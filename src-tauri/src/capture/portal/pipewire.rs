//! Receiving the shared window's frames from PipeWire.
//!
//! libpipewire is loaded at run time, so that players who never need it (an
//! X11 or XWayland game, KDE, sway) are not required to have it.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::os::fd::{IntoRawFd, OwnedFd};
use std::ptr::null_mut;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use libloading::Library;

type Image = (Vec<u8>, u32, u32);
type Ptr = *mut c_void;

const DIRECTION_INPUT: c_int = 0;
const FLAGS_AUTOCONNECT_MAP_BUFFERS: c_int = 0x1 | 0x4;
const PARAM_FORMAT: u32 = 4;
const META_VIDEO_CROP: u32 = 2;
const CHUNK_CORRUPTED: i32 = 1;
const STATE_ERROR: c_int = -1;
const STATE_UNCONNECTED: c_int = 0;
const TYPE_CHOICE: u32 = 0x13;
const VIDEO_SIZE: u32 = 0x20003;

/// The formats asked for, as the pod `spa_pod_builder_add_object` makes of
/// raw video in BGRx or BGRA, any size up to 16384, at most 5 frames a second.
/// No modifier is offered, which keeps the frames in shared memory.
#[rustfmt::skip]
const FORMATS: &[u32] = &[
    0xf0, 0xf, 0x40003, 3,
    1, 0, 4, 3, 2, 0,
    2, 0, 4, 3, 1, 0,
    0x20001, 0, 0x1c, 0x13, 3, 0, 4, 3, 8, 8, 0xc, 0,
    VIDEO_SIZE, 0, 0x28, 0x13, 1, 0, 8, 0xa, 1920, 1080, 1, 1, 0x4000, 0x4000,
    0x20004, 0, 8, 0xb, 0, 1,
    0x20005, 0, 0x28, 0x13, 1, 0, 8, 0xb, 5, 1, 1, 1, 5, 1,
];

/// Asks for the crop rect with each buffer: Mutter's buffers are as large as
/// the monitor and hold the window in a corner.
#[rustfmt::skip]
const CROP_META: &[u32] = &[
    0x38, 0xf, 0x40005, 6,
    1, 0, 4, 3, META_VIDEO_CROP, 0,
    2, 0, 4, 4, 16, 0,
];

#[repr(C)]
struct StreamEvents {
    version: u32,
    destroy: Option<extern "C" fn(Ptr)>,
    state_changed: Option<unsafe extern "C" fn(Ptr, c_int, c_int, *const c_char)>,
    control_info: Option<extern "C" fn()>,
    io_changed: Option<extern "C" fn()>,
    param_changed: Option<unsafe extern "C" fn(Ptr, u32, *const u32)>,
    add_buffer: Option<extern "C" fn()>,
    remove_buffer: Option<extern "C" fn()>,
    process: Option<unsafe extern "C" fn(Ptr)>,
    drained: Option<extern "C" fn()>,
    command: Option<extern "C" fn()>,
    trigger_done: Option<extern "C" fn()>,
}

#[repr(C)]
struct PwBuffer {
    buffer: *mut SpaBuffer,
}

#[repr(C)]
struct SpaBuffer {
    n_metas: u32,
    n_datas: u32,
    metas: *mut SpaMeta,
    datas: *mut SpaData,
}

