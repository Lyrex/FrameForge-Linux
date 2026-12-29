//! Copying one toplevel with `ext_image_copy_capture_v1` into a `wl_shm`
//! buffer. Every grab opens its own source and session: a second frame on a
//! session blocks until the content changes, so a session cannot serve a later
//! grab.

use wayland_client::protocol::{
    wl_buffer::WlBuffer,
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
use super::wayland::{dispatch_until, ignore_events, ShmBuffer};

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

const CLOSED: &str = "The Warframe window closed during capture";

pub(super) fn grab(
    listing: &Listing,
    handle: &ExtForeignToplevelHandleV1,
) -> Result<(Vec<u8>, u32, u32), String> {
    let mut queue = listing.conn.new_event_queue::<Copy>();
    let qh = queue.handle();
    let globals = &listing.globals;
    let sources: ExtForeignToplevelImageCaptureSourceManagerV1 = globals.bind(&qh, 1..=1)?;
    let copier: ExtImageCopyCaptureManagerV1 = globals.bind(&qh, 1..=1)?;
    let shm: WlShm = globals.bind(&qh, 1..=2)?;

    let source = sources.create_source(handle, &qh, ());
    let session = copier.create_session(&source, Options::empty(), &qh, ());
    let mut state = Copy::default();
    let result = copy_session(&mut queue, &mut state, &session, &shm);
    session.destroy();
    source.destroy();
    result
}

fn copy_session(
    queue: &mut EventQueue<Copy>,
    state: &mut Copy,
    session: &ExtImageCopyCaptureSessionV1,
    shm: &WlShm,
) -> Result<(Vec<u8>, u32, u32), String> {
    let qh = queue.handle();
    // The window may resize between its constraints and our frame, which
    // fails with `buffer_constraints`: the compositor then sends the new ones.
    for attempt in 0..2 {
        dispatch_until(queue, state, |s| s.constraints.done || s.stopped)?;
        if state.stopped {
            return Err(CLOSED.into());
        }
        let Constraints {
            size: (width, height),
            ref formats,
            ..
        } = state.constraints;
        let format = pixels::first_accepted(formats)?;
        let stride = width.checked_mul(4).unwrap_or(0);
        let buffer = ShmBuffer::new(shm, &qh, (width, height, stride), format)?;
        state.outcome = None;
        // The next set replaces this one: after a resize the old formats
        // must not mix with the new.
        state.constraints = Constraints::default();
        let frame = session.create_frame(&qh, ());
        frame.attach_buffer(&buffer.buffer);
        frame.damage_buffer(0, 0, width as i32, height as i32);
        frame.capture();
        let waited = dispatch_until(queue, state, |s| s.outcome.is_some() || s.stopped);
        frame.destroy();
        waited?;
        match state.outcome {
            Some(Outcome::Ready) => return Ok((buffer.to_bgra()?, width, height)),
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

ignore_events!(Copy:
    ExtForeignToplevelImageCaptureSourceManagerV1,
    ExtImageCaptureSourceV1,
    ExtImageCopyCaptureManagerV1,
    WlShm,
    WlShmPool,
    WlBuffer,
);

#[cfg(test)]
mod tests {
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
