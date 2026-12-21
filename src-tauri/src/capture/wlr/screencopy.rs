//! Copying the game's whole output with `zwlr_screencopy_v1`, for compositors
//! without toplevel capture, and cropping the frame to the game.

use std::sync::Mutex;

use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_output::{Transform, WlOutput},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
};
use wayland_client::{
    delegate_dispatch, Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, Flags, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use super::edges::{find_window, Search};
use super::ipc::{Spot, Tile};
use super::place::Placement;
use super::wayland::{self, dispatch_until, ignore_events, Output, ShmBuffer};
use super::{pixels, place, Rect};

/// A copied output frame as packed BGRA, in the buffer's own orientation.
struct Frame<'a> {
    bgra: &'a [u8],
    width: u32,
    height: u32,
    y_invert: bool,
    transform: Transform,
}

/// Where the upright picture's top-left pixel sits in the buffer, and the
/// buffer step for one pixel right and one pixel down, as `(column, row)`.
/// `wl_output.transform` names what the compositor did to the picture:
/// rotations turn it counter-clockwise, flipped ones mirror it left to right
/// first.
fn walk(transform: Transform, w: i64, h: i64) -> Result<[(i64, i64); 3], String> {
    Ok(match transform {
        Transform::Normal => [(0, 0), (1, 0), (0, 1)],
        Transform::_90 => [(0, h - 1), (0, -1), (1, 0)],
        Transform::_180 => [(w - 1, h - 1), (-1, 0), (0, -1)],
        Transform::_270 => [(w - 1, 0), (0, 1), (-1, 0)],
        Transform::Flipped => [(w - 1, 0), (-1, 0), (0, 1)],
        Transform::Flipped90 => [(0, 0), (0, 1), (1, 0)],
        Transform::Flipped180 => [(0, h - 1), (1, 0), (0, -1)],
        Transform::Flipped270 => [(w - 1, h - 1), (0, -1), (-1, 0)],
        other => return Err(format!("Unknown output transform {other:?}")),
    })
}

/// The game's rect from an output frame: `rect` and `output` are logical, and
/// the frame's pixels per logical pixel come from the sizes alone, so
/// fractional scales work.
fn crop(frame: &Frame, rect: Rect, output: Rect) -> Result<(Vec<u8>, u32, u32), String> {
    let (w, h) = (i64::from(frame.width), i64::from(frame.height));
    if w == 0 || h == 0 || frame.bgra.len() as i64 != w * h * 4 {
        return Err(format!(
            "Unusable frame: {w}×{h}, {} bytes",
            frame.bgra.len()
        ));
    }
    if output[2] <= 0 || output[3] <= 0 {
        return Err("The compositor gave the output no size".into());
    }
    let [mut origin, mut dx, mut dy] = walk(frame.transform, w, h)?;
    if frame.y_invert {
        origin.1 = h - 1 - origin.1;
        dx.1 = -dx.1;
        dy.1 = -dy.1;
    }
    let (up_w, up_h) = if dx.0 == 0 { (h, w) } else { (w, h) };
    let sx = up_w as f64 / f64::from(output[2]);
    let sy = up_h as f64 / f64::from(output[3]);
    // The span is the window's own size rounded, which is the size a window
    // copy of it has. Subtracting two rounded edges can be a pixel off.
    let span = |at: i32, size: i32, origin: i32, scale: f64, max: i64| {
        let start = (f64::from(at - origin) * scale).round() as i64;
        let end = start + (f64::from(size) * scale).round() as i64;
        (start.clamp(0, max), end.clamp(0, max))
    };
    let (x0, x1) = span(rect[0], rect[2], output[0], sx, up_w);
    let (y0, y1) = span(rect[1], rect[3], output[1], sy, up_h);
    if x1 <= x0 || y1 <= y0 {
        return Err(format!(
            "The game at {rect:?} is outside its output at {output:?}"
        ));
    }
    let mut out = Vec::with_capacity(((x1 - x0) * (y1 - y0)) as usize * 4);
    for y in y0..y1 {
        for x in x0..x1 {
            let col = origin.0 + x * dx.0 + y * dy.0;
            let row = origin.1 + x * dx.1 + y * dy.1;
            let at = ((row * w + col) * 4) as usize;
            out.extend_from_slice(&frame.bgra[at..at + 4]);
        }
    }
    Ok((out, (x1 - x0) as u32, (y1 - y0) as u32))
}

