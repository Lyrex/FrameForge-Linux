//! Where the game is: its logical rect on the compositor's output layout, and
//! that rect in the pixels of the X11 windows the overlays are.
//!
//! sway, Hyprland and niri answer over their own IPC for any window. Without
//! one, only a fullscreen game can be placed, on the output it fills. niri
//! gives a tiled window no position, so that one is looked up in the picture.

use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::{delegate_dispatch, Connection, Dispatch, QueueHandle};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};

use super::ipc::{ipc_game, Ipc, Spot};
use super::screencopy;
use super::toplevels::{self, WlrGame};
use super::wayland::{self, ignore_events, Output};
use super::Rect;
use crate::platform::{Platform, ProcessAccess};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Placement {
    pub output: String,
    pub spot: Spot,
    pub output_rect: Rect,
}

/// Maps a logical rect into the pixels of the RandR monitor named like its
/// output, scaled by the monitor's size over the output's. The scale is taken
/// per output because sway leaves the X root at its size from before a scale
/// change while the monitors follow the new scale.
fn to_xwayland(rect: Rect, output: Rect, monitor: Rect) -> Option<Rect> {
    if output[2] <= 0 || output[3] <= 0 {
        return None;
    }
    let sx = f64::from(monitor[2]) / f64::from(output[2]);
    let sy = f64::from(monitor[3]) / f64::from(output[3]);
    let at = |v: i32, origin: i32, to: i32, scale: f64| {
        to + (f64::from(v - origin) * scale).round() as i32
    };
    Some([
        at(rect[0], output[0], monitor[0], sx),
        at(rect[1], output[1], monitor[1], sy),
        (f64::from(rect[2]) * sx).round() as i32,
        (f64::from(rect[3]) * sy).round() as i32,
    ])
}

/// Without compositor IPC the game can be placed only when it is fullscreen,
/// and then it fills the output it is on.
fn fullscreen_placement(game: &WlrGame, outputs: &[(String, Rect)]) -> Result<Placement, String> {
    if !game.fullscreen {
        return Err("The game is windowed and this compositor has no IPC to say where".into());
    }
    let name = game
        .outputs
        .first()
        .ok_or("The compositor puts the game on no output")?;
    let (_, output_rect) = outputs
        .iter()
        .find(|(n, _)| n == name)
        .ok_or_else(|| format!("The compositor reports no layout for output {name}"))?;
    Ok(Placement {
        output: name.clone(),
        spot: Spot::At(*output_rect),
        output_rect: *output_rect,
    })
}

#[derive(Default)]
struct Layout {
    outputs: Vec<Output>,
}

impl AsMut<Vec<Output>> for Layout {
    fn as_mut(&mut self) -> &mut Vec<Output> {
        &mut self.outputs
    }
}

delegate_dispatch!(Layout: [WlOutput: ()] => Output);
ignore_events!(Layout: ZxdgOutputManagerV1);

/// wlroots reports every `wl_output.geometry` at 0,0, so each output's logical
/// position comes from `zxdg_output_v1`.
fn output_layout() -> Result<Vec<Output>, String> {
    let (conn, globals) = wayland::connect()?;
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    // Version 2 added the output name.
    let manager: ZxdgOutputManagerV1 = globals.bind(&qh, 2..=3)?;
    let mut layout = Layout {
        outputs: globals.outputs(&qh),
    };
    for (i, output) in layout.outputs.iter().enumerate() {
        manager.get_xdg_output(&output.proxy, &qh, i);
    }
    wayland::roundtrip(&conn, &mut queue, &mut layout)?;
    Ok(layout.outputs)
}

impl Dispatch<ZxdgOutputV1, usize> for Layout {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        i: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zxdg_output_v1::Event;
        let output = &mut state.outputs[*i];
        match event {
            Event::Name { name } => output.name = name,
            Event::LogicalPosition { x, y } => (output.logical[0], output.logical[1]) = (x, y),
            Event::LogicalSize { width, height } => {
                (output.logical[2], output.logical[3]) = (width, height)
            }
            _ => {}
        }
    }
}