#[repr(C)]
struct SpaMeta {
    kind: u32,
    size: u32,
    data: *const Region,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Region {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[repr(C)]
struct SpaData {
    kind: u32,
    flags: u32,
    fd: i64,
    map_offset: u32,
    max_size: u32,
    data: *const u8,
    chunk: *const SpaChunk,
}

#[repr(C)]
struct SpaChunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

struct Api {
    thread_loop_new: unsafe extern "C" fn(*const c_char, Ptr) -> Ptr,
    thread_loop_get_loop: unsafe extern "C" fn(Ptr) -> Ptr,
    thread_loop_start: unsafe extern "C" fn(Ptr) -> c_int,
    thread_loop_stop: unsafe extern "C" fn(Ptr),
    thread_loop_destroy: unsafe extern "C" fn(Ptr),
    context_new: unsafe extern "C" fn(Ptr, Ptr, usize) -> Ptr,
    context_connect_fd: unsafe extern "C" fn(Ptr, c_int, Ptr, usize) -> Ptr,
    context_destroy: unsafe extern "C" fn(Ptr),
    core_disconnect: unsafe extern "C" fn(Ptr) -> c_int,
    properties_new_string: unsafe extern "C" fn(*const c_char) -> Ptr,
    stream_new: unsafe extern "C" fn(Ptr, *const c_char, Ptr) -> Ptr,
    stream_add_listener: unsafe extern "C" fn(Ptr, *mut Hook, *const StreamEvents, Ptr),
    stream_connect: unsafe extern "C" fn(Ptr, c_int, u32, c_int, *const *const u32, u32) -> c_int,
    stream_update_params: unsafe extern "C" fn(Ptr, *const *const u32, u32) -> c_int,
    stream_dequeue_buffer: unsafe extern "C" fn(Ptr) -> *mut PwBuffer,
    stream_queue_buffer: unsafe extern "C" fn(Ptr, *mut PwBuffer) -> c_int,
    stream_destroy: unsafe extern "C" fn(Ptr),
}

/// `struct spa_hook`, six pointers that PipeWire fills in.
type Hook = [usize; 6];

fn load() -> Result<Api, libloading::Error> {
    // SAFETY: the signatures are those of the installed headers, stable for the
    // library's soname. It is never unloaded, so the pointers stay valid.
    unsafe {
        let lib = Box::leak(Box::new(Library::new("libpipewire-0.3.so.0")?));
        let init = lib.get::<unsafe extern "C" fn(Ptr, Ptr)>(b"pw_init\0")?;
        init(null_mut(), null_mut());
        Ok(Api {
            thread_loop_new: *lib.get(b"pw_thread_loop_new\0")?,
            thread_loop_get_loop: *lib.get(b"pw_thread_loop_get_loop\0")?,
            thread_loop_start: *lib.get(b"pw_thread_loop_start\0")?,
            thread_loop_stop: *lib.get(b"pw_thread_loop_stop\0")?,
            thread_loop_destroy: *lib.get(b"pw_thread_loop_destroy\0")?,
            context_new: *lib.get(b"pw_context_new\0")?,
            context_connect_fd: *lib.get(b"pw_context_connect_fd\0")?,
            context_destroy: *lib.get(b"pw_context_destroy\0")?,
            core_disconnect: *lib.get(b"pw_core_disconnect\0")?,
            properties_new_string: *lib.get(b"pw_properties_new_string\0")?,
            stream_new: *lib.get(b"pw_stream_new\0")?,
            stream_add_listener: *lib.get(b"pw_stream_add_listener\0")?,
            stream_connect: *lib.get(b"pw_stream_connect\0")?,
            stream_update_params: *lib.get(b"pw_stream_update_params\0")?,
            stream_dequeue_buffer: *lib.get(b"pw_stream_dequeue_buffer\0")?,
            stream_queue_buffer: *lib.get(b"pw_stream_queue_buffer\0")?,
            stream_destroy: *lib.get(b"pw_stream_destroy\0")?,
        })
    }
}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| load().map_err(|e| format!("PipeWire is not installed: {e}")))
        .as_ref()
        .map_err(Clone::clone)
}

pub(super) fn installed() -> bool {
    api().is_ok()
}

/// The `VIDEO_SIZE` rectangle of a fixed format pod, read as `u32` words.
fn size_in_format(pod: &[u32]) -> Option<(u32, u32)> {
    let mut at = 4;
    while at + 4 <= pod.len() {
        let (key, bytes) = (pod[at], pod[at + 2]);
        if key == VIDEO_SIZE {
            // PipeWire leaves a settled choice wrapped: choice type, flags and
            // the value's own header come before the value.
            let value = if pod[at + 3] == TYPE_CHOICE { at + 8 } else { at + 4 };
            return Some((*pod.get(value)?, *pod.get(value + 1)?));
        }
        // Key, flags, and a pod header, then the value padded to 8 bytes.
        at += 4 + bytes.div_ceil(8) as usize * 2;
    }
    None
}

