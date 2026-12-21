//! Where the game is: its logical rect on the compositor's output layout, and
//! that rect in the pixels of the X11 windows the overlays are.
//!
//! sway, Hyprland and niri answer over their own IPC for any window. Without
//! one, only a fullscreen game can be placed, on the output it fills.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use serde_json::Value;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{
    wl_output::{self, WlOutput},
    wl_registry::{self, WlRegistry},
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::{self, ZxdgOutputManagerV1},
    zxdg_output_v1::{self, ZxdgOutputV1},
};

use super::toplevels::{self, pick, Candidate, WlrGame};
use crate::platform::{Platform, ProcessAccess};

const NOT_IN_IPC: &str = "The compositor lists no Warframe window";
const IPC_TIMEOUT: Duration = Duration::from_millis(1000);

/// x, y, width, height.
pub(super) type Rect = [i32; 4];

/// The game's window and its output, in the compositor's logical pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct IpcGame {
    pub output: String,
    pub rect: Rect,
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn int_of(v: &Value, key: &str) -> Option<i32> {
    Some(v[key].as_f64()?.round() as i32)
}

fn sway_box(v: &Value) -> Option<Rect> {
    Some([
        int_of(v, "x")?,
        int_of(v, "y")?,
        int_of(v, "width")?,
        int_of(v, "height")?,
    ])
}

/// Every window below an output node, with that output's name.
fn sway_windows<'a>(node: &'a Value, output: Option<&'a str>, out: &mut Vec<(&'a str, &'a Value)>) {
    let output = if node["type"] == "output" {
        node["name"].as_str()
    } else {
        output
    };
    if let Some(output) = output {
        if node["type"] == "con" || node["type"] == "floating_con" {
            out.push((output, node));
        }
    }
    for child in ["nodes", "floating_nodes"] {
        for node in node[child].as_array().into_iter().flatten() {
            sway_windows(node, output, out);
        }
    }
}

/// `get_tree` reply to the game's content rect: `rect` is the container with
/// its borders and title bar, `window_rect` the content inside it.
fn parse_sway(tree: &Value, running: bool) -> Result<IpcGame, String> {
    let mut windows = Vec::new();
    sway_windows(tree, None, &mut windows);
    let candidates: Vec<Candidate> = windows
        .iter()
        .map(|(_, n)| Candidate {
            title: str_of(n, "name").into(),
            // XWayland views carry a class instead of an app id.
            app_id: match str_of(n, "app_id") {
                "" => str_of(&n["window_properties"], "class").into(),
                id => id.into(),
            },
            activated: n["focused"] == true,
            fullscreen: n["fullscreen_mode"].as_i64().unwrap_or(0) != 0,
        })
        .collect();
    let i = pick(&candidates, running).ok_or(NOT_IN_IPC)?;
    let (output, node) = windows[i];
    if node["visible"] == false {
        return Err("sway has the game on a hidden workspace".into());
    }
    let (outer, inner) = sway_box(&node["rect"])
        .zip(sway_box(&node["window_rect"]))
        .ok_or("sway sent no rect for the game")?;
    Ok(IpcGame {
        output: output.into(),
        rect: [outer[0] + inner[0], outer[1] + inner[1], inner[2], inner[3]],
    })
}

fn pair_of(v: &Value) -> Option<[i32; 2]> {
    let a = v.as_array()?;
    Some([
        a.first()?.as_f64()?.round() as i32,
        a.get(1)?.as_f64()?.round() as i32,
    ])
}