#[derive(Clone, Copy, Debug)]
struct Shape {
    format: WEnum<wl_shm::Format>,
    width: u32,
    height: u32,
    stride: u32,
}

#[derive(Default)]
struct Capture {
    outputs: Vec<Output>,
    offered: Vec<Shape>,
    buffer_done: bool,
    y_invert: bool,
    ready: bool,
    failed: bool,
}

impl AsMut<Vec<Output>> for Capture {
    fn as_mut(&mut self) -> &mut Vec<Output> {
        &mut self.outputs
    }
}

fn usable(offered: &[Shape]) -> Result<(Shape, wl_shm::Format), String> {
    if offered.is_empty() {
        return Err("The compositor offers no shared-memory buffer for the output".into());
    }
    let formats: Vec<_> = offered.iter().map(|s| s.format).collect();
    let format = pixels::first_accepted(&formats)?;
    let shape = offered
        .iter()
        .find(|s| s.format == WEnum::Value(format))
        .expect("the format was picked from these buffers");
    Ok((*shape, format))
}

const FAILED: &str = "The compositor failed the output copy";

fn failed_message(hyprland: bool) -> String {
    if hyprland {
        format!("{FAILED}. Hyprland may need a screen-copy permission granted for FrameForge")
    } else {
        FAILED.into()
    }
}

type Image = (Vec<u8>, u32, u32);

/// A maximized niri column sits between gaps and bars niri does not report,
/// together no more than this many logical pixels.
const MAXIMIZED_SLACK: i32 = 128;

/// Where the last search found the game. The overlays themselves can hide the
/// edges a later search needs.
static LAST_FOUND: Mutex<Option<(Placement, Rect)>> = Mutex::new(None);

/// The tile in an upright picture of its output, in the picture's pixels.
fn search_tile((bgra, w, h): &Image, tile: &Tile, output: Rect) -> Result<Rect, String> {
    let sx = f64::from(*w) / f64::from(output[2]);
    let sy = f64::from(*h) / f64::from(output[3]);
    let px = |v: i32, scale: f64| (f64::from(v) * scale).round().max(0.0) as u32;
    let mut search = Search {
        width: px(tile.size[0], sx),
        height: px(tile.size[1], sy),
        same_size: None,
        game_focused: false,
        area: None,
    };
    let spare = [output[2] - tile.size[0], output[3] - tile.size[1]];
    if spare.iter().all(|s| (0..=MAXIMIZED_SLACK).contains(s)) {
        search.area = Some([0, px(spare[0], sx), 0, px(spare[1], sy)]);
        if let Ok(rect) = find_window(bgra, (*w, *h), &search) {
            return Ok(rect);
        }
        search.area = None;
    }
    search.same_size = tile.same_size.clone();
    search.game_focused = tile.focused;
    find_window(bgra, (*w, *h), &search)
        .map_err(|e| format!("niri does not report where it tiled the game, and its edges are unclear: {e}"))
}

/// The upright output picture and the tile's rect in it.
fn locate_tile(placed: &Placement, tile: &Tile) -> Result<(Image, Rect), String> {
    let image = copy_output(placed, placed.output_rect)?;
    let mut last = LAST_FOUND.lock().unwrap_or_else(|e| e.into_inner());
    let rect = match (search_tile(&image, tile, placed.output_rect), &*last) {
        (Ok(rect), _) => {
            *last = Some((placed.clone(), rect));
            rect
        }
        (Err(_), Some((before, rect))) if before == placed => *rect,
        (Err(e), _) => return Err(e),
    };
    Ok((image, rect))
}

/// The tile's rect in the compositor's logical pixels.
pub(super) fn find_tile(placed: &Placement, tile: &Tile) -> Result<Rect, String> {
    let ((_, w, h), rect) = locate_tile(placed, tile)?;
    let output = placed.output_rect;
    let sx = f64::from(output[2]) / f64::from(w);
    let sy = f64::from(output[3]) / f64::from(h);
    Ok([
        output[0] + (f64::from(rect[0]) * sx).round() as i32,
        output[1] + (f64::from(rect[1]) * sy).round() as i32,
        tile.size[0],
        tile.size[1],
    ])
}

