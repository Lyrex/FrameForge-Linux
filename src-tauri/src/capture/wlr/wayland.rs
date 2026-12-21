//! The Wayland plumbing the wlr modules share. `registry_queue_init` and
//! `EventQueue::roundtrip` would block forever on a compositor that stops
//! answering, so the globals are collected and every roundtrip runs on a wait
//! bounded by [`TIMEOUT`].

use std::fs::File;
use std::io::ErrorKind;
use std::ops::RangeInclusive;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use wayland_client::backend::protocol::Message;
use wayland_client::backend::{Backend, ObjectData, ObjectId, WaylandError};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_display,
    wl_output::{self, Transform, WlOutput},
    wl_registry::{self, WlRegistry},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum};

use super::{pixels, Rect};

const TIMEOUT: Duration = Duration::from_secs(5);

macro_rules! ignore_events {
    ($state:ty: $($proxy:ty),* $(,)?) => {$(
        impl wayland_client::Dispatch<$proxy, ()> for $state {
            fn event(
                _: &mut Self,
                _: &$proxy,
                _: <$proxy as wayland_client::Proxy>::Event,
                _: &(),
                _: &wayland_client::Connection,
                _: &wayland_client::QueueHandle<Self>,
            ) {
            }
        }
    )*};
}
pub(super) use ignore_events;

struct Global {
    name: u32,
    interface: String,
    version: u32,
}

pub(super) struct Globals {
    registry: WlRegistry,
    list: Vec<Global>,
}

struct Collected(Vec<Global>);

impl Dispatch<WlRegistry, ()> for Collected {
    fn event(
        state: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.0.push(Global {
                name,
                interface,
                version,
            });
        }
    }
}

pub(super) fn connect() -> Result<(Connection, Globals), String> {
    let conn = Connection::connect_to_env()
        .map_err(|e| format!("Cannot connect to the Wayland compositor: {e}"))?;
    let mut queue = conn.new_event_queue();
    let registry = conn.display().get_registry(&queue.handle(), ());
    let mut collected = Collected(Vec::new());
    roundtrip(&conn, &mut queue, &mut collected)
        .map_err(|e| format!("Cannot read the Wayland globals: {e}"))?;
    Ok((
        conn,
        Globals {
            registry,
            list: collected.0,
        },
    ))
}

impl Globals {
    pub fn interfaces(&self) -> impl Iterator<Item = &str> + Clone {
        self.list.iter().map(|g| g.interface.as_str())
    }

    pub fn bind<I, S>(
        &self,
        qh: &QueueHandle<S>,
        versions: RangeInclusive<u32>,
    ) -> Result<I, String>
    where
        I: Proxy + 'static,
        S: Dispatch<I, ()> + 'static,
    {
        let name = I::interface().name;
        let global = self
            .list
            .iter()
            .find(|g| g.interface == name)
            .ok_or_else(|| format!("The compositor offers no {name}"))?;
        if global.version < *versions.start() {
            return Err(format!(
                "The compositor offers {name} version {}, older than the {} needed",
                global.version,
                versions.start()
            ));
        }
        Ok(self
            .registry
            .bind(global.name, global.version.min(*versions.end()), qh, ()))
    }

    pub fn outputs<S>(&self, qh: &QueueHandle<S>) -> Vec<Output>
    where
        S: Dispatch<WlOutput, ()> + 'static,
    {
        self.list
            .iter()
            .filter(|g| g.interface == WlOutput::interface().name)
            .map(|g| Output {
                // Version 4 added the name.
                proxy: self.registry.bind(g.name, g.version.min(4), qh, ()),
                name: String::new(),
                transform: WEnum::Unknown(0),
                scale: 1,
                logical: [0; 4],
            })
            .collect()
    }
}

pub(super) struct Output {
    pub proxy: WlOutput,
    pub name: String,
    pub transform: WEnum<Transform>,
    /// The integer scale, rounded up from a fractional one.
    pub scale: i32,
    /// Filled from `zxdg_output_v1` by the callers that ask for it.
    pub logical: Rect,
}

impl<S> Dispatch<WlOutput, (), S> for Output
where
    S: AsMut<Vec<Output>> + Dispatch<WlOutput, ()>,
{
    fn event(
        state: &mut S,
        proxy: &WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<S>,
    ) {
        let Some(output) = state.as_mut().iter_mut().find(|o| o.proxy == *proxy) else {
            return;
        };
        match event {
            wl_output::Event::Name { name } => output.name = name,
            wl_output::Event::Geometry { transform, .. } => output.transform = transform,
            wl_output::Event::Scale { factor } => output.scale = factor,
            _ => {}
        }
    }
}

struct Synced(AtomicBool);

impl ObjectData for Synced {
    fn event(
        self: Arc<Self>,
        _: &Backend,
        _: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        self.0.store(true, Ordering::Relaxed);
        None
    }

    fn destroyed(&self, _: ObjectId) {}
}

pub(super) fn roundtrip<S>(
    conn: &Connection,
    queue: &mut EventQueue<S>,
    state: &mut S,
) -> Result<(), String> {
    let synced = Arc::new(Synced(AtomicBool::new(false)));
    conn.send_request(
        &conn.display(),
        wl_display::Request::Sync {},
        Some(synced.clone()),
    )
    .map_err(|e| format!("Wayland sync failed: {e}"))?;
    dispatch_until(queue, state, |_| synced.0.load(Ordering::Relaxed))
}

pub(super) fn dispatch_until<S>(
    queue: &mut EventQueue<S>,
    state: &mut S,
    done: impl Fn(&S) -> bool,
) -> Result<(), String> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        queue
            .dispatch_pending(state)
            .map_err(|e| format!("Wayland dispatch failed: {e}"))?;
        if done(state) {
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
            .ok_or("The compositor did not answer in time")?;
        let mut fds = [libc::pollfd {
            fd: guard.connection_fd().as_raw_fd(),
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

pub(super) struct ShmBuffer {
    file: File,
    pool: WlShmPool,
    pub buffer: WlBuffer,
    width: u32,
    height: u32,
    stride: u32,
    format: wl_shm::Format,
}

impl ShmBuffer {
    pub fn new<S>(
        shm: &WlShm,
        qh: &QueueHandle<S>,
        (width, height, stride): (u32, u32, u32),
        format: wl_shm::Format,
    ) -> Result<Self, String>
    where
        S: Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ()> + 'static,
    {
        let len = (u64::from(stride) * u64::from(height))
            .try_into()
            .ok()
            .filter(|&l: &i32| width > 0 && l > 0)
            .ok_or_else(|| format!("Unusable buffer size: {width}×{height}"))?;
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
        let pool = shm.create_pool(file.as_fd(), len, qh, ());
        let buffer = pool.create_buffer(
            0,
            width as i32,
            height as i32,
            stride as i32,
            format,
            qh,
            (),
        );
        Ok(Self {
            file,
            pool,
            buffer,
            width,
            height,
            stride,
            format,
        })
    }

    pub fn to_bgra(&self) -> Result<Vec<u8>, String> {
        let mut raw = vec![0u8; self.stride as usize * self.height as usize];
        self.file
            .read_exact_at(&mut raw, 0)
            .map_err(|e| format!("Cannot read the copied frame: {e}"))?;
        pixels::to_bgra(&raw, self.width, self.height, self.stride, self.format)
    }
}

impl Drop for ShmBuffer {
    fn drop(&mut self) {
        self.buffer.destroy();
        self.pool.destroy();
    }
}