/// `j/clients` and `j/monitors` replies to the game's rect. `at` and `size`
/// are already in the global logical layout.
fn parse_hyprland(clients: &Value, monitors: &Value, running: bool) -> Result<IpcGame, String> {
    let clients = clients.as_array().ok_or("Hyprland sent no client list")?;
    let candidates: Vec<Candidate> = clients
        .iter()
        .map(|c| Candidate {
            title: str_of(c, "title").into(),
            app_id: str_of(c, "class").into(),
            activated: c["focusHistoryID"] == 0,
            fullscreen: c["fullscreen"].as_i64().unwrap_or(0) != 0 || c["fullscreen"] == true,
        })
        .collect();
    let game = &clients[pick(&candidates, running).ok_or(NOT_IN_IPC)?];
    if game["hidden"] == true || game["mapped"] == false {
        return Err("Hyprland has the game hidden".into());
    }
    let monitor = monitors
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| m["id"] == game["monitor"])
        .ok_or("Hyprland lists no monitor for the game")?;
    // A workspace its monitor is not showing is not on screen; with no known
    // shown workspace there is nothing to reject on.
    let shown: Vec<&Value> = [
        &monitor["activeWorkspace"]["id"],
        &monitor["specialWorkspace"]["id"],
    ]
    .into_iter()
    .filter(|id| id.as_i64().is_some_and(|id| id != 0))
    .collect();
    let workspace = &game["workspace"]["id"];
    if workspace.is_i64() && !shown.is_empty() && !shown.contains(&workspace) {
        return Err("Hyprland has the game on a workspace no monitor shows".into());
    }
    let (at, size) = pair_of(&game["at"])
        .zip(pair_of(&game["size"]))
        .filter(|(_, size)| size[0] > 0 && size[1] > 0)
        .ok_or("Hyprland sent no rect for the game")?;
    Ok(IpcGame {
        output: str_of(monitor, "name").into(),
        rect: [at[0], at[1], size[0], size[1]],
    })
}

/// What a game's rect needs besides itself: the output it is on, and that
/// output's own logical rect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Placement {
    pub output: String,
    pub rect: Rect,
    pub output_rect: Rect,
}

/// A logical rect in the pixels of the RandR monitor named like its output:
/// `x = mon.x + (lx - out.x) * mon.w / out.w`: per output, because the X root
/// can stay at the size from before a scale change (sway) while its monitors
/// follow the new one.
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

/// Without compositor IPC only a fullscreen game is placed: it fills the
/// output it is on.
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
        rect: *output_rect,
        output_rect: *output_rect,
    })
}

/// Fractional scales round a fullscreen window's logical size by a pixel.
const FULL_OUTPUT_SLACK: i32 = 2;

/// `Windows`, `Workspaces` and `Outputs` replies (each already unwrapped from
/// its `Ok`) to the game's rect. niri reports a window's position relative to
/// its workspace view, so the output's origin is added; a window it gives no
/// position (fullscreen) but that covers its output takes the output's rect.
fn parse_niri(
    windows: &Value,
    workspaces: &Value,
    outputs: &Value,
    running: bool,
) -> Result<IpcGame, String> {
    let windows = windows.as_array().ok_or("niri sent no window list")?;
    let candidates: Vec<Candidate> = windows
        .iter()
        .map(|w| Candidate {
            title: str_of(w, "title").into(),
            app_id: str_of(w, "app_id").into(),
            activated: w["is_focused"] == true,
            fullscreen: false,
        })
        .collect();
    let game = &windows[pick(&candidates, running).ok_or(NOT_IN_IPC)?];
    let workspace = workspaces
        .as_array()
        .into_iter()
        .flatten()
        .find(|w| w["id"] == game["workspace_id"])
        .ok_or("niri lists no workspace for the game")?;
    if workspace["is_active"] == false {
        return Err("niri has the game on a workspace its output is not showing".into());
    }
    let output = workspace["output"]
        .as_str()
        .ok_or("niri has the game on no output")?;
    let origin = &outputs[output]["logical"];
    let output_rect = sway_box(origin).ok_or("niri sent no layout for the game's output")?;
    let layout = &game["layout"];
    let size = pair_of(&layout["window_size"]).ok_or("niri sent no size for the game")?;
    let rect = if let Some(tile) = pair_of(&layout["tile_pos_in_workspace_view"]) {
        let offset = pair_of(&layout["window_offset_in_tile"]).unwrap_or([0, 0]);
        [
            output_rect[0] + tile[0] + offset[0],
            output_rect[1] + tile[1] + offset[1],
            size[0],
            size[1],
        ]
    } else if (size[0] - output_rect[2]).abs() <= FULL_OUTPUT_SLACK
        && (size[1] - output_rect[3]).abs() <= FULL_OUTPUT_SLACK
    {
        output_rect
    } else {
        return Err("niri does not report where it tiled the game".into());
    };
    Ok(IpcGame {
        output: output.into(),
        rect,
    })
}