/// The game's part of its output as packed BGRA with its size.
pub(super) fn grab() -> Result<Image, String> {
    let (placed, _) = place::locate()?;
    match &placed.spot {
        Spot::At(rect) => copy_output(&placed, *rect),
        Spot::Tiled(tile) => {
            let ((bgra, width, height), rect) = locate_tile(&placed, tile)?;
            let upright = Frame {
                bgra: &bgra,
                width,
                height,
                y_invert: false,
                transform: Transform::Normal,
            };
            crop(&upright, rect, [0, 0, width as i32, height as i32])
        }
    }
}

/// Copy the output once and return the part at the logical `rect`.
fn copy_output(placed: &Placement, rect: Rect) -> Result<Image, String> {
    let (conn, globals) = wayland::connect()?;
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let manager: ZwlrScreencopyManagerV1 = globals.bind(&qh, 1..=3)?;
    let shm: WlShm = globals.bind(&qh, 1..=2)?;
    let mut state = Capture {
        outputs: globals.outputs(&qh),
        ..Capture::default()
    };
    wayland::roundtrip(&conn, &mut queue, &mut state)?;
    let output = state
        .outputs
        .iter()
        .find(|o| o.name == placed.output)
        .ok_or_else(|| format!("The compositor lists no output {}", placed.output))?;
    let transform = output
        .transform
        .into_result()
        .map_err(|e| format!("Unknown output transform {e:?}"))?;

    let frame = manager.capture_output(0, &output.proxy, &qh, ());
    let result = copy_frame(&mut queue, &mut state, &frame, &shm);
    frame.destroy();
    let (bgra, width, height) = result?;
    crop(
        &Frame {
            bgra: &bgra,
            width,
            height,
            y_invert: state.y_invert,
            transform,
        },
        rect,
        placed.output_rect,
    )
}

fn copy_frame(
    queue: &mut EventQueue<Capture>,
    state: &mut Capture,
    frame: &ZwlrScreencopyFrameV1,
    shm: &WlShm,
) -> Result<(Vec<u8>, u32, u32), String> {
    let qh = queue.handle();
    let failed = || {
        let hyprland =
            std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|v| !v.is_empty());
        failed_message(hyprland)
    };
    // Before version 3 the one `buffer` event is all there is.
    let old = frame.version() < 3;
    dispatch_until(queue, state, |s| {
        s.failed || s.buffer_done || (old && !s.offered.is_empty())
    })?;
    if state.failed {
        return Err(failed());
    }
    let (shape, format) = usable(&state.offered)?;
    let buffer = ShmBuffer::new(shm, &qh, (shape.width, shape.height, shape.stride), format)?;
    frame.copy(&buffer.buffer);
    dispatch_until(queue, state, |s| s.ready || s.failed)?;
    if state.failed {
        return Err(failed());
    }
    Ok((buffer.to_bgra()?, shape.width, shape.height))
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for Capture {
    fn event(
        state: &mut Self,
        _: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_screencopy_frame_v1::Event;
        match event {
            Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                state.offered.push(Shape {
                    format,
                    width,
                    height,
                    stride,
                });
            }
            Event::BufferDone => state.buffer_done = true,
            Event::Flags { flags } => {
                state.y_invert = matches!(flags, WEnum::Value(f) if f.contains(Flags::YInvert));
            }
            Event::Ready { .. } => state.ready = true,
            Event::Failed => state.failed = true,
            _ => {}
        }
    }
}

delegate_dispatch!(Capture: [WlOutput: ()] => Output);
ignore_events!(Capture: ZwlrScreencopyManagerV1, WlShm, WlShmPool, WlBuffer);

#[cfg(test)]
mod tests {
    use super::*;
    use Transform::*;

