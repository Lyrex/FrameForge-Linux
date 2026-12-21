//! Finding the game among the compositor's toplevels. No protocol carries a
//! pid, so the game is told apart by app id and title.
//!
//! `ext_foreign_toplevel_list_v1` handles feed the window copy;
//! `zwlr_foreign_toplevel_manager_v1` handles add activated and fullscreen
//! state and outputs. The two lists share no id, so an ext handle borrows that
//! state from the wlr entry with the same app id and title.

use wayland_client::globals::{registry_queue_init, GlobalList, GlobalListContents};
use wayland_client::protocol::{
    wl_output::{self, WlOutput},
    wl_registry::{self, WlRegistry},
};
use wayland_client::{event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
};

use crate::platform::{Platform, ProcessAccess};

const NOT_FOUND: &str = "Warframe window not found";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Candidate {
    pub app_id: String,
    pub title: String,
    pub activated: bool,
    pub fullscreen: bool,
}

/// winewayland sets the lower-cased exe name as the app id, Proton may set the
/// Steam app id. The title alone is only trusted when it is exactly the game's:
/// browser tabs and Steam dialogs carry the name too.
fn tier(c: &Candidate) -> Option<u8> {
    let app_id = c.app_id.to_ascii_lowercase();
    if app_id.contains("steam_app_230410") || app_id.contains("warframe") {
        Some(0)
    } else if c.title.eq_ignore_ascii_case("Warframe") {
        Some(1)
    } else {
        None
    }
}

/// The best tier wins; within it the activated, then the fullscreen window,
/// then the first listed.
fn pick(candidates: &[Candidate], game_running: bool) -> Option<usize> {
    if !game_running {
        return None;
    }
    candidates
        .iter()
        .enumerate()
        .filter_map(|(i, c)| Some((i, c, tier(c)?)))
        .min_by_key(|(_, c, tier)| (*tier, !c.activated, !c.fullscreen))
        .map(|(i, ..)| i)
}

#[derive(Default)]
pub(super) struct Entry {
    candidate: Candidate,
    outputs: Vec<WlOutput>,
    done: bool,
}

#[derive(Default)]
pub(super) struct State {
    ext: Vec<(ExtForeignToplevelHandleV1, Entry)>,
    wlr: Vec<(ZwlrForeignToplevelHandleV1, Entry)>,
    /// Every output with its `wl_output.name` (version 4), empty before that.
    pub outputs: Vec<(WlOutput, String)>,
}

/// The connection the listing ran on, kept open so the matched handle stays
/// valid for the copy that follows.
#[expect(
    dead_code,
    reason = "the grab and the placement do not use the connection yet"
)]
pub(super) struct Listing {
    pub conn: Connection,
    pub queue: EventQueue<State>,
    pub globals: GlobalList,
    pub state: State,
}

/// The matched wlr entry: what placement can tell without compositor IPC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WlrGame {
    pub fullscreen: bool,
    /// `wl_output` names of the outputs the window is on.
    pub outputs: Vec<String>,
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the grab and the placement do not use the match yet"
    )
)]
pub(super) struct Game {
    /// Absent when the compositor has no `ext_foreign_toplevel_list_v1`.
    pub ext: Option<ExtForeignToplevelHandleV1>,
    /// Absent when the compositor has no `zwlr_foreign_toplevel_manager_v1`.
    pub wlr: Option<WlrGame>,
}

