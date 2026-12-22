//! Backend for a game on Wine's Wayland driver under a desktop with no other
//! way to copy a window (GNOME, Plasma before 6.8): the desktop portal's
//! screen sharing.
//!
//! The player picks the window in the desktop's own dialog. The stream then
//! runs until the game exits, and a restore token spares them the dialog next
//! time where the desktop recognises the window again.

mod pipewire;

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use zbus::blocking::{connection, Connection, MessageIterator};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::MatchRule;

use self::pipewire::Stream;
use super::wlr;
use crate::cache::atomic_write;
use crate::platform::{Platform, ProcessAccess};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";
const SOURCE_WINDOW: u32 = 2;
const PERSIST_UNTIL_REVOKED: u32 = 2;

/// How long a capture waits for sharing to start. A restored session takes
/// well under a second; a dialog waits on the player, and the next capture
/// picks up their answer.
const START_WAIT: Duration = Duration::from_secs(4);
const FRAME_WAIT: Duration = Duration::from_secs(2);
/// After a refusal, captures do not open the dialog again for this long.
const REFUSED_FOR: Duration = Duration::from_secs(60);
/// For the calls themselves; the player's answer arrives as a signal.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
const GAME_CHECK_INTERVAL: Duration = Duration::from_secs(5);

type Options<'a> = HashMap<&'a str, Value<'a>>;

struct Session {
    stream: Stream,
    game: Option<u32>,
    /// The portal ends the session with the connection that asked for it.
    bus: Bus,
}

fn connect() -> zbus::Result<Connection> {
    connection::Builder::session()?
        .method_timeout(CALL_TIMEOUT)
        .build()
}

/// A connection that closes with its owner, or on a signal that ends sharing.
struct Bus {
    connection: Connection,
    closed: Arc<AtomicBool>,
}

impl Bus {
    fn close_on(&self, rule: MatchRule<'static>) -> zbus::Result<()> {
        let mut signals = MessageIterator::for_match_rule(rule, &self.connection, None)?;
        let (connection, closed) = (self.connection.clone(), self.closed.clone());
        // Closing the connection also ends this wait.
        std::thread::spawn(move || {
            signals.next();
            closed.store(true, Ordering::Relaxed);
            let _ = connection.close();
        });
        Ok(())
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.connection.clone().close();
    }
}

enum State {
    Idle,
    Starting,
    Live(Session),
    Refused(Instant, String),
}

static STATE: Mutex<State> = Mutex::new(State::Idle);
static CHANGED: Condvar = Condvar::new();
/// One share dialog at a time, also while an older session is still live.
static ASKING: AtomicBool = AtomicBool::new(false);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn token_path() -> Option<PathBuf> {
    Some(crate::paths::state_dir().ok()?.join("screen-share-token"))
}

pub(super) fn available() -> bool {
    let sources = || -> zbus::Result<u32> {
        let connection = connect()?;
        let value: OwnedValue = connection
            .call_method(
                Some(PORTAL),
                PORTAL_PATH,
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &(SCREEN_CAST, "AvailableSourceTypes"),
            )?
            .body()
            .deserialize()?;
        Ok(value.downcast_ref::<u32>()?)
    };
    match sources() {
        Ok(kinds) => kinds & SOURCE_WINDOW != 0 && pipewire::installed(),
        Err(e) => {
            tracing::debug!("No screen-sharing portal: {e}");
            false
        }
    }
}