/// The game's placement and how many outputs the compositor has.
pub(super) fn locate() -> Result<(Placement, usize), String> {
    let running = Platform::find_warframe_pid().is_some();
    let ipc = ipc_game(running);
    match &ipc {
        Some(Ipc::Placed(game)) => {
            let layout = output_layout()?;
            let output = layout
                .iter()
                .find(|o| o.name == game.output)
                .ok_or_else(|| {
                    format!(
                        "The compositor reports no layout for output {}",
                        game.output
                    )
                })?;
            let placed = Placement {
                output: game.output.clone(),
                spot: game.spot.clone(),
                output_rect: output.logical,
            };
            return Ok((placed, layout.len()));
        }
        Some(Ipc::Answered(e)) => return Err(e.clone()),
        _ => {}
    }
    let fullscreen = || {
        let layout: Vec<_> = output_layout()?
            .into_iter()
            .map(|o| (o.name, o.logical))
            .collect();
        let wlr = toplevels::list()?.game_or_err()?.wlr.ok_or(
            "The compositor has no zwlr_foreign_toplevel_manager_v1 and no IPC to place the game",
        )?;
        Ok((fullscreen_placement(&wlr, &layout)?, layout.len()))
    };
    fullscreen().map_err(|e: String| match ipc {
        Some(Ipc::Unavailable(ipc_error)) => format!("{ipc_error}; {e}"),
        _ => e,
    })
}

fn randr_monitors() -> Result<Vec<(String, Rect)>, String> {
    let (conn, screen) =
        xcb::Connection::connect_with_extensions(None, &[xcb::Extension::RandR], &[])
            .map_err(|e| format!("Cannot connect to the X server: {e}"))?;
    let root = conn
        .get_setup()
        .roots()
        .nth(screen as usize)
        .ok_or("No X screen")?
        .root();
    let reply = conn
        .wait_for_reply(conn.send_request(&xcb::randr::GetMonitors {
            window: root,
            get_active: true,
        }))
        .map_err(|e| format!("Cannot list the X monitors: {e}"))?;
    reply
        .monitors()
        .map(|m| {
            let name = conn
                .wait_for_reply(conn.send_request(&xcb::x::GetAtomName { atom: m.name() }))
                .map_err(|e| format!("Cannot read an X monitor name: {e}"))?;
            let rect = [
                i32::from(m.x()),
                i32::from(m.y()),
                i32::from(m.width()),
                i32::from(m.height()),
            ];
            Ok((name.name().to_string(), rect))
        })
        .collect()
}

/// The monitor named like the output; a lone monitor of another name still
/// pairs with a lone output, as xwayland-satellite names its own.
fn monitor_for(output: &str, monitors: &[(String, Rect)], outputs: usize) -> Option<Rect> {
    match monitors {
        [(_, rect)] if outputs == 1 => Some(*rect),
        _ => monitors.iter().find(|(n, _)| n == output).map(|(_, r)| *r),
    }
}

fn rect_of(placed: &Placement) -> Result<Rect, String> {
    match &placed.spot {
        Spot::At(rect) => Ok(*rect),
        Spot::Tiled(tile) => screencopy::find_tile(placed, tile),
    }
}

/// The game's rect in the pixels GDK gives a Wayland client: logical ones
/// times the output's integer scale.
pub(super) fn gdk_rect() -> Result<Rect, String> {
    let (placed, _) = locate()?;
    let rect = rect_of(&placed)?;
    let scale = output_layout()?
        .into_iter()
        .find(|o| o.name == placed.output)
        .map_or(1, |o| o.scale);
    Ok(rect.map(|v| v * scale))
}