/// Bind both toplevel lists where offered and wait until every handle has sent
/// its `done`.
pub(super) fn list() -> Result<Listing, String> {
    let conn = Connection::connect_to_env()
        .map_err(|e| format!("Cannot connect to the Wayland compositor: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)
        .map_err(|e| format!("Cannot read the Wayland globals: {e}"))?;
    let qh = queue.handle();
    let mut state = State::default();
    // Outputs first: `output_enter` is only sent for outputs the client has
    // already bound, and not every compositor resends it on a later bind.
    for g in globals.contents().clone_list() {
        if g.interface == WlOutput::interface().name {
            let output: WlOutput = globals.registry().bind(g.name, g.version.min(4), &qh, ());
            state.outputs.push((output, String::new()));
        }
    }
    let ext: Option<ExtForeignToplevelListV1> = globals.bind(&qh, 1..=1, ()).ok();
    let wlr: Option<ZwlrForeignToplevelManagerV1> = globals.bind(&qh, 1..=3, ()).ok();
    if ext.is_none() && wlr.is_none() {
        return Err("The compositor lists no toplevels".into());
    }
    // Each handle's initial events arrive in one burst, so one roundtrip
    // normally ends with every `done`; the bound covers a slow compositor.
    for _ in 0..5 {
        queue
            .roundtrip(&mut state)
            .map_err(|e| format!("Wayland roundtrip failed: {e}"))?;
        let ext_done = state.ext.iter().all(|(_, e)| e.done);
        if ext_done && state.wlr.iter().all(|(_, e)| e.done) {
            break;
        }
    }
    Ok(Listing {
        conn,
        queue,
        globals,
        state,
    })
}

impl Listing {
    pub fn game(&self) -> Option<Game> {
        let running = Platform::find_warframe_pid().is_some();
        let ext: Vec<_> = self.state.ext.iter().filter(|(_, e)| e.done).collect();
        let wlr: Vec<_> = self.state.wlr.iter().filter(|(_, e)| e.done).collect();
        let wlr_candidates: Vec<Candidate> = wlr.iter().map(|(_, e)| e.candidate.clone()).collect();
        let ext_candidates: Vec<Candidate> = ext
            .iter()
            .map(|(_, e)| {
                let paired = wlr_candidates
                    .iter()
                    .find(|w| w.app_id == e.candidate.app_id && w.title == e.candidate.title);
                Candidate {
                    activated: paired.is_some_and(|w| w.activated),
                    fullscreen: paired.is_some_and(|w| w.fullscreen),
                    ..e.candidate.clone()
                }
            })
            .collect();
        let ext = pick(&ext_candidates, running).map(|i| ext[i].0.clone());
        let wlr = pick(&wlr_candidates, running).map(|i| {
            let entry = &wlr[i].1;
            WlrGame {
                fullscreen: entry.candidate.fullscreen,
                outputs: entry
                    .outputs
                    .iter()
                    .filter_map(|o| self.state.outputs.iter().find(|(out, _)| out == o))
                    .map(|(_, name)| name.clone())
                    .collect(),
            }
        });
        (ext.is_some() || wlr.is_some()).then_some(Game { ext, wlr })
    }

    pub fn game_or_err(&self) -> Result<Game, String> {
        self.game().ok_or_else(|| NOT_FOUND.into())
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        output: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            if let Some((_, n)) = state.outputs.iter_mut().find(|(o, _)| o == output) {
                *n = name;
            }
        }
    }
}

impl Dispatch<ExtForeignToplevelListV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ExtForeignToplevelListV1,
        event: ext_foreign_toplevel_list_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = event {
            state.ext.push((toplevel, Entry::default()));
        }
    }

    event_created_child!(State, ExtForeignToplevelListV1, [
        ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ExtForeignToplevelHandleV1,
        event: ext_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_foreign_toplevel_handle_v1::Event;
        if let Event::Closed = event {
            state.ext.retain(|(h, _)| h != handle);
            return;
        }
        let Some((_, entry)) = state.ext.iter_mut().find(|(h, _)| h == handle) else {
            return;
        };
        match event {
            Event::Title { title } => entry.candidate.title = title,
            Event::AppId { app_id } => entry.candidate.app_id = app_id,
            Event::Done => entry.done = true,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: zwlr_foreign_toplevel_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Event::Toplevel { toplevel } = event {
            state.wlr.push((toplevel, Entry::default()));
        }
    }

    event_created_child!(State, ZwlrForeignToplevelManagerV1, [
        zwlr_foreign_toplevel_manager_v1::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        handle: &ZwlrForeignToplevelHandleV1,
        event: zwlr_foreign_toplevel_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::{Event, State as Flag};
        if let Event::Closed = event {
            state.wlr.retain(|(h, _)| h != handle);
            return;
        }
        let Some((_, entry)) = state.wlr.iter_mut().find(|(h, _)| h == handle) else {
            return;
        };
        match event {
            Event::Title { title } => entry.candidate.title = title,
            Event::AppId { app_id } => entry.candidate.app_id = app_id,
            Event::State { state: flags } => {
                let has = |flag: Flag| {
                    flags
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .any(|&f| u32::from_ne_bytes(f) == flag as u32)
                };
                entry.candidate.activated = has(Flag::Activated);
                entry.candidate.fullscreen = has(Flag::Fullscreen);
            }
            Event::OutputEnter { output } => entry.outputs.push(output),
            Event::OutputLeave { output } => entry.outputs.retain(|o| *o != output),
            Event::Done => entry.done = true,
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(app_id: &str, title: &str) -> Candidate {
        Candidate {
            app_id: app_id.into(),
            title: title.into(),
            ..Candidate::default()
        }
    }

    #[test]
    fn wine_exe_name_matches() {
        let windows = [
            window("firefox", "Mozilla Firefox"),
            window("warframe.x64.exe", "Warframe"),
        ];
        assert_eq!(pick(&windows, true), Some(1));
    }

    #[test]
    fn steam_app_id_matches() {
        let windows = [window("steam", "Steam"), window("steam_app_230410", "")];
        assert_eq!(pick(&windows, true), Some(1));
    }

    #[test]
    fn exact_title_matches_without_an_app_id() {
        assert_eq!(pick(&[window("", "Warframe")], true), Some(0));
    }

    #[test]
    fn a_title_merely_naming_the_game_is_rejected() {
        let windows = [
            window("firefox", "Warframe - Wiki"),
            window("steam", "Warframe - Steam"),
        ];
        assert_eq!(pick(&windows, true), None);
    }

    #[test]
    fn app_id_beats_an_exact_title() {
        let windows = [
            window("some.exe", "Warframe"),
            window("warframe.x64.exe", "Loading"),
        ];
        assert_eq!(pick(&windows, true), Some(1));
    }

    #[test]
    fn ties_prefer_activated_then_fullscreen() {
        let plain = window("warframe.x64.exe", "Warframe");
        let fullscreen = Candidate {
            fullscreen: true,
            ..plain.clone()
        };
        let activated = Candidate {
            activated: true,
            ..plain.clone()
        };
        assert_eq!(pick(&[plain.clone(), fullscreen.clone()], true), Some(1));
        assert_eq!(pick(&[fullscreen, activated, plain], true), Some(1));
    }

    #[test]
    fn no_game_process_matches_nothing() {
        assert_eq!(pick(&[window("warframe.x64.exe", "Warframe")], false), None);
    }

    /// Needs a compositor with both lists (sway 1.12) on `WAYLAND_DISPLAY`
    /// and a Wine-on-Wayland process run as `Warframe.x64.exe`, which Wine
    /// lists with the app id `warframe.x64.exe`.
    #[test]
    #[ignore]
    fn live_listing_finds_the_game_by_app_id() {
        assert!(super::super::interfaces_present());
        let listing = list().expect("listing");
        let game = listing.game_or_err().expect("game");
        assert!(game.ext.is_some(), "no ext handle");
        let wlr = game.wlr.expect("no wlr entry");
        println!("ext {:?} wlr {wlr:?}", game.ext.unwrap().id());
        assert!(!wlr.outputs.is_empty() && wlr.outputs.iter().all(|n| !n.is_empty()));
    }
}
