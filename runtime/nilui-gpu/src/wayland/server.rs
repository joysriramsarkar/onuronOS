// runtime/nilui-gpu/src/wayland/server.rs — the Wayland server
//
// Accepts client connections on a Unix socket, decodes requests against the
// core protocol, and turns committed `wl_surface` buffers into frames the
// DRM/KMS presenter can scan out.
//
// Design note on buffer lifetime: when a surface commits with a buffer
// attached, this server copies the pixels out of the client's pool into an
// owned buffer and immediately sends `wl_buffer.release`. A real compositor may
// instead keep the pool mapped and read it lazily, but copying at commit is
// simpler, cannot race with the client's next write, and lets the client reuse
// the buffer at once. The cost is one memcpy per commit, which is acceptable
// for a software compositor and is stated here so the choice is visible.
//
// Object-id direction, which is the classic Wayland bug: for a request whose
// signature contains `n`, the *client* picks the id and the server adopts it.
// For an event containing `n`, the *server* picks it. Every `new_id` below is
// therefore taken from the request arguments, never generated locally.

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::net::Shutdown;
use std::os::fd::RawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::input::{Device, InputState, KeyInput, PointerInput, TouchInput};
use super::protocol::*;
use super::region::{Rect, Region};
use super::shm::{BufferLayout, ShmPool};
use super::wire::{self, Arg, EncodedMessage};

/// Identifies a surface across all clients.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SurfaceKey {
    pub client: u64,
    pub object: u32,
}

/// A committed surface frame, ready to be composited.
#[derive(Debug, Clone)]
pub struct SurfaceFrame {
    pub key: SurfaceKey,
    pub width: u32,
    pub height: u32,
    /// Packed ARGB8888, row-major, tightly packed (no padding).
    pub pixels: Vec<u32>,
    pub buffer_scale: i32,
    pub transform: u32,
    /// Surface-local offset from `wl_surface.offset`.
    pub offset: (i32, i32),
    /// Monotonic commit counter, so a presenter can tell frames apart.
    pub serial: u64,
    /// Regions of the buffer that changed since the previous frame, in buffer
    /// pixels (`damage` is converted from surface-local by `buffer_scale`, and
    /// `damage_buffer` is already in this space). Empty means the client
    /// declared no change.
    pub damage: Vec<Rect>,
}

impl SurfaceFrame {
    /// Read pixel `(x, y)`, or 0 when out of range.
    pub fn pixel(&self, x: u32, y: u32) -> u32 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        self.pixels[(y as usize) * (self.width as usize) + (x as usize)]
    }

    /// Scale this frame to fit `dst_w` x `dst_h` using nearest-neighbour.
    ///
    /// Nearest-neighbour is chosen deliberately: it is exact for integer scale
    /// factors, which is the common case when an Android surface is scaled to a
    /// device panel, and it never invents a colour that was not in the source.
    pub fn scaled_to(&self, dst_w: u32, dst_h: u32) -> Vec<u32> {
        let mut out = vec![0u32; (dst_w as usize) * (dst_h as usize)];
        if self.width == 0 || self.height == 0 || dst_w == 0 || dst_h == 0 {
            return out;
        }
        for dy in 0..dst_h {
            let sy = ((dy as u64 * self.height as u64) / dst_h as u64) as u32;
            let sy = sy.min(self.height - 1);
            for dx in 0..dst_w {
                let sx = ((dx as u64 * self.width as u64) / dst_w as u64) as u32;
                let sx = sx.min(self.width - 1);
                out[(dy as usize) * (dst_w as usize) + (dx as usize)] = self.pixel(sx, sy);
            }
        }
        out
    }
}

/// State shared between the accept loop, the client threads, and the presenter.
#[derive(Default)]
pub struct CompositorState {
    /// Latest committed frame per surface, in commit order.
    frames: Vec<SurfaceFrame>,
    /// Frames committed since the last `take_frames`, in commit order.
    pending: Vec<SurfaceFrame>,
    /// Bumped on every commit, so a presenter can skip work when nothing moved.
    generation: u64,
    /// Surfaces that have been destroyed, so the presenter can drop them.
    destroyed: Vec<SurfaceKey>,
    /// Damage committed since the last `take_damage`, unioned per surface.
    damage: Vec<(SurfaceKey, Vec<Rect>)>,
}

impl CompositorState {
    /// Record a commit and queue it for the presenter.
    pub(crate) fn commit(&mut self, frame: SurfaceFrame) {
        self.generation += 1;
        if !frame.damage.is_empty() {
            match self.damage.iter_mut().find(|(key, _)| *key == frame.key) {
                Some((_, rects)) => rects.extend_from_slice(&frame.damage),
                None => self.damage.push((frame.key, frame.damage.clone())),
            }
        }
        if let Some(slot) = self.frames.iter_mut().find(|f| f.key == frame.key) {
            *slot = frame.clone();
        } else {
            self.frames.push(frame.clone());
        }
        self.pending.push(frame);
    }

    pub(crate) fn destroy(&mut self, key: SurfaceKey) {
        self.frames.retain(|f| f.key != key);
        self.pending.retain(|f| f.key != key);
        self.damage.retain(|(k, _)| *k != key);
        self.destroyed.push(key);
    }

    /// Every live surface frame, in the order the surfaces were first committed.
    pub fn frames(&self) -> &[SurfaceFrame] {
        &self.frames
    }

    /// The latest frame for one surface.
    pub fn frame(&self, key: SurfaceKey) -> Option<&SurfaceFrame> {
        self.frames.iter().find(|f| f.key == key)
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Drain the frames committed since the last call.
    pub fn take_frames(&mut self) -> Vec<SurfaceFrame> {
        std::mem::take(&mut self.pending)
    }

    /// Drain the surfaces destroyed since the last call.
    pub fn take_destroyed(&mut self) -> Vec<SurfaceKey> {
        std::mem::take(&mut self.destroyed)
    }

    /// Drain the damage committed since the last call, one entry per surface.
    ///
    /// A presenter calls this once per frame, after reading [`frames`]. The
    /// rectangles are in buffer pixels and may overlap each other; the damage
    /// path coalesces them before touching the output.
    ///
    /// [`frames`]: Self::frames
    pub fn take_damage(&mut self) -> Vec<(SurfaceKey, Vec<Rect>)> {
        std::mem::take(&mut self.damage)
    }
}

/// A protocol violation, carrying the code and message the client is owed.
///
/// The protocol requires the server to send `wl_display.error` *before* closing
/// the connection, so a bare `io::Error` is not enough: the code and message
/// must survive up to the point where the event is encoded.
#[derive(Debug, Clone)]
pub struct ProtocolError {
    pub object: u32,
    pub code: u32,
    pub message: String,
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "protocol error on object {} (code {}): {}",
            self.object, self.code, self.message
        )
    }
}

impl std::error::Error for ProtocolError {}

/// Descriptors received from a client and not yet adopted by a request.
///
/// Closing on drop is the point: a protocol violation leaves the session loop,
/// and a plain `Vec<RawFd>` left the descriptors open, leaking one per malformed
/// message until the fd table filled.
struct FdGuard(Vec<RawFd>);

impl FdGuard {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn push_all(&mut self, fds: Vec<RawFd>) {
        self.0.extend(fds);
    }

    fn len(&self) -> usize {
        self.0.len()
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Hand `n` descriptors to a request, which then owns closing them.
    fn take(&mut self, n: usize) -> Vec<RawFd> {
        self.0.drain(..n).collect()
    }

    /// Close everything still held.
    fn close_all(&mut self) {
        for fd in self.0.drain(..) {
            // SAFETY: each descriptor was received over SCM_RIGHTS and is owned
            // by this process until closed.
            unsafe { libc::close(fd) };
        }
    }
}

impl Drop for FdGuard {
    fn drop(&mut self) {
        self.close_all();
    }
}

/// A parsed request, ready to dispatch.
struct Request {
    object: u32,
    opcode: u16,
    args: Vec<Arg>,
    /// Descriptors delivered with this message. The dispatcher owns them and
    /// must close any it does not adopt.
    fds: Vec<RawFd>,
}

/// Per-client protocol state.
struct Client {
    id: u64,
    /// Read side of the connection. The write side is shared with the server
    /// handle so `WaylandServer::ping` can send a server-initiated event to a
    /// running client thread; both descriptors refer to the same socket.
    stream: UnixStream,
    /// Write side, shared and mutex-guarded so a ping from another thread
    /// cannot interleave bytes with an event built by this thread.
    write: Arc<Mutex<UnixStream>>,
    /// Objects this client has, keyed by id.
    objects: HashMap<u32, ObjectKind>,
    /// Surfaces this client created: object id -> pending state.
    surfaces: HashMap<u32, SurfaceState>,
    /// `wl_region` objects this client created, keyed by object id.
    regions: HashMap<u32, Region>,
    /// shm pools, keyed by object id.
    pools: HashMap<u32, Arc<ShmPool>>,
    /// Buffers: object id -> (pool id, layout, format).
    buffers: HashMap<u32, (u32, BufferLayout, u32)>,
    /// Frame callbacks awaiting completion: (callback object id,
    /// refresh deadline). Completed on commit (existing path) or by
    /// the session loop's read timeout once the deadline passes —
    /// a client that requests a frame *before* committing (the
    /// usual vsync-throttle pattern) must not wait for its own
    /// commit to learn it may draw.
    callbacks: Vec<(u32, Instant)>,
    /// Next output-refresh boundary for frame-callback deadlines.
    next_frame_at: Instant,
    /// Objects created through `wl_registry.bind`, so we can tell the client
    /// which globals it bound.
    bound: Vec<(u32, String)>,
    /// `xdg_surface` objects, keyed by object id.
    xdg_surfaces: HashMap<u32, XdgSurfaceState>,
    /// `xdg_toplevel` role objects, keyed by object id.
    xdg_toplevels: HashMap<u32, ToplevelState>,
    /// `xdg_positioner` objects, keyed by object id. Stored (and validated) so
    /// a client that creates one can destroy it again, even though `get_popup`
    /// is not implemented.
    xdg_positioners: HashMap<u32, PositionerState>,
    /// `xdg_popup` role objects, keyed by object id.
    xdg_popups: HashMap<u32, PopupState>,
    /// The serial from the most recent `xdg_wm_base.pong`, for diagnostics and
    /// tests. Pongs are accepted whether or not we are tracking a ping.
    last_pong: Option<u32>,
    serial: u32,
    /// Seat state shared with the injection API and every other client. Held
    /// here so `get_pointer`/`get_keyboard` and surface teardown can register
    /// and unregister this client's objects.
    input: Arc<Mutex<InputState>>,
    /// Live popup ids, shared with `WaylandServer::dismiss_popup` on the
    /// compositor thread. Without it a dismissal could name an id the client
    /// already destroyed and someone else has since reused.
    popups: Arc<Mutex<HashSet<(u64, u32)>>>,
}

/// State that accumulates between `attach` and `commit`.
#[derive(Default, Clone)]
struct SurfaceState {
    /// The buffer set by the most recent `wl_surface.attach`. It stays current
    /// until another attach replaces it or a null attach detaches it.
    current_buffer: Option<u32>,
    buffer_scale: i32,
    transform: u32,
    offset: (i32, i32),
    /// `wl_surface.damage` rectangles awaiting commit, in surface-local pixels.
    damage: Region,
    /// `wl_surface.damage_buffer` rectangles awaiting commit, in buffer pixels.
    damage_buffer: Region,
    /// `wl_surface.set_opaque_region` content, copied from the `wl_region`.
    /// Stored (and therefore validated) even though this CPU compositor does
    /// not yet use it to skip blending.
    opaque_region: Option<Vec<Rect>>,
    /// `wl_surface.set_input_region` content. Input hit-testing lives in
    /// `input.rs`, which does not consult it yet.
    input_region: Option<Vec<Rect>>,
    /// The size of the buffer at the previous commit, so a size change can be
    /// treated as damaging the whole new buffer.
    committed_size: Option<(u32, u32)>,
}

/// The `xdg_surface` half of a window: the role base shared by all xdg roles.
#[derive(Default, Clone)]
struct XdgSurfaceState {
    /// The `wl_surface` this xdg_surface was created for.
    surface: u32,
    /// The wm_base that created it, so `xdg_wm_base.destroy` can refuse while
    /// children are alive (`defunct_surfaces`).
    wm_base: u32,
    /// The role object id (currently only `xdg_toplevel`).
    role: Option<u32>,
    /// `xdg_surface.set_window_geometry` value, in surface-local coordinates.
    window_geometry: Option<(i32, i32, i32, i32)>,
    /// The serial of the configure event that is still waiting for an
    /// `ack_configure`. `None` means no configure is outstanding, which is what
    /// makes "one configure per ack cycle" true.
    awaiting_ack: Option<u32>,
}

/// Window metadata a toplevel carries. Stored even when it has no visual
/// effect yet: a compositor's task list is built from exactly these fields.
#[derive(Default, Clone)]
struct ToplevelState {
    /// The `xdg_surface` this role object belongs to.
    xdg_surface: u32,
    parent: Option<u32>,
    title: String,
    app_id: String,
    min_size: (i32, i32),
    max_size: (i32, i32),
}

/// A positioner's rules. Kept for the day `get_popup` exists; the fields are
/// validated now so a malformed positioner is rejected at the request that
/// made it malformed rather than later.
#[derive(Default, Clone)]
struct PositionerState {
    size: (i32, i32),
    anchor_rect: (i32, i32, i32, i32),
    anchor: u32,
    gravity: u32,
    constraint_adjustment: u32,
    offset: (i32, i32),
}

/// An `xdg_popup` role: which xdg_surface it sits on, which xdg_surface is its
/// parent, and the geometry the positioner resolved to.
#[derive(Default, Clone)]
struct PopupState {
    xdg_surface: u32,
    parent: Option<u32>,
    /// Position in the parent surface's coordinate space, plus the size.
    geometry: (i32, i32, i32, i32),
}

/// The listening server.
pub struct WaylandServer {
    listener: UnixListener,
    path: PathBuf,
    /// Owns the socket file, removing it on drop.
    state: Arc<Mutex<CompositorState>>,
    /// Globals offered to clients.
    globals: Vec<Global>,
    client_counter: AtomicU64,
    /// Write side of each connected client, so a server-initiated event (a
    /// ping) can reach a thread that is blocked reading requests.
    writers: Arc<Mutex<HashMap<u64, Arc<Mutex<UnixStream>>>>>,
    /// Output geometry advertised through `wl_output`.
    output: OutputInfo,
    running: Arc<AtomicBool>,
    /// Signalled whenever a surface commits, so a presenter can block instead
    /// of polling. Polling loses frames: a client that commits and then
    /// destroys its surface inside one poll interval would never be drawn.
    wake: Arc<WakeHandle>,
    /// Seat state: capabilities, focus, pressed buttons/keys, and the client
    /// object ids an injected event must be addressed to.
    input: Arc<Mutex<InputState>>,
    /// Popups that are still alive, keyed by (client, popup object). Used by
    /// `dismiss_popup` to refuse an id that was already destroyed.
    popups: Arc<Mutex<HashSet<(u64, u32)>>>,
    /// Serialises whole injection calls.
    ///
    /// The seat serial counter already orders events, but messages are written
    /// after the seat lock is dropped so a stalled client cannot freeze the
    /// seat. This guard makes that safe: one call builds its events and writes
    /// them before the next call allocates a serial, so wire order matches the
    /// counter even if two threads inject at once.
    inject: Mutex<()>,
}

/// An eventfd used to wake a blocked presenter.
///
/// An eventfd is chosen over a pipe because it is a single descriptor with no
/// buffer to fill and no partial-read semantics: a read resets the counter.
pub struct WakeHandle {
    fd: RawFd,
}

impl WakeHandle {
    fn new() -> io::Result<Self> {
        // EFD_CLOEXEC so the descriptor does not leak into a child process.
        // SAFETY: eventfd with a zero initial count and valid flags.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { fd })
    }

    /// The raw descriptor, for `poll`.
    pub fn raw_fd(&self) -> RawFd {
        self.fd
    }

    /// Bump the counter. Never blocks: the counter saturates rather than
    /// filling, so a commit can always signal.
    pub fn signal(&self) {
        let one: u64 = 1;
        // SAFETY: writing 8 bytes to an eventfd is the documented way to
        // increment it. A failure here means the descriptor is gone, which only
        // happens during teardown.
        unsafe {
            libc::write(
                self.fd,
                (&one as *const u64) as *const libc::c_void,
                std::mem::size_of::<u64>(),
            );
        }
    }

    /// Consume the counter, blocking until a commit arrives.
    pub fn wait(&self) -> io::Result<()> {
        let mut buf = [0u8; 8];
        // SAFETY: reading 8 bytes from an eventfd resets the counter.
        let n = unsafe {
            libc::read(
                self.fd,
                buf.as_mut_ptr() as *mut libc::c_void,
                std::mem::size_of::<u64>(),
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for WakeHandle {
    fn drop(&mut self) {
        // SAFETY: closing a descriptor this type owns.
        unsafe { libc::close(self.fd) };
    }
}

/// The output this compositor advertises.
#[derive(Debug, Clone, Copy)]
pub struct OutputInfo {
    pub width: u32,
    pub height: u32,
    /// Refresh in millihertz, matching `wl_output.mode`.
    pub refresh_mhz: i32,
}

impl Default for OutputInfo {
    fn default() -> Self {
        Self {
            width: 1080,
            height: 2400,
            refresh_mhz: 60_000,
        }
    }
}

impl WaylandServer {
    /// Bind a listening socket at `path`.
    ///
    /// A stale socket file from a crashed run is removed first, because
    /// `bind` fails with `EADDRINUSE` on an existing path even when nothing is
    /// listening on it.
    pub fn bind(path: impl AsRef<Path>, output: OutputInfo) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if path.exists() {
            // Only remove it if nothing answers, so two servers cannot silently
            // fight over one path.
            match UnixStream::connect(&path) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        format!("{} already has a listener", path.display()),
                    ))
                }
                Err(_) => {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        let listener = UnixListener::bind(&path)?;
        // Non-blocking, so the accept loop can notice `shutdown()` and so the
        // `WouldBlock` arm below is reachable. A blocking `accept` parked the
        // thread indefinitely, which meant the compositor could not be stopped
        // by signal and left its socket bound after a restart attempt. Accepted
        // streams are left blocking, since client threads read synchronously.
        listener.set_nonblocking(true)?;

        let globals = vec![
            Global {
                name: 1,
                interface: WL_COMPOSITOR.to_string(),
                version: VERSION_COMPOSITOR,
            },
            Global {
                name: 2,
                interface: WL_SHM.to_string(),
                version: VERSION_SHM,
            },
            Global {
                name: 3,
                interface: WL_SEAT.to_string(),
                version: VERSION_SEAT,
            },
            Global {
                name: 4,
                interface: WL_OUTPUT.to_string(),
                version: VERSION_OUTPUT,
            },
            Global {
                name: 5,
                interface: XDG_WM_BASE.to_string(),
                version: VERSION_XDG_WM_BASE,
            },
        ];

        Ok(Self {
            listener,
            path,
            state: Arc::new(Mutex::new(CompositorState::default())),
            globals,
            client_counter: AtomicU64::new(1),
            writers: Arc::new(Mutex::new(HashMap::new())),
            output,
            running: Arc::new(AtomicBool::new(true)),
            wake: Arc::new(WakeHandle::new()?),
            input: Arc::new(Mutex::new(InputState::default())),
            popups: Arc::new(Mutex::new(HashSet::new())),
            inject: Mutex::new(()),
        })
    }

    /// The seat's current capability mask (`wl_seat.capability` bits).
    pub fn input_capabilities(&self) -> u32 {
        self.input
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .capabilities()
    }

    /// The socket path clients connect to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The compositor state, for a presenter running on another thread.
    pub fn state(&self) -> Arc<Mutex<CompositorState>> {
        Arc::clone(&self.state)
    }

    /// A handle that is signalled on every commit.
    ///
    /// A presenter should `poll` [`WakeHandle::raw_fd`] and call
    /// [`WakeHandle::wait`] when it becomes readable, rather than sleeping and
    /// re-checking: polling can miss a frame entirely.
    pub fn wake_handle(&self) -> Arc<WakeHandle> {
        Arc::clone(&self.wake)
    }

    /// The globals this server offers.
    pub fn globals(&self) -> &[Global] {
        &self.globals
    }

    /// Accept one connection and service it on a new thread.
    ///
    /// Returns the assigned client id, or `None` when the server has been shut
    /// down.
    pub fn accept_one(&self) -> io::Result<Option<u64>> {
        if !self.running.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let (stream, _addr) = self.listener.accept()?;
        let id = self.client_counter.fetch_add(1, Ordering::SeqCst);
        eprintln!("[wayland] client {id} connected");
        // A second descriptor for the same socket: the client thread reads from
        // `stream`, while `WaylandServer::ping` writes through `write`. Reads
        // and writes on one socket are independent, and the mutex only orders
        // writers against each other.
        let write = Arc::new(Mutex::new(stream.try_clone()?));
        self.writers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, Arc::clone(&write));
        let state = Arc::clone(&self.state);
        let globals = self.globals.clone();
        let output = self.output;
        let running = Arc::clone(&self.running);
        let wake = Arc::clone(&self.wake);
        let writers = Arc::clone(&self.writers);
        let input = Arc::clone(&self.input);
        let popups = Arc::clone(&self.popups);
        std::thread::spawn(move || {
            let mut client = Client {
                id,
                stream,
                write,
                objects: HashMap::new(),
                surfaces: HashMap::new(),
                regions: HashMap::new(),
                pools: HashMap::new(),
                buffers: HashMap::new(),
                callbacks: Vec::new(),
                next_frame_at: Instant::now(),
                bound: Vec::new(),
                xdg_surfaces: HashMap::new(),
                xdg_toplevels: HashMap::new(),
                xdg_positioners: HashMap::new(),
                xdg_popups: HashMap::new(),
                last_pong: None,
                serial: 0,
                input: Arc::clone(&input),
                popups: Arc::clone(&popups),
            };
            client.objects.insert(1, ObjectKind::Display);
            // A protocol error or a dropped connection ends the client; either
            // way the loop stops and the state is cleaned up.
            let result = client.run(&state, &globals, output, &running, &wake);
            eprintln!("[wayland] client {id} ended: {result:?}");
            writers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            // The pointer/keyboard objects this client owned are gone with the
            // connection; focus must not keep pointing at it.
            input
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove_client(id);
            // So are its popups: a dismissal must not find a stale id.
            popups
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|(owner, _)| *owner != id);
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            let keys: Vec<SurfaceKey> = st
                .frames()
                .iter()
                .filter(|f| f.key.client == id)
                .map(|f| f.key)
                .collect();
            for k in keys {
                st.destroy(k);
            }
        });
        Ok(Some(id))
    }

