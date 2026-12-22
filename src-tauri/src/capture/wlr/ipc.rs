//! sway, Hyprland and niri report where any window is over their own IPC.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use serde_json::Value;

use super::edges::SameSize;
use super::toplevels::{pick, Candidate};
use super::Rect;

const NOT_IN_IPC: &str = "The compositor lists no Warframe window";
const IPC_TIMEOUT: Duration = Duration::from_millis(1000);

/// The game's window and its output, in the compositor's logical pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct IpcGame {
    pub output: String,
    pub spot: Spot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Spot {
    At(Rect),
    Tiled(Tile),
}

/// A window niri tiled, which it gives a size and an order but no position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Tile {
    pub size: [i32; 2],
    pub focused: bool,
    /// `None` when niri gives one of these windows no scrolling position.
    pub same_size: Option<SameSize>,
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn int_of(v: &Value, key: &str) -> Option<i32> {
    Some(v[key].as_f64()?.round() as i32)
}

fn rect_of(v: &Value) -> Option<Rect> {
    Some([
        int_of(v, "x")?,
        int_of(v, "y")?,
        int_of(v, "width")?,
        int_of(v, "height")?,
    ])
}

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
    let (outer, inner) = rect_of(&node["rect"])
        .zip(rect_of(&node["window_rect"]))
        .ok_or("sway sent no rect for the game")?;
    Ok(IpcGame {
        output: output.into(),
        spot: Spot::At([outer[0] + inner[0], outer[1] + inner[1], inner[2], inner[3]]),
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
        spot: Spot::At([at[0], at[1], size[0], size[1]]),
    })
}

/// Fractional scales round a fullscreen window's logical size by a pixel.
const FULL_OUTPUT_SLACK: i32 = 2;

fn same_size_tiles(windows: &[Value], game: &Value, size: [i32; 2]) -> Option<SameSize> {
    let position = |w: &Value| pair_of(&w["layout"]["pos_in_scrolling_layout"]);
    let is_game = |w: &Value| w["id"] == game["id"];
    let mut tiles = Vec::new();
    for window in windows {
        let alike = pair_of(&window["layout"]["window_size"]).is_some_and(|s| {
            (s[0] - size[0]).abs() <= FULL_OUTPUT_SLACK && (s[1] - size[1]).abs() <= FULL_OUTPUT_SLACK
        });
        if is_game(window)
            || (alike
                && window["workspace_id"] == game["workspace_id"]
                && window["is_floating"] != true)
        {
            tiles.push((position(window)?, is_game(window)));
        }
    }
    tiles.sort_by_key(|(position, _)| *position);
    let index = tiles.iter().position(|(_, game)| *game)?;
    Some(SameSize {
        columns: tiles.iter().map(|(p, _)| i64::from(p[0])).collect(),
        index,
    })
}

/// `Windows`, `Workspaces` and `Outputs` replies (each already unwrapped from
/// its `Ok`) to the game's rect. niri reports a window's position relative to
/// its workspace view, so the output's origin is added; a window it gives no
/// position but that covers its output (fullscreen) takes the output's rect.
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
    let output_rect = rect_of(origin).ok_or("niri sent no layout for the game's output")?;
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
        return Ok(IpcGame {
            output: output.into(),
            spot: Spot::Tiled(Tile {
                size,
                focused: game["is_focused"] == true,
                same_size: same_size_tiles(windows, game, size),
            }),
        });
    };
    Ok(IpcGame {
        output: output.into(),
        spot: Spot::At(rect),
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
pub(super) enum Ipc {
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
pub(super) fn ipc_game(running: bool) -> Option<Ipc> {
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
                spot: Spot::At([2760, 100, 400, 300])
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
                spot: Spot::At([2663, 52, 1280, 720])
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
                spot: Spot::At([2560, 0, 1920, 1080])
            }
        );
    }

    #[test]
    fn niri_tiled_window_is_described_by_its_size_and_order() {
        let [mut w, ws, o] = niri_replies(
            r#"{"window_size":[1280,720],"pos_in_scrolling_layout":[2,1]}"#,
        );
        let neighbour = |column: i32, workspace: i32, floating: bool| {
            serde_json::json!({"id": 10 + column, "workspace_id": workspace, "is_floating": floating,
                "layout": {"window_size": [1280, 721], "pos_in_scrolling_layout": [column, 1]}})
        };
        let list = w.as_array_mut().unwrap();
        list.extend([neighbour(3, 2, false), neighbour(1, 2, false)]);
        list.extend([neighbour(4, 1, false), neighbour(5, 2, true)]);
        let game = parse_niri(&w, &ws, &o, true).unwrap();
        assert_eq!(
            game.spot,
            Spot::Tiled(Tile {
                size: [1280, 720],
                focused: false,
                same_size: Some(SameSize {
                    columns: vec![1, 2, 3],
                    index: 1
                }),
            })
        );
    }

    #[test]
    fn niri_game_on_an_inactive_workspace_has_no_rect() {
        let [w, mut ws, o] = niri_replies(r#"{"window_size":[1920,1080]}"#);
        ws[1]["is_active"] = false.into();
        assert!(parse_niri(&w, &ws, &o, true).is_err());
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
            spot: Spot::At([0, 0, 1, 1]),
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
    fn sway_scale_1_5_reports_logical_pixels() {
        let game = parse_sway(&fixture("sway-tree-scale1.5.json"), true).unwrap();
        assert_eq!(
            game,
            IpcGame {
                output: "WL-1".into(),
                spot: Spot::At([200, 100, 400, 300])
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
                spot: Spot::At([0, 0, 853, 480])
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
                spot: Spot::At([200, 100, 400, 300])
            }
        );
    }
}
