//! KDE Wayland backend, for a game on Wine's Wayland driver. A thread on its
//! own Wayland connection follows `org_kde_plasma_window_management` and the
//! outputs, so readers find the game window under a mutex without a round trip.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{
    wl_output::WlOutput,
    wl_registry::{self, WlRegistry},
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};
use wayland_protocols_plasma::plasma_window_management::client::{
    org_kde_plasma_window::{self, OrgKdePlasmaWindow},
    org_kde_plasma_window_management::{self, OrgKdePlasmaWindowManagement},
};

use crate::platform::{Platform, ProcessAccess};

const NOT_FOUND: &str = "Warframe window not found";

#[derive(Clone, Debug, Default)]
struct Window {
    pid: u32,
    title: String,
    /// `client_geometry`, logical pixels. `geometry` would include the
    /// server-side decoration, which X11 leaves out of a window's rect.
    rect: Option<[i32; 4]>,
    /// Set by `initial_state`; version 18 has no `mapped` event.
    ready: bool,
}

#[derive(Default)]
struct Shared {
    /// Keyed by the protocol's uuid, braces included.
    windows: HashMap<String, Window>,
    /// Logical `[x, y, w, h]` per `wl_output` global name.
    outputs: HashMap<u32, [i32; 4]>,
    /// Cleared when the connection dies, e.g. on a KWin restart.
    alive: bool,
}