/// Call a portal method that answers through a `Request` object, and wait for
/// that answer however long the player takes.
fn request(
    connection: &Connection,
    method: &str,
    token: &str,
    call: impl FnOnce(Value<'_>) -> zbus::Result<zbus::Message>,
) -> Result<HashMap<String, OwnedValue>, String> {
    let fail = |e: zbus::Error| format!("The portal refused {method}: {e}");
    let sender = connection
        .unique_name()
        .map(|n| n.trim_start_matches(':').replace('.', "_"))
        .ok_or("The session bus gave no name")?;
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.portal.Request")
        .and_then(|r| r.member("Response"))
        .and_then(|r| r.path(format!("{PORTAL_PATH}/request/{sender}/{token}")))
        .map_err(fail)?
        .build();
    // Subscribed before the call, or a quick answer is missed.
    let mut answers = MessageIterator::for_match_rule(rule, connection, None).map_err(fail)?;
    call(Value::from(token)).map_err(fail)?;
    let answer = answers
        .next()
        .ok_or("The session bus closed")?
        .map_err(fail)?;
    let (code, results): (u32, HashMap<String, OwnedValue>) =
        answer.body().deserialize().map_err(fail)?;
    match code {
        0 => Ok(results),
        1 => Err("Sharing the Warframe window was cancelled".into()),
        _ => Err(format!("The portal ended {method} without a result")),
    }
}

fn start_session(game: Option<u32>, saved: Option<String>) -> Result<Session, String> {
    let fail = |e: zbus::Error| format!("The screen-sharing portal failed: {e}");
    let bus = Bus {
        connection: connect().map_err(|e| format!("Cannot connect to the session bus: {e}"))?,
        closed: Arc::default(),
    };
    let connection = &bus.connection;
    // A portal that dies never answers its requests.
    let portal_gone = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender("org.freedesktop.DBus")
        .and_then(|r| r.member("NameOwnerChanged"))
        .and_then(|r| r.arg(0, PORTAL))
        .map_err(fail)?
        .build();
    connection
        .call_method(Some(PORTAL), PORTAL_PATH, Some("org.freedesktop.DBus.Peer"), "Ping", &())
        .map_err(fail)?;
    bus.close_on(portal_gone).map_err(fail)?;

    let created = request(connection, "CreateSession", "ff_create", |token| {
        let options = Options::from([
            ("handle_token", token),
            ("session_handle_token", "ff_session".into()),
        ]);
        connection.call_method(Some(PORTAL), PORTAL_PATH, Some(SCREEN_CAST), "CreateSession", &(&options,))
    })?;
    let session: String = created
        .get("session_handle")
        .and_then(|v| v.downcast_ref::<String>().ok())
        .ok_or("The portal gave no session")?;
    let session = OwnedObjectPath::try_from(session).map_err(|e| fail(e.into()))?;
    let stopped = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface("org.freedesktop.portal.Session")
        .and_then(|r| r.member("Closed"))
        .and_then(|r| r.path(session.clone()))
        .map_err(fail)?
        .build();
    bus.close_on(stopped).map_err(fail)?;

    request(connection, "SelectSources", "ff_select", |token| {
        let mut options = Options::from([
            ("handle_token", token),
            ("types", SOURCE_WINDOW.into()),
            ("persist_mode", PERSIST_UNTIL_REVOKED.into()),
        ]);
        if let Some(saved) = &saved {
            options.insert("restore_token", saved.trim().into());
        }
        connection.call_method(
            Some(PORTAL),
            PORTAL_PATH,
            Some(SCREEN_CAST),
            "SelectSources",
            &(&session, &options),
        )
    })?;

    let started = request(connection, "Start", "ff_start", |token| {
        let options = Options::from([("handle_token", token)]);
        connection.call_method(
            Some(PORTAL),
            PORTAL_PATH,
            Some(SCREEN_CAST),
            "Start",
            &(&session, "", &options),
        )
    })?;
    // A token works once; each start hands out the next.
    if let (Some(path), Some(token)) = (
        token_path(),
        started
            .get("restore_token")
            .and_then(|v| v.downcast_ref::<String>().ok()),
    ) {
        if let Err(e) = atomic_write(&path, token.as_bytes()) {
            tracing::warn!("Cannot remember the shared window: {e}");
        }
    }
    let streams: Vec<(u32, HashMap<String, OwnedValue>)> = started
        .get("streams")
        .and_then(|v| v.try_clone().ok()?.try_into().ok())
        .ok_or("The portal shared no window")?;
    let node = streams.first().ok_or("The portal shared no window")?.0;

    let remote: zbus::zvariant::OwnedFd = connection
        .call_method(
            Some(PORTAL),
            PORTAL_PATH,
            Some(SCREEN_CAST),
            "OpenPipeWireRemote",
            &(&session, Options::new()),
        )
        .and_then(|reply| reply.body().deserialize())
        .map_err(fail)?;
    Ok(Session {
        stream: Stream::open(OwnedFd::from(remote), node)?,
        game,
        bus,
    })
}

/// A session that is already live keeps running until the new one is.
fn start(state: &mut State, saved: Option<String>) {
    if !matches!(state, State::Live(_)) {
        *state = State::Starting;
    }
    if ASKING.swap(true, Ordering::Relaxed) {
        return;
    }
    let game = Platform::find_warframe_pid();
    std::thread::spawn(move || {
        let outcome = start_session(game, saved);
        let mut state = self::state();
        ASKING.store(false, Ordering::Relaxed);
        match outcome {
            Ok(session) => {
                *state = State::Live(session);
                std::thread::spawn(end_with_game);
            }
            Err(e) => {
                tracing::warn!("Screen sharing did not start: {e}");
                if !matches!(*state, State::Live(_)) {
                    *state = State::Refused(Instant::now(), e);
                }
            }
        }
        CHANGED.notify_all();
    });
}

/// Once the game is gone no capture comes this way to notice.
fn end_with_game() {
    loop {
        std::thread::sleep(GAME_CHECK_INTERVAL);
        let mut state = state();
        expire(&mut state);
        if !matches!(*state, State::Live(_)) {
            return;
        }
    }
}

/// Open the dialog again, also after a refusal or for another window.
pub(super) fn choose_window() {
    start(&mut state(), None);
}

/// Drop a session whose game or stream is gone, and a refusal that has aged.
fn expire(state: &mut State) {
    let over = match state {
        State::Live(session) => {
            session.stream.ended()
                || session.bus.closed.load(Ordering::Relaxed)
                || session.game != Platform::find_warframe_pid()
        }
        State::Refused(at, _) => at.elapsed() > REFUSED_FOR,
        State::Idle | State::Starting => false,
    };
    if over {
        *state = State::Idle;
    }
}

pub(super) fn grab_bgra() -> Result<(Vec<u8>, u32, u32), String> {
    let mut state = state();
    expire(&mut state);
    if matches!(*state, State::Idle) {
        let saved = token_path().and_then(|p| std::fs::read_to_string(p).ok());
        start(&mut state, saved);
    }
    let (state, _) = CHANGED
        .wait_timeout_while(state, START_WAIT, |s| matches!(s, State::Starting))
        .unwrap_or_else(|e| e.into_inner());
    match &*state {
        State::Live(session) => session.stream.frame(FRAME_WAIT),
        State::Refused(_, reason) => Err(reason.clone()),
        State::Idle | State::Starting => {
            Err("Choose the Warframe window in the desktop's share dialog".into())
        }
    }
}

/// The monitor the shared window fills. The portal says how large the window
/// is but never where, so a windowed game has no rect.
pub(super) fn window_rect() -> Result<[i32; 4], String> {
    let size = match &*state() {
        State::Live(session) => session.stream.frame_size(),
        _ => None,
    }
    .ok_or("The Warframe window is not shared yet")?;
    filled_monitor(size, &wlr::randr_monitors()?)
}

fn filled_monitor(size: (u32, u32), monitors: &[(String, [i32; 4])]) -> Result<[i32; 4], String> {
    let mut filled = monitors
        .iter()
        .map(|(_, rect)| *rect)
        .filter(|r| (r[2], r[3]) == (size.0 as i32, size.1 as i32));
    match (filled.next(), filled.next()) {
        (Some(rect), None) => Ok(rect),
        (None, _) => Err("The desktop does not say where the shared window is".into()),
        _ => Err("Several monitors have the shared window's size".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fullscreen_window_is_on_the_one_monitor_of_its_size() {
        let monitor = |x, w, h| (String::new(), [x, 0, w, h]);
        let two = [monitor(0, 1920, 1080), monitor(1920, 2560, 1440)];
        assert_eq!(filled_monitor((2560, 1440), &two), Ok([1920, 0, 2560, 1440]));
        assert!(filled_monitor((800, 600), &two).is_err());
        let twins = [monitor(0, 1920, 1080), monitor(1920, 1920, 1080)];
        assert!(filled_monitor((1920, 1080), &twins).is_err());
    }

    /// Shares a running game's window, then again as after a restart. The
    /// player answers the first dialog; the second start must not open one.
    #[test]
    #[ignore = "needs a desktop session, the game window and a player"]
    fn live_share_and_restore() {
        let _ = std::fs::remove_file(token_path().unwrap());
        let shared = |tries: u32| {
            (0..tries).find_map(|_| match grab_bgra() {
                Ok(frame) => Some(frame),
                Err(e) => {
                    println!("{e}");
                    std::thread::sleep(Duration::from_secs(1));
                    None
                }
            })
        };
        let (pixels, w, h) = shared(8).expect("nothing shared");
        let at = |x: u32, y: u32| &pixels[((y * w + x) * 4) as usize..][..4];
        println!("{w}x{h} corners {:?} {:?}", at(5, 5), at(w - 5, h - 5));
        println!("rect {:?}", window_rect());
        *state() = State::Idle;
        let started = Instant::now();
        let (_, w, h) = shared(1).expect("the saved choice was not restored");
        println!("restored {w}x{h} in {:?}", started.elapsed());
    }
}