    /// Send `xdg_wm_base.ping` to a connected client.
    ///
    /// `client_id` is the value [`accept_one`](Self::accept_one) returned; the
    /// first connection to a fresh server is id 1. `wm_base` is the object id
    /// that client bound `xdg_wm_base` to. The client answers with
    /// `xdg_wm_base.pong`, which the server accepts.
    ///
    /// A missing client is a reported error rather than a silent success: a
    /// compositor that believes it pinged a client it never reached would draw
    /// the wrong conclusion about responsiveness.
    pub fn ping(&self, client_id: u64, wm_base: u32, serial: u32) -> io::Result<()> {
        let writer = self
            .writers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&client_id)
            .cloned()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("no client with id {client_id}"),
                )
            })?;
        let mut enc = xdg_wm_base_ping_event(wm_base, serial);
        let msg = enc
            .finish()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
        let mut stream = writer.lock().unwrap_or_else(|e| e.into_inner());
        stream.write_all(&msg.bytes)?;
        stream.flush()
    }

    /// Stop accepting new clients.
    pub fn shutdown(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    /// Run the accept loop until [`shutdown`](Self::shutdown) is called.
    ///
    /// Each connection is serviced on its own thread, so a client that stalls
    /// cannot block the others.
    pub fn run(&self) -> io::Result<()> {
        while self.running.load(Ordering::SeqCst) {
            match self.accept_one() {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Feed one pointer event into the seat.
    ///
    /// This is the single entry point the compositor's input loop uses; there
    /// is no second path for tests. `Enter` moves focus (sending `leave` for the
    /// old surface first), `Motion`/`Button`/`Axis` go to the focused surface,
    /// and `Leave` clears it. An `Enter` naming a surface with no committed
    /// frame is ignored: an unmapped surface is not under the pointer.
    ///
    /// Events are only addressed to a live `wl_pointer`; a client that never
    /// created one still has its focus recorded, and receives `enter` when it
    /// does. A write failure shuts down that one client and is returned, so the
    /// caller can log it without taking the compositor down.
    pub fn inject_pointer(&self, event: PointerInput) -> io::Result<()> {
        // Hold the call-level guard across both building and delivery, so a
        // concurrent injection cannot put a later serial on the wire first.
        let _inject = self.inject.lock().unwrap_or_else(|e| e.into_inner());
        // The compositor state lock is taken and released before the seat lock,
        // never nested inside it: surface teardown takes them in the opposite
        // order, and holding both ways would deadlock.
        if let PointerInput::Enter { target, .. } = event {
            let mapped = self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .frame(target)
                .is_some();
            if !mapped {
                return Ok(());
            }
        }

        let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
        // A device that has been reported absent must not produce events.
        if !input.has_device(Device::Pointer) {
            return Ok(());
        }
        let mut pending: Vec<(u64, wire::Encoder)> = Vec::new();
        match event {
            PointerInput::Enter { target, x, y } => {
                input.pointer_pos = (x, y);
                if input.pointer_focus == Some(target) {
                    // Re-entering the focused surface is a motion, not a second
                    // enter: duplicate enters are not meaningful to a client.
                    if let Some(pointer) = input.client(target.client).pointer {
                        let time = now_ms();
                        pending.push((target.client, pointer_motion_event(pointer, time, x, y)));
                        pending.push((target.client, pointer_frame_event(pointer)));
                    }
                } else {
                    if let Some(old) = input.pointer_focus {
                        if let Some(pointer) = input.client(old.client).pointer {
                            let serial = input.next_serial();
                            pending.push((
                                old.client,
                                pointer_leave_event(pointer, serial, old.object),
                            ));
                            pending.push((old.client, pointer_frame_event(pointer)));
                        }
                    }
                    if let Some(old) = input.keyboard_focus {
                        if let Some(keyboard) = input.client(old.client).keyboard {
                            let serial = input.next_serial();
                            pending.push((
                                old.client,
                                keyboard_leave_event(keyboard, serial, old.object),
                            ));
                        }
                    }
                    input.pointer_focus = Some(target);
                    // Focus follows the pointer until a shell exists that can
                    // move keyboard focus independently.
                    input.keyboard_focus = Some(target);
                    if let Some(pointer) = input.client(target.client).pointer {
                        let serial = input.next_serial();
                        pending.push((
                            target.client,
                            pointer_enter_event(pointer, serial, target.object, x, y),
                        ));
                        pending.push((target.client, pointer_frame_event(pointer)));
                    }
                    if let Some(keyboard) = input.client(target.client).keyboard {
                        let keys = input.pressed_keycodes_on_wire();
                        let serial = input.next_serial();
                        let modifiers = input.modifiers;
                        let modifiers_serial = input.next_serial();
                        pending.push((
                            target.client,
                            keyboard_enter_event(keyboard, serial, target.object, &keys),
                        ));
                        pending.push((
                            target.client,
                            keyboard_modifiers_event(
                                keyboard,
                                modifiers_serial,
                                modifiers.depressed,
                                modifiers.latched,
                                modifiers.locked,
                                modifiers.group,
                            ),
                        ));
                    }
                }
            }
            PointerInput::Motion { x, y } => {
                input.pointer_pos = (x, y);
                if let Some(focus) = input.pointer_focus {
                    if let Some(pointer) = input.client(focus.client).pointer {
                        let time = now_ms();
                        pending.push((focus.client, pointer_motion_event(pointer, time, x, y)));
                        pending.push((focus.client, pointer_frame_event(pointer)));
                    }
                }
            }
            PointerInput::Leave => {
                if let Some(old) = input.pointer_focus.take() {
                    if let Some(pointer) = input.client(old.client).pointer {
                        let serial = input.next_serial();
                        pending
                            .push((old.client, pointer_leave_event(pointer, serial, old.object)));
                        pending.push((old.client, pointer_frame_event(pointer)));
                    }
                }
                if let Some(old) = input.keyboard_focus.take() {
                    if let Some(keyboard) = input.client(old.client).keyboard {
                        let serial = input.next_serial();
                        pending.push((
                            old.client,
                            keyboard_leave_event(keyboard, serial, old.object),
                        ));
                    }
                }
            }
            PointerInput::Button { button, pressed } => {
                // The state changes even with no focus, so the next enter can
                // report the button that is still held.
                if input.set_button(button, pressed) {
                    if let Some(focus) = input.pointer_focus {
                        if let Some(pointer) = input.client(focus.client).pointer {
                            let serial = input.next_serial();
                            let state = if pressed {
                                pointer_button_state::PRESSED
                            } else {
                                pointer_button_state::RELEASED
                            };
                            pending.push((
                                focus.client,
                                pointer_button_event(pointer, serial, now_ms(), button, state),
                            ));
                            pending.push((focus.client, pointer_frame_event(pointer)));
                        }
                    }
                }
            }
            PointerInput::Axis {
                axis,
                value,
                discrete,
            } => {
                if let Some(focus) = input.pointer_focus {
                    if let Some(pointer) = input.client(focus.client).pointer {
                        let time = now_ms();
                        pending.push((
                            focus.client,
                            pointer_axis_source_event(pointer, pointer_axis_source::WHEEL),
                        ));
                        if discrete != 0 {
                            pending.push((
                                focus.client,
                                pointer_axis_discrete_event(pointer, axis, discrete),
                            ));
                        }
                        pending
                            .push((focus.client, pointer_axis_event(pointer, time, axis, value)));
                        pending.push((focus.client, pointer_frame_event(pointer)));
                    }
                }
            }
        }
        drop(input);
        self.deliver(pending)
    }

    /// Feed one keyboard event into the seat.
    ///
    /// A key transition is only sent to the focused client's `wl_keyboard`; a
    /// modifier change is seat-wide and goes to every keyboard object, which is
    /// what lets an unfocused client keep its indicator state right. The
    /// keycode is the Linux input code (`KEY_A` = 30); the wire value is that
    /// code minus 8.
    pub fn inject_key(&self, event: KeyInput) -> io::Result<()> {
        let _inject = self.inject.lock().unwrap_or_else(|e| e.into_inner());
        let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
        if !input.has_device(Device::Keyboard) {
            return Ok(());
        }
        let mut pending: Vec<(u64, wire::Encoder)> = Vec::new();
        match event {
            KeyInput::Key { keycode, pressed } => {
                if input.set_key(keycode, pressed) {
                    if let Some(focus) = input.keyboard_focus {
                        if let Some(keyboard) = input.client(focus.client).keyboard {
                            let serial = input.next_serial();
                            let wire_key = keycode.saturating_sub(8);
                            let state = if pressed {
                                keyboard_key_state::PRESSED
                            } else {
                                keyboard_key_state::RELEASED
                            };
                            pending.push((
                                focus.client,
                                keyboard_key_event(keyboard, serial, now_ms(), wire_key, state),
                            ));
                        }
                    }
                }
            }
            KeyInput::Modifiers(modifiers) => {
                if input.modifiers != modifiers {
                    input.modifiers = modifiers;
                    let targets = input.keyboards();
                    for (client, keyboard) in targets {
                        let serial = input.next_serial();
                        pending.push((
                            client,
                            keyboard_modifiers_event(
                                keyboard,
                                serial,
                                modifiers.depressed,
                                modifiers.latched,
                                modifiers.locked,
                                modifiers.group,
                            ),
                        ));
                    }
                }
            }
        }
        drop(input);
        self.deliver(pending)
    }

    /// Feed one touch event into the seat.
    ///
    /// Touch is the primary input path on a phone, so it goes through the same
    /// injection contract as the pointer and keyboard: `services/inputd` calls
    /// this, and no code in this crate opens `/dev/input`.
    ///
    /// Semantics:
    ///
    /// - `Down` names a mapped surface and starts an **implicit grab** for its
    ///   touch id. `Motion`/`Up` for that id go to the same surface even when
    ///   the coordinate leaves it, which is the `wl_touch` contract.
    /// - `Motion`/`Up` for an id that is not down, and a duplicate `Down`, are
    ///   no-ops. An unknown id is never delivered to another client's surface.
    /// - `down`/`up` carry a fresh seat serial; `motion` carries none, as the
    ///   protocol defines. All carry the same monotonic millisecond clock the
    ///   pointer path uses.
    /// - Events are addressed only to a live `wl_touch` (`ObjectKind::Touch`).
    ///   A client that destroys its object, its surface or its seat mid-grab
    ///   has the grab dropped, so nothing is written to a dead id.
    /// - `Frame` closes the sample: one `wl_touch.frame` per client that
    ///   received a touch event since the previous frame. `Cancel` sends one
    ///   `wl_touch.cancel` per client with an active grab and releases them all
    ///   without a frame.
    pub fn inject_touch(&self, event: TouchInput) -> io::Result<()> {
        let _inject = self.inject.lock().unwrap_or_else(|e| e.into_inner());
        // Same lock order as pointer `Enter`: compositor state first, then the
        // seat, never nested. An unmapped surface is not under the finger.
        if let TouchInput::Down { target, .. } = event {
            let mapped = self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .frame(target)
                .is_some();
            if !mapped {
                return Ok(());
            }
        }

        let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
        if !input.has_device(Device::Touch) {
            return Ok(());
        }
        let mut pending: Vec<(u64, wire::Encoder)> = Vec::new();
        match event {
            TouchInput::Down { target, id, x, y } => {
                // `begin_touch` also refuses an id that is down or a client
                // with no live wl_touch; either way there is nothing to send.
                if input.begin_touch(id, target) {
                    if let Some(touch) = input.client(target.client).touch {
                        let serial = input.next_serial();
                        pending.push((
                            target.client,
                            touch_down_event(touch, serial, now_ms(), target.object, id, x, y),
                        ));
                        input.mark_touch_frame(target.client);
                    }
                }
            }
            TouchInput::Motion { id, x, y } => {
                if let Some(target) = input.touch_target(id) {
                    if let Some(touch) = input.client(target.client).touch {
                        pending
                            .push((target.client, touch_motion_event(touch, now_ms(), id, x, y)));
                        input.mark_touch_frame(target.client);
                    }
                }
            }
            TouchInput::Up { id } => {
                if let Some(target) = input.end_touch(id) {
                    if let Some(touch) = input.client(target.client).touch {
                        let serial = input.next_serial();
                        pending.push((target.client, touch_up_event(touch, serial, now_ms(), id)));
                        input.mark_touch_frame(target.client);
                    }
                }
            }
            TouchInput::Frame => {
                for client in input.take_touch_frame_clients() {
                    if let Some(touch) = input.client(client).touch {
                        pending.push((client, touch_frame_event(touch)));
                    }
                }
            }
            TouchInput::Cancel => {
                let clients = input.cancel_touches();
                for client in clients {
                    if let Some(touch) = input.client(client).touch {
                        pending.push((client, touch_cancel_event(touch)));
                    }
                }
            }
        }
        drop(input);
        self.deliver(pending)
    }

    /// Add or remove a seat device and re-broadcast `wl_seat.capabilities`.
    ///
    /// Removing a device sends `leave` to the focused surface *before* the
    /// capability event: a client may destroy the pointer/keyboard object as
    /// soon as it sees the capability disappear, and no event may follow that.
    pub fn set_device_present(&self, device: Device, present: bool) -> io::Result<()> {
        let _inject = self.inject.lock().unwrap_or_else(|e| e.into_inner());
        let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
        if !input.set_present(device, present) {
            return Ok(());
        }
        let capabilities = input.capabilities();
        let mut pending: Vec<(u64, wire::Encoder)> = Vec::new();

        if !present {
            if device == Device::Pointer {
                if let Some(old) = input.pointer_focus.take() {
                    if let Some(pointer) = input.client(old.client).pointer {
                        let serial = input.next_serial();
                        pending
                            .push((old.client, pointer_leave_event(pointer, serial, old.object)));
                        pending.push((old.client, pointer_frame_event(pointer)));
                    }
                }
            }
            if device == Device::Keyboard {
                if let Some(old) = input.keyboard_focus.take() {
                    if let Some(keyboard) = input.client(old.client).keyboard {
                        let serial = input.next_serial();
                        pending.push((
                            old.client,
                            keyboard_leave_event(keyboard, serial, old.object),
                        ));
                    }
                }
            }
            if device == Device::Touch {
                // Active contacts cannot continue on a device that is gone.
                // Cancel them before `retire` forgets the touch objects.
                for client in input.cancel_touches() {
                    if let Some(touch) = input.client(client).touch {
                        pending.push((client, touch_cancel_event(touch)));
                    }
                }
            }
            // Events must stop even if the client has not released yet, and a
            // later get_pointer/get_keyboard must be able to arm a new object.
            input.retire(device);
        }

        for (client, seat) in input.seats() {
            pending.push((client, seat_capabilities_event(seat, capabilities)));
        }
        drop(input);
        self.deliver(pending)
    }

    /// Dismiss a popup by sending `xdg_popup.popup_done`.
    ///
    /// `client_id` and `popup` are the pair returned by the compositor's own
    /// registry view; the call is refused if that popup is no longer alive, so a
    /// dismissal racing a client destroy cannot name a reused object id. The
    /// popup object and its surface stay alive until the client destroys them,
    /// as the protocol requires.
    pub fn dismiss_popup(&self, client_id: u64, popup: u32) -> io::Result<()> {
        let _inject = self.inject.lock().unwrap_or_else(|e| e.into_inner());
        let removed = self
            .popups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(client_id, popup));
        if !removed {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("client {client_id} has no live popup {popup}"),
            ));
        }
        let mut encoder = xdg_popup_popup_done_event(popup);
        let message = encoder.finish().map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("could not serialise popup_done: {e}"),
            )
        })?;
        self.write_batch(client_id, &[message])
    }

    /// Group messages by client and write each group, in order.
    ///
    /// A failure closes only the client whose socket failed: the compositor
    /// keeps serving everyone else. The failing client's reader is shut down, so
    /// its session thread exits instead of staying blocked on a broken socket.
    fn deliver(&self, pending: Vec<(u64, wire::Encoder)>) -> io::Result<()> {
        let mut batches: Vec<(u64, Vec<EncodedMessage>)> = Vec::new();
        for (client, mut encoder) in pending {
            let message = encoder.finish().map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("could not serialise an input event: {e}"),
                )
            })?;
            match batches.iter_mut().find(|(id, _)| *id == client) {
                Some((_, messages)) => messages.push(message),
                None => batches.push((client, vec![message])),
            }
        }

        let mut first_error = None;
        for (client, messages) in batches {
            if let Err(e) = self.write_batch(client, &messages) {
                self.drop_client(client);
                if first_error.is_none() {
                    first_error = Some(e);
                }
            }
        }
        match first_error {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Write one client's messages under its writer lock, so they cannot
    /// interleave with an event the client thread is writing.
    fn write_batch(&self, client: u64, messages: &[EncodedMessage]) -> io::Result<()> {
        let writer = self
            .writers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&client)
            .cloned();
        // A client that disconnected between focus and delivery is not an
        // error: there is simply nobody to tell.
        let Some(writer) = writer else {
            return Ok(());
        };
        let mut stream = writer.lock().unwrap_or_else(|e| e.into_inner());
        let mut result = Ok(());
        for message in messages {
            if let Err(e) = stream.write_all(&message.bytes) {
                result = Err(e);
                break;
            }
        }
        if result.is_ok() {
            if let Err(e) = stream.flush() {
                result = Err(e);
            }
        }
        if result.is_err() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        result
    }

    fn drop_client(&self, client: u64) {
        let writer = self
            .writers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&client)
            .cloned();
        if let Some(writer) = writer {
            let stream = writer.lock().unwrap_or_else(|e| e.into_inner());
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

/// Milliseconds on a clock that never goes backwards, for the `time` argument
/// of `wl_pointer`/`wl_keyboard` events.
fn now_ms() -> u32 {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let epoch = EPOCH.get_or_init(std::time::Instant::now);
    epoch.elapsed().as_millis() as u32
}

/// Resolve an `xdg_positioner` to a popup rectangle in the parent's
/// surface-local coordinates.
///
/// This is the protocol's simple anchoring rule, without
/// `constraint_adjustment`: the anchor picks a point on the anchor rectangle
/// (or its centre), gravity picks which edge of the popup sits on that point
/// (or centres it), and the offset is added last. A popup near the screen edge
/// is therefore not flipped back on screen yet; that is the one part of
/// positioner semantics this server does not implement (ADR-0030).
fn place_popup(p: &PositionerState) -> (i32, i32, i32, i32) {
    // `xdg_positioner.anchor` bits: top 1, bottom 2, left 4, right 8.
    let (ax, ay, aw, ah) = p.anchor_rect;
    let anchor_x = if p.anchor & 4 != 0 {
        ax
    } else if p.anchor & 8 != 0 {
        ax.saturating_add(aw)
    } else {
        ax.saturating_add(aw / 2)
    };
    let anchor_y = if p.anchor & 1 != 0 {
        ay
    } else if p.anchor & 2 != 0 {
        ay.saturating_add(ah)
    } else {
        ay.saturating_add(ah / 2)
    };
    let (width, height) = p.size;
    let x = if p.gravity & 4 != 0 {
        anchor_x
    } else if p.gravity & 8 != 0 {
        anchor_x.saturating_sub(width)
    } else {
        anchor_x.saturating_sub(width / 2)
    };
    let y = if p.gravity & 1 != 0 {
        anchor_y
    } else if p.gravity & 2 != 0 {
        anchor_y.saturating_sub(height)
    } else {
        anchor_y.saturating_sub(height / 2)
    };
    (
        x.saturating_add(p.offset.0),
        y.saturating_add(p.offset.1),
        width,
        height,
    )
}

impl Drop for WaylandServer {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Frame-callback timestamp: monotonic milliseconds since process
/// start, truncated to the protocol's u32 (clients compute deltas
/// modulo 2^32). Instant-based so wall-clock jumps cannot corrupt
/// frame timing.
fn monotonic_ms() -> u32 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u32
}

/// Refresh period for frame-callback deadlines (0/unset = 60 Hz).
fn frame_period(refresh_mhz: i32) -> Duration {
    let hz = ((refresh_mhz.max(0) + 500) / 1000).max(1) as u64;
    Duration::from_micros(1_000_000 / hz)
}

impl Client {
    /// Complete frame callbacks whose refresh deadline has passed,
    /// without requiring a commit from the client. The commit path
    /// drains all pending callbacks; this timer path covers clients
    /// that request a frame before committing (vsync throttling).
    fn emit_due_frame_callbacks(&mut self) -> Result<(), ProtocolError> {
        let now = Instant::now();
        let mut due: Vec<u32> = Vec::new();
        let mut i = 0;
        while i < self.callbacks.len() {
            if self.callbacks[i].1 <= now {
                due.push(self.callbacks[i].0);
                self.callbacks.remove(i);
            } else {
                i += 1;
            }
        }
        for cb in due {
            self.emit(callback_done_event(cb, monotonic_ms()))?;
            self.emit(delete_id_event(1, cb))?;
            self.objects.remove(&cb);
        }
        Ok(())
    }

    /// Build the error for a failed write.
    fn transport_err(&self, e: io::Error) -> ProtocolError {
        ProtocolError {
            object: 1,
            code: display_error::IMPLEMENTATION,
            message: format!("transport failure: {e}"),
        }
    }

    fn err(&self, object: u32, code: u32, msg: &str) -> ProtocolError {
        ProtocolError {
            object,
            code,
            message: msg.to_string(),
        }
    }

    /// Send one event, attaching any descriptors with SCM_RIGHTS.
    ///
    /// A transport failure is reported as a `ProtocolError` with code
    /// `IMPLEMENTATION`: it ends the session but is our fault, not the client's.
    fn send(&mut self, mut msg: EncodedMessage) -> Result<(), ProtocolError> {
        let mut stream = self.write.lock().unwrap_or_else(|e| e.into_inner());
        if msg.fds.is_empty() {
            stream
                .write_all(&msg.bytes)
                .map_err(|e| self.transport_err(e))?;
            stream.flush().map_err(|e| self.transport_err(e))?;
            return Ok(());
        }
        // An fd can only travel with at least one byte of payload. Every
        // Wayland message has an 8-byte header, so that is satisfied already.
        let fds = std::mem::take(&mut msg.fds);
        let result = send_with_fds(&stream, &msg.bytes, &fds);
        // Close our copies whether or not the transfer succeeded. On failure
        // the peer never received them, so skipping this would leak one fd per
        // failed send — the FdGuard discipline applies to every fd we hand over,
        // not only to fds we receive.
        for fd in fds {
            unsafe { libc::close(fd) };
        }
        result.map_err(|e| self.transport_err(e))?;
        Ok(())
    }

    /// Send a built encoder.
    fn emit(&mut self, mut enc: wire::Encoder) -> Result<(), ProtocolError> {
        let msg = enc.finish().map_err(|e| ProtocolError {
            object: 1,
            code: display_error::IMPLEMENTATION,
            message: format!("could not serialise an event: {e}"),
        })?;
        self.send(msg)
    }

    fn run(
        &mut self,
        state: &Arc<Mutex<CompositorState>>,
        globals: &[Global],
        output: OutputInfo,
        running: &AtomicBool,
        wake: &WakeHandle,
    ) -> io::Result<()> {
        let mut buf = vec![0u8; 64 * 1024];
        // Bytes read but not yet consumed by a complete message.
        let mut pending: Vec<u8> = Vec::new();
        // Descriptors received with the current read.
        let mut pending_fds = FdGuard::new();

        // The protocol requires `wl_display.error` to be sent before the
        // connection closes, so protocol violations are collected here and
        // reported after the loop rather than returned straight away.
        let mut protocol_error: Option<ProtocolError> = None;

        'session: while running.load(Ordering::SeqCst) {
            // Wake at the earliest frame-callback deadline so due
            // callbacks complete even without further requests.
            let timeout = self.callbacks.iter().map(|(_, d)| *d).min().map(|d| {
                let now = Instant::now();
                if d > now {
                    d - now
                } else {
                    Duration::from_millis(1)
                }
            });
            let _ = self.stream.set_read_timeout(timeout);
            let mut fds = Vec::new();
            let n = match recv_with_fds(&self.stream, &mut buf, &mut fds) {
                Ok(0) => break, // clean disconnect
                Ok(n) => n,
                Err(e)
                    if e.kind() == io::ErrorKind::Interrupted
                        || e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut =>
                {
                    if let Err(pe) = self.emit_due_frame_callbacks() {
                        protocol_error = Some(pe);
                        break 'session;
                    }
                    continue;
                }
                Err(e) => return Err(e),
            };
            pending.extend_from_slice(&buf[..n]);
            pending_fds.push_all(fds);

            // Consume every complete message currently buffered.
            loop {
                if pending.len() < wire::HEADER_SIZE {
                    break;
                }
                let size = match wire::declared_size(&pending) {
                    Ok(s) => s,
                    Err(e) => {
                        protocol_error = Some(ProtocolError {
                            object: 1,
                            code: display_error::INVALID_METHOD,
                            message: format!("unframeable message: {e}"),
                        });
                        break 'session;
                    }
                };
                if pending.len() < size {
                    break;
                }
                let message: Vec<u8> = pending.drain(..size).collect();
                let (object, opcode, body) = match wire::decode_message(&message) {
                    Ok(v) => v,
                    Err(e) => {
                        protocol_error = Some(ProtocolError {
                            object: 1,
                            code: display_error::INVALID_METHOD,
                            message: format!("undecodable header: {e}"),
                        });
                        break 'session;
                    }
                };

                // A request on an unknown object or with an unknown opcode has
                // no signature, so it is reported before any descriptor
                // accounting happens.
                let signature = match self.signature(object, opcode) {
                    Ok(s) => s,
                    Err(e) => {
                        protocol_error = Some(e);
                        break 'session;
                    }
                };

                // Descriptors are consumed per message; any the message did not
                // use stay buffered for the next one.
                let fd_count = signature.chars().filter(|c| *c == 'h').count();
                if pending_fds.len() < fd_count {
                    protocol_error = Some(ProtocolError {
                        object,
                        code: display_error::INVALID_METHOD,
                        message: "message expects more descriptors than were received".into(),
                    });
                    break 'session;
                }
                let msg_fds: Vec<RawFd> = pending_fds.take(fd_count);
                let args = match wire::decode_body(signature, body, &msg_fds) {
                    Ok(a) => a,
                    Err(e) => {
                        for fd in &msg_fds {
                            unsafe { libc::close(*fd) };
                        }
                        protocol_error = Some(ProtocolError {
                            object,
                            code: display_error::INVALID_METHOD,
                            message: format!("malformed arguments for {signature}: {e}"),
                        });
                        break 'session;
                    }
                };

                // A commit is the only request a presenter needs to hear about.
                let wake_pending = matches!(self.objects.get(&object), Some(ObjectKind::Surface))
                    && opcode == surface_req::COMMIT;

                let req = Request {
                    object,
                    opcode,
                    args,
                    fds: msg_fds,
                };
                if let Err(e) = self.dispatch(req, state, globals, output) {
                    protocol_error = Some(e);
                    break 'session;
                }
                // A commit may have been recorded; wake the presenter.
                if wake_pending {
                    wake.signal();
                }
            }

            // Deadlines may have passed while processing the batch
            // above; complete those callbacks before blocking again.
            if let Err(e) = self.emit_due_frame_callbacks() {
                protocol_error = Some(e);
                break 'session;
            }

            // Descriptors without a corresponding complete message cannot be
            // matched to one, so they are closed rather than held indefinitely.
            if pending.is_empty() && !pending_fds.is_empty() {
                pending_fds.close_all();
            }
        }

        // Report the violation to the client before the socket closes. A failed
        // write here means the client is already gone, which is not an error.
        if let Some(e) = protocol_error {
            let enc = display_error_event(1, e.object, e.code, &e.message);
            let _ = self.emit(enc);
            return Err(io::Error::new(io::ErrorKind::InvalidData, e.to_string()));
        }

        // Whatever is left is closed by the guard when it drops.
        Ok(())
    }

    /// The argument signature for a request, or an error for an unknown one.
    fn signature(&self, object: u32, opcode: u16) -> Result<&'static str, ProtocolError> {
        let kind = self.objects.get(&object).ok_or_else(|| {
            self.err(
                object,
                display_error::INVALID_OBJECT,
                "request on an object the server does not know",
            )
        })?;
        request_signature(kind, opcode).ok_or_else(|| {
            self.err(
                object,
                display_error::INVALID_METHOD,
                &format!("unknown opcode {opcode} for this object"),
            )
        })
    }

    fn dispatch(
        &mut self,
        req: Request,
        state: &Arc<Mutex<CompositorState>>,
        globals: &[Global],
        output: OutputInfo,
    ) -> Result<(), ProtocolError> {
        let kind = match self.objects.get(&req.object) {
            Some(k) => k.clone(),
            None => {
                for fd in &req.fds {
                    unsafe { libc::close(*fd) };
                }
                return Err(self.err(
                    req.object,
                    display_error::INVALID_OBJECT,
                    "request on an unknown object",
                ));
            }
        };

        // Descriptors that this request did not adopt must be closed.
        let mut adopted = false;
        let result = match (kind, req.opcode) {
            (ObjectKind::Display, display_req::SYNC) => {
                let cb = req.args[0].as_u32().unwrap();
                self.objects.insert(cb, ObjectKind::Callback);
                self.emit(callback_done_event(cb, self.serial))?;
                self.serial = self.serial.wrapping_add(1);
                self.emit(delete_id_event(req.object, cb))?;
                self.objects.remove(&cb);
                Ok(())
            }
            (ObjectKind::Display, display_req::GET_REGISTRY) => {
                let registry = req.args[0].as_u32().unwrap();
                self.objects.insert(registry, ObjectKind::Registry);
                for g in globals {
                    self.emit(global_event(registry, g))?;
                }
                Ok(())
            }
            (ObjectKind::Registry, registry_req::BIND) => {
                let name = req.args[0].as_u32().unwrap();
                let iface = req.args[1].as_str().unwrap().to_string();
                let version = req.args[2].as_u32().unwrap();
                let new_id = req.args[3].as_u32().unwrap();
                self.bind_global(name, &iface, version, new_id, output)
            }
            (ObjectKind::Registry, registry_req::DESTROY) => {
                self.objects.remove(&req.object);
                Ok(())
            }
            (ObjectKind::Compositor, compositor_req::CREATE_SURFACE) => {
                let id = req.args[0].as_u32().unwrap();
                self.objects.insert(id, ObjectKind::Surface);
                self.surfaces.insert(id, SurfaceState::default());
                // Tell the client which output it is on and what scale to use,
                // which real clients wait for before attaching a buffer.
                // Only when an output is actually bound: enter(0) would
                // name a nonexistent object, and clients that bind the
                // output after creating surfaces get their enter then
                // (see the wl_output bind path).
                let output_id = self.output_object_id();
                if output_id != 0 {
                    self.emit(surface_enter_event(id, output_id))?;
                }
                Ok(())
            }
            (ObjectKind::Compositor, compositor_req::CREATE_REGION) => {
                let id = req.args[0].as_u32().unwrap();
                if id == 0 || self.objects.contains_key(&id) {
                    return Err(self.err(
                        req.object,
                        display_error::INVALID_OBJECT,
                        &format!("create_region: invalid or already-used new_id {id}"),
                    ));
                }
                self.objects.insert(id, ObjectKind::Region);
                self.regions.insert(id, Region::new());
                Ok(())
            }
            (ObjectKind::Surface, surface_req::DESTROY) => {
                let key = SurfaceKey {
                    client: self.id,
                    object: req.object,
                };
                state.lock().unwrap_or_else(|e| e.into_inner()).destroy(key);
                // A destroyed surface cannot be focused. Nothing is sent: the
                // object no longer exists, and a `leave` naming it would be a
                // protocol violation.
                self.clear_focus_for_surface(req.object);
                // An xdg surface belongs to exactly one wl_surface. Leaving it
                // behind would keep ids alive that name a destroyed surface, so
                // the whole role chain goes with it.
                self.destroy_xdg_for_surface(req.object);
                self.surfaces.remove(&req.object);
                self.objects.remove(&req.object);
                Ok(())
            }
            (ObjectKind::Surface, surface_req::ATTACH) => {
                let buffer = req.args[0].as_u32().unwrap();
                let x = req.args[1].as_i32().unwrap();
                let y = req.args[2].as_i32().unwrap();
                let s = self.surfaces.entry(req.object).or_default();
                // A zero buffer id means detach.
                s.current_buffer = if buffer == 0 { None } else { Some(buffer) };
                s.offset = (x, y);
                Ok(())
            }
            (ObjectKind::Surface, surface_req::DAMAGE) => {
                // `wl_surface.damage` is surface-local. A non-positive width or
                // height is ignored, as the protocol specifies; negative
                // coordinates are legal and are clipped by the compositor.
                let (x, y, w, h) = rect_args(&req);
                if w > 0 && h > 0 {
                    self.surfaces
                        .entry(req.object)
                        .or_default()
                        .damage
                        .add(Rect::new(x, y, w as u32, h as u32));
                }
                Ok(())
            }
            (ObjectKind::Surface, surface_req::FRAME) => {
                let cb = req.args[0].as_u32().unwrap();
                self.objects.insert(cb, ObjectKind::Callback);
                // Deadline at the next output-refresh boundary after
                // the request. The session loop completes due
                // callbacks on its read timeout even if this client
                // has not committed yet (vsync-throttle pattern):
                // tying completion to commit alone deadlocks such
                // clients (measured: Waydroid hwcomposer never
                // commits a first frame through this server).
                let period = frame_period(output.refresh_mhz);
                let now = Instant::now();
                if now >= self.next_frame_at {
                    self.next_frame_at = now + period;
                }
                let deadline = self.next_frame_at;
                self.next_frame_at += period;
                self.callbacks.push((cb, deadline));
                Ok(())
            }
            (ObjectKind::Surface, surface_req::SET_OPAQUE_REGION)
            | (ObjectKind::Surface, surface_req::SET_INPUT_REGION) => {
                // A region argument is a `wl_region` object id, or 0 to clear
                // it. The region is copied: destroying the wl_region afterwards
                // must not change a surface that already used it.
                let region_id = req.args[0].as_u32().unwrap();
                let rects = if region_id == 0 {
                    None
                } else {
                    match self.regions.get(&region_id) {
                        Some(r) => Some(r.rects().to_vec()),
                        None => {
                            return Err(self.err(
                                req.object,
                                display_error::INVALID_OBJECT,
                                &format!(
                                    "set_opaque_region/set_input_region: object {region_id} \
                                     is not a live wl_region"
                                ),
                            ))
                        }
                    }
                };
                let state = self.surfaces.entry(req.object).or_default();
                if req.opcode == surface_req::SET_OPAQUE_REGION {
                    state.opaque_region = rects;
                } else {
                    state.input_region = rects;
                }
                Ok(())
            }
            (ObjectKind::Surface, surface_req::COMMIT) => {
                self.commit_surface(req.object, state, output)
            }
            (ObjectKind::Surface, surface_req::SET_BUFFER_TRANSFORM) => {
                let t = req.args[0].as_u32().unwrap();
                if t > transform::FLIPPED_270 {
                    return Err(self.err(
                        req.object,
                        display_error::INVALID_METHOD,
                        "buffer transform out of range",
                    ));
                }
                self.surfaces.entry(req.object).or_default().transform = t;
                Ok(())
            }
            (ObjectKind::Surface, surface_req::SET_BUFFER_SCALE) => {
                let s = req.args[0].as_i32().unwrap();
                if s < 1 {
                    return Err(self.err(
                        req.object,
                        display_error::INVALID_METHOD,
                        "buffer scale must be at least 1",
                    ));
                }
                self.surfaces.entry(req.object).or_default().buffer_scale = s;
                Ok(())
            }
            (ObjectKind::Surface, surface_req::DAMAGE_BUFFER) => {
                // `wl_surface.damage_buffer` (v4) is already in buffer pixels.
                let (x, y, w, h) = rect_args(&req);
                if w > 0 && h > 0 {
                    self.surfaces
                        .entry(req.object)
                        .or_default()
                        .damage_buffer
                        .add(Rect::new(x, y, w as u32, h as u32));
                }
                Ok(())
            }
            (ObjectKind::Shm, shm_req::CREATE_POOL) => {
                let id = req.args[0].as_u32().unwrap();
                let size = req.args[2].as_i32().unwrap();
                let fd = match req.args[1].as_fd() {
                    Some(fd) => fd,
                    None => {
                        return Err(self.err(
                            req.object,
                            shm_error::INVALID_FD,
                            "create_pool without a descriptor",
                        ))
                    }
                };
                if size <= 0 {
                    unsafe { libc::close(fd) };
                    return Err(self.err(
                        req.object,
                        shm_error::INVALID_STRIDE,
                        "pool size must be positive",
                    ));
                }
                let pool = match ShmPool::map(fd, size as u32) {
                    Ok(p) => p,
                    Err(e) => {
                        unsafe { libc::close(fd) };
                        return Err(self.err(req.object, shm_error::INVALID_FD, &e.to_string()));
                    }
                };
                // The mapping is independent of the fd, so the descriptor is
                // closed now; keeping it would leak one fd per pool.
                unsafe { libc::close(fd) };
                adopted = true;
                self.pools.insert(id, Arc::new(pool));
                self.objects.insert(id, ObjectKind::ShmPool);
                Ok(())
            }
            (ObjectKind::ShmPool, shm_pool_req::CREATE_BUFFER) => {
                let id = req.args[0].as_u32().unwrap();
                let offset = req.args[1].as_i32().unwrap();
                let width = req.args[2].as_i32().unwrap();
                let height = req.args[3].as_i32().unwrap();
                let stride = req.args[4].as_i32().unwrap();
                let format = req.args[5].as_u32().unwrap();

                if format != shm_format::ARGB8888 && format != shm_format::XRGB8888 {
                    return Err(self.err(
                        req.object,
                        shm_error::INVALID_FORMAT,
                        "only ARGB8888 and XRGB8888 are supported",
                    ));
                }
                let pool = match self.pools.get(&req.object) {
                    Some(p) => Arc::clone(p),
                    None => {
                        return Err(self.err(
                            req.object,
                            display_error::INVALID_OBJECT,
                            "create_buffer on an unknown pool",
                        ))
                    }
                };
                let layout = match pool.validate_buffer(offset, width, height, stride) {
                    Ok(l) => l,
                    Err(e) => {
                        let code = match e {
                            super::shm::ShmError::StrideTooSmall { .. } => {
                                shm_error::INVALID_STRIDE
                            }
                            super::shm::ShmError::UnsupportedFormat(_) => shm_error::INVALID_FORMAT,
                            _ => shm_error::INVALID_STRIDE,
                        };
                        return Err(self.err(req.object, code, &e.to_string()));
                    }
                };
                self.buffers.insert(id, (req.object, layout, format));
                self.objects.insert(id, ObjectKind::Buffer);
                Ok(())
            }
            (ObjectKind::ShmPool, shm_pool_req::DESTROY) => {
                // Destroying the pool object does not destroy the
                // storage: buffers created from it stay valid until
                // they are destroyed (libwayland clients routinely
                // destroy the pool right after create_buffer). Only
                // the protocol object goes away here; the storage
                // entry is dropped when its last buffer is destroyed
                // (see Buffer::DESTROY) or with the client.
                self.objects.remove(&req.object);
                Ok(())
            }
            (ObjectKind::ShmPool, shm_pool_req::RESIZE) => {
                // Growing a pool would require remapping, and every buffer made
                // from it would need revalidation. Refused loudly instead of
                // accepting a size we would then not honour.
                Err(self.err(
                    req.object,
                    display_error::INVALID_METHOD,
                    "wl_shm_pool.resize is not supported; create a new pool",
                ))
            }
            (ObjectKind::Buffer, buffer_req::DESTROY) => {
                if let Some((pool_id, _, _)) = self.buffers.remove(&req.object) {
                    // Pool storage dies with its last buffer (the
                    // pool object itself may already be destroyed).
                    if !self.buffers.values().any(|(p, _, _)| *p == pool_id) {
                        self.pools.remove(&pool_id);
                    }
                }
                self.objects.remove(&req.object);
                Ok(())
            }
            (ObjectKind::Output, output_req::RELEASE) => {
                self.objects.remove(&req.object);
                Ok(())
            }
            (ObjectKind::Region, region_req::DESTROY) => {
                self.regions.remove(&req.object);
                self.objects.remove(&req.object);
                Ok(())
            }
            (ObjectKind::Region, region_req::ADD) => {
                let (x, y, w, h) = rect_args(&req);
                if w > 0 && h > 0 {
                    if let Some(region) = self.regions.get_mut(&req.object) {
                        region.add(Rect::new(x, y, w as u32, h as u32));
                    }
                }
                Ok(())
            }
            (ObjectKind::Region, region_req::SUBTRACT) => {
                let (x, y, w, h) = rect_args(&req);
                if w > 0 && h > 0 {
                    if let Some(region) = self.regions.get_mut(&req.object) {
                        region.subtract(Rect::new(x, y, w as u32, h as u32));
                    }
                }
                Ok(())
            }
            (ObjectKind::Seat, seat_req::GET_POINTER) => {
                let id = req.args[0].as_u32().unwrap();
                {
                    let input = self.input.lock().unwrap_or_else(|e| e.into_inner());
                    if !input.has_device(Device::Pointer) {
                        return Err(self.err(
                            req.object,
                            seat_error::MISSING_CAPABILITY,
                            "the seat has no pointer capability",
                        ));
                    }
                    // A second pointer object on the same seat is refused, as
                    // upstream libwayland-server does: there is one pointer, and
                    // two objects would need a rule for which one gets events.
                    if input.client(self.id).pointer.is_some() {
                        return Err(self.err(
                            req.object,
                            seat_error::MISSING_CAPABILITY,
                            "get_pointer called twice for this seat",
                        ));
                    }
                }
                if id == 0 || self.objects.contains_key(&id) {
                    return Err(self.err(
                        req.object,
                        display_error::INVALID_OBJECT,
                        &format!("get_pointer: invalid or already-used new_id {id}"),
                    ));
                }
                self.objects.insert(id, ObjectKind::Pointer);
                // If the pointer is already over one of this client's
                // surfaces, the new object owes an enter: it became usable
                // inside the surface, and a client that waits for enter would
                // otherwise see no pointer at all.
                let enter = {
                    let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
                    input.client_mut(self.id).pointer = Some(id);
                    match input.pointer_focus {
                        Some(focus) if focus.client == self.id => {
                            let serial = input.next_serial();
                            Some((serial, focus.object, input.pointer_pos))
                        }
                        _ => None,
                    }
                };
                if let Some((serial, surface, (x, y))) = enter {
                    self.emit(pointer_enter_event(id, serial, surface, x, y))?;
                    self.emit(pointer_frame_event(id))?;
                }
                Ok(())
            }
            (ObjectKind::Seat, seat_req::GET_KEYBOARD) => {
                let id = req.args[0].as_u32().unwrap();
                {
                    let input = self.input.lock().unwrap_or_else(|e| e.into_inner());
                    if !input.has_device(Device::Keyboard) {
                        return Err(self.err(
                            req.object,
                            seat_error::MISSING_CAPABILITY,
                            "the seat has no keyboard capability",
                        ));
                    }
                    if input.client(self.id).keyboard.is_some() {
                        return Err(self.err(
                            req.object,
                            seat_error::MISSING_CAPABILITY,
                            "get_keyboard called twice for this seat",
                        ));
                    }
                }
                if id == 0 || self.objects.contains_key(&id) {
                    return Err(self.err(
                        req.object,
                        display_error::INVALID_OBJECT,
                        &format!("get_keyboard: invalid or already-used new_id {id}"),
                    ));
                }
                let fd = super::input::create_keymap_memfd().map_err(|e| {
                    self.err(
                        req.object,
                        display_error::NO_MEMORY,
                        &format!("could not create the keymap memfd: {e}"),
                    )
                })?;
                let size = super::input::KEYMAP_XKB_V1.len() as u32 + 1;
                self.objects.insert(id, ObjectKind::Keyboard);
                // Register before emitting, and hold the input lock across
                // the emits: the keymap must precede any `key` event (a
                // client that has not received it cannot translate a
                // keycode), and a concurrent injection must find the object
                // registered yet stay behind the keymap on the wire. Same
                // ordering rule as the seat bind above.
                {
                    // Clone the Arc so the guard does not borrow `self`
                    // while `emit(&mut self)` runs below.
                    let input_arc = std::sync::Arc::clone(&self.input);
                    let mut input = input_arc.lock().unwrap_or_else(|e| e.into_inner());
                    input.client_mut(self.id).keyboard = Some(id);
                    self.emit(keyboard_keymap_event(
                        id,
                        keyboard_keymap_format::XKB_V1,
                        fd,
                        size,
                    ))?;
                    // Repeat is the client's job on Wayland; these are the rate and
                    // delay it should use.
                    self.emit(keyboard_repeat_info_event(id, 25, 600))?;
                    if let Some(focus) = input.keyboard_focus.filter(|f| f.client == self.id) {
                        let keys = input.pressed_keycodes_on_wire();
                        let serial = input.next_serial();
                        let modifiers = input.modifiers;
                        let modifiers_serial = input.next_serial();
                        self.emit(keyboard_enter_event(id, serial, focus.object, &keys))?;
                        self.emit(keyboard_modifiers_event(
                            id,
                            modifiers_serial,
                            modifiers.depressed,
                            modifiers.latched,
                            modifiers.locked,
                            modifiers.group,
                        ))?;
                    }
                }
                Ok(())
            }
            (ObjectKind::Seat, seat_req::GET_TOUCH) => {
                let id = req.args[0].as_u32().unwrap();
                {
                    let input = self.input.lock().unwrap_or_else(|e| e.into_inner());
                    if !input.has_device(Device::Touch) {
                        return Err(self.err(
                            req.object,
                            seat_error::MISSING_CAPABILITY,
                            "the seat has no touch capability",
                        ));
                    }
                    if input.client(self.id).touch.is_some() {
                        return Err(self.err(
                            req.object,
                            seat_error::MISSING_CAPABILITY,
                            "get_touch called twice for this seat",
                        ));
                    }
                }
                if id == 0 || self.objects.contains_key(&id) {
                    return Err(self.err(
                        req.object,
                        display_error::INVALID_OBJECT,
                        &format!("get_touch: invalid or already-used new_id {id}"),
                    ));
                }
                self.objects.insert(id, ObjectKind::Touch);
                self.input
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .client_mut(self.id)
                    .touch = Some(id);
                Ok(())
            }
            (ObjectKind::Seat, seat_req::RELEASE) => {
                self.release_seat(req.object);
                Ok(())
            }
            (ObjectKind::Pointer, pointer_req::SET_CURSOR) => {
                // Cursor surfaces are accepted (the arguments are validated by
                // the codec) but not drawn: this compositor has no cursor
                // sprite path yet. Refusing would kill every toolkit on enter.
                Ok(())
            }
            (ObjectKind::Pointer, pointer_req::RELEASE) => {
                self.objects.remove(&req.object);
                let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
                let c = input.client_mut(self.id);
                if c.pointer == Some(req.object) {
                    c.pointer = None;
                }
                Ok(())
            }
            (ObjectKind::Touch, touch_req::RELEASE) => {
                self.objects.remove(&req.object);
                let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
                // A grab must not outlive the object that receives its events.
                input.drop_touches_for_client(self.id);
                let c = input.client_mut(self.id);
                if c.touch == Some(req.object) {
                    c.touch = None;
                }
                Ok(())
            }
            (ObjectKind::Keyboard, keyboard_req::RELEASE) => {
                self.objects.remove(&req.object);
                let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
                let c = input.client_mut(self.id);
                if c.keyboard == Some(req.object) {
                    c.keyboard = None;
                }
                Ok(())
            }
            // ── xdg_wm_base ─────────────────────────────────────────────────
            (ObjectKind::XdgWmBase, xdg_wm_base_req::DESTROY) => {
                if self.xdg_surfaces.values().any(|s| s.wm_base == req.object) {
                    return Err(self.err(
                        req.object,
                        xdg_wm_base_error::DEFUNCT_SURFACES,
                        "xdg_wm_base destroyed while an xdg_surface it created is alive",
                    ));
                }
                self.objects.remove(&req.object);
                Ok(())
            }
            (ObjectKind::XdgWmBase, xdg_wm_base_req::CREATE_POSITIONER) => {
                let id = req.args[0].as_u32().unwrap();
                self.xdg_positioners.insert(id, PositionerState::default());
                self.objects.insert(id, ObjectKind::XdgPositioner);
                Ok(())
            }
            (ObjectKind::XdgWmBase, xdg_wm_base_req::GET_XDG_SURFACE) => {
                let id = req.args[0].as_u32().unwrap();
                let surface = req.args[1].as_u32().unwrap();
                if !matches!(self.objects.get(&surface), Some(ObjectKind::Surface)) {
                    return Err(self.err(
                        req.object,
                        display_error::INVALID_OBJECT,
                        "get_xdg_surface for a wl_surface this server does not know",
                    ));
                }
                // One role chain per wl_surface; a second one is the protocol's
                // `role` error and would otherwise make the configure target
                // ambiguous.
                if self.xdg_surfaces.values().any(|s| s.surface == surface) {
                    return Err(self.err(
                        req.object,
                        xdg_wm_base_error::ROLE,
                        "the wl_surface already has an xdg_surface",
                    ));
                }
                self.xdg_surfaces.insert(
                    id,
                    XdgSurfaceState {
                        surface,
                        wm_base: req.object,
                        ..Default::default()
                    },
                );
                self.objects.insert(id, ObjectKind::XdgSurface);
                Ok(())
            }
            (ObjectKind::XdgWmBase, xdg_wm_base_req::PONG) => {
                // A pong is accepted unconditionally: it carries an opaque
                // serial, and treating an unexpected one as fatal would kill
                // clients over a lost race, which the protocol does not ask for.
                self.last_pong = req.args[0].as_u32();
                Ok(())
            }
            // ── xdg_positioner ──────────────────────────────────────────────
            (ObjectKind::XdgPositioner, xdg_positioner_req::DESTROY) => {
                self.xdg_positioners.remove(&req.object);
                self.objects.remove(&req.object);
                Ok(())
            }
            (ObjectKind::XdgPositioner, xdg_positioner_req::SET_SIZE) => {
                let w = req.args[0].as_i32().unwrap();
                let h = req.args[1].as_i32().unwrap();
                if w <= 0 || h <= 0 {
                    return Err(self.err(
                        req.object,
                        xdg_positioner_error::INVALID_INPUT,
                        "positioner size must be positive",
                    ));
                }
                if let Some(p) = self.xdg_positioners.get_mut(&req.object) {
                    p.size = (w, h);
                }
                Ok(())
            }
            (ObjectKind::XdgPositioner, xdg_positioner_req::SET_ANCHOR_RECT) => {
                let (x, y, w, h) = (
                    req.args[0].as_i32().unwrap(),
                    req.args[1].as_i32().unwrap(),
                    req.args[2].as_i32().unwrap(),
                    req.args[3].as_i32().unwrap(),
                );
                if w < 0 || h < 0 {
                    return Err(self.err(
                        req.object,
                        xdg_positioner_error::INVALID_INPUT,
                        "anchor rectangle must not have a negative size",
                    ));
                }
                if let Some(p) = self.xdg_positioners.get_mut(&req.object) {
                    p.anchor_rect = (x, y, w, h);
                }
                Ok(())
            }
            (ObjectKind::XdgPositioner, xdg_positioner_req::SET_ANCHOR)
            | (ObjectKind::XdgPositioner, xdg_positioner_req::SET_GRAVITY) => {
                let value = req.args[0].as_u32().unwrap();
                if !xdg_positioner_anchor::valid(value) {
                    return Err(self.err(
                        req.object,
                        xdg_positioner_error::INVALID_INPUT,
                        "anchor/gravity is not a legal side combination",
                    ));
                }
                if let Some(p) = self.xdg_positioners.get_mut(&req.object) {
                    if req.opcode == xdg_positioner_req::SET_ANCHOR {
                        p.anchor = value;
                    } else {
                        p.gravity = value;
                    }
                }
                Ok(())
            }
            (ObjectKind::XdgPositioner, xdg_positioner_req::SET_CONSTRAINT_ADJUSTMENT) => {
                if let Some(p) = self.xdg_positioners.get_mut(&req.object) {
                    p.constraint_adjustment = req.args[0].as_u32().unwrap();
                }
                Ok(())
            }
            (ObjectKind::XdgPositioner, xdg_positioner_req::SET_OFFSET) => {
                if let Some(p) = self.xdg_positioners.get_mut(&req.object) {
                    p.offset = (req.args[0].as_i32().unwrap(), req.args[1].as_i32().unwrap());
                }
                Ok(())
            }
            // ── xdg_surface ─────────────────────────────────────────────────
            (ObjectKind::XdgSurface, xdg_surface_req::DESTROY) => {
                // The specification asks for the role object to be destroyed
                // first. Cascading instead of raising `defunct_role_object`
                // keeps the object table free of ids that name a destroyed
                // role; a later request on the old role id is then the usual
                // INVALID_OBJECT, never a use-after-free.
                let role = self.xdg_surfaces.get(&req.object).and_then(|s| s.role);
                if let Some(role) = role {
                    match self.objects.get(&role) {
                        Some(ObjectKind::XdgPopup) => self.destroy_popup_tree(role),
                        _ => {
                            self.xdg_toplevels.remove(&role);
                            self.objects.remove(&role);
                        }
                    }
                }
                // Popups whose parent is this xdg_surface lose their coordinate
                // space even when this surface's own role was a toplevel.
                let children: Vec<u32> = self
                    .xdg_popups
                    .iter()
                    .filter(|(_, p)| p.parent == Some(req.object))
                    .map(|(id, _)| *id)
                    .collect();
                for child in children {
                    self.destroy_popup_tree(child);
                }
                self.xdg_surfaces.remove(&req.object);
                self.objects.remove(&req.object);
                Ok(())
            }
            (ObjectKind::XdgSurface, xdg_surface_req::GET_TOPLEVEL) => {
                let id = req.args[0].as_u32().unwrap();
                let role = self.xdg_surfaces.get(&req.object).and_then(|s| s.role);
                if role.is_some() {
                    return Err(self.err(
                        req.object,
                        xdg_surface_error::ALREADY_CONSTRUCTED,
                        "xdg_surface already has a role object",
                    ));
                }
                self.xdg_toplevels.insert(
                    id,
                    ToplevelState {
                        xdg_surface: req.object,
                        ..Default::default()
                    },
                );
                self.objects.insert(id, ObjectKind::XdgToplevel);
                if let Some(s) = self.xdg_surfaces.get_mut(&req.object) {
                    s.role = Some(id);
                }
                Ok(())
            }
            (ObjectKind::XdgSurface, xdg_surface_req::GET_POPUP) => {
                let id = req.args[0].as_u32().unwrap();
                let parent = req.args[1].as_u32().unwrap();
                let positioner = req.args[2].as_u32().unwrap();
                if self
                    .xdg_surfaces
                    .get(&req.object)
                    .and_then(|s| s.role)
                    .is_some()
                {
                    return Err(self.err(
                        req.object,
                        xdg_surface_error::ALREADY_CONSTRUCTED,
                        "xdg_surface already has a role object",
                    ));
                }
                if id == 0 || self.objects.contains_key(&id) {
                    return Err(self.err(
                        req.object,
                        display_error::INVALID_OBJECT,
                        &format!("get_popup: invalid or already-used new_id {id}"),
                    ));
                }
                // The parent is an xdg_surface, and it must be a live one: a
                // popup placed against a dead surface has no coordinate space.
                // A null parent is a version 3 feature and this server
                // advertises xdg-shell version 1.
                if !matches!(self.objects.get(&parent), Some(ObjectKind::XdgSurface)) {
                    return Err(self.err(
                        req.object,
                        display_error::INVALID_OBJECT,
                        "get_popup parent is not a live xdg_surface",
                    ));
                }
                let positioner_state = match self.xdg_positioners.get(&positioner) {
                    Some(p) => p.clone(),
                    None => {
                        return Err(self.err(
                            req.object,
                            display_error::INVALID_OBJECT,
                            "get_popup positioner is not a live xdg_positioner",
                        ))
                    }
                };
                if positioner_state.size.0 <= 0 || positioner_state.size.1 <= 0 {
                    return Err(self.err(
                        positioner,
                        xdg_positioner_error::INVALID_INPUT,
                        "get_popup positioner has no size; call set_size first",
                    ));
                }
                let geometry = place_popup(&positioner_state);
                self.xdg_popups.insert(
                    id,
                    PopupState {
                        xdg_surface: req.object,
                        parent: Some(parent),
                        geometry,
                    },
                );
                self.objects.insert(id, ObjectKind::XdgPopup);
                if let Some(s) = self.xdg_surfaces.get_mut(&req.object) {
                    s.role = Some(id);
                }
                self.popups
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert((self.id, id));
                Ok(())
            }
            (ObjectKind::XdgSurface, xdg_surface_req::SET_WINDOW_GEOMETRY) => {
                let x = req.args[0].as_i32().unwrap();
                let y = req.args[1].as_i32().unwrap();
                let w = req.args[2].as_i32().unwrap();
                let h = req.args[3].as_i32().unwrap();
                if w <= 0 || h <= 0 {
                    return Err(self.err(
                        req.object,
                        xdg_surface_error::INVALID_SIZE,
                        "window geometry must have a positive size",
                    ));
                }
                if let Some(s) = self.xdg_surfaces.get_mut(&req.object) {
                    s.window_geometry = Some((x, y, w, h));
                }
                Ok(())
            }
            (ObjectKind::XdgSurface, xdg_surface_req::ACK_CONFIGURE) => {
                let serial = req.args[0].as_u32().unwrap();
                let awaiting = self
                    .xdg_surfaces
                    .get(&req.object)
                    .and_then(|s| s.awaiting_ack);
                if awaiting == Some(serial) {
                    if let Some(s) = self.xdg_surfaces.get_mut(&req.object) {
                        s.awaiting_ack = None;
                    }
                    Ok(())
                } else {
                    // Acking a serial that was never sent (or was already
                    // consumed) is `invalid_serial`: accepting it would let a
                    // client clear an outstanding configure it never received.
                    Err(self.err(
                        req.object,
                        xdg_surface_error::INVALID_SERIAL,
                        &format!(
                            "ack_configure serial {serial} but the outstanding configure is {awaiting:?}"
                        ),
                    ))
                }
            }
            // ── xdg_toplevel ────────────────────────────────────────────────
            (ObjectKind::XdgToplevel, xdg_toplevel_req::DESTROY) => {
                let xdg = self.xdg_toplevels.get(&req.object).map(|t| t.xdg_surface);
                self.xdg_toplevels.remove(&req.object);
                self.objects.remove(&req.object);
                if let Some(xdg) = xdg {
                    if let Some(s) = self.xdg_surfaces.get_mut(&xdg) {
                        if s.role == Some(req.object) {
                            s.role = None;
                            // Unmapping resets the configure cycle, so a
                            // re-created role gets a fresh initial configure.
                            s.awaiting_ack = None;
                        }
                    }
                }
                Ok(())
            }
            (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_PARENT) => {
                let parent = req.args[0].as_u32().unwrap();
                if parent == req.object {
                    return Err(self.err(
                        req.object,
                        xdg_toplevel_error::INVALID_PARENT,
                        "a toplevel cannot be its own parent",
                    ));
                }
                if parent != 0
                    && !matches!(self.objects.get(&parent), Some(ObjectKind::XdgToplevel))
                {
                    return Err(self.err(
                        req.object,
                        xdg_toplevel_error::INVALID_PARENT,
                        "parent object is not an xdg_toplevel",
                    ));
                }
                if let Some(t) = self.xdg_toplevels.get_mut(&req.object) {
                    t.parent = if parent == 0 { None } else { Some(parent) };
                }
                Ok(())
            }
            (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_TITLE) => {
                let title = req.args[0].as_str().unwrap_or_default().to_string();
                if let Some(t) = self.xdg_toplevels.get_mut(&req.object) {
                    t.title = title;
                }
                Ok(())
            }
            (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_APP_ID) => {
                let app_id = req.args[0].as_str().unwrap_or_default().to_string();
                if let Some(t) = self.xdg_toplevels.get_mut(&req.object) {
                    t.app_id = app_id;
                }
                Ok(())
            }
            (ObjectKind::XdgToplevel, xdg_toplevel_req::SHOW_WINDOW_MENU) => {
                // Accepted and ignored: this compositor has no window menu and
                // no pointer to trigger one from.
                Ok(())
            }
            (ObjectKind::XdgToplevel, xdg_toplevel_req::MOVE) => {
                // No pointer grab exists, so an interactive move cannot start.
                Ok(())
            }
            (ObjectKind::XdgToplevel, xdg_toplevel_req::RESIZE) => {
                let edges = req.args[2].as_u32().unwrap();
                // The resize_edge enum's valid values are exactly these; any
                // other bit pattern is the protocol's invalid_resize_edge.
                if !matches!(edges, 0 | 1 | 2 | 4 | 5 | 6 | 8 | 9 | 10) {
                    return Err(self.err(
                        req.object,
                        xdg_toplevel_error::INVALID_RESIZE_EDGE,
                        "resize edges are not a valid combination",
                    ));
                }
                Ok(())
            }
            (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_MAX_SIZE) => {
                let w = req.args[0].as_i32().unwrap();
                let h = req.args[1].as_i32().unwrap();
                let min = self
                    .xdg_toplevels
                    .get(&req.object)
                    .map(|t| t.min_size)
                    .unwrap_or((0, 0));
                if w < 0
                    || h < 0
                    || (w > 0 && min.0 > 0 && w < min.0)
                    || (h > 0 && min.1 > 0 && h < min.1)
                {
                    return Err(self.err(
                        req.object,
                        xdg_toplevel_error::INVALID_SIZE,
                        "max size is negative or smaller than the min size",
                    ));
                }
                if let Some(t) = self.xdg_toplevels.get_mut(&req.object) {
                    t.max_size = (w, h);
                }
                Ok(())
            }
            (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_MIN_SIZE) => {
                let w = req.args[0].as_i32().unwrap();
                let h = req.args[1].as_i32().unwrap();
                let max = self
                    .xdg_toplevels
                    .get(&req.object)
                    .map(|t| t.max_size)
                    .unwrap_or((0, 0));
                if w < 0 || h < 0 || (max.0 > 0 && w > max.0) || (max.1 > 0 && h > max.1) {
                    return Err(self.err(
                        req.object,
                        xdg_toplevel_error::INVALID_SIZE,
                        "min size is negative or larger than the max size",
                    ));
                }
                if let Some(t) = self.xdg_toplevels.get_mut(&req.object) {
                    t.min_size = (w, h);
                }
                Ok(())
            }
            (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_MAXIMIZED)
            | (ObjectKind::XdgToplevel, xdg_toplevel_req::UNSET_MAXIMIZED)
            | (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_FULLSCREEN)
            | (ObjectKind::XdgToplevel, xdg_toplevel_req::UNSET_FULLSCREEN)
            | (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_MINIMIZED) => {
                // Window state is not modelled yet; there is no shell that
                // could honour maximize/fullscreen/minimize. The requests are
                // accepted so a toolkit that sends them is not disconnected.
                Ok(())
            }
            // ── xdg_popup ───────────────────────────────────────────────────
            (ObjectKind::XdgPopup, xdg_popup_req::DESTROY) => {
                // Destroying a popup also destroys menus parented to it, so no
                // child is left pointing at a dead coordinate space.
                self.destroy_popup_tree(req.object);
                Ok(())
            }
            _ => Err(self.err(
                req.object,
                display_error::INVALID_METHOD,
                "unhandled request",
            )),
        };

        // Close any descriptor the request carried but did not adopt.
        if !adopted {
            for fd in &req.fds {
                unsafe { libc::close(*fd) };
            }
        }
        result
    }

    /// The id of the `wl_output` object this client bound, if any.
    fn output_object_id(&self) -> u32 {
        self.bound
            .iter()
            .find(|(_, iface)| iface == WL_OUTPUT)
            .map(|(id, _)| *id)
            .unwrap_or(0)
    }

    /// Forget the seat and every child object created from it.
    ///
    /// `wl_seat.release` asks the client to destroy its children first, but a
    /// client that does not would otherwise leave pointer/keyboard ids in the
    /// object table that nothing can ever release. Cascading is what the xdg
    /// role teardown already does for the same reason. Each id is removed only
    /// if it still names the expected kind, so a client that reused an id for
    /// another object cannot lose that object here.
    fn release_seat(&mut self, seat: u32) {
        let (pointer, keyboard, touch) = {
            let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
            let c = input.client_mut(self.id);
            if c.seat == Some(seat) {
                c.seat = None;
            }
            let objects = (c.pointer.take(), c.keyboard.take(), c.touch.take());
            // The child objects are about to disappear; their grabs go with
            // them so a later motion cannot address a dead id.
            input.drop_touches_for_client(self.id);
            objects
        };
        for (id, kind) in [
            (pointer, ObjectKind::Pointer),
            (keyboard, ObjectKind::Keyboard),
            (touch, ObjectKind::Touch),
        ] {
            if let Some(id) = id {
                if self.objects.get(&id) == Some(&kind) {
                    self.objects.remove(&id);
                }
            }
        }
        self.objects.remove(&seat);
    }

    /// Clear pointer/keyboard focus that named `surface` on this client.
    ///
    /// No event is sent: the surface is being destroyed by the client that owns
    /// it, and a `leave` naming a destroyed object is invalid.
    fn clear_focus_for_surface(&mut self, surface: u32) {
        let key = SurfaceKey {
            client: self.id,
            object: surface,
        };
        let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
        if input.pointer_focus == Some(key) {
            input.pointer_focus = None;
        }
        if input.keyboard_focus == Some(key) {
            input.keyboard_focus = None;
        }
        // A touch that started on this surface cannot continue once it is gone.
        input.drop_touches_for_surface(key);
    }

    fn bind_global(
        &mut self,
        name: u32,
        iface: &str,
        version: u32,
        new_id: u32,
        output: OutputInfo,
    ) -> Result<(), ProtocolError> {
        // Reject an invalid/already-bound object id: a client that can reuse a
        // `new_id` could clobber server-side object state. Only ids ≥ 1 are
        // legal, and an id that is already bound is a protocol violation.
        if new_id == 0 || self.objects.contains_key(&new_id) {
            return Err(self.err(
                self.registry_object_id(),
                display_error::INVALID_OBJECT,
                &format!("bind_global: invalid or already-bound new_id {new_id}"),
            ));
        }
        let known = match iface {
            WL_COMPOSITOR => Some((ObjectKind::Compositor, VERSION_COMPOSITOR)),
            WL_SHM => Some((ObjectKind::Shm, VERSION_SHM)),
            WL_SEAT => Some((ObjectKind::Seat, VERSION_SEAT)),
            WL_OUTPUT => Some((ObjectKind::Output, VERSION_OUTPUT)),
            XDG_WM_BASE => Some((ObjectKind::XdgWmBase, VERSION_XDG_WM_BASE)),
            _ => None,
        };
        let (kind, max_version) = match known {
            Some(k) => k,
            None => {
                return Err(self.err(
                    self.registry_object_id(),
                    display_error::INVALID_METHOD,
                    &format!("no global named {iface} (name {name})"),
                ))
            }
        };
        // Advertise no higher than we implement, and no higher than requested.
        let effective = version.min(max_version);
        eprintln!(
            "[wayland] client {} bound {iface} v{effective} as {new_id}",
            self.id
        );
        self.objects.insert(new_id, kind.clone());
        self.bound.push((new_id, iface.to_string()));

        match kind {
            ObjectKind::Shm => {
                self.emit(shm_format_event(new_id, shm_format::ARGB8888))?;
                self.emit(shm_format_event(new_id, shm_format::XRGB8888))?;
            }
            ObjectKind::Seat => {
                let caps = self
                    .input
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .capabilities();
                // Register before announcing the seat: a client may act on
                // the capabilities event immediately, and a concurrent
                // `set_device_present` broadcast iterates registered seats
                // only. Registering after the emit loses that broadcast
                // (the client then waits for an event that never comes).
                self.input
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .client_mut(self.id)
                    .seat = Some(new_id);
                self.emit(seat_capabilities_event(new_id, caps))?;
                self.emit(seat_name_event(new_id, "onuron-seat0"))?;
            }
            ObjectKind::Output => {
                self.emit(output_geometry_event(
                    new_id,
                    0,
                    0,
                    output.width as i32 * 4 / 1000,
                    output.height as i32 * 4 / 1000,
                    subpixel::UNKNOWN,
                    "Onuron",
                    "OnuronOS Panel",
                    transform::NORMAL as i32,
                ))?;
                self.emit(output_mode_event(
                    new_id,
                    output_mode::CURRENT | output_mode::PREFERRED,
                    output.width as i32,
                    output.height as i32,
                    output.refresh_mhz,
                ))?;
                if effective >= 2 {
                    self.emit(output_scale_event(new_id, 1))?;
                }
                self.emit(output_done_event(new_id))?;
                // Surfaces created before this bind have not had an
                // enter event yet (creation only emits one when an
                // output is already bound); deliver it now so clients
                // gating first attach on enter are not stuck.
                let existing: Vec<u32> = self.surfaces.keys().copied().collect();
                for surface_id in existing {
                    self.emit(surface_enter_event(surface_id, new_id))?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn registry_object_id(&self) -> u32 {
        self.objects
            .iter()
            .find(|(_, k)| **k == ObjectKind::Registry)
            .map(|(id, _)| *id)
            .unwrap_or(1)
    }

    /// The `xdg_surface` bound to `surface`, if any.
    fn xdg_surface_for(&self, surface: u32) -> Option<u32> {
        self.xdg_surfaces
            .iter()
            .find(|(_, s)| s.surface == surface)
            .map(|(id, _)| *id)
    }

    /// Tear down every xdg object attached to a `wl_surface`.
    fn destroy_xdg_for_surface(&mut self, surface: u32) {
        let xdgs: Vec<u32> = self
            .xdg_surfaces
            .iter()
            .filter(|(_, s)| s.surface == surface)
            .map(|(id, _)| *id)
            .collect();
        for id in xdgs {
            if let Some(role) = self.xdg_surfaces.get(&id).and_then(|s| s.role) {
                match self.objects.get(&role) {
                    Some(ObjectKind::XdgPopup) => self.destroy_popup_tree(role),
                    _ => {
                        self.xdg_toplevels.remove(&role);
                        self.objects.remove(&role);
                    }
                }
            }
            let children: Vec<u32> = self
                .xdg_popups
                .iter()
                .filter(|(_, p)| p.parent == Some(id))
                .map(|(popup, _)| *popup)
                .collect();
            for child in children {
                self.destroy_popup_tree(child);
            }
            self.xdg_surfaces.remove(&id);
            self.objects.remove(&id);
        }
    }

    /// Destroy a popup and every popup parented to its surface.
    ///
    /// Iterative rather than recursive: the nesting depth is client-controlled,
    /// and a menu chain must not be able to grow the stack on the way out.
    fn destroy_popup_tree(&mut self, root: u32) {
        let mut doomed = vec![root];
        let mut index = 0;
        while index < doomed.len() {
            let popup = doomed[index];
            index += 1;
            let Some(xdg_surface) = self.xdg_popups.get(&popup).map(|p| p.xdg_surface) else {
                continue;
            };
            let children: Vec<u32> = self
                .xdg_popups
                .iter()
                .filter(|(id, p)| p.parent == Some(xdg_surface) && !doomed.contains(id))
                .map(|(id, _)| *id)
                .collect();
            doomed.extend(children);
        }
        for popup in doomed {
            self.destroy_popup_object(popup);
        }
    }

    fn destroy_popup_object(&mut self, popup: u32) {
        let Some(state) = self.xdg_popups.remove(&popup) else {
            return;
        };
        self.objects.remove(&popup);
        self.popups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(self.id, popup));
        if let Some(s) = self.xdg_surfaces.get_mut(&state.xdg_surface) {
            if s.role == Some(popup) {
                s.role = None;
                // A destroyed role starts a fresh configure cycle when it is
                // recreated, exactly as a destroyed toplevel does.
                s.awaiting_ack = None;
            }
        }
    }

    /// The size a toplevel should be configured to.
    ///
    /// Prefer the last committed buffer, in window-geometry coordinates (so
    /// divided by the surface's buffer scale). Before the first buffer, use the
    /// output size: zero would mean "the compositor has no preference", and a
    /// toolkit lays out far more predictably when told the panel size up front.
    fn configure_size(&self, surface: u32, output: OutputInfo) -> (i32, i32) {
        let state = self.surfaces.get(&surface);
        let buffer = state.and_then(|s| s.current_buffer);
        let scale = state.map(|s| s.buffer_scale.max(1)).unwrap_or(1);
        if let Some(layout) = buffer
            .and_then(|b| self.buffers.get(&b))
            .map(|(_, layout, _)| *layout)
        {
            if layout.width > 0 && layout.height > 0 {
                return (
                    (layout.width / scale as u32).max(1) as i32,
                    (layout.height / scale as u32).max(1) as i32,
                );
            }
        }
        (output.width as i32, output.height as i32)
    }

    /// Emit a configure sequence for a surface that has an xdg role and no
    /// buffer yet.
    ///
    /// Exactly one sequence is outstanding at a time: the next one is only sent
    /// after `ack_configure` consumed the previous serial. That is what makes
    /// "one configure per ack cycle" true, and it is why the state keeps the
    /// outstanding serial rather than a counter.
    fn maybe_configure_xdg(
        &mut self,
        surface: u32,
        output: OutputInfo,
    ) -> Result<(), ProtocolError> {
        let Some(xdg) = self.xdg_surface_for(surface) else {
            return Ok(());
        };
        // A role must exist before the surface can be configured: a configure
        // with no toplevel would be a sequence the client cannot act on.
        let Some(role) = self.xdg_surfaces.get(&xdg).and_then(|s| s.role) else {
            return Ok(());
        };
        if self
            .xdg_surfaces
            .get(&xdg)
            .and_then(|s| s.awaiting_ack)
            .is_some()
        {
            return Ok(());
        }
        let has_buffer = self
            .surfaces
            .get(&surface)
            .map(|s| s.current_buffer.is_some())
            .unwrap_or(false);
        if has_buffer {
            return Ok(());
        }
        let serial = self.serial;
        self.serial = self.serial.wrapping_add(1);
        // xdg_toplevel.configure / xdg_popup.configure must precede
        // xdg_surface.configure: the latter is the event that closes the
        // sequence.
        match self.objects.get(&role) {
            Some(ObjectKind::XdgPopup) => {
                let (x, y, w, h) = self
                    .xdg_popups
                    .get(&role)
                    .map(|p| p.geometry)
                    .unwrap_or((0, 0, 0, 0));
                self.emit(xdg_popup_configure_event(role, x, y, w, h))?;
            }
            _ => {
                let (w, h) = self.configure_size(surface, output);
                self.emit(xdg_toplevel_configure_event(role, w, h, &[]))?;
            }
        }
        self.emit(xdg_surface_configure_event(xdg, serial))?;
        if let Some(s) = self.xdg_surfaces.get_mut(&xdg) {
            s.awaiting_ack = Some(serial);
        }
        Ok(())
    }

    /// Convert pending damage to buffer pixels and clear it.
    ///
    /// `damage` is surface-local and is scaled by `buffer_scale`; `damage_buffer`
    /// is already in buffer pixels. A buffer-size change damages the whole new
    /// buffer, which is both what the protocol requires and what makes resizing
    /// safe: the previous frame's pixels no longer describe this area.
    fn take_pending_damage(
        &mut self,
        surface: u32,
        buffer_w: u32,
        buffer_h: u32,
        size_changed: bool,
    ) -> Vec<Rect> {
        let mut out = Vec::new();
        if let Some(s) = self.surfaces.get(&surface) {
            if size_changed {
                out.push(Rect::new(0, 0, buffer_w, buffer_h));
            } else {
                out.extend_from_slice(s.damage_buffer.rects());
                let scale = s.buffer_scale.max(1) as i64;
                for r in s.damage.rects() {
                    let x0 = (r.x as i64 * scale).max(0);
                    let y0 = (r.y as i64 * scale).max(0);
                    let x1 = ((r.x as i64 + r.width as i64) * scale).min(buffer_w as i64);
                    let y1 = ((r.y as i64 + r.height as i64) * scale).min(buffer_h as i64);
                    if let Some(clipped) = Rect::from_edges(x0, y0, x1, y1) {
                        out.push(clipped);
                    }
                }
            }
        }
        self.clear_pending_damage(surface);
        out
    }

    fn clear_pending_damage(&mut self, surface: u32) {
        if let Some(s) = self.surfaces.get_mut(&surface) {
            s.damage.clear();
            s.damage_buffer.clear();
        }
    }

    /// Apply a `wl_surface.commit`.
    fn commit_surface(
        &mut self,
        surface: u32,
        state: &Arc<Mutex<CompositorState>>,
        output: OutputInfo,
    ) -> Result<(), ProtocolError> {
        // The buffer stays current across commits: `attach` sets it and only a
        // later `attach` (or a null attach) replaces it. Taking it here would
        // draw a client's first frame and then nothing.
        let pending = self.surfaces.get(&surface).and_then(|s| s.current_buffer);

        if let Some(buffer_id) = pending {
            let (pool_id, layout, _format) = match self.buffers.get(&buffer_id) {
                Some(b) => *b,
                None => {
                    return Err(self.err(
                        surface,
                        display_error::INVALID_OBJECT,
                        "commit attached an unknown buffer",
                    ))
                }
            };
            let pool = match self.pools.get(&pool_id) {
                Some(p) => Arc::clone(p),
                None => {
                    return Err(self.err(
                        surface,
                        display_error::INVALID_OBJECT,
                        "buffer refers to a pool that is gone",
                    ))
                }
            };

            // Copy the pixels out of the client's pool. Rows are read through
            // the validated stride, so a padded buffer is handled correctly.
            let mut pixels = Vec::with_capacity((layout.width * layout.height) as usize);
            let mut row = Vec::new();
            for y in 0..layout.height {
                pool.copy_row(&layout, y, &mut row);
                pixels.extend_from_slice(&row);
            }

            let surface_state = self.surfaces.get(&surface).cloned().unwrap_or_default();
            let size_changed = surface_state.committed_size != Some((layout.width, layout.height));
            let damage =
                self.take_pending_damage(surface, layout.width, layout.height, size_changed);
            let frame = SurfaceFrame {
                key: SurfaceKey {
                    client: self.id,
                    object: surface,
                },
                width: layout.width,
                height: layout.height,
                pixels,
                buffer_scale: surface_state.buffer_scale,
                transform: surface_state.transform,
                offset: surface_state.offset,
                serial: self.serial as u64,
                damage,
            };
            state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .commit(frame);
            self.surfaces.entry(surface).or_default().committed_size =
                Some((layout.width, layout.height));

            // We have copied everything we need, so the client may reuse it.
            self.emit(buffer_release_event(buffer_id))?;
        } else {
            // A commit with no buffer carries no frame, but its pending damage
            // must still be consumed: leaving it would apply a stale rectangle
            // to a later buffer.
            self.clear_pending_damage(surface);
        }

        // An xdg surface commits its role state and asks to be configured
        // before it draws. A commit with a buffer is a mapped update and needs
        // no configure.
        self.maybe_configure_xdg(surface, output)?;

        // Complete any frame callbacks requested on this surface.
        let callbacks = std::mem::take(&mut self.callbacks);
        for (cb, _deadline) in callbacks {
            self.emit(callback_done_event(cb, monotonic_ms()))?;
            self.emit(delete_id_event(1, cb))?;
            self.objects.remove(&cb);
        }
        self.serial = self.serial.wrapping_add(1);
        Ok(())
    }
}

// ─── socket helpers ──────────────────────────────────────────────────────────

/// Send `bytes` with `fds` attached as SCM_RIGHTS.
pub fn send_with_fds(stream: &UnixStream, bytes: &[u8], fds: &[RawFd]) -> io::Result<()> {
    if fds.is_empty() {
        let mut s = stream;
        s.write_all(bytes)?;
        return s.flush();
    }
    use std::os::fd::AsRawFd;
    let mut iov = libc::iovec {
        iov_base: bytes.as_ptr() as *mut libc::c_void,
        iov_len: bytes.len(),
    };
    let mut control = vec![0u8; unsafe { libc::CMSG_SPACE(4 * fds.len() as u32) } as usize];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
    // `msg_controllen` is `usize` on x86_64 but `u32` on aarch64 musl.
    msg.msg_controllen = control.len() as _;

    // SAFETY: `msg` is initialised with a control buffer sized for `fds.len()`
    // descriptors via CMSG_SPACE above.
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        if cmsg.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "control buffer too small for fds",
            ));
        }
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(4 * fds.len() as u32) as _;
        std::ptr::copy_nonoverlapping(
            fds.as_ptr() as *const u8,
            libc::CMSG_DATA(cmsg),
            4 * fds.len(),
        );
        msg.msg_controllen = libc::CMSG_SPACE(4 * fds.len() as u32) as _;

        let fd = stream.as_raw_fd();
        // The descriptors travel with the first sendmsg call. A short write
        // means the remainder is plain payload, so the control buffer is
        // detached before the follow-up sends.
        let mut sent = 0usize;
        loop {
            let n = libc::sendmsg(fd, &msg, libc::MSG_NOSIGNAL);
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            sent += n as usize;
            if sent >= bytes.len() {
                break;
            }
            iov.iov_base = (bytes.as_ptr() as usize + sent) as *mut libc::c_void;
            iov.iov_len = bytes.len() - sent;
            msg.msg_iov = &mut iov;
            msg.msg_control = std::ptr::null_mut();
            msg.msg_controllen = 0;
        }
    }
    Ok(())
}