/// The game window as the protocol reports it, in logical pixels.
pub(super) struct GameWindow {
    pub uuid: String,
    pub rect: [i32; 4],
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// Windows are matched by pid at read time, so a game restart needs nothing
/// from the thread. One process may own several toplevels: the one titled
/// "Warframe" wins, then the largest.
fn pick(windows: &HashMap<String, Window>, pid: u32) -> Option<&str> {
    windows
        .iter()
        .filter(|(_, w)| w.ready && w.pid == pid)
        .filter_map(|(uuid, w)| Some((uuid, w, w.rect?)))
        .max_by_key(|(_, w, [.., width, height])| {
            (
                w.title == "Warframe",
                i64::from(*width) * i64::from(*height),
            )
        })
        .map(|(uuid, ..)| uuid.as_str())
}

static TRACKER: Mutex<Option<Arc<Mutex<Shared>>>> = Mutex::new(None);

/// The running tracker, started on first use and again after its connection died.
fn tracker() -> Result<Arc<Mutex<Shared>>, String> {
    let mut slot = TRACKER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(shared) = slot.as_ref().filter(|s| lock(s).alive) {
        return Ok(shared.clone());
    }
    let shared = start()?;
    *slot = Some(shared.clone());
    Ok(shared)
}

/// Whether the compositor offers the window-management protocol.
pub(super) fn interfaces_present() -> bool {
    tracker()
        .inspect_err(|e| tracing::debug!("KDE window management unavailable: {e}"))
        .is_ok()
}

pub(super) fn game_window() -> Result<GameWindow, String> {
    let pid = Platform::find_warframe_pid().ok_or(NOT_FOUND)?;
    let shared = tracker()?;
    let shared = lock(&shared);
    let uuid = pick(&shared.windows, pid).ok_or(NOT_FOUND)?;
    let rect = shared.windows[uuid].rect.ok_or(NOT_FOUND)?;
    Ok(GameWindow {
        uuid: uuid.to_owned(),
        rect,
    })
}

/// The game's rect in XWayland pixels, the space the X11 backend reports in.
pub(super) fn window_rect() -> Result<[i32; 4], String> {
    let rect = game_window()?.rect;
    let outputs: Vec<[i32; 4]> = lock(&*tracker()?).outputs.values().copied().collect();
    let (conn, screen) = xcb::Connection::connect(None)
        .map_err(|e| format!("Cannot connect to the X server: {e}"))?;
    let root = conn
        .get_setup()
        .roots()
        .nth(screen as usize)
        .ok_or("No X screen")?;
    let x_root = (
        u32::from(root.width_in_pixels()),
        u32::from(root.height_in_pixels()),
    );
    to_xwayland(rect, &outputs, x_root).ok_or_else(|| "No Wayland outputs known".into())
}

/// Logical to XWayland pixels. KWin scales X clients by one global factor from
/// the origin (the largest output scale, or 1 when the user switches Xwayland
/// scaling off), and Xwayland's root runs from 0 to the furthest output end, so
/// the root against that end gives the factor without reading any
/// configuration or pairing outputs by name.
///
/// Halves round down. KWin rounded the X size to the nearest logical pixel,
/// halves up, so 52 X px became 41.6 → 42 logical, and 42 × 1.25 = 52.5 has to
/// come back as 52. Other sizes can still be a pixel off.
fn to_xwayland(rect: [i32; 4], outputs: &[[i32; 4]], x_root: (u32, u32)) -> Option<[i32; 4]> {
    let end = |axis: usize| {
        let end = outputs.iter().map(|o| o[axis] + o[axis + 2]).max()?;
        (end > 0).then_some(f64::from(end))
    };
    let (rx, ry) = (f64::from(x_root.0) / end(0)?, f64::from(x_root.1) / end(1)?);
    let [x, y, w, h] = rect.map(f64::from);
    Some([x * rx, y * ry, w * rx, h * ry].map(|v| (v - 0.5).ceil() as i32))
}

/// `QImage::Format` values of the two byte orders KWin hands back, both R,G,B,A
/// in memory.
const RGBA8888: u32 = 17;
const RGBA8888_PREMULTIPLIED: u32 = 18;

/// Checked before the pipe is read, so a frame KWin describes wrongly is
/// refused by name instead of surfacing as a short read.
fn check_layout(width: u32, height: u32, stride: u32, format: u32) -> Result<(), String> {
    if format != RGBA8888 && format != RGBA8888_PREMULTIPLIED {
        return Err(format!("KWin returned unsupported pixel format {format}"));
    }
    if width == 0 || height == 0 || u64::from(stride) < u64::from(width) * 4 {
        return Err(format!(
            "KWin described an unusable frame: {width}×{height} with stride {stride}"
        ));
    }
    Ok(())
}

/// Packed BGRA with alpha 255, the shape the X11 grab returns. The stride may
/// exceed `width × 4`; the padding is dropped.
fn frame_to_bgra(
    raw: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    format: u32,
) -> Result<Vec<u8>, String> {
    check_layout(width, height, stride, format)?;
    let (row, stride) = (width as usize * 4, stride as usize);
    if raw.len() < stride * height as usize {
        return Err(format!(
            "KWin frame of {} bytes does not fit {width}×{height} with stride {stride}",
            raw.len()
        ));
    }
    let mut out = Vec::with_capacity(row * height as usize);
    for line in raw.chunks(stride).take(height as usize) {
        for &[r, g, b, _] in line[..row].as_chunks::<4>().0 {
            out.extend_from_slice(&[b, g, r, 255]);
        }
    }
    Ok(out)
}

/// Grab the game window through KWin's ScreenShot2.
pub(super) fn grab_bgra() -> Result<(Vec<u8>, u32, u32), String> {
    grab_window(&game_window()?.uuid)
}

fn grab_window(uuid: &str) -> Result<(Vec<u8>, u32, u32), String> {
    use std::io::Read;
    use zbus::zvariant::{Fd, OwnedValue, Value};

    let conn = zbus::blocking::Connection::session()
        .map_err(|e| format!("Cannot connect to the session bus: {e}"))?;
    let (mut reader, writer) =
        std::io::pipe().map_err(|e| format!("Cannot open a pipe for KWin: {e}"))?;
    // By default the frame includes the window shadow: larger than the window,
    // with a transparent border.
    let options = HashMap::from([("include-shadow", Value::Bool(false))]);
    let reply = conn.call_method(
        Some("org.kde.KWin"),
        "/org/kde/KWin/ScreenShot2",
        Some("org.kde.KWin.ScreenShot2"),
        "CaptureWindow",
        &(uuid, options, Fd::from(&writer)),
    );
    // Our copy of the write end must close before reading, or a write KWin
    // abandons never produces end-of-file. The pixels follow the reply, so the
    // call needs no concurrent reader.
    drop(writer);
    let reply = reply.map_err(|e| format!("KWin could not capture the window: {e}"))?;
    let meta: HashMap<String, OwnedValue> = reply
        .body()
        .deserialize()
        .map_err(|e| format!("Unreadable KWin reply: {e}"))?;
    let field = |key: &str| {
        meta.get(key)
            .and_then(|v| v.downcast_ref::<u32>().ok())
            .ok_or_else(|| format!("KWin reply lacks `{key}`"))
    };
    let (width, height, stride, format) = (
        field("width")?,
        field("height")?,
        field("stride")?,
        field("format")?,
    );
    check_layout(width, height, stride, format)?;
    let mut raw = vec![0u8; stride as usize * height as usize];
    reader
        .read_exact(&mut raw)
        .map_err(|e| format!("KWin sent an incomplete frame: {e}"))?;
    Ok((
        frame_to_bgra(&raw, width, height, stride, format)?,
        width,
        height,
    ))
}

struct State {
    shared: Arc<Mutex<Shared>>,
    xdg_outputs: ZxdgOutputManagerV1,
}

impl State {
    fn bind_output(&self, registry: &WlRegistry, name: u32, version: u32, qh: &QueueHandle<Self>) {
        let output: WlOutput = registry.bind(name, version.min(4), qh, ());
        self.xdg_outputs.get_xdg_output(&output, qh, name);
    }
}

fn start() -> Result<Arc<Mutex<Shared>>, String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("No Wayland display: {e}"))?;
    let (globals, mut queue) =
        registry_queue_init::<State>(&conn).map_err(|e| format!("Wayland registry: {e}"))?;
    let qh = queue.handle();
    // Capped at the crate's version 18: KWin advertises 21, whose extra
    // `mapped` event the generated parser rejects, killing the connection.
    let management: OrgKdePlasmaWindowManagement = globals
        .bind(&qh, 17..=18, ())
        .map_err(|e| format!("org_kde_plasma_window_management: {e}"))?;
    let xdg_outputs = globals
        .bind(&qh, 1..=3, ())
        .map_err(|e| format!("zxdg_output_manager_v1: {e}"))?;
    let shared = Arc::new(Mutex::new(Shared {
        alive: true,
        ..Default::default()
    }));
    let mut state = State {
        shared: shared.clone(),
        xdg_outputs,
    };
    for global in globals.contents().clone_list() {
        if global.interface == WlOutput::interface().name {
            state.bind_output(globals.registry(), global.name, global.version, &qh);
        }
    }
    // The first round trip announces the existing windows, the second
    // delivers their state through `initial_state`.
    for _ in 0..2 {
        queue
            .roundtrip(&mut state)
            .map_err(|e| format!("Wayland round trip: {e}"))?;
    }
    std::thread::Builder::new()
        .name("kde-windows".into())
        .spawn(move || {
            // Clears `alive` on every exit, a panicking handler included, so
            // the next reader starts a new tracker instead of reading frozen state.
            struct Exit(Arc<Mutex<Shared>>);
            impl Drop for Exit {
                fn drop(&mut self) {
                    lock(&self.0).alive = false;
                }
            }
            let _exit = Exit(state.shared.clone());
            let _management = management;
            let error = loop {
                if let Err(e) = queue.blocking_dispatch(&mut state) {
                    break e;
                }
            };
            tracing::warn!("KDE window tracking stopped: {error}");
        })
        .map_err(|e| format!("Cannot start the KDE window thread: {e}"))?;
    Ok(shared)
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == WlOutput::interface().name => {
                state.bind_output(registry, name, version, qh);
            }
            wl_registry::Event::GlobalRemove { name } => {
                lock(&state.shared).outputs.remove(&name);
            }
            _ => {}
        }
    }
}

