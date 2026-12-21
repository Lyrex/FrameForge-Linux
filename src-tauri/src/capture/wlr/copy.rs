//! Copying one toplevel with `ext_image_copy_capture_v1` into a `wl_shm`
//! buffer. Every grab opens its own source and session: a second frame on a
//! session blocks until the content changes, so a session cannot serve a later
//! grab.

use std::fs::File;
use std::io::ErrorKind;
use std::os::fd::{AsFd, FromRawFd};
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

use wayland_client::backend::WaylandError;
use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_registry::WlRegistry,
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1;
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1,
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1, FailureReason},
    ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};

use super::pixels;
use super::toplevels::Listing;

/// A compositor that answers nothing must not hang the caller.
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Constraints {
    size: (u32, u32),
    formats: Vec<WEnum<wl_shm::Format>>,
    done: bool,
}

enum Outcome {
    Ready,
    Failed(WEnum<FailureReason>),
}

#[derive(Default)]
struct Copy {
    constraints: Constraints,
    stopped: bool,
    outcome: Option<Outcome>,
}

/// An anonymous file of `len` bytes for a `wl_shm` pool.
pub(super) fn memfd(len: usize) -> Result<File, String> {
    // SAFETY: a fresh descriptor, owned by nothing else.
    let fd = unsafe { libc::memfd_create(c"frameforge-capture".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(format!(
            "Cannot create a shared-memory file: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `fd` was just checked valid and is not used elsewhere.
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_len(len as u64)
        .map_err(|e| format!("Cannot size the shared-memory file: {e}"))?;
    Ok(file)
}

/// Dispatch until `done` holds, the connection fails or `TIMEOUT` passes.
fn dispatch_until(
    queue: &mut EventQueue<Copy>,
    state: &mut Copy,
    done: impl Fn(&Copy) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        queue
            .dispatch_pending(state)
            .map_err(|e| format!("Wayland dispatch failed: {e}"))?;
        if done(state) || state.stopped {
            return Ok(());
        }
        // A full socket buffer drains while polling for the reply.
        match queue.flush() {
            Err(WaylandError::Io(e)) if e.kind() == ErrorKind::WouldBlock => {}
            r => r.map_err(|e| format!("Wayland flush failed: {e}"))?,
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        let left = deadline
            .checked_duration_since(Instant::now())
            .ok_or("The compositor did not answer the window copy in time")?;
        let mut fds = [libc::pollfd {
            fd: std::os::fd::AsRawFd::as_raw_fd(&guard.connection_fd()),
            events: libc::POLLIN,
            revents: 0,
        }];
        // SAFETY: one valid pollfd, and the guard keeps the fd open.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 1, left.as_millis() as i32 + 1) };
        if ready < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(format!("Waiting for the compositor failed: {e}"));
        }
        if ready > 0 {
            match guard.read() {
                Err(WaylandError::Io(e)) if e.kind() == ErrorKind::WouldBlock => {}
                r => {
                    r.map_err(|e| format!("Wayland read failed: {e}"))?;
                }
            }
        }
    }
}

fn usable_format(offered: &[WEnum<wl_shm::Format>]) -> Option<wl_shm::Format> {
    offered.iter().find_map(|f| match f {
        WEnum::Value(f) if pixels::accepts(*f) => Some(*f),
        _ => None,
    })
}

const CLOSED: &str = "The Warframe window closed during capture";

/// Copy `handle` once and return packed BGRA with its size.
pub(super) fn grab(
    listing: &Listing,
    handle: &ExtForeignToplevelHandleV1,
) -> Result<(Vec<u8>, u32, u32), String> {
    let mut queue = listing.conn.new_event_queue::<Copy>();
    let qh = queue.handle();
    let globals = &listing.globals;
    let missing =
        |what: &str, e| format!("The compositor cannot copy a single window: {what}: {e}");
    let sources: ExtForeignToplevelImageCaptureSourceManagerV1 = globals
        .bind(&qh, 1..=1, ())
        .map_err(|e| missing("ext_foreign_toplevel_image_capture_source_manager_v1", e))?;
    let copier: ExtImageCopyCaptureManagerV1 = globals
        .bind(&qh, 1..=1, ())
        .map_err(|e| missing("ext_image_copy_capture_manager_v1", e))?;
    let shm: WlShm = globals
        .bind(&qh, 1..=2, ())
        .map_err(|e| missing("wl_shm", e))?;

    let source = sources.create_source(handle, &qh, ());
    let session = copier.create_session(&source, Options::empty(), &qh, ());
    let mut state = Copy::default();
    let result = copy(&mut queue, &mut state, &session, &shm);
    session.destroy();
    source.destroy();
    result
}

fn copy(
    queue: &mut EventQueue<Copy>,
    state: &mut Copy,
    session: &ExtImageCopyCaptureSessionV1,
    shm: &WlShm,
) -> Result<(Vec<u8>, u32, u32), String> {
    let qh = queue.handle();
    // The window may resize between its constraints and our frame, which
    // fails with `buffer_constraints`: the compositor then sends the new ones.
    for attempt in 0..2 {
        dispatch_until(queue, state, |s| s.constraints.done)?;
        if state.stopped {
            return Err(CLOSED.into());
        }
        let Constraints {
            size: (width, height),
            ref formats,
            ..
        } = state.constraints;
        let format = usable_format(formats)
            .ok_or_else(|| format!("The compositor offers no usable pixel format: {formats:?}"))?;
        let stride = width.checked_mul(4).filter(|_| width > 0 && height > 0);
        let len = stride
            .and_then(|s| s.checked_mul(height))
            .filter(|&l| i32::try_from(l).is_ok())
            .ok_or_else(|| format!("The window has an unusable size: {width}×{height}"))?;
        let stride = stride.unwrap_or(0);

        let file = memfd(len as usize)?;
        let pool = shm.create_pool(file.as_fd(), len as i32, &qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            format,
            &qh,
            (),
        );
        state.outcome = None;
        // The next set replaces this one: after a resize the old formats
        // must not mix with the new.
        state.constraints = Constraints::default();
        let frame = session.create_frame(&qh, ());
        frame.attach_buffer(&buffer);
        frame.damage_buffer(0, 0, width as i32, height as i32);
        frame.capture();
        let waited = dispatch_until(queue, state, |s| s.outcome.is_some());
        frame.destroy();
        buffer.destroy();
        pool.destroy();
        waited?;
        match state.outcome {
            Some(Outcome::Ready) => {
                let mut raw = vec![0u8; len as usize];
                file.read_exact_at(&mut raw, 0)
                    .map_err(|e| format!("Cannot read the captured frame: {e}"))?;
                let bgra = pixels::to_bgra(&raw, width, height, stride, WEnum::Value(format))?;
                return Ok((bgra, width, height));
            }
            Some(Outcome::Failed(WEnum::Value(FailureReason::BufferConstraints)))
                if attempt == 0 => {}
            Some(Outcome::Failed(WEnum::Value(FailureReason::Stopped))) => {
                return Err(CLOSED.into())
            }
            _ if state.stopped => return Err(CLOSED.into()),
            Some(Outcome::Failed(reason)) => {
                return Err(format!("The compositor failed the window copy: {reason:?}"))
            }
            None => return Err("The compositor ended the window copy without a result".into()),
        }
    }
    Err("The window kept resizing during capture".into())
}

impl Dispatch<ExtImageCopyCaptureSessionV1, ()> for Copy {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureSessionV1,
        event: ext_image_copy_capture_session_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_session_v1::Event;
        match event {
            Event::BufferSize { width, height } => state.constraints.size = (width, height),
            Event::ShmFormat { format } => state.constraints.formats.push(format),
            Event::Done => state.constraints.done = true,
            Event::Stopped => state.stopped = true,
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, ()> for Copy {
    fn event(
        state: &mut Self,
        _: &ExtImageCopyCaptureFrameV1,
        event: ext_image_copy_capture_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use ext_image_copy_capture_frame_v1::Event;
        match event {
            Event::Ready => state.outcome = Some(Outcome::Ready),
            Event::Failed { reason } => state.outcome = Some(Outcome::Failed(reason)),
            _ => {}
        }
    }
}

/// Objects whose events carry nothing this grab uses.
macro_rules! ignore_events {
    ($($proxy:ty),*) => {$(
        impl Dispatch<$proxy, ()> for Copy {
            fn event(
                _: &mut Self,
                _: &$proxy,
                _: <$proxy as wayland_client::Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    )*};
}

ignore_events!(
    ExtForeignToplevelImageCaptureSourceManagerV1,
    ExtImageCaptureSourceV1,
    ExtImageCopyCaptureManagerV1,
    WlShm,
    WlShmPool,
    WlBuffer
);

impl Dispatch<WlRegistry, GlobalListContents> for Copy {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_convertible_format_is_used() {
        use wl_shm::Format::{Abgr8888, Rgb565, Xrgb8888};
        let offered = [
            WEnum::Unknown(0x1234),
            WEnum::Value(Rgb565),
            WEnum::Value(Xrgb8888),
            WEnum::Value(Abgr8888),
        ];
        assert_eq!(usable_format(&offered), Some(Xrgb8888));
        assert_eq!(usable_format(&offered[..2]), None);
    }

    /// Needs a compositor with toplevel capture (sway 1.12) on
    /// `WAYLAND_DISPLAY`, `SWAYSOCK` for its window size, and a
    /// Wine-on-Wayland window run as `Warframe.x64.exe`.
    #[test]
    #[ignore]
    fn live_grab_of_the_game_window() {
        let tree = std::process::Command::new("swaymsg")
            .args(["-t", "get_tree"])
            .output()
            .expect("swaymsg");
        let tree: serde_json::Value = serde_json::from_slice(&tree.stdout).expect("tree json");
        let mut stack = vec![&tree];
        let mut window = None;
        while let Some(node) = stack.pop() {
            if node["app_id"] == "warframe.x64.exe" {
                window = Some((
                    node["window_rect"]["width"].as_u64().expect("width") as u32,
                    node["window_rect"]["height"].as_u64().expect("height") as u32,
                ));
            }
            for key in ["nodes", "floating_nodes"] {
                stack.extend(node[key].as_array().into_iter().flatten());
            }
        }
        let window = window.expect("the game window in sway's tree");
        assert!(window.0 >= 100 && window.1 >= 100, "{window:?}");

        let listing = super::super::toplevels::list().expect("listing");
        let handle = listing
            .game_or_err()
            .expect("game")
            .ext
            .expect("ext handle");
        for run in 0..2 {
            let t = std::time::Instant::now();
            let (px, w, h) = super::grab(&listing, &handle).expect("grab");
            println!("grab {run}: {w}×{h} in {:?}", t.elapsed());
            assert_eq!((w, h), window);
            let px = px.as_chunks::<4>().0;
            assert!(px.iter().all(|p| p[3] == 255));
            assert!(px.iter().any(|p| p[..3] != [0, 0, 0]), "frame is blank");
        }
    }
}