/// Receive into `buf`, collecting any descriptors into `fds`.
pub fn recv_with_fds(
    stream: &UnixStream,
    buf: &mut [u8],
    fds: &mut Vec<RawFd>,
) -> io::Result<usize> {
    use std::os::fd::AsRawFd;
    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr() as *mut libc::c_void,
        iov_len: buf.len(),
    };
    // Space for several descriptors; a single read can carry more than one.
    const MAX_FDS: usize = 16;
    let mut control = vec![0u8; unsafe { libc::CMSG_SPACE(4 * MAX_FDS as u32) } as usize];
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
    // `msg_controllen` is `usize` on x86_64 but `u32` on aarch64 musl.
    msg.msg_controllen = control.len() as _;

    // SAFETY: `msg` points at `buf` and a control buffer sized for MAX_FDS.
    let n = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, 0) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "control data was truncated: too many descriptors in one message",
        ));
    }

    // SAFETY: walking the control messages the kernel wrote into `control`.
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let payload = (*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let count = payload / 4;
                let mut got = [0i32; MAX_FDS];
                std::ptr::copy_nonoverlapping(
                    libc::CMSG_DATA(cmsg),
                    got.as_mut_ptr() as *mut u8,
                    payload,
                );
                for fd in got.iter().take(count) {
                    fds.push(*fd);
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    Ok(n as usize)
}

/// The default socket path, honouring `XDG_RUNTIME_DIR` as Wayland requires.
pub fn default_socket_path() -> PathBuf {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/run/onuron".to_string());
    Path::new(&dir).join("wayland-0")
}

/// The four integer arguments shared by `wl_region.add`/`subtract` and
/// `wl_surface.damage`/`damage_buffer`: x, y, width, height.
fn rect_args(req: &Request) -> (i32, i32, i32, i32) {
    (
        req.args[0].as_i32().unwrap(),
        req.args[1].as_i32().unwrap(),
        req.args[2].as_i32().unwrap(),
        req.args[3].as_i32().unwrap(),
    )
}

/// The argument signature for a request, exposed so tests can build valid
/// messages without duplicating the table.
pub fn request_signature(kind: &ObjectKind, opcode: u16) -> Option<&'static str> {
    Some(match (kind, opcode) {
        (ObjectKind::Display, display_req::SYNC) => "n",
        (ObjectKind::Display, display_req::GET_REGISTRY) => "n",
        (ObjectKind::Registry, registry_req::BIND) => "usun",
        (ObjectKind::Registry, registry_req::DESTROY) => "",
        (ObjectKind::Compositor, compositor_req::CREATE_SURFACE) => "n",
        (ObjectKind::Compositor, compositor_req::CREATE_REGION) => "n",
        (ObjectKind::Surface, surface_req::DESTROY) => "",
        (ObjectKind::Surface, surface_req::ATTACH) => "oii",
        (ObjectKind::Surface, surface_req::DAMAGE) => "iiii",
        (ObjectKind::Surface, surface_req::FRAME) => "n",
        (ObjectKind::Surface, surface_req::SET_OPAQUE_REGION) => "o",
        (ObjectKind::Surface, surface_req::SET_INPUT_REGION) => "o",
        (ObjectKind::Surface, surface_req::COMMIT) => "",
        (ObjectKind::Surface, surface_req::SET_BUFFER_TRANSFORM) => "i",
        (ObjectKind::Surface, surface_req::SET_BUFFER_SCALE) => "i",
        (ObjectKind::Surface, surface_req::DAMAGE_BUFFER) => "iiii",
        (ObjectKind::Shm, shm_req::CREATE_POOL) => "nhi",
        (ObjectKind::ShmPool, shm_pool_req::CREATE_BUFFER) => "niiiiu",
        (ObjectKind::ShmPool, shm_pool_req::DESTROY) => "",
        (ObjectKind::ShmPool, shm_pool_req::RESIZE) => "i",
        (ObjectKind::Buffer, buffer_req::DESTROY) => "",
        (ObjectKind::Output, output_req::RELEASE) => "",
        (ObjectKind::Seat, seat_req::GET_POINTER) => "n",
        (ObjectKind::Seat, seat_req::GET_KEYBOARD) => "n",
        (ObjectKind::Seat, seat_req::GET_TOUCH) => "n",
        (ObjectKind::Seat, seat_req::RELEASE) => "",
        (ObjectKind::Pointer, pointer_req::SET_CURSOR) => "uoii",
        (ObjectKind::Pointer, pointer_req::RELEASE) => "",
        (ObjectKind::Keyboard, keyboard_req::RELEASE) => "",
        (ObjectKind::Touch, touch_req::RELEASE) => "",
        // wl_region
        (ObjectKind::Region, region_req::DESTROY) => "",
        (ObjectKind::Region, region_req::ADD) => "iiii",
        (ObjectKind::Region, region_req::SUBTRACT) => "iiii",
        // xdg_wm_base
        (ObjectKind::XdgWmBase, xdg_wm_base_req::DESTROY) => "",
        (ObjectKind::XdgWmBase, xdg_wm_base_req::CREATE_POSITIONER) => "n",
        (ObjectKind::XdgWmBase, xdg_wm_base_req::GET_XDG_SURFACE) => "no",
        (ObjectKind::XdgWmBase, xdg_wm_base_req::PONG) => "u",
        // xdg_positioner (version 1: no set_reactive/set_parent_size yet)
        (ObjectKind::XdgPositioner, xdg_positioner_req::DESTROY) => "",
        (ObjectKind::XdgPositioner, xdg_positioner_req::SET_SIZE) => "ii",
        (ObjectKind::XdgPositioner, xdg_positioner_req::SET_ANCHOR_RECT) => "iiii",
        (ObjectKind::XdgPositioner, xdg_positioner_req::SET_ANCHOR) => "u",
        (ObjectKind::XdgPositioner, xdg_positioner_req::SET_GRAVITY) => "u",
        (ObjectKind::XdgPositioner, xdg_positioner_req::SET_CONSTRAINT_ADJUSTMENT) => "u",
        (ObjectKind::XdgPositioner, xdg_positioner_req::SET_OFFSET) => "ii",
        // xdg_surface
        (ObjectKind::XdgSurface, xdg_surface_req::DESTROY) => "",
        (ObjectKind::XdgSurface, xdg_surface_req::GET_TOPLEVEL) => "n",
        (ObjectKind::XdgSurface, xdg_surface_req::GET_POPUP) => "noo",
        (ObjectKind::XdgSurface, xdg_surface_req::SET_WINDOW_GEOMETRY) => "iiii",
        (ObjectKind::XdgSurface, xdg_surface_req::ACK_CONFIGURE) => "u",
        // xdg_toplevel
        (ObjectKind::XdgToplevel, xdg_toplevel_req::DESTROY) => "",
        (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_PARENT) => "o",
        (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_TITLE) => "s",
        (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_APP_ID) => "s",
        (ObjectKind::XdgToplevel, xdg_toplevel_req::SHOW_WINDOW_MENU) => "ouii",
        (ObjectKind::XdgToplevel, xdg_toplevel_req::MOVE) => "ou",
        (ObjectKind::XdgToplevel, xdg_toplevel_req::RESIZE) => "ouu",
        (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_MAX_SIZE) => "ii",
        (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_MIN_SIZE) => "ii",
        (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_MAXIMIZED) => "",
        (ObjectKind::XdgToplevel, xdg_toplevel_req::UNSET_MAXIMIZED) => "",
        (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_FULLSCREEN) => "o",
        (ObjectKind::XdgToplevel, xdg_toplevel_req::UNSET_FULLSCREEN) => "",
        (ObjectKind::XdgToplevel, xdg_toplevel_req::SET_MINIMIZED) => "",
        // xdg_popup version 1: only destroy. grab/reposition are version 3 and
        // are deliberately absent, so a client that uses them is told the
        // method is unknown rather than silently ungrab.
        (ObjectKind::XdgPopup, xdg_popup_req::DESTROY) => "",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wayland::input::Modifiers;
    use std::io::{Read, Write};
    use std::os::fd::{FromRawFd, IntoRawFd};

    fn temp_socket(tag: &str) -> PathBuf {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("onuron-wl-{tag}-{}-{n}.sock", std::process::id()))
    }

    #[test]
    fn binds_and_removes_the_socket_on_drop() {
        let path = temp_socket("bind");
        let server = WaylandServer::bind(&path, OutputInfo::default()).unwrap();
        assert!(path.exists());
        drop(server);
        assert!(!path.exists(), "socket file should be cleaned up");
    }

    #[test]
    fn refuses_to_steal_a_path_that_already_has_a_listener() {
        let path = temp_socket("dup");
        let _first = WaylandServer::bind(&path, OutputInfo::default()).unwrap();
        let second = WaylandServer::bind(&path, OutputInfo::default());
        assert!(second.is_err(), "second bind must not silently take over");
    }

    #[test]
    fn removes_a_stale_socket_file() {
        let path = temp_socket("stale");
        // A socket file left behind by a crash has no listener.
        let listener = UnixListener::bind(&path).unwrap();
        drop(listener);
        assert!(path.exists());
        let server = WaylandServer::bind(&path, OutputInfo::default()).unwrap();
        assert!(server.path().exists());
    }

    #[test]
    fn advertises_the_expected_globals() {
        let path = temp_socket("globals");
        let server = WaylandServer::bind(&path, OutputInfo::default()).unwrap();
        let names: Vec<&str> = server
            .globals()
            .iter()
            .map(|g| g.interface.as_str())
            .collect();
        assert!(names.contains(&WL_COMPOSITOR));
        assert!(names.contains(&WL_SHM));
        assert!(names.contains(&WL_SEAT));
        assert!(names.contains(&WL_OUTPUT));
        assert!(names.contains(&XDG_WM_BASE));

        // A toolkit checks this version before it decides whether to use the
        // stable xdg-shell at all, so the version is as load-bearing as the
        // name. Popups and reactive positioners are version-gated, hence 1.
        let xdg = server
            .globals()
            .iter()
            .find(|g| g.interface == XDG_WM_BASE)
            .unwrap();
        assert_eq!(xdg.version, 1);
    }

    #[test]
    fn signature_table_covers_the_requests_clients_need() {
        assert_eq!(request_signature(&ObjectKind::Display, 1), Some("n"));
        assert_eq!(
            request_signature(&ObjectKind::Registry, registry_req::BIND),
            Some("usun")
        );
        assert_eq!(
            request_signature(&ObjectKind::Surface, surface_req::ATTACH),
            Some("oii")
        );
        assert_eq!(
            request_signature(&ObjectKind::ShmPool, shm_pool_req::CREATE_BUFFER),
            Some("niiiiu")
        );
        // The seat's child objects: set_cursor is u+o+i+i, releases are empty,
        // and a keymap's fd is an `h` (zero body bytes).
        assert_eq!(
            request_signature(&ObjectKind::Pointer, pointer_req::SET_CURSOR),
            Some("uoii")
        );
        assert_eq!(
            request_signature(&ObjectKind::Pointer, pointer_req::RELEASE),
            Some("")
        );
        assert_eq!(
            request_signature(&ObjectKind::Keyboard, keyboard_req::RELEASE),
            Some("")
        );
        // wl_region add/subtract carry x,y,width,height; destroy is empty.
        assert_eq!(
            request_signature(&ObjectKind::Region, region_req::ADD),
            Some("iiii")
        );
        assert_eq!(
            request_signature(&ObjectKind::Region, region_req::SUBTRACT),
            Some("iiii")
        );
        assert_eq!(
            request_signature(&ObjectKind::Region, region_req::DESTROY),
            Some("")
        );
        assert_eq!(request_signature(&ObjectKind::Region, 99), None);
        // An opcode nobody implements must be reported, not guessed at.
        assert_eq!(request_signature(&ObjectKind::Display, 99), None);
        assert_eq!(request_signature(&ObjectKind::Pointer, 99), None);
    }

    #[test]
    fn surface_frame_scales_to_fit_a_panel() {
        // A 2x2 checkerboard scaled up to 4x4 must reproduce the checkerboard.
        let frame = SurfaceFrame {
            key: SurfaceKey {
                client: 1,
                object: 1,
            },
            width: 2,
            height: 2,
            pixels: vec![0xFF000000, 0xFFFFFFFF, 0xFFFFFFFF, 0xFF000000],
            buffer_scale: 1,
            transform: 0,
            offset: (0, 0),
            serial: 0,
            damage: Vec::new(),
        };
        let scaled = frame.scaled_to(4, 4);
        assert_eq!(scaled.len(), 16);
        // Top-left 2x2 block came from source pixel (0,0).
        assert_eq!(scaled[0], 0xFF000000);
        assert_eq!(scaled[1], 0xFF000000);
        assert_eq!(scaled[4], 0xFF000000);
        // Top-right block came from source pixel (1,0).
        assert_eq!(scaled[2], 0xFFFFFFFF);
        assert_eq!(scaled[3], 0xFFFFFFFF);
    }

    #[test]
    fn scaled_to_handles_a_zero_sized_target() {
        let frame = SurfaceFrame {
            key: SurfaceKey {
                client: 1,
                object: 1,
            },
            width: 2,
            height: 2,
            pixels: vec![1, 2, 3, 4],
            buffer_scale: 1,
            transform: 0,
            offset: (0, 0),
            serial: 0,
            damage: Vec::new(),
        };
        assert!(frame.scaled_to(0, 0).is_empty());
        assert!(frame.scaled_to(0, 10).is_empty());
    }

    #[test]
    fn compositor_state_tracks_commit_and_destroy() {
        let mut st = CompositorState::default();
        let key = SurfaceKey {
            client: 1,
            object: 5,
        };
        let frame = SurfaceFrame {
            key,
            width: 1,
            height: 1,
            pixels: vec![0xFF112233],
            buffer_scale: 1,
            transform: 0,
            offset: (0, 0),
            serial: 1,
            damage: vec![Rect::new(0, 0, 1, 1)],
        };
        st.commit(frame.clone());
        assert_eq!(st.generation(), 1);
        assert_eq!(st.frames().len(), 1);
        assert_eq!(st.frame(key).unwrap().pixels[0], 0xFF112233);
        assert_eq!(st.take_frames().len(), 1);
        assert_eq!(st.take_damage(), vec![(key, vec![Rect::new(0, 0, 1, 1)])]);
        // Draining twice yields nothing the second time.
        assert!(st.take_frames().is_empty());

        // A second commit replaces rather than appends.
        st.commit(frame);
        assert_eq!(st.frames().len(), 1);
        assert_eq!(st.generation(), 2);

        st.destroy(key);
        assert!(st.frames().is_empty());
        assert_eq!(st.take_destroyed(), vec![key]);
    }

    #[test]
    fn default_socket_path_follows_xdg_runtime_dir() {
        // The lookup is environment-driven, so assert the shape rather than a
        // fixed value, and that the final component is the Wayland socket name.
        let p = default_socket_path();
        assert_eq!(p.file_name().unwrap(), "wayland-0");
    }

    /// A minimal but real client: connects, handshakes, creates a surface,
    /// attaches a shm buffer with known pixels, commits, and reads the events.
    ///
    /// Nothing here is mocked. The client speaks the same wire format the
    /// server parses and passes a real memfd over SCM_RIGHTS.
    struct TestClient {
        stream: UnixStream,
        buf: Vec<u8>,
        /// Descriptors received over SCM_RIGHTS and not yet claimed by a
        /// message. Only a `wl_keyboard.keymap` carries one here, so a test
        /// that expects the keymap takes whatever has arrived.
        pending_fds: Vec<RawFd>,
    }

    impl TestClient {
        fn connect(path: &Path) -> Self {
            let stream = UnixStream::connect(path).expect("connect");
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            Self {
                stream,
                buf: Vec::new(),
                pending_fds: Vec::new(),
            }
        }

        fn send(&mut self, mut enc: wire::Encoder) {
            let msg = enc.finish().unwrap();
            send_with_fds(&self.stream, &msg.bytes, &msg.fds).unwrap();
            for fd in msg.fds {
                unsafe { libc::close(fd) };
            }
        }

        /// Read one message, decoding it with `signature`.
        fn recv(&mut self, signature: &str) -> Vec<Arg> {
            let (obj, op, body, fds) = self.recv_raw_with_fds();
            let _ = (obj, op);
            wire::decode_body(signature, &body, &fds).expect("decode")
        }

        /// Read one message without decoding, returning (object, opcode, body).
        fn recv_raw(&mut self) -> (u32, u16, Vec<u8>) {
            let (obj, opcode, body, _fds) = self.recv_raw_with_fds();
            (obj, opcode, body)
        }

        /// Read one message, also returning the descriptors that arrived with
        /// it. Reading through `UnixStream::read` would make the kernel close
        /// any SCM_RIGHTS descriptor, so a test that wants the keymap must use
        /// this path.
        fn recv_raw_with_fds(&mut self) -> (u32, u16, Vec<u8>, Vec<RawFd>) {
            loop {
                if self.buf.len() >= wire::HEADER_SIZE {
                    let size = wire::declared_size(&self.buf).expect("framing");
                    if self.buf.len() >= size {
                        let msg: Vec<u8> = self.buf.drain(..size).collect();
                        let (obj, op, body) = wire::decode_message(&msg).unwrap();
                        return (
                            obj,
                            op,
                            body.to_vec(),
                            std::mem::take(&mut self.pending_fds),
                        );
                    }
                }
                let mut chunk = [0u8; 8192];
                let mut fds = Vec::new();
                let n = recv_with_fds(&self.stream, &mut chunk, &mut fds).expect("read");
                assert!(n > 0, "server closed the connection");
                self.buf.extend_from_slice(&chunk[..n]);
                self.pending_fds.extend(fds);
            }
        }
    }

    impl Drop for TestClient {
        fn drop(&mut self) {
            for fd in self.pending_fds.drain(..) {
                // SAFETY: each descriptor arrived over SCM_RIGHTS and is owned
                // by this process until closed.
                unsafe { libc::close(fd) };
            }
        }
    }

    /// Send a `wl_registry.bind`.
    fn send_bind(c: &mut TestClient, registry: u32, name: u32, iface: &str, version: u32, id: u32) {
        let mut e = wire::Encoder::begin(registry, registry_req::BIND);
        e.put_uint(name)
            .put_string(iface)
            .put_uint(version)
            .put_new_id(id);
        c.send(e);
    }

    /// Read the registry's globals until a `wl_display.sync` round trip proves
    /// the burst is over.
    ///
    /// Counting globals is fragile in exactly the way that bit this suite when
    /// `xdg_wm_base` was added: a leftover `global` event was then decoded
    /// against the next event's signature. A sync is ordered after every
    /// global, so its `delete_id` is a real end marker.
    fn drain_globals(c: &mut TestClient, registry: u32) -> Vec<Global> {
        const SYNC_ID: u32 = 0x4000_0000;
        let mut e = wire::Encoder::begin(1, display_req::GET_REGISTRY);
        e.put_new_id(registry);
        c.send(e);
        let mut e = wire::Encoder::begin(1, display_req::SYNC);
        e.put_new_id(SYNC_ID);
        c.send(e);

        let mut globals = Vec::new();
        loop {
            let (obj, op, body) = c.recv_raw();
            if obj == registry && op == registry_ev::GLOBAL {
                let args = wire::decode_body("usu", &body, &[]).unwrap();
                globals.push(Global {
                    name: args[0].as_u32().unwrap(),
                    interface: args[1].as_str().unwrap().to_string(),
                    version: args[2].as_u32().unwrap(),
                });
            }
            if obj == 1 && op == display_ev::DELETE_ID {
                return globals;
            }
        }
    }

    /// Read messages until `want` matches, skipping unrelated events such as
    /// `wl_surface.enter`.
    fn recv_until(
        c: &mut TestClient,
        want: impl Fn(u32, u16, &[u8]) -> bool,
    ) -> (u32, u16, Vec<u8>) {
        loop {
            let (obj, op, body) = c.recv_raw();
            if want(obj, op, &body) {
                return (obj, op, body);
            }
        }
    }

    /// Read one touch sample from `c`, ending at `end` (a frame or a cancel),
    /// and return the opcodes and bodies in wire order.
    fn recv_touch_sample(c: &mut TestClient, touch: u32, end: u16) -> Vec<(u16, Vec<u8>)> {
        let mut batch = Vec::new();
        loop {
            let (obj, op, body) = c.recv_raw();
            if obj != touch {
                continue;
            }
            batch.push((op, body));
            if op == end {
                return batch;
            }
        }
    }

    /// Bind `wl_compositor` (id 3) and `xdg_wm_base` (id 4).
    fn bind_compositor_and_xdg(c: &mut TestClient) -> (u32, u32) {
        let globals = drain_globals(c, 2);
        let compositor = globals
            .iter()
            .find(|g| g.interface == WL_COMPOSITOR)
            .expect("wl_compositor global")
            .name;
        let wm_base = globals
            .iter()
            .find(|g| g.interface == XDG_WM_BASE)
            .expect("xdg_wm_base global")
            .name;
        send_bind(c, 2, compositor, WL_COMPOSITOR, VERSION_COMPOSITOR, 3);
        send_bind(c, 2, wm_base, XDG_WM_BASE, VERSION_XDG_WM_BASE, 4);
        (3, 4)
    }

    /// `wl_compositor.create_surface`.
    fn create_surface(c: &mut TestClient, compositor: u32, id: u32) {
        let mut e = wire::Encoder::begin(compositor, compositor_req::CREATE_SURFACE);
        e.put_new_id(id);
        c.send(e);
    }

    /// `wl_surface.commit`.
    fn commit(c: &mut TestClient, surface: u32) {
        let e = wire::Encoder::begin(surface, surface_req::COMMIT);
        c.send(e);
    }

    /// Drive the full role chain (registry → compositor + xdg_wm_base →
    /// wl_surface → xdg_surface → xdg_toplevel), commit once without a buffer,
    /// and return the `xdg_surface.configure` serial.
    fn open_toplevel(c: &mut TestClient) -> u32 {
        let (compositor, wm_base) = bind_compositor_and_xdg(c);
        create_surface(c, compositor, 5);

        let mut e = wire::Encoder::begin(wm_base, xdg_wm_base_req::GET_XDG_SURFACE);
        e.put_new_id(6).put_object(5);
        c.send(e);
        let mut e = wire::Encoder::begin(6, xdg_surface_req::GET_TOPLEVEL);
        e.put_new_id(7);
        c.send(e);
        commit(c, 5);

        let mut serial = None;
        while serial.is_none() {
            let (obj, op, body) = c.recv_raw();
            if obj == 6 && op == xdg_surface_ev::CONFIGURE {
                serial = Some(
                    wire::decode_body("u", &body, &[]).unwrap()[0]
                        .as_u32()
                        .unwrap(),
                );
            }
        }
        serial.unwrap()
    }

    /// Whether this round's pool descriptor is still open anywhere in the
    /// process, verified by inode **and** by the magic this round wrote into
    /// the pool.
    ///
    /// Checking a specific inode rather than counting descriptors is what makes
    /// this test immune to the other tests running in parallel: their pools have
    /// different inodes and are simply not this test's business. But inodes are
    /// recycled: once the server closes this round's descriptor, a parallel
    /// test thread can hand the very same number to a brand-new file before
    /// this scan runs, which once reported a phantom leak on a freshly booted
    /// CI runner (small inode numbers, busy allocation). The magic settles it:
    /// the server rejects the request without reading the pool, so a genuinely
    /// surviving descriptor still starts with the bytes written this round,
    /// while a recycled inode does not. Descriptors that cannot be reopened
    /// through their /proc path (sockets and the like) are not ours either.
    fn inode_still_open(inode: u64, magic: &[u8]) -> bool {
        let Ok(dir) = std::fs::read_dir("/proc/self/fd") else {
            return false;
        };
        for entry in dir.filter_map(|e| e.ok()) {
            // SAFETY: fstat on a descriptor path we just listed; a vanished
            // entry simply fails and is skipped.
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            let path = entry.path();
            let Ok(cpath) = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()) else {
                continue;
            };
            if unsafe { libc::stat(cpath.as_ptr(), &mut st) } != 0 || st.st_ino as u64 != inode {
                continue;
            }
            match std::fs::read(&path) {
                Ok(bytes) if bytes.starts_with(magic) => return true,
                _ => continue,
            }
        }
        false
    }

    /// The inode of an open descriptor.
    fn inode_of(fd: RawFd) -> u64 {
        // SAFETY: fstat on a live descriptor into our own fd table.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::fstat(fd, &mut st) };
        assert_eq!(rc, 0, "fstat on the pool descriptor");
        st.st_ino as u64
    }

    /// A rejected message that carried a descriptor must not leak it.
    ///
    /// The server closes every descriptor it does not adopt, and a client that
    /// can make the server leak one fd per message can exhaust the fd table and
    /// take down the whole system service. This drives that path repeatedly and
    /// checks the descriptor count does not grow.
    #[test]
    fn rejected_messages_do_not_leak_descriptors() {
        let path = temp_socket("fdleak");
        let server = spawn_server(path.clone(), OutputInfo::default());

        /// Run the handshake up to a bound wl_shm, draining every global.
        fn bind_shm(c: &mut TestClient) {
            // Every global is drained before binding; binding while the burst
            // is still arriving would leave later events to be mistaken for
            // replies.
            let globals = drain_globals(c, 2);
            let shm_name = globals
                .iter()
                .find(|g| g.interface == WL_SHM)
                .expect("wl_shm global")
                .name;
            send_bind(c, 2, shm_name, WL_SHM, VERSION_SHM, 3);
            // Drain the two format events.
            let _ = c.recv("u");
            let _ = c.recv("u");
        }

        const ROUNDS: usize = 40;
        let mut leaked = Vec::new();
        for round in 0..ROUNDS {
            let mut c = TestClient::connect(&path);
            // Handshake far enough to own a wl_shm, then misuse it: create_pool
            // on an object that was never created. The descriptor attached here
            // must be closed by the server when it rejects the request.
            bind_shm(&mut c);

            // A fresh descriptor each round, attached to a request the server
            // must reject because object 4 was never created.
            let fd = crate::wayland::shm::create_pool_fd(4096).expect("memfd");
            // Tag the pool with a magic unique to this round. The server never
            // reads a pool it rejects, so a descriptor that survived against all
            // odds still carries it — and an inode recycled to some other
            // parallel test's file does not.
            let mut magic: Vec<u8> = b"FDLEAK-R".to_vec();
            magic.extend_from_slice(&(round as u64).to_le_bytes());
            // SAFETY: writing our own freshly created descriptor.
            let wrote = unsafe { libc::write(fd, magic.as_ptr().cast(), magic.len()) };
            assert_eq!(
                wrote,
                magic.len() as isize,
                "write the round magic into the pool descriptor"
            );
            let inode = inode_of(fd);
            let mut e = wire::Encoder::begin(4, shm_req::CREATE_POOL);
            e.put_new_id(5).put_fd(fd).put_int(4096);
            c.send(e);

            // The server should report an error and close the connection.
            let mut closed = false;
            for _ in 0..8 {
                if c.stream.read(&mut [0u8; 4096]).unwrap_or(0) == 0 {
                    closed = true;
                    break;
                }
            }
            assert!(closed, "the server should have closed the connection");

            // The descriptor this round sent must be gone. The client's copy was
            // closed by `send`, so any surviving reference is the server's.
            // (The magic check in `inode_still_open` is what distinguishes a
            // genuine survivor from an inode number recycled to another test.)
            if inode_still_open(inode, &magic) {
                leaked.push(inode);
            }
        }

        server.shutdown();

        assert!(
            leaked.is_empty(),
            "the server leaked {} of {ROUNDS} descriptors (inodes: {leaked:?})",
            leaked.len()
        );
    }

    /// `shutdown()` must stop a running accept loop even with no clients.
    ///
    /// A blocking `accept` parked the loop forever, so a compositor could not be
    /// stopped by signal: the process stayed alive, kept the socket bound, and
    /// the next start saw a busy path. The listener is now non-blocking and the
    /// loop checks `running`, so this returns promptly.
    #[test]
    fn shutdown_stops_the_accept_loop_with_no_clients() {
        let path = temp_socket("shutdown");
        let server = Arc::new(WaylandServer::bind(&path, OutputInfo::default()).unwrap());
        let s = Arc::clone(&server);

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = s.run();
            let _ = tx.send(());
        });

        // Give the loop a moment to enter `accept`.
        std::thread::sleep(std::time::Duration::from_millis(50));
        server.shutdown();

        assert!(
            rx.recv_timeout(std::time::Duration::from_secs(2)).is_ok(),
            "the accept loop did not return after shutdown(); accept() is blocking"
        );
    }

    /// Drive the server's accept loop in the background.
    fn spawn_server(path: PathBuf, output: OutputInfo) -> Arc<WaylandServer> {
        let server = Arc::new(WaylandServer::bind(&path, output).unwrap());
        let s = Arc::clone(&server);
        std::thread::spawn(move || {
            let _ = s.run();
        });
        server
    }

    /// Wait until a surface frame with the given key exists.
    fn wait_for_frame(
        state: &Arc<Mutex<CompositorState>>,
        key: SurfaceKey,
        timeout: std::time::Duration,
    ) -> Option<SurfaceFrame> {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if let Some(f) = state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .frame(key)
                .cloned()
            {
                return Some(f);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        None
    }

    #[test]
    fn real_client_creates_a_surface_and_commits_pixels() {
        let path = temp_socket("e2e");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();

        let mut client = TestClient::connect(&path);

        // 1–2. Registry, globals, and the two globals this surface needs.
        let globals = drain_globals(&mut client, 2);
        let compositor_name = globals
            .iter()
            .find(|g| g.interface == WL_COMPOSITOR)
            .unwrap()
            .name;
        let shm_name = globals.iter().find(|g| g.interface == WL_SHM).unwrap().name;

        // 3. Bind wl_compositor -> id 3
        send_bind(&mut client, 2, compositor_name, WL_COMPOSITOR, 4, 3);

        // 4. Bind wl_shm -> id 4, and read the two format events.
        send_bind(&mut client, 2, shm_name, WL_SHM, 1, 4);
        let mut formats = Vec::new();
        while formats.len() < 2 {
            let (obj, op, body) = client.recv_raw();
            if obj == 4 && op == shm_ev::FORMAT {
                let args = wire::decode_body("u", &body, &[]).unwrap();
                formats.push(args[0].as_u32().unwrap());
            }
        }
        assert!(formats.contains(&shm_format::ARGB8888));

        // 5. wl_compositor.create_surface -> id 5
        let mut e = wire::Encoder::begin(3, compositor_req::CREATE_SURFACE);
        e.put_new_id(5);
        client.send(e);

        // 6. Create a real memfd pool holding a 4x4 pattern, and send it.
        let w = 4u32;
        let h = 4u32;
        let size = w * h * 4;
        let pool_fd = super::super::shm::create_pool_fd(size).unwrap();
        // SAFETY: `pool_fd` is a live descriptor we own.
        let mut file = unsafe { std::fs::File::from_raw_fd(pool_fd) };
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let px = 0xFF00_0000u32 | (y << 8) | x;
                data.extend_from_slice(&px.to_le_bytes());
            }
        }
        file.write_all(&data).unwrap();
        file.flush().unwrap();

        // 7. wl_shm.create_pool -> id 6, passing the fd. `into_raw_fd` hands
        // ownership to the encoder, which closes it after the send.
        let mut e = wire::Encoder::begin(4, shm_req::CREATE_POOL);
        e.put_new_id(6)
            .put_fd(file.into_raw_fd())
            .put_int(size as i32);
        client.send(e);

        // 8. wl_shm_pool.create_buffer -> id 7
        let mut e = wire::Encoder::begin(6, shm_pool_req::CREATE_BUFFER);
        e.put_new_id(7)
            .put_int(0)
            .put_int(w as i32)
            .put_int(h as i32)
            .put_int((w * 4) as i32)
            .put_uint(shm_format::ARGB8888);
        client.send(e);

        // 9. wl_surface.attach + commit
        let mut e = wire::Encoder::begin(5, surface_req::ATTACH);
        e.put_object(7).put_int(0).put_int(0);
        client.send(e);

        let mut e = wire::Encoder::begin(5, surface_req::COMMIT);
        let msg = e.finish().unwrap();
        send_with_fds(&client.stream, &msg.bytes, &[]).unwrap();

        // 10. The server must have produced a frame with the exact pixels.
        let key = SurfaceKey {
            client: 1,
            object: 5,
        };
        let frame = wait_for_frame(&state, key, std::time::Duration::from_secs(5))
            .expect("server should have committed a frame");
        assert_eq!(frame.width, 4);
        assert_eq!(frame.height, 4);
        assert_eq!(frame.pixel(0, 0), 0xFF00_0000);
        assert_eq!(frame.pixel(3, 2), 0xFF00_0203);
        assert_eq!(frame.pixel(3, 3), 0xFF00_0303);

        // 11. The server must have released the buffer back to the client.
        let mut saw_release = false;
        for _ in 0..8 {
            match client.recv_raw() {
                (7, buffer_ev::RELEASE, _) => {
                    saw_release = true;
                    break;
                }
                _ => continue,
            }
        }
        assert!(
            saw_release,
            "server must send wl_buffer.release after copying"
        );

        server.shutdown();
    }

    #[test]
    fn buffer_survives_pool_destroy_until_commit() {
        // Regression: libwayland clients destroy the wl_shm_pool right
        // after create_buffer; the buffer (and its storage) must stay
        // valid until the buffer itself is destroyed. Dropping the
        // pool at DESTROY made the Waydroid hwcomposer's first commit
        // fail with "buffer refers to a pool that is gone".
        let path = temp_socket("pooldestroy");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();

        let mut client = TestClient::connect(&path);
        let globals = drain_globals(&mut client, 2);
        let compositor_name = globals
            .iter()
            .find(|g| g.interface == WL_COMPOSITOR)
            .unwrap()
            .name;
        let shm_name = globals.iter().find(|g| g.interface == WL_SHM).unwrap().name;
        send_bind(&mut client, 2, compositor_name, WL_COMPOSITOR, 4, 3);
        send_bind(&mut client, 2, shm_name, WL_SHM, 1, 4);
        let mut formats = Vec::new();
        while formats.len() < 2 {
            let (obj, op, body) = client.recv_raw();
            if obj == 4 && op == shm_ev::FORMAT {
                let args = wire::decode_body("u", &body, &[]).unwrap();
                formats.push(args[0].as_u32().unwrap());
            }
        }
        let mut e = wire::Encoder::begin(3, compositor_req::CREATE_SURFACE);
        e.put_new_id(5);
        client.send(e);

        let (w, h) = (4u32, 4u32);
        let size = w * h * 4;
        let pool_fd = super::super::shm::create_pool_fd(size).unwrap();
        // SAFETY: `pool_fd` is a live descriptor we own.
        let mut file = unsafe { std::fs::File::from_raw_fd(pool_fd) };
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&(0xFF00_0000u32 | (y << 8) | x).to_le_bytes());
            }
        }
        file.write_all(&data).unwrap();
        file.flush().unwrap();

        let mut e = wire::Encoder::begin(4, shm_req::CREATE_POOL);
        e.put_new_id(6)
            .put_fd(file.into_raw_fd())
            .put_int(size as i32);
        client.send(e);

        let mut e = wire::Encoder::begin(6, shm_pool_req::CREATE_BUFFER);
        e.put_new_id(7)
            .put_int(0)
            .put_int(w as i32)
            .put_int(h as i32)
            .put_int((w * 4) as i32)
            .put_uint(shm_format::ARGB8888);
        client.send(e);

        // The pool object goes away BEFORE attach/commit, as real
        // clients do.
        let e = wire::Encoder::begin(6, shm_pool_req::DESTROY)
            .finish()
            .unwrap();
        send_with_fds(&client.stream, &e.bytes, &[]).unwrap();

        let mut e = wire::Encoder::begin(5, surface_req::ATTACH);
        e.put_object(7).put_int(0).put_int(0);
        client.send(e);

        let e = wire::Encoder::begin(5, surface_req::COMMIT)
            .finish()
            .unwrap();
        send_with_fds(&client.stream, &e.bytes, &[]).unwrap();

        let key = SurfaceKey {
            client: 1,
            object: 5,
        };
        let frame = wait_for_frame(&state, key, std::time::Duration::from_secs(5))
            .expect("buffer from a destroyed pool must still commit");
        assert_eq!(frame.pixel(3, 3), 0xFF00_0303);

        server.shutdown();
    }

    #[test]
    fn real_client_sync_round_trips_a_callback() {
        let path = temp_socket("sync");
        let server = spawn_server(path.clone(), OutputInfo::default());

        let mut client = TestClient::connect(&path);
        let mut e = wire::Encoder::begin(1, display_req::SYNC);
        e.put_new_id(2);
        client.send(e);

        // wl_callback.done(callback_data) then wl_display.delete_id.
        let args = client.recv("u");
        assert_eq!(args[0].as_u32(), Some(0));
        let (obj, op, _) = client.recv_raw();
        assert_eq!((obj, op), (1, display_ev::DELETE_ID));

        server.shutdown();
    }

    #[test]
    fn frame_callback_completes_without_commit() {
        let path = temp_socket("framecb");
        let server = spawn_server(path.clone(), OutputInfo::default());

        let mut client = TestClient::connect(&path);
        let (compositor, _wm_base) = bind_compositor_and_xdg(&mut client);
        create_surface(&mut client, compositor, 5);

        // Request a frame callback but never commit: a vsync-throttled
        // client waits for this done before drawing its first frame,
        // so completion must not depend on a commit arriving first
        // (measured stall: Waydroid hwcomposer under this server).
        let started = Instant::now();
        let mut e = wire::Encoder::begin(5, surface_req::FRAME);
        e.put_new_id(6);
        client.send(e);
        let (obj, op, body) = recv_until(&mut client, |o, p, _| o == 6 && p == callback_ev::DONE);
        assert_eq!((obj, op), (6, callback_ev::DONE));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "frame callback took {:?}",
            started.elapsed()
        );
        let args = wire::decode_body("u", &body, &[]).unwrap();
        assert!(args[0].as_u32().is_some());
        let (obj, op, _) = recv_until(&mut client, |o, p, _| o == 1 && p == display_ev::DELETE_ID);
        assert_eq!((obj, op), (1, display_ev::DELETE_ID));

        // The connection is still usable afterwards.
        let mut e = wire::Encoder::begin(1, display_req::SYNC);
        e.put_new_id(7);
        client.send(e);
        let _ = client.recv("u");

        server.shutdown();
    }

    #[test]
    fn surface_created_before_output_bind_gets_enter_on_bind() {
        let path = temp_socket("enterlate");
        let server = spawn_server(path.clone(), OutputInfo::default());

        let mut client = TestClient::connect(&path);
        let globals = drain_globals(&mut client, 2);
        let compositor = globals
            .iter()
            .find(|g| g.interface == WL_COMPOSITOR)
            .expect("wl_compositor global")
            .name;
        let output = globals
            .iter()
            .find(|g| g.interface == WL_OUTPUT)
            .expect("wl_output global")
            .name;
        send_bind(
            &mut client,
            2,
            compositor,
            WL_COMPOSITOR,
            VERSION_COMPOSITOR,
            3,
        );
        // Surface first, output second: no enter(0) may be emitted at
        // creation (0 is not a bound output object).
        create_surface(&mut client, 3, 5);
        send_bind(&mut client, 2, output, WL_OUTPUT, VERSION_OUTPUT, 6);
        // Output bind emits geometry/mode/scale/done on 6, then the
        // deferred enter for the pre-existing surface 5.
        let (obj, op, body) = recv_until(&mut client, |o, p, _| o == 5 && p == surface_ev::ENTER);
        assert_eq!((obj, op), (5, surface_ev::ENTER));
        let args = wire::decode_body("o", &body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(6));

        server.shutdown();
    }

    #[test]
    fn server_rejects_a_buffer_that_exceeds_its_pool() {
        let path = temp_socket("badbuf");
        let server = spawn_server(path.clone(), OutputInfo::default());

        let mut client = TestClient::connect(&path);

        // Get registry and bind shm.
        let globals = drain_globals(&mut client, 2);
        let shm_name = globals.iter().find(|g| g.interface == WL_SHM).unwrap().name;
        send_bind(&mut client, 2, shm_name, WL_SHM, 1, 4);
        for _ in 0..2 {
            client.recv_raw();
        }

        // A 64-byte pool, then a buffer claiming to be 64x64.
        let pool_fd = super::super::shm::create_pool_fd(64).unwrap();
        let mut e = wire::Encoder::begin(4, shm_req::CREATE_POOL);
        e.put_new_id(6).put_fd(pool_fd).put_int(64);
        client.send(e);

        let mut e = wire::Encoder::begin(6, shm_pool_req::CREATE_BUFFER);
        e.put_new_id(7)
            .put_int(0)
            .put_int(64)
            .put_int(64)
            .put_int(256)
            .put_uint(shm_format::ARGB8888);
        client.send(e);

        // The server must send wl_display.error and then close, rather than
        // reading past the mapping.
        let mut chunk = [0u8; 4096];
        let mut got_error = false;
        let mut closed = false;
        for _ in 0..40 {
            match client.stream.read(&mut chunk) {
                Ok(0) => {
                    closed = true;
                    break;
                }
                Ok(n) => client.buf.extend_from_slice(&chunk[..n]),
                Err(_) => {
                    closed = true;
                    break;
                }
            }
            while client.buf.len() >= wire::HEADER_SIZE {
                let size = match wire::declared_size(&client.buf) {
                    Ok(s) => s,
                    Err(_) => break,
                };
                if client.buf.len() < size {
                    break;
                }
                let msg: Vec<u8> = client.buf.drain(..size).collect();
                let (obj, op, _) = wire::decode_message(&msg).unwrap();
                if obj == 1 && op == display_ev::ERROR {
                    got_error = true;
                }
            }
            if got_error && closed {
                break;
            }
        }
        assert!(
            got_error,
            "an oversized buffer must produce wl_display.error"
        );
        assert!(
            closed,
            "the server must close the connection after the error"
        );

        server.shutdown();
    }

    // ─── xdg-shell ───────────────────────────────────────────────────────────

    /// A configure sequence must be `xdg_toplevel.configure` first and
    /// `xdg_surface.configure` last, with a serial the client can ack.
    #[test]
    fn xdg_toplevel_is_configured_after_a_bufferless_commit() {
        let path = temp_socket("xdg-configure");
        let output = OutputInfo {
            width: 720,
            height: 1280,
            refresh_mhz: 60_000,
        };
        let server = spawn_server(path.clone(), output);
        let mut client = TestClient::connect(&path);
        let (compositor, wm_base) = bind_compositor_and_xdg(&mut client);
        create_surface(&mut client, compositor, 5);

        let mut e = wire::Encoder::begin(wm_base, xdg_wm_base_req::GET_XDG_SURFACE);
        e.put_new_id(6).put_object(5);
        client.send(e);
        let mut e = wire::Encoder::begin(6, xdg_surface_req::GET_TOPLEVEL);
        e.put_new_id(7);
        client.send(e);
        commit(&mut client, 5);

        // Collect the two configure events in arrival order (skipping the
        // surface.enter sent at surface creation).
        let mut sequence = Vec::new();
        while sequence.len() < 2 {
            let (obj, op, body) = client.recv_raw();
            if op == xdg_toplevel_ev::CONFIGURE && obj == 7 {
                sequence.push(("toplevel", body));
            } else if op == xdg_surface_ev::CONFIGURE && obj == 6 {
                sequence.push(("surface", body));
            }
        }
        assert_eq!(
            sequence[0].0, "toplevel",
            "xdg_toplevel.configure must precede xdg_surface.configure"
        );
        assert_eq!(sequence[1].0, "surface");

        let args = wire::decode_body("iia", &sequence[0].1, &[]).unwrap();
        assert_eq!(
            args[0].as_i32(),
            Some(720),
            "configured to the output width"
        );
        assert_eq!(args[1].as_i32(), Some(1280));
        assert!(
            args[2].as_array().unwrap().is_empty(),
            "no window state is claimed"
        );

        let serial = wire::decode_body("u", &sequence[1].1, &[]).unwrap()[0]
            .as_u32()
            .unwrap();
        assert!(serial > 0, "configure carries a usable serial");

        server.shutdown();
    }

    /// One configure per ack cycle: a second bufferless commit while the first
    /// configure is unacked must not send another one, and an ack must open the
    /// door for exactly one new configure with a fresh serial.
    #[test]
    fn xdg_configure_is_sent_once_per_ack_cycle() {
        const SYNC_ID: u32 = 0x4000_0000;
        let path = temp_socket("xdg-ack");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let mut client = TestClient::connect(&path);
        let first = open_toplevel(&mut client);

        // A second bufferless commit before acking must not configure again.
        commit(&mut client, 5);
        let mut e = wire::Encoder::begin(6, xdg_surface_req::ACK_CONFIGURE);
        e.put_uint(first);
        client.send(e);
        commit(&mut client, 5);

        // A sync after the ack+commit bounds the window: any configure the
        // server emitted for the second commit arrives before the sync reply.
        let mut e = wire::Encoder::begin(1, display_req::SYNC);
        e.put_new_id(SYNC_ID);
        client.send(e);

        let mut serials = Vec::new();
        loop {
            let (obj, op, body) = client.recv_raw();
            if obj == 6 && op == xdg_surface_ev::CONFIGURE {
                serials.push(
                    wire::decode_body("u", &body, &[]).unwrap()[0]
                        .as_u32()
                        .unwrap(),
                );
            }
            if obj == 1 && op == display_ev::DELETE_ID {
                break;
            }
        }
        assert_eq!(
            serials.len(),
            1,
            "exactly one configure per ack cycle, got {serials:?}"
        );
        assert_ne!(serials[0], first, "the new cycle uses a new serial");

        server.shutdown();
    }

    /// Acking a serial that was never sent is `xdg_surface.invalid_serial`, and
    /// the offending object named in `wl_display.error` is the xdg_surface.
    #[test]
    fn xdg_ack_with_an_unknown_serial_is_a_protocol_error() {
        let path = temp_socket("xdg-badack");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let mut client = TestClient::connect(&path);
        let serial = open_toplevel(&mut client);

        let mut e = wire::Encoder::begin(6, xdg_surface_req::ACK_CONFIGURE);
        e.put_uint(serial.wrapping_add(7));
        client.send(e);

        let (obj, op, body) = recv_until(&mut client, |o, op, _| o == 1 && op == display_ev::ERROR);
        assert_eq!((obj, op), (1, display_ev::ERROR));
        let args = wire::decode_body("ous", &body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(6), "error names the xdg_surface");
        assert_eq!(
            args[1].as_u32(),
            Some(xdg_surface_error::INVALID_SERIAL),
            "code is invalid_serial"
        );

        server.shutdown();
    }

    /// A ping emitted by the compositor reaches the client, and the client's
    /// pong is accepted: the connection still answers a later sync.
    #[test]
    fn xdg_ping_is_answered_by_pong_without_an_error() {
        const SYNC_ID: u32 = 0x4000_0000;
        let path = temp_socket("xdg-ping");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let mut client = TestClient::connect(&path);
        let (_compositor, wm_base) = bind_compositor_and_xdg(&mut client);

        // This is the first connection to a fresh server, so its id is 1.
        server
            .ping(1, wm_base, 4242)
            .expect("the compositor can reach a connected client");

        let (obj, op, body) = recv_until(&mut client, |o, op, _| {
            o == wm_base && op == xdg_wm_base_ev::PING
        });
        assert_eq!((obj, op), (wm_base, xdg_wm_base_ev::PING));
        assert_eq!(
            wire::decode_body("u", &body, &[]).unwrap()[0].as_u32(),
            Some(4242)
        );

        let mut e = wire::Encoder::begin(wm_base, xdg_wm_base_req::PONG);
        e.put_uint(4242);
        client.send(e);
        let mut e = wire::Encoder::begin(1, display_req::SYNC);
        e.put_new_id(SYNC_ID);
        client.send(e);

        // If the pong had been rejected the server would have closed the
        // connection after a display error instead of completing this sync.
        let (obj, op, _) = recv_until(&mut client, |o, op, _| {
            o == 1 && op == display_ev::DELETE_ID
        });
        assert_eq!((obj, op), (1, display_ev::DELETE_ID));

        server.shutdown();
    }

    /// A client over an in-memory socket pair, for dispatch-level tests that do
    /// not need the accept loop.
    fn bare_client() -> (Client, UnixStream) {
        let (server_side, client_side) = UnixStream::pair().unwrap();
        let write = Arc::new(Mutex::new(server_side.try_clone().unwrap()));
        let mut c = Client {
            id: 1,
            stream: server_side,
            write,
            objects: HashMap::new(),
            surfaces: HashMap::new(),
            regions: HashMap::new(),
            pools: HashMap::new(),
            buffers: HashMap::new(),
            callbacks: Vec::new(),
            next_frame_at: Instant::now(),
            bound: Vec::new(),
            xdg_surfaces: HashMap::new(),
            xdg_toplevels: HashMap::new(),
            xdg_positioners: HashMap::new(),
            xdg_popups: HashMap::new(),
            last_pong: None,
            serial: 0,
            input: Arc::new(Mutex::new(InputState::default())),
            popups: Arc::new(Mutex::new(HashSet::new())),
        };
        c.objects.insert(1, ObjectKind::Display);
        (c, client_side)
    }

    fn dispatch_request(
        c: &mut Client,
        object: u32,
        opcode: u16,
        args: Vec<Arg>,
    ) -> Result<(), ProtocolError> {
        let state = Arc::new(Mutex::new(CompositorState::default()));
        c.dispatch(
            Request {
                object,
                opcode,
                args,
                fds: Vec::new(),
            },
            &state,
            &[],
            OutputInfo::default(),
        )
    }

    /// Dispatch-level assertions: metadata is really stored, and destroying a
    /// role or its xdg_surface leaves no id naming a dead object.
    #[test]
    fn xdg_toplevel_metadata_is_stored_and_destroy_clears_the_chain() {
        let (mut c, _peer) = bare_client();
        c.objects.insert(3, ObjectKind::Compositor);
        dispatch_request(
            &mut c,
            3,
            compositor_req::CREATE_SURFACE,
            vec![Arg::NewId(5)],
        )
        .unwrap();

        c.objects.insert(4, ObjectKind::XdgWmBase);
        dispatch_request(
            &mut c,
            4,
            xdg_wm_base_req::GET_XDG_SURFACE,
            vec![Arg::NewId(6), Arg::Object(5)],
        )
        .unwrap();
        dispatch_request(
            &mut c,
            6,
            xdg_surface_req::GET_TOPLEVEL,
            vec![Arg::NewId(7)],
        )
        .unwrap();

        dispatch_request(
            &mut c,
            7,
            xdg_toplevel_req::SET_TITLE,
            vec![Arg::Str("Notes".into())],
        )
        .unwrap();
        dispatch_request(
            &mut c,
            7,
            xdg_toplevel_req::SET_APP_ID,
            vec![Arg::Str("org.onuron.notes".into())],
        )
        .unwrap();
        dispatch_request(
            &mut c,
            7,
            xdg_toplevel_req::SET_MIN_SIZE,
            vec![Arg::Int(320), Arg::Int(240)],
        )
        .unwrap();
        dispatch_request(
            &mut c,
            7,
            xdg_toplevel_req::SET_MAX_SIZE,
            vec![Arg::Int(1920), Arg::Int(1080)],
        )
        .unwrap();

        {
            let t = &c.xdg_toplevels[&7];
            assert_eq!(t.xdg_surface, 6);
            assert_eq!(t.title, "Notes");
            assert_eq!(t.app_id, "org.onuron.notes");
            assert_eq!(t.min_size, (320, 240));
            assert_eq!(t.max_size, (1920, 1080));
        }

        // A second role object on the same xdg_surface is refused.
        let err = dispatch_request(
            &mut c,
            6,
            xdg_surface_req::GET_TOPLEVEL,
            vec![Arg::NewId(8)],
        )
        .unwrap_err();
        assert_eq!(err.code, xdg_surface_error::ALREADY_CONSTRUCTED);

        // A second role on the same xdg_surface is refused before anything
        // else: popup creation goes through the same role check.
        let err = dispatch_request(
            &mut c,
            6,
            xdg_surface_req::GET_POPUP,
            vec![Arg::NewId(9), Arg::Object(0), Arg::Object(0)],
        )
        .unwrap_err();
        assert_eq!(err.code, xdg_surface_error::ALREADY_CONSTRUCTED);

        // A same-surface xdg_surface is the wm_base `role` error.
        let err = dispatch_request(
            &mut c,
            4,
            xdg_wm_base_req::GET_XDG_SURFACE,
            vec![Arg::NewId(10), Arg::Object(5)],
        )
        .unwrap_err();
        assert_eq!(err.code, xdg_wm_base_error::ROLE);

        // A positioner is accepted, validated, and destroyable.
        dispatch_request(
            &mut c,
            4,
            xdg_wm_base_req::CREATE_POSITIONER,
            vec![Arg::NewId(11)],
        )
        .unwrap();
        dispatch_request(
            &mut c,
            11,
            xdg_positioner_req::SET_SIZE,
            vec![Arg::Int(100), Arg::Int(50)],
        )
        .unwrap();
        assert_eq!(c.xdg_positioners[&11].size, (100, 50));
        let err = dispatch_request(
            &mut c,
            11,
            xdg_positioner_req::SET_SIZE,
            vec![Arg::Int(0), Arg::Int(50)],
        )
        .unwrap_err();
        assert_eq!(err.code, xdg_positioner_error::INVALID_INPUT);
        dispatch_request(&mut c, 11, xdg_positioner_req::DESTROY, vec![]).unwrap();
        assert!(!c.objects.contains_key(&11));

        // Destroying the wm_base while an xdg_surface it created is alive is
        // defunct_surfaces.
        let err = dispatch_request(&mut c, 4, xdg_wm_base_req::DESTROY, vec![]).unwrap_err();
        assert_eq!(err.code, xdg_wm_base_error::DEFUNCT_SURFACES);

        // Destroying the toplevel removes the role and its id; using the old
        // id is an unknown-object error, never a stale lookup.
        dispatch_request(&mut c, 7, xdg_toplevel_req::DESTROY, vec![]).unwrap();
        assert!(!c.objects.contains_key(&7));
        assert!(!c.xdg_toplevels.contains_key(&7));
        assert_eq!(c.xdg_surfaces[&6].role, None);
        let err = dispatch_request(
            &mut c,
            7,
            xdg_toplevel_req::SET_TITLE,
            vec![Arg::Str("late".into())],
        )
        .unwrap_err();
        assert_eq!(err.code, display_error::INVALID_OBJECT);

        // Double destroy of the xdg_surface is an error too.
        dispatch_request(&mut c, 6, xdg_surface_req::DESTROY, vec![]).unwrap();
        let err = dispatch_request(&mut c, 6, xdg_surface_req::DESTROY, vec![]).unwrap_err();
        assert_eq!(err.code, display_error::INVALID_OBJECT);

        // With no children left, the wm_base can be destroyed.
        dispatch_request(&mut c, 4, xdg_wm_base_req::DESTROY, vec![]).unwrap();
        assert!(!c.objects.contains_key(&4));
    }

    /// Destroying an xdg_toplevel must not leave the xdg_surface configured
    /// against a dead role: the next bufferless commit has to start a fresh
    /// configure cycle.
    #[test]
    fn xdg_role_destroy_resets_the_configure_cycle() {
        let path = temp_socket("xdg-recreate");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let mut client = TestClient::connect(&path);
        let first = open_toplevel(&mut client);

        // Destroy the role, create a new one on the same xdg_surface, and
        // commit again: the client must be configured without first acking the
        // old serial.
        let e = wire::Encoder::begin(7, xdg_toplevel_req::DESTROY);
        client.send(e);
        let mut e = wire::Encoder::begin(6, xdg_surface_req::GET_TOPLEVEL);
        e.put_new_id(8);
        client.send(e);
        commit(&mut client, 5);

        let (obj, op, body) = recv_until(&mut client, |o, op, _| {
            o == 6 && op == xdg_surface_ev::CONFIGURE
        });
        assert_eq!((obj, op), (6, xdg_surface_ev::CONFIGURE));
        let second = wire::decode_body("u", &body, &[]).unwrap()[0]
            .as_u32()
            .unwrap();
        assert_ne!(second, first);

        server.shutdown();
    }

    // ─── pointer and keyboard input ──────────────────────────────────────────

    /// The object ids these tests use for the seat and its children. They are
    /// deliberately distinct from the compositor/shm/xdg ids the other helpers
    /// pick, so one client can bind everything.
    const SEAT_ID: u32 = 8;
    const POINTER_ID: u32 = 9;
    const KEYBOARD_ID: u32 = 10;
    const TOUCH_ID: u32 = 11;
    const SURFACE_ID: u32 = 5;

    /// Bind `wl_compositor`, `wl_shm` and `wl_seat` in one go.
    ///
    /// Returns `(compositor, shm, seat, capabilities)`. The capabilities are
    /// the ones the server sent on bind, so a test asserting them is reading
    /// the wire, not the server's internal state.
    fn bind_core(c: &mut TestClient) -> (u32, u32, u32, u32) {
        let globals = drain_globals(c, 2);
        let name = |iface: &str| {
            globals
                .iter()
                .find(|g| g.interface == iface)
                .unwrap_or_else(|| panic!("missing global {iface}"))
                .name
        };
        send_bind(
            c,
            2,
            name(WL_COMPOSITOR),
            WL_COMPOSITOR,
            VERSION_COMPOSITOR,
            3,
        );
        send_bind(c, 2, name(WL_SHM), WL_SHM, VERSION_SHM, 4);
        send_bind(c, 2, name(WL_SEAT), WL_SEAT, VERSION_SEAT, SEAT_ID);

        let mut formats = 0;
        let mut capabilities = None;
        let mut named = false;
        while formats < 2 || capabilities.is_none() || !named {
            let (obj, op, body) = c.recv_raw();
            match (obj, op) {
                (4, shm_ev::FORMAT) => formats += 1,
                (SEAT_ID, seat_ev::CAPABILITIES) => {
                    capabilities = Some(
                        wire::decode_body("u", &body, &[]).unwrap()[0]
                            .as_u32()
                            .unwrap(),
                    );
                }
                (SEAT_ID, seat_ev::NAME) => named = true,
                _ => {}
            }
        }
        (3, 4, SEAT_ID, capabilities.unwrap())
    }

    fn get_pointer(c: &mut TestClient, seat: u32, id: u32) {
        let mut e = wire::Encoder::begin(seat, seat_req::GET_POINTER);
        e.put_new_id(id);
        c.send(e);
    }

    fn get_keyboard(c: &mut TestClient, seat: u32, id: u32) {
        let mut e = wire::Encoder::begin(seat, seat_req::GET_KEYBOARD);
        e.put_new_id(id);
        c.send(e);
    }

    fn get_touch(c: &mut TestClient, seat: u32, id: u32) {
        let mut e = wire::Encoder::begin(seat, seat_req::GET_TOUCH);
        e.put_new_id(id);
        c.send(e);
    }

    /// Read the keymap event that `get_keyboard` sends first, returning the
    /// descriptor and the size argument. The descriptor is owned by the caller.
    fn read_keymap(c: &mut TestClient, keyboard: u32) -> (RawFd, u32) {
        let (obj, op, body, fds) = c.recv_raw_with_fds();
        assert_eq!((obj, op), (keyboard, keyboard_ev::KEYMAP));
        let args = wire::decode_body("uhu", &body, &fds).unwrap();
        assert_eq!(
            args[0].as_u32(),
            Some(keyboard_keymap_format::XKB_V1),
            "the server must send an XKB v1 keymap, not an empty one"
        );
        (
            args[1].as_fd().expect("keymap descriptor"),
            args[2].as_u32().unwrap(),
        )
    }

    /// Create a surface and commit a 1x1 opaque frame, waiting until the
    /// compositor has the pixels. Injection refuses to focus an unmapped
    /// surface, so a focus test needs a real commit.
    fn commit_surface_and_wait(
        c: &mut TestClient,
        state: &Arc<Mutex<CompositorState>>,
        surface: u32,
        shm: u32,
        key: SurfaceKey,
    ) {
        const POOL: u32 = 0x300;
        const BUFFER: u32 = 0x301;
        let fd = super::super::shm::create_pool_fd(4).unwrap();
        let mut e = wire::Encoder::begin(shm, shm_req::CREATE_POOL);
        e.put_new_id(POOL).put_fd(fd).put_int(4);
        c.send(e);

        let mut e = wire::Encoder::begin(POOL, shm_pool_req::CREATE_BUFFER);
        e.put_new_id(BUFFER)
            .put_int(0)
            .put_int(1)
            .put_int(1)
            .put_int(4)
            .put_uint(shm_format::ARGB8888);
        c.send(e);

        let mut e = wire::Encoder::begin(surface, surface_req::ATTACH);
        e.put_object(BUFFER).put_int(0).put_int(0);
        c.send(e);
        commit(c, surface);

        wait_for_frame(state, key, std::time::Duration::from_secs(5))
            .expect("the compositor should have committed the 1x1 frame");
    }

    /// Send a sync and return only after its `delete_id`. Everything the server
    /// did before the sync has arrived by then, so the messages skipped on the
    /// way are the complete set in that window.
    fn collect_until_sync(c: &mut TestClient) -> Vec<(u32, u16)> {
        const SYNC_ID: u32 = 0x4000_0000;
        let mut e = wire::Encoder::begin(1, display_req::SYNC);
        e.put_new_id(SYNC_ID);
        c.send(e);

        let mut seen = Vec::new();
        loop {
            let (obj, op, _) = c.recv_raw();
            if obj == 1 && op == display_ev::DELETE_ID {
                return seen;
            }
            seen.push((obj, op));
        }
    }

    /// Install a real shm pool + buffer holding `pixels` and return its id.
    fn install_buffer(
        c: &mut TestClient,
        shm: u32,
        pool: u32,
        buffer: u32,
        w: u32,
        h: u32,
        pixels: &[u32],
    ) {
        assert_eq!(pixels.len(), (w * h) as usize);
        let size = w * h * 4;
        let fd = super::super::shm::create_pool_fd(size).unwrap();
        // SAFETY: `fd` is a live descriptor we own.
        let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
        let mut data = Vec::with_capacity(size as usize);
        for px in pixels {
            data.extend_from_slice(&px.to_le_bytes());
        }
        file.write_all(&data).unwrap();
        file.flush().unwrap();

        let mut e = wire::Encoder::begin(shm, shm_req::CREATE_POOL);
        e.put_new_id(pool)
            .put_fd(file.into_raw_fd())
            .put_int(size as i32);
        c.send(e);

        let mut e = wire::Encoder::begin(pool, shm_pool_req::CREATE_BUFFER);
        e.put_new_id(buffer)
            .put_int(0)
            .put_int(w as i32)
            .put_int(h as i32)
            .put_int((w * 4) as i32)
            .put_uint(shm_format::ARGB8888);
        c.send(e);
    }

    /// Send one of the four-int rectangle requests.
    fn send_rect(c: &mut TestClient, object: u32, opcode: u16, x: i32, y: i32, w: i32, h: i32) {
        let mut e = wire::Encoder::begin(object, opcode);
        e.put_int(x).put_int(y).put_int(w).put_int(h);
        c.send(e);
    }

    fn wait_for_serial(
        state: &Arc<Mutex<CompositorState>>,
        key: SurfaceKey,
        serial: u64,
    ) -> SurfaceFrame {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut last = None;
        while std::time::Instant::now() < deadline {
            if let Some(f) = state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .frame(key)
                .cloned()
            {
                last = Some(f.serial);
                if f.serial == serial {
                    return f;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("the compositor never committed serial {serial} for {key:?}; last was {last:?}");
    }

    #[test]
    fn damage_accumulates_until_commit_and_a_size_change_damages_everything() {
        let path = temp_socket("damage-state");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();
        let mut c = TestClient::connect(&path);
        let (compositor, shm, _seat, _caps) = bind_core(&mut c);
        create_surface(&mut c, compositor, SURFACE_ID);

        const POOL_A: u32 = 0x310;
        const BUF_A: u32 = 0x311;
        const POOL_B: u32 = 0x312;
        const BUF_B: u32 = 0x313;
        let key = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        let pixels: Vec<u32> = (0..16).map(|i| 0xFF00_0000 | i).collect();
        install_buffer(&mut c, shm, POOL_A, BUF_A, 4, 4, &pixels);

        // 1. The first commit of a buffer damages the whole buffer, whatever
        // the client says: there is no previous frame to compare against.
        let mut e = wire::Encoder::begin(SURFACE_ID, surface_req::ATTACH);
        e.put_object(BUF_A).put_int(0).put_int(0);
        c.send(e);
        send_rect(&mut c, SURFACE_ID, surface_req::DAMAGE, 1, 1, 2, 2);
        commit(&mut c, SURFACE_ID);
        let first = wait_for_frame(&state, key, std::time::Duration::from_secs(5))
            .expect("the first buffer commit should produce a frame");
        // The handshake's `sync` already advanced the server serial, so the
        // rest of this test is relative to whatever the first commit used.
        let base = first.serial;
        assert_eq!(first.damage, vec![Rect::new(0, 0, 4, 4)]);

        // 2. Same-size commit: only the declared rectangle.
        send_rect(&mut c, SURFACE_ID, surface_req::DAMAGE, 1, 1, 2, 2);
        commit(&mut c, SURFACE_ID);
        let second = wait_for_serial(&state, key, base + 1);
        assert_eq!(second.damage, vec![Rect::new(1, 1, 2, 2)]);

        // 3. Surface-local damage and buffer-local damage accumulate.
        send_rect(&mut c, SURFACE_ID, surface_req::DAMAGE, 0, 0, 1, 1);
        send_rect(&mut c, SURFACE_ID, surface_req::DAMAGE_BUFFER, 2, 2, 1, 1);
        commit(&mut c, SURFACE_ID);
        let third = wait_for_serial(&state, key, base + 2);
        assert_eq!(
            third.damage,
            vec![Rect::new(2, 2, 1, 1), Rect::new(0, 0, 1, 1)]
        );

        // 4. A commit with no damage declares nothing changed.
        commit(&mut c, SURFACE_ID);
        let fourth = wait_for_serial(&state, key, base + 3);
        assert!(fourth.damage.is_empty());

        // 5. Attaching a buffer with a new size damages the new area, even
        // though the client only declared one pixel.
        install_buffer(&mut c, shm, POOL_B, BUF_B, 2, 2, &[0xFFAA0000; 4]);
        let mut e = wire::Encoder::begin(SURFACE_ID, surface_req::ATTACH);
        e.put_object(BUF_B).put_int(0).put_int(0);
        c.send(e);
        send_rect(&mut c, SURFACE_ID, surface_req::DAMAGE, 0, 0, 1, 1);
        commit(&mut c, SURFACE_ID);
        let fifth = wait_for_serial(&state, key, base + 4);
        assert_eq!(fifth.damage, vec![Rect::new(0, 0, 2, 2)]);
        assert_eq!((fifth.width, fifth.height), (2, 2));

        server.shutdown();
    }

    #[test]
    fn region_requests_are_applied_and_a_non_region_argument_is_refused() {
        let path = temp_socket("region");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let mut c = TestClient::connect(&path);
        let (compositor, _shm, _seat, _caps) = bind_core(&mut c);
        create_surface(&mut c, compositor, SURFACE_ID);

        const REGION: u32 = 0x220;
        let mut e = wire::Encoder::begin(compositor, compositor_req::CREATE_REGION);
        e.put_new_id(REGION);
        c.send(e);
        // Negative coordinates are legal; a non-positive size is ignored.
        send_rect(&mut c, REGION, region_req::ADD, -4, 30, 200, 120);
        send_rect(&mut c, REGION, region_req::ADD, 0, 0, 0, 10);
        send_rect(&mut c, REGION, region_req::SUBTRACT, 0, 0, 10, 10);

        let mut e = wire::Encoder::begin(SURFACE_ID, surface_req::SET_OPAQUE_REGION);
        e.put_object(REGION);
        c.send(e);
        // A null region clears it.
        let mut e = wire::Encoder::begin(SURFACE_ID, surface_req::SET_INPUT_REGION);
        e.put_object(0);
        c.send(e);

        let e = wire::Encoder::begin(REGION, region_req::DESTROY);
        c.send(e);
        commit(&mut c, SURFACE_ID);

        // No error was owed for any of that.
        let seen = collect_until_sync(&mut c);
        assert!(
            !seen
                .iter()
                .any(|(obj, op)| *obj == 1 && *op == display_ev::ERROR),
            "region requests produced a protocol error: {seen:?}"
        );

        // A wl_surface is not a wl_region. The surfaceless object id must be
        // refused with a protocol error rather than silently stored.
        let mut e = wire::Encoder::begin(SURFACE_ID, surface_req::SET_OPAQUE_REGION);
        e.put_object(SURFACE_ID);
        c.send(e);
        let (obj, op, body) = recv_until(&mut c, |obj, op, _| obj == 1 && op == display_ev::ERROR);
        assert_eq!((obj, op), (1, display_ev::ERROR));
        let args = wire::decode_body("ous", &body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(SURFACE_ID));
        assert_eq!(args[1].as_u32(), Some(display_error::INVALID_OBJECT));

        server.shutdown();
    }

    #[test]
    fn seat_advertises_pointer_keyboard_and_touch_on_bind() {
        let path = temp_socket("seat-caps");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let mut client = TestClient::connect(&path);

        // bind_core asserts the capability event it decoded from the socket.
        let (_, _, _, capabilities) = bind_core(&mut client);
        assert_eq!(
            capabilities,
            seat_capability::POINTER | seat_capability::KEYBOARD | seat_capability::TOUCH
        );
        assert_eq!(server.input_capabilities(), capabilities);

        server.shutdown();
    }

    #[test]
    fn keyboard_capability_delivers_a_keymap_fd_then_key_and_modifiers() {
        let path = temp_socket("keyboard");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();
        let mut client = TestClient::connect(&path);
        let (compositor, shm, seat, _) = bind_core(&mut client);

        get_pointer(&mut client, seat, POINTER_ID);
        get_keyboard(&mut client, seat, KEYBOARD_ID);

        // 1. The keymap arrives with a real descriptor, and its contents are a
        // complete XKB v1 map, not an empty buffer.
        let (fd, size) = read_keymap(&mut client, KEYBOARD_ID);
        // SAFETY: the descriptor arrived over SCM_RIGHTS and is ours now.
        let mut keymap = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
        let mut text = String::new();
        keymap.read_to_string(&mut text).expect("read keymap fd");
        assert_eq!(
            text,
            format!("{}\0", super::super::input::KEYMAP_XKB_V1),
            "the client must receive the exact keymap text plus its NUL"
        );
        assert_eq!(size as usize, text.len());

        // repeat_info is version 4+, and the seat is v7, so it must be sent.
        let (obj, op, body) = client.recv_raw();
        assert_eq!((obj, op), (KEYBOARD_ID, keyboard_ev::REPEAT_INFO));
        let args = wire::decode_body("ii", &body, &[]).unwrap();
        assert!(args[0].as_i32().unwrap() > 0);
        assert!(args[1].as_i32().unwrap() > 0);

        // 2. Focus the surface. Pointer enter precedes keyboard enter because
        // focus-follows-pointer; both serials come from the one seat counter.
        create_surface(&mut client, compositor, SURFACE_ID);
        commit_surface_and_wait(
            &mut client,
            &state,
            SURFACE_ID,
            shm,
            SurfaceKey {
                client: 1,
                object: SURFACE_ID,
            },
        );
        server
            .inject_pointer(PointerInput::Enter {
                target: SurfaceKey {
                    client: 1,
                    object: SURFACE_ID,
                },
                x: 4.0,
                y: 5.0,
            })
            .unwrap();

        let (_, op, body) = recv_until(&mut client, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::ENTER
        });
        assert_eq!(op, pointer_ev::ENTER);
        let pointer_serial = wire::decode_body("uoff", &body, &[]).unwrap()[0]
            .as_u32()
            .unwrap();

        let (_, op, body) = recv_until(&mut client, |o, op, _| {
            o == KEYBOARD_ID && op == keyboard_ev::ENTER
        });
        assert_eq!(op, keyboard_ev::ENTER);
        let args = wire::decode_body("uoa", &body, &[]).unwrap();
        let enter_serial = args[0].as_u32().unwrap();
        assert_eq!(args[1].as_u32(), Some(SURFACE_ID));
        assert!(
            args[2].as_array().unwrap().is_empty(),
            "no key is held yet, so the enter keys array is empty"
        );
        assert!(
            enter_serial > pointer_serial,
            "keyboard serial {enter_serial} must follow pointer serial {pointer_serial}"
        );

        let (_, op, body) = recv_until(&mut client, |o, op, _| {
            o == KEYBOARD_ID && op == keyboard_ev::MODIFIERS
        });
        assert_eq!(op, keyboard_ev::MODIFIERS);
        let modifiers = wire::decode_body("uuuuu", &body, &[]).unwrap();
        let modifiers_serial = modifiers[0].as_u32().unwrap();
        assert!(modifiers_serial > enter_serial);
        assert_eq!(
            modifiers[1..]
                .iter()
                .map(|a| a.as_u32())
                .collect::<Vec<_>>(),
            vec![Some(0), Some(0), Some(0), Some(0)]
        );

        // 3. KEY_A is Linux input code 30; the wire value is 30 - 8.
        server
            .inject_key(KeyInput::Key {
                keycode: 30,
                pressed: true,
            })
            .unwrap();
        let (_, op, body) = recv_until(&mut client, |o, op, _| {
            o == KEYBOARD_ID && op == keyboard_ev::KEY
        });
        assert_eq!(op, keyboard_ev::KEY);
        let key = wire::decode_body("uuuu", &body, &[]).unwrap();
        let key_serial = key[0].as_u32().unwrap();
        assert!(key_serial > modifiers_serial, "serials only move forward");
        assert_eq!(key[2].as_u32(), Some(22), "keycode is Linux code - 8");
        assert_eq!(key[3].as_u32(), Some(keyboard_key_state::PRESSED));

        // 4. A modifier change is seat-wide and carries the XKB mask.
        server
            .inject_key(KeyInput::Modifiers(Modifiers {
                depressed: keyboard_modifier::SHIFT,
                latched: 0,
                locked: keyboard_modifier::CAPS,
                group: 0,
            }))
            .unwrap();
        let (_, op, body) = recv_until(&mut client, |o, op, _| {
            o == KEYBOARD_ID && op == keyboard_ev::MODIFIERS
        });
        assert_eq!(op, keyboard_ev::MODIFIERS);
        let args = wire::decode_body("uuuuu", &body, &[]).unwrap();
        assert!(args[0].as_u32().unwrap() > key_serial);
        assert_eq!(args[1].as_u32(), Some(keyboard_modifier::SHIFT));
        assert_eq!(args[3].as_u32(), Some(keyboard_modifier::CAPS));

        // 5. Release. The event is still serialled, and the key is no longer in
        // the pressed set: a later enter must not claim it is held.
        server
            .inject_key(KeyInput::Key {
                keycode: 30,
                pressed: false,
            })
            .unwrap();
        let (_, op, body) = recv_until(&mut client, |o, op, _| {
            o == KEYBOARD_ID && op == keyboard_ev::KEY
        });
        assert_eq!(op, keyboard_ev::KEY);
        assert_eq!(
            wire::decode_body("uuuu", &body, &[]).unwrap()[3].as_u32(),
            Some(keyboard_key_state::RELEASED)
        );

        server.shutdown();
    }

    #[test]
    fn pointer_focus_moves_between_two_clients_with_leave_before_enter() {
        let path = temp_socket("pointer-focus");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();

        // Two independent connections. The first accepted client is id 1.
        let mut a = TestClient::connect(&path);
        let (comp_a, shm_a, seat_a, _) = bind_core(&mut a);
        get_pointer(&mut a, seat_a, POINTER_ID);
        create_surface(&mut a, comp_a, SURFACE_ID);
        let key_a = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut a, &state, SURFACE_ID, shm_a, key_a);

        let mut b = TestClient::connect(&path);
        let (comp_b, shm_b, seat_b, _) = bind_core(&mut b);
        get_pointer(&mut b, seat_b, POINTER_ID);
        create_surface(&mut b, comp_b, SURFACE_ID);
        let key_b = SurfaceKey {
            client: 2,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut b, &state, SURFACE_ID, shm_b, key_b);

        // 1. The pointer enters client A's surface.
        server
            .inject_pointer(PointerInput::Enter {
                target: key_a,
                x: 10.5,
                y: 20.25,
            })
            .unwrap();
        let (obj, op, body) = recv_until(&mut a, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::ENTER
        });
        assert_eq!((obj, op), (POINTER_ID, pointer_ev::ENTER));
        let args = wire::decode_body("uoff", &body, &[]).unwrap();
        assert_eq!(args[1].as_u32(), Some(SURFACE_ID));
        assert_eq!(args[2].as_f64(), Some(10.5));
        assert_eq!(args[3].as_f64(), Some(20.25));
        let enter_serial = args[0].as_u32().unwrap();
        // enter is part of a frame: a v5+ client batches on it.
        recv_until(&mut a, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::FRAME
        });

        // 2. Moving to B must leave A before entering B, and the shared serial
        // counter makes that visible across the two sockets.
        server
            .inject_pointer(PointerInput::Enter {
                target: key_b,
                x: 1.0,
                y: 2.0,
            })
            .unwrap();
        let (obj, op, body) = recv_until(&mut a, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::LEAVE
        });
        assert_eq!((obj, op), (POINTER_ID, pointer_ev::LEAVE));
        let args = wire::decode_body("uo", &body, &[]).unwrap();
        let leave_serial = args[0].as_u32().unwrap();
        assert_eq!(args[1].as_u32(), Some(SURFACE_ID));

        let (obj, op, body) = recv_until(&mut b, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::ENTER
        });
        assert_eq!((obj, op), (POINTER_ID, pointer_ev::ENTER));
        let args = wire::decode_body("uoff", &body, &[]).unwrap();
        let b_enter_serial = args[0].as_u32().unwrap();
        assert_eq!(args[1].as_u32(), Some(SURFACE_ID));
        assert_eq!(args[2].as_f64(), Some(1.0));
        assert_eq!(args[3].as_f64(), Some(2.0));
        assert!(
            b_enter_serial > leave_serial,
            "enter serial {b_enter_serial} must follow leave serial {leave_serial}"
        );
        assert!(leave_serial > enter_serial);

        // 3. Motion goes to B only; A is no longer focused.
        server
            .inject_pointer(PointerInput::Motion { x: 3.5, y: 4.25 })
            .unwrap();
        let (obj, op, body) = recv_until(&mut b, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::MOTION
        });
        assert_eq!((obj, op), (POINTER_ID, pointer_ev::MOTION));
        let args = wire::decode_body("uff", &body, &[]).unwrap();
        assert_eq!(args[1].as_f64(), Some(3.5));
        assert_eq!(args[2].as_f64(), Some(4.25));

        let seen = collect_until_sync(&mut a);
        assert!(
            !seen
                .iter()
                .any(|(o, op)| *o == POINTER_ID && *op == pointer_ev::MOTION),
            "the unfocused client received a motion: {seen:?}"
        );

        server.shutdown();
    }

    #[test]
    fn pointer_button_and_axis_are_serialled_and_framed() {
        let path = temp_socket("pointer-button");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();
        let mut client = TestClient::connect(&path);
        let (compositor, shm, seat, _) = bind_core(&mut client);
        get_pointer(&mut client, seat, POINTER_ID);
        create_surface(&mut client, compositor, SURFACE_ID);
        let key = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut client, &state, SURFACE_ID, shm, key);
        server
            .inject_pointer(PointerInput::Enter {
                target: key,
                x: 8.0,
                y: 9.0,
            })
            .unwrap();
        let (_, _, body) = recv_until(&mut client, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::ENTER
        });
        let enter_serial = wire::decode_body("uoff", &body, &[]).unwrap()[0]
            .as_u32()
            .unwrap();

        // BTN_LEFT is 0x110.
        server
            .inject_pointer(PointerInput::Button {
                button: 0x110,
                pressed: true,
            })
            .unwrap();
        let (obj, op, body) = recv_until(&mut client, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::BUTTON
        });
        assert_eq!((obj, op), (POINTER_ID, pointer_ev::BUTTON));
        let args = wire::decode_body("uuuu", &body, &[]).unwrap();
        let button_serial = args[0].as_u32().unwrap();
        assert!(button_serial > enter_serial);
        assert_eq!(args[2].as_u32(), Some(0x110));
        assert_eq!(args[3].as_u32(), Some(pointer_button_state::PRESSED));
        recv_until(&mut client, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::FRAME
        });

        // A wheel scroll: source + discrete + axis + frame, in that order.
        server
            .inject_pointer(PointerInput::Axis {
                axis: pointer_axis::VERTICAL_SCROLL,
                value: 15.0,
                discrete: 1,
            })
            .unwrap();
        let (_, op, body) = recv_until(&mut client, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::AXIS_SOURCE
        });
        assert_eq!(op, pointer_ev::AXIS_SOURCE);
        assert_eq!(
            wire::decode_body("u", &body, &[]).unwrap()[0].as_u32(),
            Some(pointer_axis_source::WHEEL)
        );
        let (_, op, body) = recv_until(&mut client, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::AXIS_DISCRETE
        });
        assert_eq!(op, pointer_ev::AXIS_DISCRETE);
        let args = wire::decode_body("ui", &body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(pointer_axis::VERTICAL_SCROLL));
        assert_eq!(args[1].as_i32(), Some(1));
        let (_, op, body) = recv_until(&mut client, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::AXIS
        });
        assert_eq!(op, pointer_ev::AXIS);
        let args = wire::decode_body("uuf", &body, &[]).unwrap();
        assert_eq!(args[1].as_u32(), Some(pointer_axis::VERTICAL_SCROLL));
        assert_eq!(args[2].as_f64(), Some(15.0));
        recv_until(&mut client, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::FRAME
        });

        server.shutdown();
    }

    #[test]
    fn releasing_the_pointer_stops_events_to_that_object() {
        let path = temp_socket("pointer-release");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();
        let mut client = TestClient::connect(&path);
        let (compositor, shm, seat, _) = bind_core(&mut client);
        get_pointer(&mut client, seat, POINTER_ID);
        create_surface(&mut client, compositor, SURFACE_ID);
        let key = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut client, &state, SURFACE_ID, shm, key);

        server
            .inject_pointer(PointerInput::Enter {
                target: key,
                x: 1.0,
                y: 1.0,
            })
            .unwrap();
        recv_until(&mut client, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::ENTER
        });

        // Destroy the pointer object. A sync after it proves the server has
        // processed the release before the injection below.
        client.send(wire::Encoder::begin(POINTER_ID, pointer_req::RELEASE));
        let _ = collect_until_sync(&mut client);

        server
            .inject_pointer(PointerInput::Motion { x: 2.0, y: 2.0 })
            .unwrap();

        // The surface is still focused, but no pointer object exists. Nothing
        // may be addressed to the destroyed id, and the server must not panic.
        let seen = collect_until_sync(&mut client);
        assert!(
            !seen.iter().any(|(o, _)| *o == POINTER_ID),
            "an event was sent to the destroyed pointer: {seen:?}"
        );

        server.shutdown();
    }

    #[test]
    fn a_second_get_pointer_is_a_protocol_error() {
        let path = temp_socket("pointer-twice");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let mut client = TestClient::connect(&path);
        let (_, _, seat, _) = bind_core(&mut client);

        get_pointer(&mut client, seat, POINTER_ID);
        get_pointer(&mut client, seat, 11);

        let (_, _, body) = recv_until(&mut client, |o, op, _| o == 1 && op == display_ev::ERROR);
        let args = wire::decode_body("ous", &body, &[]).unwrap();
        assert_eq!(
            args[0].as_u32(),
            Some(seat),
            "the error names the seat object"
        );
        assert_eq!(args[1].as_u32(), Some(seat_error::MISSING_CAPABILITY));
        assert!(
            args[2].as_str().unwrap().contains("twice"),
            "the message should say what went wrong, got {:?}",
            args[2].as_str()
        );

        server.shutdown();
    }

    #[test]
    fn a_second_get_keyboard_is_a_protocol_error() {
        let path = temp_socket("keyboard-twice");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let mut client = TestClient::connect(&path);
        let (_, _, seat, _) = bind_core(&mut client);

        get_keyboard(&mut client, seat, KEYBOARD_ID);
        let _ = read_keymap(&mut client, KEYBOARD_ID);
        get_keyboard(&mut client, seat, 11);

        let (_, _, body) = recv_until(&mut client, |o, op, _| o == 1 && op == display_ev::ERROR);
        let args = wire::decode_body("ous", &body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(seat));
        assert_eq!(args[1].as_u32(), Some(seat_error::MISSING_CAPABILITY));

        server.shutdown();
    }

    #[test]
    fn removing_the_pointer_sends_leave_then_a_reduced_capability_mask() {
        let path = temp_socket("pointer-remove");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();
        let mut client = TestClient::connect(&path);
        let (compositor, shm, seat, _) = bind_core(&mut client);
        get_pointer(&mut client, seat, POINTER_ID);
        create_surface(&mut client, compositor, SURFACE_ID);
        let key = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut client, &state, SURFACE_ID, shm, key);
        server
            .inject_pointer(PointerInput::Enter {
                target: key,
                x: 1.0,
                y: 1.0,
            })
            .unwrap();
        recv_until(&mut client, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::ENTER
        });

        server
            .set_device_present(Device::Pointer, false)
            .expect("device change");

        // The leave must arrive while the pointer object still exists. The
        // capability event that tells the client to destroy it comes after.
        let (obj, op, _) = recv_until(&mut client, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::LEAVE
        });
        assert_eq!((obj, op), (POINTER_ID, pointer_ev::LEAVE));
        let (obj, op, body) = recv_until(&mut client, |o, op, _| {
            o == seat && op == seat_ev::CAPABILITIES
        });
        assert_eq!((obj, op), (seat, seat_ev::CAPABILITIES));
        let caps = wire::decode_body("u", &body, &[]).unwrap()[0]
            .as_u32()
            .unwrap();
        assert_eq!(
            caps,
            seat_capability::KEYBOARD | seat_capability::TOUCH,
            "the capability mask must drop the pointer bit"
        );
        assert_eq!(server.input_capabilities(), caps);

        // A device reported absent produces no events even if the client has
        // not destroyed its object yet.
        server
            .inject_pointer(PointerInput::Motion { x: 5.0, y: 5.0 })
            .unwrap();
        let seen = collect_until_sync(&mut client);
        assert!(
            !seen.iter().any(|(o, _)| *o == POINTER_ID),
            "an absent pointer produced an event: {seen:?}"
        );

        // Re-adding the device lets the client arm a *new* pointer object. The
        // old one is retired (v5+ objects created before the capability event
        // must not start producing events again), so a fresh get_pointer is
        // accepted and receives events.
        server
            .set_device_present(Device::Pointer, true)
            .expect("re-add the pointer");
        let (_, _, body) = recv_until(&mut client, |o, op, _| {
            o == seat && op == seat_ev::CAPABILITIES
        });
        assert_eq!(
            wire::decode_body("u", &body, &[]).unwrap()[0].as_u32(),
            Some(seat_capability::ALL)
        );
        get_pointer(&mut client, seat, 11);
        server
            .inject_pointer(PointerInput::Enter {
                target: key,
                x: 2.0,
                y: 3.0,
            })
            .expect("focus the surface for the new pointer");
        let (obj, op, _) = recv_until(&mut client, |o, op, _| o == 11 && op == pointer_ev::ENTER);
        assert_eq!(
            (obj, op),
            (11, pointer_ev::ENTER),
            "the new pointer must receive enter"
        );

        // Once the capability is gone again, a new pointer object is refused.
        server
            .set_device_present(Device::Pointer, false)
            .expect("remove the pointer again");
        get_pointer(&mut client, seat, 12);
        let (_, _, body) = recv_until(&mut client, |o, op, _| o == 1 && op == display_ev::ERROR);
        let args = wire::decode_body("ous", &body, &[]).unwrap();
        assert_eq!(args[1].as_u32(), Some(seat_error::MISSING_CAPABILITY));

        server.shutdown();
    }

    // ── wl_touch ────────────────────────────────────────────────────────────

    #[test]
    fn touch_down_motion_up_are_one_framed_batch() {
        let path = temp_socket("touch-framed");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();
        let mut client = TestClient::connect(&path);
        let (compositor, shm, seat, _) = bind_core(&mut client);
        get_touch(&mut client, seat, TOUCH_ID);
        create_surface(&mut client, compositor, SURFACE_ID);
        let target = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut client, &state, SURFACE_ID, shm, target);

        server
            .inject_touch(TouchInput::Down {
                target,
                id: 0,
                x: 3.5,
                y: 4.25,
            })
            .unwrap();
        server
            .inject_touch(TouchInput::Motion {
                id: 0,
                x: 6.0,
                y: 7.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Up { id: 0 }).unwrap();
        // A motion after `up` in the same batch must not resurrect the contact.
        server
            .inject_touch(TouchInput::Motion {
                id: 0,
                x: 9.0,
                y: 9.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();

        let batch = recv_touch_sample(&mut client, TOUCH_ID, touch_ev::FRAME);
        assert_eq!(
            batch.iter().map(|(op, _)| *op).collect::<Vec<_>>(),
            vec![
                touch_ev::DOWN,
                touch_ev::MOTION,
                touch_ev::UP,
                touch_ev::FRAME
            ],
            "exactly the events before the frame, in order"
        );

        // down: serial, time, surface, id, x, y.
        let down = wire::decode_body("uuoiff", &batch[0].1, &[]).unwrap();
        assert_eq!(down[2].as_u32(), Some(SURFACE_ID), "down names the surface");
        assert_eq!(down[3].as_i32(), Some(0));
        assert_eq!(down[4].as_f64(), Some(3.5));
        assert_eq!(down[5].as_f64(), Some(4.25));
        let down_serial = down[0].as_u32().unwrap();

        // motion carries no serial: time, id, x, y.
        let motion = wire::decode_body("uiff", &batch[1].1, &[]).unwrap();
        assert_eq!(motion[1].as_i32(), Some(0));
        assert_eq!(motion[2].as_f64(), Some(6.0));
        assert_eq!(motion[3].as_f64(), Some(7.0));

        // up: serial, time, id.
        let up = wire::decode_body("uui", &batch[2].1, &[]).unwrap();
        assert_eq!(up[2].as_i32(), Some(0));
        assert!(
            up[0].as_u32().unwrap() > down_serial,
            "up must carry a later seat serial than down"
        );
        assert_eq!(batch[3].1.len(), 0, "frame has no arguments");

        server.shutdown();
    }

    #[test]
    fn two_contacts_share_one_frame() {
        let path = temp_socket("touch-multi");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();
        let mut client = TestClient::connect(&path);
        let (compositor, shm, seat, _) = bind_core(&mut client);
        get_touch(&mut client, seat, TOUCH_ID);
        create_surface(&mut client, compositor, SURFACE_ID);
        let target = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut client, &state, SURFACE_ID, shm, target);

        server
            .inject_touch(TouchInput::Down {
                target,
                id: 0,
                x: 1.0,
                y: 2.0,
            })
            .unwrap();
        server
            .inject_touch(TouchInput::Down {
                target,
                id: 1,
                x: 3.0,
                y: 4.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();

        let batch = recv_touch_sample(&mut client, TOUCH_ID, touch_ev::FRAME);
        assert_eq!(
            batch.iter().map(|(op, _)| *op).collect::<Vec<_>>(),
            vec![touch_ev::DOWN, touch_ev::DOWN, touch_ev::FRAME],
            "two contacts are grouped by a single frame"
        );
        let second = wire::decode_body("uuoiff", &batch[1].1, &[]).unwrap();
        assert_eq!(second[3].as_i32(), Some(1));

        server.shutdown();
    }

    #[test]
    fn a_touch_drag_outside_the_surface_stays_with_the_grabbed_client() {
        let path = temp_socket("touch-drag");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();
        let mut client = TestClient::connect(&path);
        let (compositor, shm, seat, _) = bind_core(&mut client);
        get_touch(&mut client, seat, TOUCH_ID);
        create_surface(&mut client, compositor, SURFACE_ID);
        let target = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut client, &state, SURFACE_ID, shm, target);
        // The committed surface is 1x1, so the motion below is genuinely off
        // it. The implicit grab is what keeps the contact on this surface.
        let (width, height) = {
            let st = state.lock().unwrap();
            let f = st.frame(target).expect("committed frame");
            (f.width, f.height)
        };
        assert_eq!((width, height), (1, 1));

        server
            .inject_touch(TouchInput::Down {
                target,
                id: 4,
                x: 0.5,
                y: 0.5,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();
        recv_touch_sample(&mut client, TOUCH_ID, touch_ev::FRAME);

        server
            .inject_touch(TouchInput::Motion {
                id: 4,
                x: 500.0,
                y: 800.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();

        let batch = recv_touch_sample(&mut client, TOUCH_ID, touch_ev::FRAME);
        assert_eq!(
            batch.iter().map(|(op, _)| *op).collect::<Vec<_>>(),
            vec![touch_ev::MOTION, touch_ev::FRAME],
            "the off-surface motion must still reach the grabbing client"
        );
        let motion = wire::decode_body("uiff", &batch[0].1, &[]).unwrap();
        assert_eq!(motion[1].as_i32(), Some(4));
        assert_eq!(motion[2].as_f64(), Some(500.0));
        assert_eq!(motion[3].as_f64(), Some(800.0));

        server.shutdown();
    }

    #[test]
    fn a_second_client_never_receives_another_clients_touch() {
        let path = temp_socket("touch-isolation");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();

        let mut a = TestClient::connect(&path);
        let (comp_a, shm_a, seat_a, _) = bind_core(&mut a);
        get_touch(&mut a, seat_a, TOUCH_ID);
        create_surface(&mut a, comp_a, SURFACE_ID);
        let key_a = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut a, &state, SURFACE_ID, shm_a, key_a);

        let mut b = TestClient::connect(&path);
        let (comp_b, shm_b, seat_b, _) = bind_core(&mut b);
        get_touch(&mut b, seat_b, TOUCH_ID);
        create_surface(&mut b, comp_b, SURFACE_ID);
        let key_b = SurfaceKey {
            client: 2,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut b, &state, SURFACE_ID, shm_b, key_b);

        server
            .inject_touch(TouchInput::Down {
                target: key_a,
                id: 0,
                x: 2.0,
                y: 3.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();
        let batch = recv_touch_sample(&mut a, TOUCH_ID, touch_ev::FRAME);
        assert_eq!(batch[0].0, touch_ev::DOWN);

        // B's socket must be silent: a touch only ever targets the client whose
        // surface the contact started on.
        let seen_b = collect_until_sync(&mut b);
        assert!(
            !seen_b.iter().any(|(o, _)| *o == TOUCH_ID),
            "client B received another client's touch: {seen_b:?}"
        );

        server.shutdown();
    }

    #[test]
    fn touch_up_routes_by_grab_and_unknown_ids_are_no_ops() {
        let path = temp_socket("touch-up-routing");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();

        let mut a = TestClient::connect(&path);
        let (comp_a, shm_a, seat_a, _) = bind_core(&mut a);
        get_touch(&mut a, seat_a, TOUCH_ID);
        create_surface(&mut a, comp_a, SURFACE_ID);
        let key_a = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut a, &state, SURFACE_ID, shm_a, key_a);

        let mut b = TestClient::connect(&path);
        let (comp_b, shm_b, seat_b, _) = bind_core(&mut b);
        get_touch(&mut b, seat_b, TOUCH_ID);
        create_surface(&mut b, comp_b, SURFACE_ID);
        let key_b = SurfaceKey {
            client: 2,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut b, &state, SURFACE_ID, shm_b, key_b);

        server
            .inject_touch(TouchInput::Down {
                target: key_a,
                id: 7,
                x: 1.0,
                y: 1.0,
            })
            .unwrap();
        server
            .inject_touch(TouchInput::Down {
                target: key_b,
                id: 8,
                x: 1.0,
                y: 1.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();
        assert_eq!(
            recv_touch_sample(&mut a, TOUCH_ID, touch_ev::FRAME)
                .iter()
                .map(|(op, _)| *op)
                .collect::<Vec<_>>(),
            vec![touch_ev::DOWN, touch_ev::FRAME]
        );
        assert_eq!(
            recv_touch_sample(&mut b, TOUCH_ID, touch_ev::FRAME)
                .iter()
                .map(|(op, _)| *op)
                .collect::<Vec<_>>(),
            vec![touch_ev::DOWN, touch_ev::FRAME]
        );

        // Each id is released on the surface it grabbed, not on whichever
        // surface happened to be touched last.
        server.inject_touch(TouchInput::Up { id: 7 }).unwrap();
        server.inject_touch(TouchInput::Up { id: 8 }).unwrap();
        // An id that is not down anywhere is simply nothing to send.
        server.inject_touch(TouchInput::Up { id: 99 }).unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();

        let up_a = recv_touch_sample(&mut a, TOUCH_ID, touch_ev::FRAME);
        assert_eq!(
            up_a.iter().map(|(op, _)| *op).collect::<Vec<_>>(),
            vec![touch_ev::UP, touch_ev::FRAME]
        );
        assert_eq!(
            wire::decode_body("uui", &up_a[0].1, &[]).unwrap()[2].as_i32(),
            Some(7)
        );
        let up_b = recv_touch_sample(&mut b, TOUCH_ID, touch_ev::FRAME);
        assert_eq!(
            up_b.iter().map(|(op, _)| *op).collect::<Vec<_>>(),
            vec![touch_ev::UP, touch_ev::FRAME]
        );
        assert_eq!(
            wire::decode_body("uui", &up_b[0].1, &[]).unwrap()[2].as_i32(),
            Some(8)
        );

        // The unknown `up` and the final frame produced nothing on either
        // socket.
        for c in [&mut a, &mut b] {
            let seen = collect_until_sync(c);
            assert!(
                !seen.iter().any(|(o, _)| *o == TOUCH_ID),
                "an unknown touch id produced an event: {seen:?}"
            );
        }

        server.shutdown();
    }

    #[test]
    fn cancelling_a_touch_releases_the_grab() {
        let path = temp_socket("touch-cancel");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();
        let mut client = TestClient::connect(&path);
        let (compositor, shm, seat, _) = bind_core(&mut client);
        get_touch(&mut client, seat, TOUCH_ID);
        create_surface(&mut client, compositor, SURFACE_ID);
        let target = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut client, &state, SURFACE_ID, shm, target);

        server
            .inject_touch(TouchInput::Down {
                target,
                id: 0,
                x: 1.0,
                y: 1.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();
        recv_touch_sample(&mut client, TOUCH_ID, touch_ev::FRAME);

        server.inject_touch(TouchInput::Cancel).unwrap();
        // Cancel is not framed; it is its own terminal event.
        let (obj, op, body) = recv_until(&mut client, |o, op, _| {
            o == TOUCH_ID && op == touch_ev::CANCEL
        });
        assert_eq!((obj, op), (TOUCH_ID, touch_ev::CANCEL));
        assert!(body.is_empty());

        // The id is no longer grabbed, so a later motion is dropped...
        server
            .inject_touch(TouchInput::Motion {
                id: 0,
                x: 9.0,
                y: 9.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();
        let seen = collect_until_sync(&mut client);
        assert!(
            !seen.iter().any(|(o, _)| *o == TOUCH_ID),
            "a cancelled contact still produced an event: {seen:?}"
        );

        // ...and the id can start a fresh contact.
        server
            .inject_touch(TouchInput::Down {
                target,
                id: 0,
                x: 2.0,
                y: 2.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();
        let batch = recv_touch_sample(&mut client, TOUCH_ID, touch_ev::FRAME);
        assert_eq!(batch[0].0, touch_ev::DOWN);

        server.shutdown();
    }

    #[test]
    fn releasing_the_touch_object_mid_grab_stops_events() {
        let path = temp_socket("touch-release");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();
        let mut client = TestClient::connect(&path);
        let (compositor, shm, seat, _) = bind_core(&mut client);
        get_touch(&mut client, seat, TOUCH_ID);
        create_surface(&mut client, compositor, SURFACE_ID);
        let target = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut client, &state, SURFACE_ID, shm, target);

        server
            .inject_touch(TouchInput::Down {
                target,
                id: 0,
                x: 1.0,
                y: 1.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();
        recv_touch_sample(&mut client, TOUCH_ID, touch_ev::FRAME);

        client.send(wire::Encoder::begin(TOUCH_ID, touch_req::RELEASE));
        let _ = collect_until_sync(&mut client);

        server
            .inject_touch(TouchInput::Motion {
                id: 0,
                x: 5.0,
                y: 5.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();
        let seen = collect_until_sync(&mut client);
        assert!(
            !seen.iter().any(|(o, _)| *o == TOUCH_ID),
            "a released wl_touch still received an event: {seen:?}"
        );

        server.shutdown();
    }

    #[test]
    fn destroying_the_surface_mid_grab_stops_events() {
        let path = temp_socket("touch-surface-destroy");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();
        let mut client = TestClient::connect(&path);
        let (compositor, shm, seat, _) = bind_core(&mut client);
        get_touch(&mut client, seat, TOUCH_ID);
        create_surface(&mut client, compositor, SURFACE_ID);
        let target = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut client, &state, SURFACE_ID, shm, target);

        server
            .inject_touch(TouchInput::Down {
                target,
                id: 0,
                x: 1.0,
                y: 1.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();
        recv_touch_sample(&mut client, TOUCH_ID, touch_ev::FRAME);

        client.send(wire::Encoder::begin(SURFACE_ID, surface_req::DESTROY));
        let _ = collect_until_sync(&mut client);

        server
            .inject_touch(TouchInput::Motion {
                id: 0,
                x: 5.0,
                y: 5.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();
        let seen = collect_until_sync(&mut client);
        assert!(
            !seen.iter().any(|(o, _)| *o == TOUCH_ID),
            "a touch whose surface is gone still produced an event: {seen:?}"
        );

        server.shutdown();
    }

    #[test]
    fn removing_the_touch_device_cancels_contact_then_drops_the_capability() {
        let path = temp_socket("touch-remove");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();
        let mut client = TestClient::connect(&path);
        let (compositor, shm, seat, _) = bind_core(&mut client);
        get_touch(&mut client, seat, TOUCH_ID);
        create_surface(&mut client, compositor, SURFACE_ID);
        let target = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut client, &state, SURFACE_ID, shm, target);

        server
            .inject_touch(TouchInput::Down {
                target,
                id: 0,
                x: 1.0,
                y: 1.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();
        recv_touch_sample(&mut client, TOUCH_ID, touch_ev::FRAME);

        server
            .set_device_present(Device::Touch, false)
            .expect("remove the touchscreen");

        // An active contact is cancelled before the client is told the object
        // is going away.
        let (obj, op, _) = recv_until(&mut client, |o, op, _| {
            o == TOUCH_ID && op == touch_ev::CANCEL
        });
        assert_eq!((obj, op), (TOUCH_ID, touch_ev::CANCEL));
        let (obj, op, body) = recv_until(&mut client, |o, op, _| {
            o == seat && op == seat_ev::CAPABILITIES
        });
        assert_eq!((obj, op), (seat, seat_ev::CAPABILITIES));
        let caps = wire::decode_body("u", &body, &[]).unwrap()[0]
            .as_u32()
            .unwrap();
        assert_eq!(caps, seat_capability::POINTER | seat_capability::KEYBOARD);
        assert_eq!(server.input_capabilities(), caps);

        // Re-adding it restores the mask and a fresh object receives input. (A
        // refused `get_touch` is checked separately: a protocol error ends that
        // client's session, so it cannot share a connection with this.)
        server
            .set_device_present(Device::Touch, true)
            .expect("re-add the touchscreen");
        let (_, _, body) = recv_until(&mut client, |o, op, _| {
            o == seat && op == seat_ev::CAPABILITIES
        });
        assert_eq!(
            wire::decode_body("u", &body, &[]).unwrap()[0].as_u32(),
            Some(seat_capability::ALL)
        );
        get_touch(&mut client, seat, 13);
        // Bound the request so the new object is registered before injection:
        // the client and the server run on different threads.
        let _ = collect_until_sync(&mut client);
        server
            .inject_touch(TouchInput::Down {
                target,
                id: 0,
                x: 2.0,
                y: 2.0,
            })
            .unwrap();
        server.inject_touch(TouchInput::Frame).unwrap();
        let batch = recv_touch_sample(&mut client, 13, touch_ev::FRAME);
        assert_eq!(batch[0].0, touch_ev::DOWN);

        server.shutdown();
    }

    #[test]
    fn get_touch_is_refused_without_the_touch_capability() {
        let path = temp_socket("touch-absent");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let mut client = TestClient::connect(&path);
        let (_, _, seat, _) = bind_core(&mut client);

        server
            .set_device_present(Device::Touch, false)
            .expect("remove the touchscreen");
        // The reduced mask arrives first; then the request is refused.
        let (_, _, body) = recv_until(&mut client, |o, op, _| {
            o == seat && op == seat_ev::CAPABILITIES
        });
        assert_eq!(
            wire::decode_body("u", &body, &[]).unwrap()[0].as_u32(),
            Some(seat_capability::POINTER | seat_capability::KEYBOARD)
        );

        get_touch(&mut client, seat, TOUCH_ID);
        let (_, _, body) = recv_until(&mut client, |o, op, _| o == 1 && op == display_ev::ERROR);
        let args = wire::decode_body("ous", &body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(seat));
        assert_eq!(args[1].as_u32(), Some(seat_error::MISSING_CAPABILITY));
        assert!(
            args[2].as_str().unwrap().contains("no touch capability"),
            "the message should name the missing capability, got {:?}",
            args[2].as_str()
        );

        server.shutdown();
    }

    #[test]
    fn a_second_get_touch_is_a_protocol_error() {
        let path = temp_socket("touch-twice");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let mut client = TestClient::connect(&path);
        let (_, _, seat, _) = bind_core(&mut client);

        get_touch(&mut client, seat, TOUCH_ID);
        get_touch(&mut client, seat, 12);

        let (_, _, body) = recv_until(&mut client, |o, op, _| o == 1 && op == display_ev::ERROR);
        let args = wire::decode_body("ous", &body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(seat));
        assert_eq!(args[1].as_u32(), Some(seat_error::MISSING_CAPABILITY));
        assert!(
            args[2].as_str().unwrap().contains("twice"),
            "the message should say what went wrong, got {:?}",
            args[2].as_str()
        );

        server.shutdown();
    }

    #[test]
    fn entering_an_unmapped_surface_does_nothing() {
        let path = temp_socket("pointer-unmapped");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let mut client = TestClient::connect(&path);
        let (compositor, _, seat, _) = bind_core(&mut client);
        get_pointer(&mut client, seat, POINTER_ID);
        create_surface(&mut client, compositor, SURFACE_ID);
        // The surface exists but has no committed buffer, so it is not mapped.

        server
            .inject_pointer(PointerInput::Enter {
                target: SurfaceKey {
                    client: 1,
                    object: SURFACE_ID,
                },
                x: 1.0,
                y: 1.0,
            })
            .expect("an unmapped target is ignored, not an error");

        let seen = collect_until_sync(&mut client);
        assert!(
            !seen.iter().any(|(o, _)| *o == POINTER_ID),
            "no pointer event may name an unmapped surface: {seen:?}"
        );

        server.shutdown();
    }

    #[test]
    fn surface_destroy_clears_focus_without_sending_to_the_dead_object() {
        let path = temp_socket("focus-destroy");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let state = server.state();
        let mut client = TestClient::connect(&path);
        let (compositor, shm, seat, _) = bind_core(&mut client);
        get_pointer(&mut client, seat, POINTER_ID);
        create_surface(&mut client, compositor, SURFACE_ID);
        let key = SurfaceKey {
            client: 1,
            object: SURFACE_ID,
        };
        commit_surface_and_wait(&mut client, &state, SURFACE_ID, shm, key);
        server
            .inject_pointer(PointerInput::Enter {
                target: key,
                x: 1.0,
                y: 1.0,
            })
            .unwrap();
        recv_until(&mut client, |o, op, _| {
            o == POINTER_ID && op == pointer_ev::ENTER
        });

        client.send(wire::Encoder::begin(SURFACE_ID, surface_req::DESTROY));
        let _ = collect_until_sync(&mut client);

        // Both a motion and a fresh button must be dropped: focus went with the
        // surface, and neither event carries a surface id of its own.
        server
            .inject_pointer(PointerInput::Motion { x: 2.0, y: 2.0 })
            .unwrap();
        server
            .inject_pointer(PointerInput::Button {
                button: 0x110,
                pressed: true,
            })
            .unwrap();
        let seen = collect_until_sync(&mut client);
        assert!(
            !seen.iter().any(|(o, op)| *o == POINTER_ID
                && (*op == pointer_ev::MOTION || *op == pointer_ev::BUTTON)),
            "the destroyed surface did not drop focus: {seen:?}"
        );

        server.shutdown();
    }

    #[test]
    fn seat_release_cascades_to_pointer_and_keyboard_objects() {
        let (mut c, _peer) = bare_client();
        c.objects.insert(SEAT_ID, ObjectKind::Seat);
        dispatch_request(&mut c, SEAT_ID, seat_req::GET_POINTER, vec![Arg::NewId(9)]).unwrap();
        dispatch_request(
            &mut c,
            SEAT_ID,
            seat_req::GET_KEYBOARD,
            vec![Arg::NewId(10)],
        )
        .unwrap();
        {
            let input = c.input.lock().unwrap_or_else(|e| e.into_inner());
            let owned = input.client(1);
            assert_eq!(owned.seat, None, "the seat was inserted by the test");
            assert_eq!(owned.pointer, Some(9));
            assert_eq!(owned.keyboard, Some(10));
        }

        dispatch_request(&mut c, SEAT_ID, seat_req::RELEASE, vec![]).unwrap();
        assert!(!c.objects.contains_key(&SEAT_ID));
        assert!(!c.objects.contains_key(&9));
        assert!(!c.objects.contains_key(&10));
        {
            let input = c.input.lock().unwrap_or_else(|e| e.into_inner());
            let owned = input.client(1);
            assert_eq!(owned.pointer, None);
            assert_eq!(owned.keyboard, None);
        }

        // A release of a pointer object only clears that object.
        c.objects.insert(SEAT_ID, ObjectKind::Seat);
        dispatch_request(&mut c, SEAT_ID, seat_req::GET_POINTER, vec![Arg::NewId(9)]).unwrap();
        dispatch_request(&mut c, 9, pointer_req::RELEASE, vec![]).unwrap();
        assert!(!c.objects.contains_key(&9));
        let pointer_after_release = {
            let input = c.input.lock().unwrap_or_else(|e| e.into_inner());
            input.client(1).pointer
        };
        assert_eq!(pointer_after_release, None);
    }

    // ─── xdg_popup ───────────────────────────────────────────────────────────

    /// Create a positioner `id` with a size, anchored at the bottom-right of
    /// `(10, 20, 30, 40)` with matching gravity and an offset.
    fn create_positioner(c: &mut TestClient, wm_base: u32, id: u32) {
        let mut e = wire::Encoder::begin(wm_base, xdg_wm_base_req::CREATE_POSITIONER);
        e.put_new_id(id);
        c.send(e);

        let mut e = wire::Encoder::begin(id, xdg_positioner_req::SET_SIZE);
        e.put_int(100).put_int(50);
        c.send(e);

        let mut e = wire::Encoder::begin(id, xdg_positioner_req::SET_ANCHOR_RECT);
        e.put_int(10).put_int(20).put_int(30).put_int(40);
        c.send(e);

        let mut e = wire::Encoder::begin(id, xdg_positioner_req::SET_ANCHOR);
        e.put_uint(xdg_positioner_anchor::BOTTOM_RIGHT);
        c.send(e);

        let mut e = wire::Encoder::begin(id, xdg_positioner_req::SET_GRAVITY);
        e.put_uint(xdg_positioner_anchor::BOTTOM_RIGHT);
        c.send(e);

        let mut e = wire::Encoder::begin(id, xdg_positioner_req::SET_OFFSET);
        e.put_int(2).put_int(3);
        c.send(e);
    }

    #[test]
    fn xdg_popup_is_configured_from_the_positioner_and_can_be_dismissed() {
        let path = temp_socket("popup");
        let server = spawn_server(path.clone(), OutputInfo::default());
        let mut client = TestClient::connect(&path);

        // Parent toplevel: compositor 3, wm_base 4, surface 5, xdg_surface 6,
        // toplevel 7. `open_toplevel` returns the configure serial and leaves
        // all of those ids live.
        let _parent_configure = open_toplevel(&mut client);
        let (compositor, wm_base) = (3, 4);

        // Positioner 8 and a popup surface: surface 9, xdg_surface 10, popup 11.
        create_positioner(&mut client, wm_base, 8);
        create_surface(&mut client, compositor, 9);
        let mut e = wire::Encoder::begin(wm_base, xdg_wm_base_req::GET_XDG_SURFACE);
        e.put_new_id(10).put_object(9);
        client.send(e);
        let mut e = wire::Encoder::begin(10, xdg_surface_req::GET_POPUP);
        e.put_new_id(11).put_object(6).put_object(8);
        client.send(e);
        commit(&mut client, 9);

        // The popup configure is the resolved rectangle: anchor bottom-right of
        // (10,20,30,40) is (40,60); gravity bottom-right puts the 100x50 popup
        // above-left of it (40-100, 60-50), then the offset (2,3) is added.
        let mut sequence = Vec::new();
        while sequence.len() < 2 {
            let (obj, op, body) = client.recv_raw();
            if obj == 11 && op == xdg_popup_ev::CONFIGURE {
                sequence.push(("popup", body));
            } else if obj == 10 && op == xdg_surface_ev::CONFIGURE {
                sequence.push(("surface", body));
            }
        }
        assert_eq!(sequence[0].0, "popup", "popup configure sequences first");
        assert_eq!(sequence[1].0, "surface");
        let args = wire::decode_body("iiii", &sequence[0].1, &[]).unwrap();
        let placement: Vec<i32> = args.iter().map(|a| a.as_i32().unwrap()).collect();
        assert_eq!(placement, vec![-58, 13, 100, 50]);

        // A serial the client can ack closes the sequence.
        let serial = wire::decode_body("u", &sequence[1].1, &[]).unwrap()[0]
            .as_u32()
            .unwrap();
        let mut e = wire::Encoder::begin(10, xdg_surface_req::ACK_CONFIGURE);
        e.put_uint(serial);
        client.send(e);

        // Dismissal carries popup_done, and cannot be repeated: the shared
        // liveness check refuses a second dismissal of the same popup.
        server.dismiss_popup(1, 11).expect("dismiss a live popup");
        let (obj, op, _) = recv_until(&mut client, |o, op, _| {
            o == 11 && op == xdg_popup_ev::POPUP_DONE
        });
        assert_eq!((obj, op), (11, xdg_popup_ev::POPUP_DONE));
        let second = server.dismiss_popup(1, 11);
        assert!(second.is_err(), "a popup may only be dismissed once");

        // Destroying the popup object clears the role so the surface can take
        // a new role later; the old id is an unknown object.
        let e = wire::Encoder::begin(11, xdg_popup_req::DESTROY);
        client.send(e);
        let seen = collect_until_sync(&mut client);
        assert!(!seen.iter().any(|(o, _)| *o == 11));

        server.shutdown();
    }

    #[test]
    fn get_popup_needs_a_sized_positioner_and_a_single_role() {
        let (mut c, _peer) = bare_client();
        // Parent xdg_surface 6, popup xdg_surface 10, positioner 8.
        c.objects.insert(6, ObjectKind::XdgSurface);
        c.objects.insert(8, ObjectKind::XdgPositioner);
        c.objects.insert(10, ObjectKind::XdgSurface);
        c.xdg_positioners.insert(8, PositionerState::default());
        c.xdg_surfaces.insert(10, XdgSurfaceState::default());
        c.objects.insert(4, ObjectKind::XdgWmBase);

        // A null parent is refused: popups attach to a live xdg_surface at
        // version 1.
        let err = dispatch_request(
            &mut c,
            10,
            xdg_surface_req::GET_POPUP,
            vec![Arg::NewId(11), Arg::Object(0), Arg::Object(8)],
        )
        .unwrap_err();
        assert_eq!(err.code, display_error::INVALID_OBJECT);
        assert!(err.message.contains("parent"), "{}", err.message);

        // A positioner without a size cannot place a popup.
        let err = dispatch_request(
            &mut c,
            10,
            xdg_surface_req::GET_POPUP,
            vec![Arg::NewId(11), Arg::Object(6), Arg::Object(8)],
        )
        .unwrap_err();
        assert_eq!(err.code, xdg_positioner_error::INVALID_INPUT);
        assert!(err.message.contains("size"), "{}", err.message);

        dispatch_request(
            &mut c,
            8,
            xdg_positioner_req::SET_SIZE,
            vec![Arg::Int(80), Arg::Int(40)],
        )
        .unwrap();
        dispatch_request(
            &mut c,
            10,
            xdg_surface_req::GET_POPUP,
            vec![Arg::NewId(11), Arg::Object(6), Arg::Object(8)],
        )
        .unwrap();
        assert_eq!(c.objects.get(&11), Some(&ObjectKind::XdgPopup));
        assert_eq!(c.xdg_surfaces[&10].role, Some(11));
        assert!(c
            .popups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&(1, 11)));

        // A second role on the same xdg_surface is already_constructed.
        c.objects.insert(12, ObjectKind::XdgPositioner);
        c.xdg_positioners.insert(12, PositionerState::default());
        let err = dispatch_request(
            &mut c,
            10,
            xdg_surface_req::GET_POPUP,
            vec![Arg::NewId(13), Arg::Object(6), Arg::Object(12)],
        )
        .unwrap_err();
        assert_eq!(err.code, xdg_surface_error::ALREADY_CONSTRUCTED);
    }

    #[test]
    fn destroying_a_parent_surface_cascades_to_its_popups() {
        let (mut c, _peer) = bare_client();
        c.objects.insert(6, ObjectKind::XdgSurface);
        c.objects.insert(8, ObjectKind::XdgPositioner);
        c.objects.insert(10, ObjectKind::XdgSurface);
        c.xdg_positioners.insert(8, PositionerState::default());
        c.xdg_surfaces.insert(10, XdgSurfaceState::default());
        c.objects.insert(4, ObjectKind::XdgWmBase);
        dispatch_request(
            &mut c,
            8,
            xdg_positioner_req::SET_SIZE,
            vec![Arg::Int(80), Arg::Int(40)],
        )
        .unwrap();
        dispatch_request(
            &mut c,
            10,
            xdg_surface_req::GET_POPUP,
            vec![Arg::NewId(11), Arg::Object(6), Arg::Object(8)],
        )
        .unwrap();
        assert!(c
            .popups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&(1, 11)));

        // Destroying the parent xdg_surface must take the popup with it: the
        // popup's coordinate space no longer exists.
        dispatch_request(&mut c, 6, xdg_surface_req::DESTROY, vec![]).unwrap();
        assert!(!c.objects.contains_key(&11));
        assert!(!c.xdg_popups.contains_key(&11));
        assert_eq!(c.xdg_surfaces[&10].role, None);
        assert!(
            !c.popups
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&(1, 11)),
            "the cascade must unregister the popup, or a dismissal could hit a stale id"
        );

        // And a dismissal of the cascaded popup is refused.
        // (The client here is not a WaylandServer, so check the registry only.)
    }
}