fn connect(path: &str) -> Result<UnixStream, String> {
    let socket = UnixStream::connect(path)
        .map_err(|e| format!("Cannot reach the compositor's IPC socket {path}: {e}"))?;
    socket
        .set_read_timeout(Some(IPC_TIMEOUT))
        .and_then(|()| socket.set_write_timeout(Some(IPC_TIMEOUT)))
        .map_err(|e| format!("Cannot set the IPC socket timeout: {e}"))?;
    Ok(socket)
}

fn io_err(e: std::io::Error) -> String {
    format!("Compositor IPC failed: {e}")
}

fn json_err(e: serde_json::Error) -> String {
    format!("The compositor sent unreadable IPC JSON: {e}")
}

/// i3-ipc `GET_TREE`: `i3-ipc`, payload length and type as native-endian u32.
fn sway_tree(socket: &str) -> Result<Value, String> {
    const MAGIC: &[u8] = b"i3-ipc";
    const GET_TREE: u32 = 4;
    let mut stream = connect(socket)?;
    let mut request = MAGIC.to_vec();
    request.extend(0u32.to_ne_bytes());
    request.extend(GET_TREE.to_ne_bytes());
    stream.write_all(&request).map_err(io_err)?;
    let mut header = [0u8; 14];
    stream.read_exact(&mut header).map_err(io_err)?;
    if &header[..6] != MAGIC {
        return Err("sway's IPC socket answered with something other than i3-ipc".into());
    }
    let length = u32::from_ne_bytes([header[6], header[7], header[8], header[9]]);
    let mut body = vec![0u8; length as usize];
    stream.read_exact(&mut body).map_err(io_err)?;
    serde_json::from_slice(&body).map_err(json_err)
}

/// One command per connection; the reply ends when Hyprland closes it.
fn hyprland_json(socket: &str, command: &str) -> Result<Value, String> {
    let mut stream = connect(socket)?;
    stream.write_all(command.as_bytes()).map_err(io_err)?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).map_err(io_err)?;
    serde_json::from_slice(&reply).map_err(json_err)
}

/// One request per connection: a JSON line each way, `{"Ok":{"<name>":..}}`
/// on success.
fn niri_reply(socket: &str, request: &str) -> Result<Value, String> {
    let mut stream = connect(socket)?;
    writeln!(stream, "\"{request}\"").map_err(io_err)?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .map_err(io_err)?;
    let mut reply: Value = serde_json::from_str(&line).map_err(json_err)?;
    match reply["Ok"][request].take() {
        Value::Null => Err(format!("niri refused {request}: {reply}")),
        ok => Ok(ok),
    }
}

/// What asking the compositor's IPC came to.
enum Ipc {
    Placed(IpcGame),
    /// The compositor answered and the game cannot be placed (hidden, no
    /// position): that is the answer, and the fullscreen path would be wrong.
    Answered(String),
    /// No answer, or the game is not among its windows.
    Unavailable(String),
}

fn classify(parsed: Result<IpcGame, String>) -> Ipc {
    match parsed {
        Ok(game) => Ipc::Placed(game),
        Err(e) if e == NOT_IN_IPC => Ipc::Unavailable(e),
        Err(e) => Ipc::Answered(e),
    }
}

/// The compositor is told by its IPC environment variable, not by
/// `XDG_CURRENT_DESKTOP`, which a compositor started from a tty never sees.
fn ipc_game(running: bool) -> Option<Ipc> {
    let ask = |f: &dyn Fn() -> Result<Result<IpcGame, String>, String>| {
        f().map_or_else(Ipc::Unavailable, classify)
    };
    let env = |key: &str| std::env::var(key).ok().filter(|v| !v.is_empty());
    if let Some(socket) = env("NIRI_SOCKET") {
        return Some(ask(&|| {
            Ok(parse_niri(
                &niri_reply(&socket, "Windows")?,
                &niri_reply(&socket, "Workspaces")?,
                &niri_reply(&socket, "Outputs")?,
                running,
            ))
        }));
    }
    if let Some(socket) = env("SWAYSOCK") {
        return Some(ask(&|| Ok(parse_sway(&sway_tree(&socket)?, running))));
    }
    let (signature, runtime) = (env("HYPRLAND_INSTANCE_SIGNATURE")?, env("XDG_RUNTIME_DIR")?);
    let socket = format!("{runtime}/hypr/{signature}/.socket.sock");
    Some(ask(&|| {
        Ok(parse_hyprland(
            &hyprland_json(&socket, "j/clients")?,
            &hyprland_json(&socket, "j/monitors")?,
            running,
        ))
    }))
}