impl Dispatch<OrgKdePlasmaWindowManagement, ()> for State {
    fn event(
        _: &mut Self,
        management: &OrgKdePlasmaWindowManagement,
        event: org_kde_plasma_window_management::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let org_kde_plasma_window_management::Event::WindowWithUuid { uuid, .. } = event {
            management.get_window_by_uuid(uuid.clone(), qh, uuid);
        }
    }
}

impl Dispatch<OrgKdePlasmaWindow, String> for State {
    fn event(
        state: &mut Self,
        window: &OrgKdePlasmaWindow,
        event: org_kde_plasma_window::Event,
        uuid: &String,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use org_kde_plasma_window::Event;
        let mut shared = lock(&state.shared);
        if let Event::Unmapped = event {
            shared.windows.remove(uuid);
            window.destroy();
            return;
        }
        let entry = shared.windows.entry(uuid.clone()).or_default();
        match event {
            Event::PidChanged { pid } => entry.pid = pid,
            Event::TitleChanged { title } => entry.title = title,
            Event::ClientGeometry {
                x,
                y,
                width,
                height,
            } => {
                entry.rect = Some([x, y, width as i32, height as i32]);
            }
            Event::InitialState => entry.ready = true,
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputV1, u32> for State {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mut shared = lock(&state.shared);
        let output = shared.outputs.entry(*name).or_default();
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => [output[0], output[1]] = [x, y],
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                [output[2], output[3]] = [width, height];
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(State: ignore WlOutput);
wayland_client::delegate_noop!(State: ZxdgOutputManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    const TWO_4K_AT_125: [[i32; 4]; 2] = [[0, 0, 3072, 1728], [3072, 0, 3072, 1728]];

    #[test]
    fn fullscreen_on_second_monitor_at_scale_125() {
        assert_eq!(
            to_xwayland([3072, 0, 3072, 1728], &TWO_4K_AT_125, (7680, 2160)),
            Some([3840, 0, 3840, 2160])
        );
    }

    #[test]
    fn partial_window_on_second_monitor_matches_x11() {
        // Measured: X11 reports this window at +5000+435 296x52.
        assert_eq!(
            to_xwayland([4000, 348, 237, 42], &TWO_4K_AT_125, (7680, 2160)),
            Some([5000, 435, 296, 52])
        );
    }

    #[test]
    fn layout_not_starting_at_the_origin() {
        // Xwayland sizes its root from 0 to the furthest output end.
        let outputs = [[1920, 0, 3072, 1728]];
        assert_eq!(
            to_xwayland([1920, 0, 3072, 1728], &outputs, (6240, 2160)),
            Some([2400, 0, 3840, 2160])
        );
    }

    #[test]
    fn mixed_scales_use_the_largest() {
        // 1080p at 1 beside 4K at 1.5: KWin scales every X client by 1.5.
        let outputs = [[0, 0, 1920, 1080], [1920, 0, 2560, 1440]];
        assert_eq!(
            to_xwayland([1920, 0, 2560, 1440], &outputs, (6720, 2160)),
            Some([2880, 0, 3840, 2160])
        );
    }

    #[test]
    fn xwayland_scaling_off_is_identity() {
        assert_eq!(
            to_xwayland([4000, 348, 237, 42], &TWO_4K_AT_125, (6144, 1728)),
            Some([4000, 348, 237, 42])
        );
    }

    fn win(pid: u32, title: &str, w: i32) -> Window {
        Window {
            pid,
            title: title.into(),
            rect: Some([0, 0, w, w]),
            ready: true,
        }
    }

    #[test]
    fn game_window_is_matched_by_pid() {
        let windows = HashMap::from([
            ("{a}".to_string(), win(7, "Warframe", 900)),
            ("{b}".to_string(), win(42, "Launcher", 100)),
            ("{c}".to_string(), win(42, "Warframe", 50)),
            (
                "{d}".to_string(),
                Window {
                    ready: false,
                    ..win(42, "Warframe", 900)
                },
            ),
        ]);
        assert_eq!(pick(&windows, 42), Some("{c}"));
        assert_eq!(pick(&windows, 99), None);
    }

    /// Needs a Plasma session; any window stands in for the game.
    #[test]
    #[ignore]
    fn live_tracker_finds_windows_by_pid() {
        let shared = tracker().expect("KDE window management");
        std::thread::sleep(std::time::Duration::from_secs(1));
        let shared = lock(&shared);
        assert!(shared.alive, "connection died after the bind");
        let outputs: Vec<_> = shared.outputs.values().copied().collect();
        for (uuid, w) in shared.windows.iter().filter(|(_, w)| w.ready) {
            let rect = w.rect.unwrap();
            assert!(pick(&shared.windows, w.pid).is_some());
            println!("{uuid} pid={} {:?} {rect:?}", w.pid, w.title);
        }
        assert!(!outputs.is_empty());
    }

    #[test]
    fn frame_swaps_red_and_blue_and_forces_alpha() {
        let rgba = [1, 2, 3, 4, 5, 6, 7, 8];
        for format in [RGBA8888, RGBA8888_PREMULTIPLIED] {
            assert_eq!(
                frame_to_bgra(&rgba, 2, 1, 8, format).unwrap(),
                [3, 2, 1, 255, 7, 6, 5, 255]
            );
        }
    }

    #[test]
    fn frame_drops_stride_padding() {
        // Two rows of one pixel, each followed by four bytes of padding.
        let rgba = [1, 2, 3, 4, 9, 9, 9, 9, 5, 6, 7, 8, 9, 9, 9, 9];
        for format in [RGBA8888, RGBA8888_PREMULTIPLIED] {
            assert_eq!(
                frame_to_bgra(&rgba, 1, 2, 8, format).unwrap(),
                [3, 2, 1, 255, 7, 6, 5, 255]
            );
        }
    }

    #[test]
    fn frame_refuses_an_empty_size() {
        for (w, h, stride) in [(0, 1, 0), (0, 1, 8), (1, 0, 4)] {
            assert!(frame_to_bgra(&[0; 8], w, h, stride, RGBA8888).is_err());
        }
    }

    #[test]
    fn layout_names_the_format_before_any_pixels_exist() {
        let err = check_layout(1, 1, 4, 6).unwrap_err();
        assert!(err.contains("format 6"), "{err}");
    }

    #[test]
    fn frame_refuses_other_formats() {
        let err = frame_to_bgra(&[0; 4], 1, 1, 4, 6).unwrap_err();
        assert!(err.contains('6'), "{err}");
    }

    #[test]
    fn frame_refuses_a_stride_shorter_than_a_row() {
        assert!(frame_to_bgra(&[0; 8], 2, 1, 4, RGBA8888).is_err());
    }

    /// Needs a Plasma session; any window stands in for the game.
    #[test]
    #[ignore]
    fn live_grab_of_a_found_window() {
        let shared = tracker().expect("KDE window management");
        std::thread::sleep(std::time::Duration::from_secs(1));
        let pid = {
            let shared = lock(&shared);
            shared
                .windows
                .values()
                .find(|w| w.ready && w.rect.is_some())
                .expect("a window")
                .pid
        };
        let uuid = pick(&lock(&shared).windows, pid)
            .expect("window")
            .to_owned();
        let t = std::time::Instant::now();
        let (px, w, h) = grab_window(&uuid).expect("grab");
        println!("{uuid} {w}×{h} in {:?}", t.elapsed());
        assert_eq!(px.len(), (w * h * 4) as usize);
        assert!(px.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        assert!(px.iter().any(|&b| b != 0), "frame is blank");
        let gone = grab_window("{00000000-0000-0000-0000-000000000000}").unwrap_err();
        assert!(gone.contains("InvalidWindow"), "{gone}");
    }

    #[test]
    fn no_outputs_is_none() {
        assert_eq!(to_xwayland([0, 0, 10, 10], &[], (1920, 1080)), None);
    }
}