/// The window's part of a mapped buffer as packed BGRA.
fn cut(data: &[u8], stride: usize, size: (u32, u32), crop: Option<Region>) -> Result<Image, String> {
    let whole = Region {
        width: size.0,
        height: size.1,
        ..Region::default()
    };
    let area = crop.filter(|c| c.width > 0 && c.height > 0).unwrap_or(whole);
    let (x, y) = (
        usize::try_from(area.x).map_err(|_| "The frame's crop starts outside it")?,
        usize::try_from(area.y).map_err(|_| "The frame's crop starts outside it")?,
    );
    let (width, height) = (area.width as usize, area.height as usize);
    let end = (y + height)
        .checked_sub(1)
        .and_then(|rows| rows.checked_mul(stride)?.checked_add((x + width) * 4));
    // Before the allocation, which a nonsense height would make abort.
    let fits = (x + width) * 4 <= stride && end.is_some_and(|end| end <= data.len());
    if width == 0 || height == 0 || !fits {
        return Err(format!("Unusable frame: {area:?} at stride {stride}"));
    }
    let mut out = Vec::with_capacity(width * height * 4);
    for row in y..y + height {
        let start = row * stride + x * 4;
        out.extend_from_slice(&data[start..start + width * 4]);
    }
    // BGRx leaves the fourth byte undefined.
    out.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
    Ok((out, area.width, area.height))
}

#[derive(Default)]
struct Received {
    size: (u32, u32),
    frame: Option<Image>,
    ended: Option<String>,
}

/// What the callbacks, which run on PipeWire's own thread, share with us.
struct Shared {
    api: &'static Api,
    stream: Ptr,
    received: Mutex<Received>,
    changed: Condvar,
}

impl Shared {
    fn update(&self, change: impl FnOnce(&mut Received)) {
        change(&mut self.received.lock().unwrap_or_else(|e| e.into_inner()));
        self.changed.notify_all();
    }
}

unsafe extern "C" fn on_state(shared: Ptr, old: c_int, state: c_int, error: *const c_char) {
    let shared = &*(shared as *const Shared);
    let left = state == STATE_UNCONNECTED && old != STATE_UNCONNECTED;
    if state == STATE_ERROR || left {
        let reason = if error.is_null() {
            "the window was closed or sharing stopped".into()
        } else {
            CStr::from_ptr(error).to_string_lossy().into_owned()
        };
        shared.update(|r| r.ended = Some(reason));
    }
}

unsafe extern "C" fn on_param(shared: Ptr, id: u32, pod: *const u32) {
    let shared = &*(shared as *const Shared);
    if id != PARAM_FORMAT || pod.is_null() {
        return;
    }
    let words = 2 + (*pod as usize) / 4;
    if let Some(size) = size_in_format(std::slice::from_raw_parts(pod, words)) {
        shared.update(|r| r.size = size);
    }
    let params = [CROP_META.as_ptr()];
    (shared.api.stream_update_params)(shared.stream, params.as_ptr(), 1);
}

unsafe extern "C" fn on_process(shared: Ptr) {
    let shared = &*(shared as *const Shared);
    let mut newest: *mut PwBuffer = null_mut();
    loop {
        let next = (shared.api.stream_dequeue_buffer)(shared.stream);
        if next.is_null() {
            break;
        }
        if !newest.is_null() {
            (shared.api.stream_queue_buffer)(shared.stream, newest);
        }
        newest = next;
    }
    if newest.is_null() {
        return;
    }
    let size = shared.received.lock().unwrap_or_else(|e| e.into_inner()).size;
    match read_buffer(&*(*newest).buffer, size) {
        Ok(Some(frame)) => shared.update(|r| r.frame = Some(frame)),
        Ok(None) => {}
        Err(e) => tracing::warn!("Dropped a shared frame: {e}"),
    }
    (shared.api.stream_queue_buffer)(shared.stream, newest);
}