/// The game's rect in XWayland pixels, the space the X11 backend reports in.
pub(super) fn xwayland_rect() -> Result<Rect, String> {
    let (placed, outputs) = locate()?;
    let rect = rect_of(&placed)?;
    let monitor = monitor_for(&placed.output, &randr_monitors()?, outputs)
        .ok_or_else(|| format!("The X server has no monitor for output {}", placed.output))?;
    to_xwayland(rect, placed.output_rect, monitor)
        .ok_or_else(|| format!("Output {} has no size", placed.output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xwayland_at_scale_1_is_the_logical_rect() {
        let out = [0, 0, 1920, 1080];
        assert_eq!(
            to_xwayland([200, 100, 400, 300], out, out),
            Some([200, 100, 400, 300])
        );
    }

    #[test]
    fn xwayland_scales_by_the_monitor_to_output_ratio() {
        // An X monitor of 1920x1080 over a 1.5-scaled output of 1280x720
        // logical, a second output right of it, and the game on the second.
        let first = [0, 0, 1280, 720];
        let second = [1280, 0, 1280, 720];
        assert_eq!(
            to_xwayland([100, 60, 640, 360], first, [0, 0, 1920, 1080]),
            Some([150, 90, 960, 540])
        );
        assert_eq!(
            to_xwayland([1380, 60, 640, 360], second, [1920, 0, 1920, 1080]),
            Some([2070, 90, 960, 540])
        );
    }

    #[test]
    fn xwayland_at_a_scale_the_x_monitor_follows_is_the_logical_rect() {
        // Nested sway at 1.5 resizes the RandR monitor to the logical output
        // (the X root, still 1280x720, is not consulted).
        let out = [0, 0, 853, 480];
        assert_eq!(
            to_xwayland([200, 100, 400, 300], out, out),
            Some([200, 100, 400, 300])
        );
    }

    fn monitors() -> Vec<(String, Rect)> {
        vec![
            ("DP-1".into(), [0, 0, 1920, 1080]),
            ("DP-2".into(), [1920, 0, 1280, 720]),
        ]
    }

    #[test]
    fn a_monitor_is_found_by_the_outputs_name() {
        assert_eq!(
            monitor_for("DP-2", &monitors(), 2),
            Some([1920, 0, 1280, 720])
        );
    }

    #[test]
    fn a_lone_output_pairs_with_a_lone_monitor_of_another_name() {
        // xwayland-satellite names its monitor differently.
        let one = [("XWAYLAND0".to_string(), [0, 0, 1920, 1080])];
        assert_eq!(monitor_for("DP-1", &one, 1), Some([0, 0, 1920, 1080]));
    }

    #[test]
    fn differing_names_among_several_monitors_do_not_pair() {
        let one = [("XWAYLAND0".to_string(), [0, 0, 1920, 1080])];
        assert_eq!(monitor_for("DP-1", &one, 2), None);
        assert_eq!(monitor_for("DP-9", &monitors(), 1), None);
    }

    #[test]
    fn xwayland_on_a_second_monitor_at_an_offset() {
        let out = [2560, 0, 1920, 1080];
        // The same monitor in X pixels, doubled (a scale-less X server).
        let monitor = [5120, 0, 3840, 2160];
        assert_eq!(
            to_xwayland([2760, 100, 400, 300], out, monitor),
            Some([5520, 200, 800, 600])
        );
        // Origins differ between the two spaces.
        assert_eq!(
            to_xwayland([2760, 100, 400, 300], out, [1000, 50, 1920, 1080]),
            Some([1200, 150, 400, 300])
        );
    }

    #[test]
    fn xwayland_of_an_output_without_size_is_none() {
        assert_eq!(to_xwayland([0, 0, 1, 1], [0, 0, 0, 0], [0, 0, 1, 1]), None);
    }

    fn layout() -> Vec<(String, Rect)> {
        vec![
            ("DP-1".into(), [0, 0, 2560, 1440]),
            ("HDMI-A-1".into(), [2560, 0, 1920, 1080]),
        ]
    }

    #[test]
    fn a_fullscreen_game_fills_its_output() {
        let game = WlrGame {
            fullscreen: true,
            outputs: vec!["HDMI-A-1".into()],
        };
        let placed = fullscreen_placement(&game, &layout()).unwrap();
        assert_eq!(
            placed,
            Placement {
                output: "HDMI-A-1".into(),
                spot: Spot::At([2560, 0, 1920, 1080]),
                output_rect: [2560, 0, 1920, 1080]
            }
        );
    }

    #[test]
    fn a_windowed_game_without_ipc_is_an_error_saying_why() {
        let game = WlrGame {
            fullscreen: false,
            outputs: vec!["DP-1".into()],
        };
        let err = fullscreen_placement(&game, &layout()).unwrap_err();
        assert!(err.contains("windowed") && err.contains("IPC"), "{err}");
    }

    #[test]
    fn a_fullscreen_game_on_no_known_output_is_an_error() {
        let on_none = WlrGame {
            fullscreen: true,
            outputs: vec![],
        };
        assert!(fullscreen_placement(&on_none, &layout()).is_err());
        let on_unknown = WlrGame {
            fullscreen: true,
            outputs: vec!["DP-9".into()],
        };
        assert!(fullscreen_placement(&on_unknown, &layout())
            .unwrap_err()
            .contains("DP-9"));
    }

    /// Needs a nested sway with Wine's Wayland driver running the game as
    /// `Warframe.x64.exe`, `WAYLAND_DISPLAY`, `DISPLAY` (its Xwayland) and
    /// `SWAYSOCK` pointing at it. `EXPECT_RECT` is `x,y,width,height`, or
    /// `error:<text>` for a game that cannot be placed. Unset `SWAYSOCK` to
    /// exercise the fullscreen fallback.
    #[test]
    #[ignore]
    fn live_game_rect_in_xwayland_pixels() {
        let expect = std::env::var("EXPECT_RECT").expect("EXPECT_RECT");
        println!("logical: {:?}", locate());
        let got = xwayland_rect();
        println!("xwayland: {got:?}");
        match expect.strip_prefix("error:") {
            Some(text) => assert!(got.unwrap_err().contains(text)),
            None => {
                let want: Vec<i32> = expect.split(',').map(|n| n.parse().unwrap()).collect();
                assert_eq!(got.unwrap().to_vec(), want);
            }
        }
    }
}
