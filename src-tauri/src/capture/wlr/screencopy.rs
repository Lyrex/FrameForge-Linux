//! Copying the game's whole output with `zwlr_screencopy_v1`, for compositors
//! without toplevel capture, and cropping the frame to the game.

use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;

use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_callback::{self, WlCallback},
    wl_output::{self, Transform, WlOutput},
    wl_registry::WlRegistry,
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, Flags, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use super::copy::{dispatch_until, memfd};
use super::pixels;
use super::place::{self, Rect};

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
    // The window's own size, rounded, rather than the difference of two
    // rounded edges: that is the size a window copy of it has.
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

/// A `wl_shm` buffer the compositor offered.
#[derive(Clone, Copy, Debug)]
struct Shape {
    format: WEnum<wl_shm::Format>,
    width: u32,
    height: u32,
    stride: u32,
}

#[derive(Default)]
struct Capture {
    /// Every output with its `wl_output.name` and transform.
    outputs: Vec<(WlOutput, String, WEnum<Transform>)>,
    synced: bool,
    /// Every `wl_shm` buffer the compositor offered.
    offered: Vec<Shape>,
    buffer_done: bool,
    y_invert: bool,
    ready: bool,
    failed: bool,
}

/// The first offered buffer in a format `pixels` converts.
fn usable(offered: &[Shape]) -> Result<Shape, String> {
    offered
        .iter()
        .find(|s| matches!(s.format, WEnum::Value(f) if pixels::accepts(f)))
        .copied()
        .ok_or_else(|| {
            if offered.is_empty() {
                "The compositor offers no shared-memory buffer for the output".into()
            } else {
                let formats: Vec<_> = offered.iter().map(|s| s.format).collect();
                format!("The compositor offers no usable pixel format for the output: {formats:?}")
            }
        })
}

const FAILED: &str = "The compositor failed the output copy";

/// Copy the game's output once and return the game's part as packed BGRA
/// with its size.
pub(super) fn grab() -> Result<(Vec<u8>, u32, u32), String> {
    let placed = place::locate()?;
    let conn = Connection::connect_to_env()
        .map_err(|e| format!("Cannot connect to the Wayland compositor: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<Capture>(&conn)
        .map_err(|e| format!("Cannot read the Wayland globals: {e}"))?;
    let qh = queue.handle();
    let missing = |what: &str, e| format!("The compositor cannot copy an output: {what}: {e}");
    let manager: ZwlrScreencopyManagerV1 = globals
        .bind(&qh, 1..=3, ())
        .map_err(|e| missing("zwlr_screencopy_manager_v1", e))?;
    let shm: WlShm = globals
        .bind(&qh, 1..=2, ())
        .map_err(|e| missing("wl_shm", e))?;

    let mut state = Capture::default();
    for g in globals.contents().clone_list() {
        if g.interface == WlOutput::interface().name {
            // Version 4 added the name.
            let output: WlOutput = globals.registry().bind(g.name, g.version.min(4), &qh, ());
            state
                .outputs
                .push((output, String::new(), WEnum::Unknown(0)));
        }
    }
    let _sync = conn.display().sync(&qh, ());
    dispatch_until(&mut queue, &mut state, |s| s.synced)?;
    let (output, _, transform) = state
        .outputs
        .iter()
        .find(|(_, name, _)| *name == placed.output)
        .ok_or_else(|| format!("The compositor lists no output {}", placed.output))?;
    let transform = transform
        .into_result()
        .map_err(|e| format!("Unknown output transform {e:?}"))?;

    let frame = manager.capture_output(0, output, &qh, ());
    let result = copy(&mut queue, &mut state, &frame, &shm);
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
        placed.rect,
        placed.output_rect,
    )
}

fn copy(
    queue: &mut wayland_client::EventQueue<Capture>,
    state: &mut Capture,
    frame: &ZwlrScreencopyFrameV1,
    shm: &WlShm,
) -> Result<(Vec<u8>, u32, u32), String> {
    let qh = queue.handle();
    // Before version 3 the one `buffer` event is all there is.
    let old = frame.version() < 3;
    dispatch_until(queue, state, |s| {
        s.failed || s.buffer_done || (old && !s.offered.is_empty())
    })?;
    if state.failed {
        return Err(FAILED.into());
    }
    let Shape {
        format,
        width,
        height,
        stride,
    } = usable(&state.offered)?;
    let len = u64::from(stride) * u64::from(height);
    let len = usize::try_from(len)
        .ok()
        .filter(|&l| l > 0 && i32::try_from(l).is_ok())
        .ok_or_else(|| format!("The output has an unusable size: {width}×{height}"))?;
    let file = memfd(len)?;
    let pool = shm.create_pool(file.as_fd(), len as i32, &qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        stride as i32,
        // `usable` only returns formats `pixels` converts.
        match format {
            WEnum::Value(f) => f,
            WEnum::Unknown(_) => return Err("Unknown pixel format".into()),
        },
        &qh,
        (),
    );
    frame.copy(&buffer);
    let waited = dispatch_until(queue, state, |s| s.ready || s.failed);
    buffer.destroy();
    pool.destroy();
    waited?;
    if state.failed {
        return Err(FAILED.into());
    }
    let mut raw = vec![0u8; len];
    file.read_exact_at(&mut raw, 0)
        .map_err(|e| format!("Cannot read the copied frame: {e}"))?;
    let bgra = pixels::to_bgra(&raw, width, height, stride, format)?;
    Ok((bgra, width, height))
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

impl Dispatch<WlOutput, ()> for Capture {
    fn event(
        state: &mut Self,
        output: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some((_, name, transform)) = state.outputs.iter_mut().find(|(o, ..)| o == output)
        else {
            return;
        };
        match event {
            wl_output::Event::Name { name: n } => *name = n,
            wl_output::Event::Geometry { transform: t, .. } => *transform = t,
            _ => {}
        }
    }
}

impl Dispatch<WlCallback, ()> for Capture {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.synced = true;
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Capture {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// Objects whose events carry nothing this copy uses.
macro_rules! ignore_events {
    ($($proxy:ty),*) => {$(
        impl Dispatch<$proxy, ()> for Capture {
            fn event(
                _: &mut Self,
                _: &$proxy,
                _: <$proxy as Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    )*};
}

ignore_events!(ZwlrScreencopyManagerV1, WlShm, WlShmPool, WlBuffer);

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
        let picked = usable(&[shape(Rgb565), shape(Xbgr8888), shape(Xrgb8888)]).unwrap();
        assert_eq!(picked.format, WEnum::Value(Xbgr8888));
    }

    #[test]
    fn unconvertible_buffers_are_refused_by_name() {
        let err = usable(&[shape(wl_shm::Format::Rgb565)]).unwrap_err();
        assert!(err.contains("Rgb565"), "{err}");
        assert!(usable(&[]).unwrap_err().contains("no shared-memory"));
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
        // x: 3 to 6; y: 0 to 3.
        assert_eq!((w, h), (3, 3));
        assert_eq!(&out[..4], [3, 0, 0, 255]);
        assert_eq!(&out[out.len() - 4..], [5, 2, 0, 255]);
    }

    #[test]
    fn the_scale_is_the_frame_over_the_logical_size_not_an_integer() {
        // A 1066×600 logical output copied as 1600×900.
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
    /// buffer, each read back upright. Rotations turn the picture
    /// counter-clockwise, flipped ones mirror it left to right first.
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