/// `None` for a buffer that carries no picture, which Mutter sends for a
/// cursor or metadata change alone.
unsafe fn read_buffer(buffer: &SpaBuffer, size: (u32, u32)) -> Result<Option<Image>, String> {
    if buffer.n_datas == 0 {
        return Ok(None);
    }
    let data = &*buffer.datas;
    if data.chunk.is_null() {
        return Ok(None);
    }
    let chunk = &*data.chunk;
    if chunk.size == 0 || chunk.flags & CHUNK_CORRUPTED != 0 {
        return Ok(None);
    }
    if data.data.is_null() {
        return Err("it is not in shared memory".into());
    }
    let crop = (0..buffer.n_metas as usize)
        .map(|i| &*buffer.metas.add(i))
        .find(|m| m.kind == META_VIDEO_CROP && m.size as usize >= size_of::<Region>())
        .map(|m| *m.data);
    let offset = chunk.offset.min(data.max_size) as usize;
    let bytes = std::slice::from_raw_parts(
        data.data.add(offset),
        (chunk.size as usize).min(data.max_size as usize - offset),
    );
    let stride = usize::try_from(chunk.stride).unwrap_or(0);
    cut(bytes, stride, size, crop).map(Some)
}

static EVENTS: StreamEvents = StreamEvents {
    version: 2,
    destroy: None,
    state_changed: Some(on_state),
    control_info: None,
    io_changed: None,
    param_changed: Some(on_param),
    add_buffer: None,
    remove_buffer: None,
    process: Some(on_process),
    drained: None,
    command: None,
    trigger_done: None,
};

/// A running stream; dropping it ends it.
pub(super) struct Stream {
    api: &'static Api,
    thread_loop: Ptr,
    context: Ptr,
    core: Ptr,
    stream: Ptr,
    // Boxed because PipeWire keeps the addresses.
    shared: Box<Shared>,
    hook: Box<Hook>,
}

// SAFETY: after `open` only the loop's own thread touches the PipeWire objects,
// until `drop` has stopped it.
unsafe impl Send for Stream {}

impl Stream {
    pub fn open(remote: OwnedFd, node: u32) -> Result<Stream, String> {
        let api = api()?;
        // SAFETY: calls follow PipeWire's documented order, and nothing runs
        // concurrently before `thread_loop_start`. On an early return `Stream`'s
        // drop releases what exists.
        unsafe {
            let thread_loop = (api.thread_loop_new)(c"frameforge-capture".as_ptr(), null_mut());
            if thread_loop.is_null() {
                return Err("Cannot create a PipeWire loop".into());
            }
            let mut this = Stream {
                api,
                thread_loop,
                context: null_mut(),
                core: null_mut(),
                stream: null_mut(),
                shared: Box::new(Shared {
                    api,
                    stream: null_mut(),
                    received: Mutex::default(),
                    changed: Condvar::new(),
                }),
                hook: Box::default(),
            };
            let pw_loop = (api.thread_loop_get_loop)(thread_loop);
            this.context = (api.context_new)(pw_loop, null_mut(), 0);
            if this.context.is_null() {
                return Err("Cannot create a PipeWire context".into());
            }
            // PipeWire closes the fd, also when this fails.
            this.core =
                (api.context_connect_fd)(this.context, remote.into_raw_fd(), null_mut(), 0);
            if this.core.is_null() {
                return Err("Cannot connect to the shared PipeWire remote".into());
            }
            let properties = (api.properties_new_string)(
                c"{ media.type = Video, media.category = Capture, media.role = Screen }".as_ptr(),
            );
            this.stream = (api.stream_new)(this.core, c"FrameForge".as_ptr(), properties);
            if this.stream.is_null() {
                return Err("Cannot create a PipeWire stream".into());
            }
            this.shared.stream = this.stream;
            let shared: *const Shared = &*this.shared;
            (api.stream_add_listener)(this.stream, &mut *this.hook, &EVENTS, shared as Ptr);
            let formats = [FORMATS.as_ptr()];
            let connected = (api.stream_connect)(
                this.stream,
                DIRECTION_INPUT,
                node,
                FLAGS_AUTOCONNECT_MAP_BUFFERS,
                formats.as_ptr(),
                1,
            );
            if connected < 0 || (api.thread_loop_start)(thread_loop) < 0 {
                return Err("Cannot start the PipeWire stream".into());
            }
            Ok(this)
        }
    }