#[derive(Default)]
struct Layout {
    outputs: Vec<(ZxdgOutputV1, String, Rect)>,
}

/// Every output's name and logical rect from `zxdg_output_v1`: wlroots
/// reports `wl_output.geometry` at 0,0 and carries the position there.
fn output_layout() -> Result<Vec<(String, Rect)>, String> {
    let conn = Connection::connect_to_env()
        .map_err(|e| format!("Cannot connect to the Wayland compositor: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<Layout>(&conn)
        .map_err(|e| format!("Cannot read the Wayland globals: {e}"))?;
    let qh = queue.handle();
    // Version 2 added the output name.
    let manager: ZxdgOutputManagerV1 = globals
        .bind(&qh, 2..=3, ())
        .map_err(|_| "The compositor offers no zxdg_output_manager_v1 with output names")?;
    let mut layout = Layout::default();
    for g in globals.contents().clone_list() {
        if g.interface == WlOutput::interface().name {
            let output: WlOutput = globals.registry().bind(g.name, g.version.min(4), &qh, ());
            let xdg = manager.get_xdg_output(&output, &qh, ());
            layout.outputs.push((xdg, String::new(), [0; 4]));
        }
    }
    queue
        .roundtrip(&mut layout)
        .map_err(|e| format!("Wayland roundtrip failed: {e}"))?;
    Ok(layout
        .outputs
        .into_iter()
        .map(|(_, name, rect)| (name, rect))
        .collect())
}

impl Dispatch<WlRegistry, GlobalListContents> for Layout {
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

impl Dispatch<WlOutput, ()> for Layout {
    fn event(
        _: &mut Self,
        _: &WlOutput,
        _: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for Layout {
    fn event(
        _: &mut Self,
        _: &ZxdgOutputManagerV1,
        _: zxdg_output_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgOutputV1, ()> for Layout {
    fn event(
        state: &mut Self,
        xdg: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zxdg_output_v1::Event;
        let Some((_, name, rect)) = state.outputs.iter_mut().find(|(x, ..)| x == xdg) else {
            return;
        };
        match event {
            Event::Name { name: n } => *name = n,
            Event::LogicalPosition { x, y } => (rect[0], rect[1]) = (x, y),
            Event::LogicalSize { width, height } => (rect[2], rect[3]) = (width, height),
            _ => {}
        }
    }
}

/// The game's logical rect, its output and that output's logical rect.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the output crop does not use the logical rect yet"
    )
)]
pub(super) fn locate() -> Result<Placement, String> {
    locate_counted().map(|(placed, _)| placed)
}

/// `locate` and how many outputs the compositor has.
fn locate_counted() -> Result<(Placement, usize), String> {
    let running = Platform::find_warframe_pid().is_some();
    let ipc = ipc_game(running);
    match &ipc {
        Some(Ipc::Placed(game)) => {
            let layout = output_layout()?;
            let (_, output_rect) = layout
                .iter()
                .find(|(name, _)| *name == game.output)
                .ok_or_else(|| {
                    format!(
                        "The compositor reports no layout for output {}",
                        game.output
                    )
                })?;
            let placed = Placement {
                output: game.output.clone(),
                rect: game.rect,
                output_rect: *output_rect,
            };
            return Ok((placed, layout.len()));
        }
        Some(Ipc::Answered(e)) => return Err(e.clone()),
        _ => {}
    }
    let fullscreen = || {
        let layout = output_layout()?;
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

/// The RandR monitors of the X server on `DISPLAY` by name, in X pixels.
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

/// The game's rect in XWayland pixels, the space the X11 backend reports in.
pub(super) fn xwayland_rect() -> Result<[i32; 4], String> {
    let (placed, outputs) = locate_counted()?;
    let monitor = monitor_for(&placed.output, &randr_monitors()?, outputs)
        .ok_or_else(|| format!("The X server has no monitor for output {}", placed.output))?;
    to_xwayland(placed.rect, placed.output_rect, monitor)
        .ok_or_else(|| format!("Output {} has no size", placed.output))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let path = format!(
            "{}/src/capture/wlr/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn hypr_clients(game: &str) -> Value {
        serde_json::from_str(&format!(
            r#"[
              {{"address":"0x1","mapped":true,"hidden":false,"at":[10,10],"size":[800,600],
                "workspace":{{"id":1,"name":"1"}},"monitor":0,"class":"firefox",
                "title":"Warframe - Wiki","focusHistoryID":0,"fullscreen":0}},
              {{"address":"0x2","mapped":true,"hidden":false,"workspace":{{"id":2,"name":"2"}},
                "monitor":1,"class":"warframe.x64.exe","title":"Warframe","focusHistoryID":1,
                "fullscreen":0, {game}}}
            ]"#
        ))
        .unwrap()
    }

    fn hypr_monitors() -> Value {
        serde_json::from_str(
            r#"[
              {"id":0,"name":"DP-1","x":0,"y":0,"width":2560,"height":1440,"scale":1.0,
               "activeWorkspace":{"id":1,"name":"1"},"specialWorkspace":{"id":0,"name":""}},
              {"id":1,"name":"HDMI-A-1","x":2560,"y":0,"width":3840,"height":2160,"scale":1.5,
               "activeWorkspace":{"id":2,"name":"2"},"specialWorkspace":{"id":0,"name":""}}
            ]"#,
        )
        .unwrap()
    }

    #[test]
    fn hyprland_game_on_the_second_monitor() {
        let clients = hypr_clients(r#""at":[2760,100],"size":[400,300]"#);
        let game = parse_hyprland(&clients, &hypr_monitors(), true).unwrap();
        assert_eq!(
            game,
            IpcGame {
                output: "HDMI-A-1".into(),
                rect: [2760, 100, 400, 300]
            }
        );
    }

    #[test]
    fn hyprland_game_on_an_unshown_workspace_has_no_rect() {
        let mut monitors = hypr_monitors();
        monitors[1]["activeWorkspace"]["id"] = 5.into();
        let clients = hypr_clients(r#""at":[2760,100],"size":[400,300]"#);
        assert!(parse_hyprland(&clients, &monitors, true).is_err());
    }

    #[test]
    fn hyprland_hidden_game_has_no_rect() {
        let mut clients = hypr_clients(r#""at":[2760,100],"size":[400,300]"#);
        clients[1]["hidden"] = true.into();
        assert!(parse_hyprland(&clients, &hypr_monitors(), true)
            .unwrap_err()
            .contains("hidden"));
    }

    #[test]
    fn hyprland_ignores_a_browser_tab_named_like_the_game() {
        let clients = hypr_clients(r#""at":[2760,100],"size":[400,300]"#);
        let only_tab = Value::Array(vec![clients[0].clone()]);
        assert!(parse_hyprland(&only_tab, &hypr_monitors(), true).is_err());
    }

    fn niri_replies(layout: &str) -> [Value; 3] {
        let parse = |s: String| serde_json::from_str(&s).unwrap();
        [
            parse(format!(
                r#"[{{"id":1,"title":"Alacritty","app_id":"Alacritty","workspace_id":1,"is_focused":true,
                     "is_floating":false,"layout":{{"window_size":[800,600]}}}},
                    {{"id":2,"title":"Warframe","app_id":"warframe.x64.exe","workspace_id":2,
                     "is_focused":false,"is_floating":false,"layout":{layout}}}]"#
            )),
            parse(
                r#"[{"id":1,"idx":1,"output":"DP-1","is_active":true},
                    {"id":2,"idx":1,"output":"HDMI-A-1","is_active":true}]"#
                    .into(),
            ),
            parse(
                r#"{"DP-1":{"name":"DP-1","logical":{"x":0,"y":0,"width":2560,"height":1440,"scale":1.0}},
                    "HDMI-A-1":{"name":"HDMI-A-1","logical":{"x":2560,"y":0,"width":1920,"height":1080,"scale":2.0}}}"#
                    .into(),
            ),
        ]
    }

    #[test]
    fn niri_tile_position_is_offset_by_the_output_origin() {
        let [w, ws, o] = niri_replies(
            r#"{"window_size":[1280,720],"tile_pos_in_workspace_view":[100.5,50.0],"window_offset_in_tile":[2.0,2.0]}"#,
        );
        let game = parse_niri(&w, &ws, &o, true).unwrap();
        assert_eq!(
            game,
            IpcGame {
                output: "HDMI-A-1".into(),
                rect: [2663, 52, 1280, 720]
            }
        );
    }

    #[test]
    fn niri_window_covering_its_output_takes_the_output_rect() {
        let [w, ws, o] = niri_replies(r#"{"window_size":[1920,1079]}"#);
        let game = parse_niri(&w, &ws, &o, true).unwrap();
        assert_eq!(
            game,
            IpcGame {
                output: "HDMI-A-1".into(),
                rect: [2560, 0, 1920, 1080]
            }
        );
    }

    #[test]
    fn niri_tiled_window_without_a_position_is_an_error() {
        let [w, ws, o] = niri_replies(r#"{"window_size":[1280,720]}"#);
        assert!(parse_niri(&w, &ws, &o, true).unwrap_err().contains("tiled"));
    }

    #[test]
    fn niri_game_on_an_inactive_workspace_has_no_rect() {
        let [w, mut ws, o] = niri_replies(r#"{"window_size":[1920,1080]}"#);
        ws[1]["is_active"] = false.into();
        assert!(parse_niri(&w, &ws, &o, true).is_err());
    }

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
    fn a_hidden_game_the_compositor_reports_is_an_answer_not_a_fallback() {
        let hidden = classify(Err("sway has the game on a hidden workspace".into()));
        assert!(matches!(hidden, Ipc::Answered(_)));
        assert!(matches!(
            classify(Err(NOT_IN_IPC.into())),
            Ipc::Unavailable(_)
        ));
        let game = IpcGame {
            output: "DP-1".into(),
            rect: [0, 0, 1, 1],
        };
        assert!(matches!(classify(Ok(game)), Ipc::Placed(_)));
    }

    #[test]
    fn hyprland_without_a_known_shown_workspace_does_not_reject() {
        let mut monitors = hypr_monitors();
        monitors[1]["activeWorkspace"] = Value::Null;
        let clients = hypr_clients(r#""at":[2760,100],"size":[400,300]"#);
        assert!(parse_hyprland(&clients, &monitors, true).is_ok());
    }

    #[test]
    fn hyprland_empty_size_is_rejected() {
        let clients = hypr_clients(r#""at":[2760,100],"size":[0,300]"#);
        assert!(parse_hyprland(&clients, &hypr_monitors(), true).is_err());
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
                rect: [2560, 0, 1920, 1080],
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

    #[test]
    fn sway_scale_1_5_reports_logical_pixels() {
        let game = parse_sway(&fixture("sway-tree-scale1.5.json"), true).unwrap();
        assert_eq!(
            game,
            IpcGame {
                output: "WL-1".into(),
                rect: [200, 100, 400, 300]
            }
        );
    }

    #[test]
    fn sway_fullscreen_game_covers_its_output() {
        let game = parse_sway(&fixture("sway-tree-fullscreen-scale1.5.json"), true).unwrap();
        assert_eq!(
            game,
            IpcGame {
                output: "WL-1".into(),
                rect: [0, 0, 853, 480]
            }
        );
    }

    #[test]
    fn sway_without_a_running_game_finds_nothing() {
        assert!(parse_sway(&fixture("sway-tree-scale1.json"), false).is_err());
    }

    #[test]
    fn sway_game_on_a_hidden_workspace_has_no_rect() {
        let mut tree = fixture("sway-tree-scale1.json");
        let text = tree
            .to_string()
            .replace("\"visible\":true", "\"visible\":false");
        tree = serde_json::from_str(&text).unwrap();
        assert!(parse_sway(&tree, true).unwrap_err().contains("hidden"));
    }

    #[test]
    fn sway_other_windows_are_not_the_game() {
        let text = fixture("sway-tree-scale1.json")
            .to_string()
            .replace("warframe.x64.exe", "firefox");
        assert!(parse_sway(&serde_json::from_str(&text).unwrap(), true).is_err());
    }

    #[test]
    fn sway_windowed_game_gives_its_content_rect_and_output() {
        let game = parse_sway(&fixture("sway-tree-scale1.json"), true).unwrap();
        assert_eq!(
            game,
            IpcGame {
                output: "WL-1".into(),
                rect: [200, 100, 400, 300]
            }
        );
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