    /// A frame whose pixel at `(x, y)` is `[x, y, 0, 255]`.
    fn gradient(width: u32, height: u32) -> Vec<u8> {
        (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| [x as u8, y as u8, 0, 255]))
            .collect()
    }

    fn frame(bgra: &[u8], width: u32, height: u32) -> Frame<'_> {
        Frame {
            bgra,
            width,
            height,
            y_invert: false,
            transform: Normal,
        }
    }

    /// One byte per pixel, so fixtures read as letters.
    fn letters(rows: &[&str]) -> Vec<u8> {
        rows.iter()
            .flat_map(|r| r.bytes().flat_map(|b| [b, b, b, 255]))
            .collect()
    }

    fn read(bgra: &[u8]) -> String {
        bgra.chunks(4).map(|p| p[0] as char).collect()
    }

    fn shape(format: wl_shm::Format) -> Shape {
        Shape {
            format: WEnum::Value(format),
            width: 4,
            height: 2,
            stride: 16,
        }
    }

    #[test]
    fn the_first_convertible_buffer_is_used() {
        use wl_shm::Format::{Rgb565, Xbgr8888, Xrgb8888};
        let (picked, _) = usable(&[shape(Rgb565), shape(Xbgr8888), shape(Xrgb8888)]).unwrap();
        assert_eq!(picked.format, WEnum::Value(Xbgr8888));
    }

    #[test]
    fn unconvertible_buffers_are_refused_by_name() {
        let err = usable(&[shape(wl_shm::Format::Rgb565)]).unwrap_err();
        assert!(err.contains("Rgb565"), "{err}");
        assert!(usable(&[]).unwrap_err().contains("no shared-memory"));
    }

    #[test]
    fn a_failed_copy_on_hyprland_names_the_permission() {
        assert_eq!(failed_message(false), FAILED);
        let hint = failed_message(true);
        assert!(
            hint.starts_with(FAILED) && hint.contains("permission"),
            "{hint}"
        );
    }

    #[test]
    fn the_whole_output_at_scale_one_is_the_whole_frame() {
        let px = gradient(8, 4);
        let (out, w, h) = crop(&frame(&px, 8, 4), [0, 0, 8, 4], [0, 0, 8, 4]).unwrap();
        assert_eq!((w, h, out), (8, 4, px));
    }

    #[test]
    fn a_window_is_cut_out_at_scale_one() {
        let px = gradient(8, 6);
        let (out, w, h) = crop(&frame(&px, 8, 6), [2, 1, 3, 2], [0, 0, 8, 6]).unwrap();
        assert_eq!((w, h), (3, 2));
        let want: Vec<u8> = [(2, 1), (3, 1), (4, 1), (2, 2), (3, 2), (4, 2)]
            .into_iter()
            .flat_map(|(x, y)| [x, y, 0, 255])
            .collect();
        assert_eq!(out, want);
    }

    #[test]
    fn a_fractional_scale_maps_logical_to_buffer_pixels() {
        // 4×2 logical, 6×3 pixels: scale 1.5.
        let px = gradient(6, 3);
        let (out, w, h) = crop(&frame(&px, 6, 3), [2, 0, 2, 2], [0, 0, 4, 2]).unwrap();
        assert_eq!((w, h), (3, 3));
        assert_eq!(&out[..4], [3, 0, 0, 255]);
        assert_eq!(&out[out.len() - 4..], [5, 2, 0, 255]);
    }

    #[test]
    fn the_scale_is_the_frame_over_the_logical_size() {
        // A 1066×600 logical output copied as 160×90.
        let px = gradient(160, 90);
        let (_, w, h) = crop(&frame(&px, 160, 90), [0, 0, 1066, 600], [0, 0, 1066, 600]).unwrap();
        assert_eq!((w, h), (160, 90));
    }

    #[test]
    fn a_second_output_at_an_offset_crops_relative_to_its_origin() {
        let px = gradient(8, 6);
        let (out, w, h) = crop(&frame(&px, 8, 6), [1922, 101, 2, 1], [1920, 100, 8, 6]).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(out, [2, 1, 0, 255, 3, 1, 0, 255]);
    }

    #[test]
    fn a_rect_hanging_over_the_output_edge_is_clamped() {
        let px = gradient(8, 6);
        let (_, w, h) = crop(&frame(&px, 8, 6), [-3, -3, 20, 20], [0, 0, 8, 6]).unwrap();
        assert_eq!((w, h), (8, 6));
    }

    #[test]
    fn a_rect_off_the_output_is_an_error() {
        let px = gradient(8, 6);
        let err = crop(&frame(&px, 8, 6), [100, 0, 4, 4], [0, 0, 8, 6]).unwrap_err();
        assert!(err.contains("outside"), "{err}");
    }

    #[test]
    fn y_invert_reads_the_rows_bottom_up() {
        let px = letters(&["ab", "cd", "ef"]);
        let f = Frame {
            y_invert: true,
            ..frame(&px, 2, 3)
        };
        let (out, ..) = crop(&f, [0, 0, 2, 3], [0, 0, 2, 3]).unwrap();
        assert_eq!(read(&out), "efcdab");
    }

    /// The picture `ABC / DEF` as the compositor's transform leaves it in the
    /// buffer, each read back upright.
    #[test]
    fn every_output_transform_reads_back_upright() {
        let cases: [(Transform, &[&str]); 8] = [
            (Normal, &["ABC", "DEF"]),
            (_90, &["CF", "BE", "AD"]),
            (_180, &["FED", "CBA"]),
            (_270, &["DA", "EB", "FC"]),
            (Flipped, &["CBA", "FED"]),
            (Flipped90, &["AD", "BE", "CF"]),
            (Flipped180, &["DEF", "ABC"]),
            (Flipped270, &["FC", "EB", "DA"]),
        ];
        for (transform, rows) in cases {
            let px = letters(rows);
            let f = Frame {
                transform,
                ..frame(&px, rows[0].len() as u32, rows.len() as u32)
            };
            let (out, ow, oh) = crop(&f, [0, 0, 3, 2], [0, 0, 3, 2]).unwrap();
            assert_eq!((ow, oh), (3, 2), "{transform:?}");
            assert_eq!(read(&out), "ABCDEF", "{transform:?}");
        }
    }

    #[test]
    fn y_invert_applies_before_the_transform() {
        // `CF / BE / AD` turned 90° and stored bottom-up.
        let px = letters(&["AD", "BE", "CF"]);
        let f = Frame {
            y_invert: true,
            transform: _90,
            ..frame(&px, 2, 3)
        };
        let (out, ..) = crop(&f, [0, 0, 3, 2], [0, 0, 3, 2]).unwrap();
        assert_eq!(read(&out), "ABCDEF");
    }

    #[test]
    fn a_window_is_cut_from_a_turned_output_in_logical_space() {
        // Logical 3×2, buffer 2×3 (90°): the right-hand column `C / F`.
        let px = letters(&["CF", "BE", "AD"]);
        let f = Frame {
            transform: _90,
            ..frame(&px, 2, 3)
        };
        let (out, w, h) = crop(&f, [2, 0, 1, 2], [0, 0, 3, 2]).unwrap();
        assert_eq!((w, h, read(&out).as_str()), (1, 2, "CF"));
    }

    /// Needs a compositor with both copies (sway 1.12) on `WAYLAND_DISPLAY`,
    /// `SWAYSOCK` for the game's rect, and a Wine-on-Wayland window run as
    /// `Warframe.x64.exe`. The output copy cropped to the game must match the
    /// window copy of the same window.
    #[test]
    #[ignore]
    fn live_output_copy_matches_the_window_copy() {
        let listing = super::super::toplevels::list().expect("listing");
        let handle = listing
            .game_or_err()
            .expect("game")
            .ext
            .expect("ext handle");
        let t = std::time::Instant::now();
        let (win, ww, wh) = super::super::copy::grab(&listing, &handle).expect("window copy");
        println!("window copy: {ww}×{wh} in {:?}", t.elapsed());
        for run in 0..2 {
            let t = std::time::Instant::now();
            let (out, w, h) = grab().expect("output copy");
            println!("output copy {run}: {w}×{h} in {:?}", t.elapsed());
            if let Ok(path) = std::env::var("DUMP_PPM") {
                let rgb = out.chunks(4).flat_map(|p| [p[2], p[1], p[0]]);
                let header = format!("P6 {w} {h} 255\n").into_bytes();
                std::fs::write(path, [header, rgb.collect()].concat()).expect("dump");
            }
            // Wine keeps the buffer of a window the compositor resized, so
            // compare the part both frames show.
            let (cw, ch) = (w.min(ww) as usize, h.min(wh) as usize);
            let at = |px: &[u8], width: u32, x: usize, y: usize| {
                let i = (y * width as usize + x) * 4;
                [px[i], px[i + 1], px[i + 2]]
            };
            let differing: Vec<_> = (0..ch)
                .flat_map(|y| (0..cw).map(move |x| (x, y)))
                .filter(|&(x, y)| at(&out, w, x, y) != at(&win, ww, x, y))
                .collect();
            println!("differing pixels: {} of {}", differing.len(), cw * ch);
            if let (Some(first), Some(last)) = (differing.first(), differing.last()) {
                println!("first {first:?}, last {last:?}");
            }
            assert!(differing.len() * 5000 <= cw * ch, "crop is misplaced");
            assert!(out.chunks(4).any(|p| p[..3] != [0, 0, 0]), "frame is blank");
        }
    }
}