    pub fn ended(&self) -> bool {
        self.shared.received.lock().unwrap_or_else(|e| e.into_inner()).ended.is_some()
    }

    /// The newest frame, waiting for the first one.
    pub fn frame(&self, timeout: Duration) -> Result<Image, String> {
        let received = self.shared.received.lock().unwrap_or_else(|e| e.into_inner());
        let (received, _) = self
            .shared
            .changed
            .wait_timeout_while(received, timeout, |r| r.frame.is_none() && r.ended.is_none())
            .unwrap_or_else(|e| e.into_inner());
        match (&received.ended, &received.frame) {
            (Some(reason), _) => Err(format!("The shared window is gone: {reason}")),
            (None, Some(frame)) => Ok(frame.clone()),
            (None, None) => Err("The shared window sent no frame".into()),
        }
    }

    pub fn frame_size(&self) -> Option<(u32, u32)> {
        let received = self.shared.received.lock().unwrap_or_else(|e| e.into_inner());
        received.frame.as_ref().map(|(_, w, h)| (*w, *h))
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: stopping the loop joins its thread, so no callback runs while
        // the objects go, in the reverse order of their creation.
        unsafe {
            (self.api.thread_loop_stop)(self.thread_loop);
            if !self.stream.is_null() {
                (self.api.stream_destroy)(self.stream);
            }
            if !self.core.is_null() {
                (self.api.core_disconnect)(self.core);
            }
            if !self.context.is_null() {
                (self.api.context_destroy)(self.context);
            }
            (self.api.thread_loop_destroy)(self.thread_loop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pods_state_their_own_length() {
        for pod in [FORMATS, CROP_META] {
            assert_eq!(pod[0] as usize, pod.len() * 4 - 8);
        }
    }

    #[test]
    fn the_size_is_found_behind_padded_properties() {
        let pod = [
            0, 0xf, 0x40003, 4, 1, 0, 4, 3, 2, 0, 2, 0, 4, 3, 1, 0, VIDEO_SIZE, 0, 8, 0xa, 2560, 1440,
        ];
        assert_eq!(size_in_format(&pod), Some((2560, 1440)));
        assert_eq!(size_in_format(&pod[..18]), None);
        let settled_choice = [
            0, 0xf, 0x40003, 4, VIDEO_SIZE, 0, 0x18, TYPE_CHOICE, 0, 0, 8, 0xa, 2560, 1440,
        ];
        assert_eq!(size_in_format(&settled_choice), Some((2560, 1440)));
    }

    /// 4x2 pixels at a stride of 20 bytes, each pixel's blue its index.
    fn buffer() -> Vec<u8> {
        let mut data = vec![0; 40];
        for i in 0..8 {
            data[i / 4 * 20 + i % 4 * 4] = i as u8;
        }
        data
    }

    #[test]
    fn a_crop_takes_the_window_out_of_a_larger_buffer() {
        let crop = Region { x: 1, y: 1, width: 2, height: 1 };
        let (pixels, w, h) = cut(&buffer(), 20, (4, 2), Some(crop)).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(pixels, [5, 0, 0, 255, 6, 0, 0, 255]);
    }

    #[test]
    fn an_empty_crop_means_the_whole_buffer() {
        let (_, w, h) = cut(&buffer(), 20, (4, 2), Some(Region::default())).unwrap();
        assert_eq!((w, h), (4, 2));
    }

    #[test]
    fn a_crop_outside_the_buffer_is_an_error() {
        let crop = |x, y, width, height| cut(&buffer(), 20, (4, 2), Some(Region { x, y, width, height }));
        assert!(crop(-1, 0, 2, 1).is_err());
        assert!(crop(4, 0, 2, 1).is_err());
        assert!(crop(0, 1, 4, 2).is_err());
        assert!(crop(0, 0, 4, u32::MAX).is_err());
    }
}
