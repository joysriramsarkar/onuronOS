#![cfg(unix)]
// runtime/nilui-gpu/tests/wayland_inputd_bridge.rs — the real input path,
// end to end, without a device.
//
// A fake `services/inputd` speaks the real framed `nilprotocol` protocol over a
// Unix socket: it answers `InputGeometryRequest`, then replies to each
// `InputPollEvents` with a scripted batch. The compositor's bridge (the same
// `wayland::inputd::spawn` the binary calls) translates those batches into
// `wl_touch`/`wl_keyboard` events on a real Wayland socket, read by a real
// client. Nothing here opens `/dev/input`, touches a GPU or needs a panel.

use std::collections::VecDeque;
use std::io::Read;
use std::os::fd::RawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nilprotocol::{Frame, InputEvent, InputGeometryPayload, MessageType, SwipeDirection};
use nilui_gpu::wayland::compose::Layout;
use nilui_gpu::wayland::input::{PointerInput, KEYMAP_XKB_V1};
use nilui_gpu::wayland::inputd;
use nilui_gpu::wayland::protocol::*;
use nilui_gpu::wayland::server::{
    recv_with_fds, send_with_fds, OutputInfo, SurfaceKey, WaylandServer,
};
use nilui_gpu::wayland::wire::{self, Encoder};

// ─── scratch space ──────────────────────────────────────────────────────────

struct TempDir {
    dir: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("onuron-wl-inputd-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    predicate()
}

// ─── a minimal real Wayland client ──────────────────────────────────────────

struct Client {
    stream: UnixStream,
    buf: Vec<u8>,
    pending_fds: Vec<RawFd>,
    next_id: u32,
}

impl Client {
    fn connect(path: &Path) -> Self {
        let stream = UnixStream::connect(path).expect("connect to compositor");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("read timeout");
        Self {
            stream,
            buf: Vec::new(),
            pending_fds: Vec::new(),
            next_id: 2,
        }
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn send(&mut self, mut enc: Encoder) {
        let msg = enc.finish().expect("encode");
        send_with_fds(&self.stream, &msg.bytes, &msg.fds).expect("send");
        for fd in msg.fds {
            // SAFETY: the kernel duplicated the descriptor into the compositor.
            unsafe { libc::close(fd) };
        }
    }

    /// One message, with whatever descriptors arrived with it.
    fn recv(&mut self) -> std::io::Result<(u32, u16, Vec<u8>, Vec<RawFd>)> {
        loop {
            if self.buf.len() >= wire::HEADER_SIZE {
                let size = wire::declared_size(&self.buf).expect("framing");
                if self.buf.len() >= size {
                    let msg: Vec<u8> = self.buf.drain(..size).collect();
                    let (obj, op, body) = wire::decode_message(&msg).expect("decode");
                    return Ok((
                        obj,
                        op,
                        body.to_vec(),
                        std::mem::take(&mut self.pending_fds),
                    ));
                }
            }
            let mut chunk = [0u8; 8192];
            let mut fds = Vec::new();
            let n = recv_with_fds(&self.stream, &mut chunk, &mut fds)?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "the compositor closed the connection",
                ));
            }
            self.buf.extend_from_slice(&chunk[..n]);
            self.pending_fds.extend(fds);
        }
    }

    /// Read messages until one matches, skipping unrelated events.
    fn recv_until(
        &mut self,
        mut want: impl FnMut(u32, u16) -> bool,
    ) -> (u32, u16, Vec<u8>, Vec<RawFd>) {
        loop {
            let event = self.recv().expect("read from compositor");
            if want(event.0, event.1) {
                return event;
            }
        }
    }

    fn bind(&mut self, registry: u32, name: u32, iface: &str, version: u32, id: u32) {
        let mut e = Encoder::begin(registry, registry_req::BIND);
        e.put_uint(name)
            .put_string(iface)
            .put_uint(version)
            .put_new_id(id);
        self.send(e);
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        for fd in self.pending_fds.drain(..) {
            // SAFETY: each descriptor arrived over SCM_RIGHTS and is ours.
            unsafe { libc::close(fd) };
        }
    }
}

/// Bind `wl_compositor` (id 3), `wl_shm` (4) and `wl_seat` (5), and drain the
/// events those binds produce.
fn bind_core(c: &mut Client) -> (u32, u32, u32) {
    let registry = c.alloc_id();
    let mut e = Encoder::begin(1, display_req::GET_REGISTRY);
    e.put_new_id(registry);
    c.send(e);
    // A sync after the registry request bounds the global burst.
    const SYNC_ID: u32 = 0x4000_0000;
    let mut e = Encoder::begin(1, display_req::SYNC);
    e.put_new_id(SYNC_ID);
    c.send(e);

    let mut globals: Vec<(String, u32)> = Vec::new();
    loop {
        let (obj, op, body, _) = c.recv().expect("registry");
        if obj == registry && op == registry_ev::GLOBAL {
            let args = wire::decode_body("usu", &body, &[]).unwrap();
            globals.push((
                args[1].as_str().unwrap().to_string(),
                args[0].as_u32().unwrap(),
            ));
        }
        if obj == 1 && op == display_ev::DELETE_ID {
            break;
        }
    }
    let name = |iface: &str| {
        globals
            .iter()
            .find(|(n, _)| n == iface)
            .unwrap_or_else(|| panic!("missing global {iface}"))
            .1
    };

    let compositor = c.alloc_id();
    let shm = c.alloc_id();
    let seat = c.alloc_id();
    c.bind(
        registry,
        name(WL_COMPOSITOR),
        WL_COMPOSITOR,
        VERSION_COMPOSITOR,
        compositor,
    );
    c.bind(registry, name(WL_SHM), WL_SHM, VERSION_SHM, shm);
    c.bind(registry, name(WL_SEAT), WL_SEAT, VERSION_SEAT, seat);

    // Drain shm formats and the seat's capability/name pair.
    let mut formats = 0;
    let mut capabilities = None;
    let mut named = false;
    while formats < 2 || capabilities.is_none() || !named {
        let (obj, op, body, _) = c.recv().expect("bind events");
        match (obj, op) {
            (o, shm_ev::FORMAT) if o == shm => formats += 1,
            (o, seat_ev::CAPABILITIES) if o == seat => {
                capabilities = Some(
                    wire::decode_body("u", &body, &[]).unwrap()[0]
                        .as_u32()
                        .unwrap(),
                );
            }
            (o, seat_ev::NAME) if o == seat => named = true,
            _ => {}
        }
    }
    assert_eq!(
        capabilities,
        Some(seat_capability::POINTER | seat_capability::KEYBOARD | seat_capability::TOUCH)
    );
    (compositor, shm, seat)
}

fn get_touch(c: &mut Client, seat: u32, id: u32) {
    let mut e = Encoder::begin(seat, seat_req::GET_TOUCH);
    e.put_new_id(id);
    c.send(e);
}

/// Create a `wl_keyboard` and consume its keymap descriptor (closing it).
fn get_keyboard(c: &mut Client, seat: u32, id: u32) {
    let mut e = Encoder::begin(seat, seat_req::GET_KEYBOARD);
    e.put_new_id(id);
    c.send(e);
    let (obj, op, body, fds) = c.recv_until(|o, op| o == id && op == keyboard_ev::KEYMAP);
    assert_eq!((obj, op), (id, keyboard_ev::KEYMAP));
    let args = wire::decode_body("uhu", &body, &fds).expect("keymap args");
    assert_eq!(args[0].as_u32(), Some(keyboard_keymap_format::XKB_V1));
    let fd = args[1].as_fd().expect("keymap descriptor");
    // SAFETY: the descriptor arrived over SCM_RIGHTS and is ours.
    let mut keymap = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
    let mut text = String::new();
    keymap.read_to_string(&mut text).expect("read keymap");
    assert_eq!(text, format!("{KEYMAP_XKB_V1}\0"));
}

/// Create a surface and commit an opaque `width`x`height` ARGB buffer.
fn commit_surface(
    c: &mut Client,
    compositor: u32,
    shm: u32,
    surface: u32,
    width: u32,
    height: u32,
) {
    let mut e = Encoder::begin(compositor, compositor_req::CREATE_SURFACE);
    e.put_new_id(surface);
    c.send(e);

    let stride = width * 4;
    let size = stride * height;
    let fd = nilui_gpu::wayland::shm::create_pool_fd(size).expect("memfd");
    let pool = 0x300;
    let buffer = 0x301;
    let mut e = Encoder::begin(shm, shm_req::CREATE_POOL);
    e.put_new_id(pool).put_fd(fd).put_int(size as i32);
    c.send(e);
    let mut e = Encoder::begin(pool, shm_pool_req::CREATE_BUFFER);
    e.put_new_id(buffer)
        .put_int(0)
        .put_int(width as i32)
        .put_int(height as i32)
        .put_int(stride as i32)
        .put_uint(shm_format::ARGB8888);
    c.send(e);
    let mut e = Encoder::begin(surface, surface_req::ATTACH);
    e.put_object(buffer).put_int(0).put_int(0);
    c.send(e);
    c.send(Encoder::begin(surface, surface_req::COMMIT));
}

// ─── the fake daemon ────────────────────────────────────────────────────────

struct FakeInputd {
    socket: PathBuf,
    /// Batches handed out, one per `InputPollEvents`, once `go` is set.
    batches: Arc<Mutex<VecDeque<Vec<InputEvent>>>>,
    go: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl FakeInputd {
    fn start(dir: &Path, width: f32, height: f32) -> Self {
        let socket = dir.join("input.sock");
        let listener = UnixListener::bind(&socket).expect("bind fake inputd socket");
        let batches = Arc::new(Mutex::new(VecDeque::new()));
        let go = Arc::new(AtomicBool::new(false));

        let batches_thread = Arc::clone(&batches);
        let go_thread = Arc::clone(&go);
        let join = std::thread::spawn(move || {
            // One client is enough: the bridge holds one connection for a
            // session and reconnects only on failure.
            let (mut stream, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(_) => return,
            };
            loop {
                let frame = match Frame::read_from(&mut stream) {
                    Ok(f) => f,
                    Err(_) => return, // bridge went away
                };
                let response = match MessageType::from(frame.message_type) {
                    MessageType::InputGeometryRequest => {
                        let payload = InputGeometryPayload { width, height };
                        Frame::with_json(
                            MessageType::InputGeometryResponse,
                            frame.request_id,
                            &payload,
                        )
                        .expect("encode geometry")
                    }
                    MessageType::InputPollEvents => {
                        let events = if go_thread.load(Ordering::SeqCst) {
                            batches_thread
                                .lock()
                                .unwrap()
                                .pop_front()
                                .unwrap_or_default()
                        } else {
                            Vec::new()
                        };
                        Frame::with_json(MessageType::InputEventsBatch, frame.request_id, &events)
                            .expect("encode batch")
                    }
                    _ => Frame::new(
                        MessageType::ErrorResponse,
                        frame.request_id,
                        b"unsupported".to_vec(),
                    ),
                };
                if response.write_to(&mut stream).is_err() {
                    return;
                }
            }
        });

        Self {
            socket,
            batches,
            go,
            join: Some(join),
        }
    }

    fn script(&self, batch: Vec<InputEvent>) {
        self.batches.lock().unwrap().push_back(batch);
    }

    fn release(&self) {
        self.go.store(true, Ordering::SeqCst);
    }
}

impl Drop for FakeInputd {
    fn drop(&mut self) {
        // The bridge is stopped by the caller; the fake thread exits when the
        // socket closes, so a short join is enough. Do not hang a failed test.
        if let Some(join) = self.join.take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !join.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            if join.is_finished() {
                let _ = join.join();
            }
        }
    }
}

// ─── the bridge, end to end ─────────────────────────────────────────────────

#[test]
fn inputd_touch_and_keys_reach_a_real_client_scaled_and_framed() {
    let dir = TempDir::new("touch");
    let output = OutputInfo {
        width: 128,
        height: 128,
        refresh_mhz: 60_000,
    };

    // inputd's geometry is deliberately 1080x2340, not the 128x128 output: the
    // bridge must scale from the reply, not assume they agree.
    let fake = FakeInputd::start(&dir.dir, 1080.0, 2340.0);

    let server =
        Arc::new(WaylandServer::bind(dir.path("wayland-0"), output).expect("bind compositor"));
    let stop = Arc::new(AtomicBool::new(false));
    let bridge = inputd::spawn(
        Arc::clone(&server),
        fake.socket.clone(),
        output,
        Layout::Fullscreen,
        Arc::clone(&stop),
    )
    .expect("spawn bridge");

    let accept_server = Arc::clone(&server);
    let accept = std::thread::spawn(move || {
        let _ = accept_server.run();
    });

    // ── client 1: seat, touch, keyboard and a surface ──────────────────────
    let mut c = Client::connect(&dir.path("wayland-0"));
    let (compositor, shm, seat) = bind_core(&mut c);
    let touch = c.alloc_id();
    let keyboard = c.alloc_id();
    get_touch(&mut c, seat, touch);
    get_keyboard(&mut c, seat, keyboard);
    let surface = c.alloc_id();
    commit_surface(&mut c, compositor, shm, surface, 128, 128);

    let state = server.state();
    let target = SurfaceKey {
        client: 1,
        object: surface,
    };
    assert!(
        wait_until(Duration::from_secs(5), || state
            .lock()
            .unwrap()
            .frame(target)
            .is_some()),
        "the client's surface was never committed"
    );

    // Keyboard focus is the compositor's policy, not the bridge's: touch does
    // not move it. Set it the same way the pointer path does, then the bridge's
    // forwarded keys have a destination.
    server
        .inject_pointer(PointerInput::Enter {
            target,
            x: 1.0,
            y: 1.0,
        })
        .expect("focus the surface for keys");
    c.recv_until(|o, op| o == keyboard && op == keyboard_ev::ENTER);

    // ── script the real daemon's output ────────────────────────────────────
    // 540,1170 in 1080x2340 is the centre: 64,64 in a 128x128 output.
    fake.script(vec![
        InputEvent::TouchDown {
            id: 0,
            x: 540.0,
            y: 1170.0,
        },
        // 1200,1200 scales to (142.2, 65.6), outside the 128x128 surface: the
        // grab, not a new hit test, must still deliver it.
        InputEvent::TouchMove {
            id: 0,
            x: 1200.0,
            y: 1200.0,
        },
        InputEvent::TouchUp { id: 0 },
    ]);
    // An untracked id must produce nothing at all.
    fake.script(vec![
        InputEvent::TouchMove {
            id: 7,
            x: 10.0,
            y: 10.0,
        },
        InputEvent::TouchUp { id: 7 },
    ]);
    // Gestures are shell-level summaries of contacts already forwarded. They
    // must not become a second contact.
    fake.script(vec![
        InputEvent::Tap { x: 5.0, y: 5.0 },
        InputEvent::DoubleTap { x: 5.0, y: 5.0 },
        InputEvent::LongPress { x: 5.0, y: 5.0 },
        InputEvent::Swipe {
            direction: SwipeDirection::Left,
            velocity: 900.0,
        },
        InputEvent::Drag {
            x: 5.0,
            y: 5.0,
            dx: 2.0,
            dy: 1.0,
        },
        InputEvent::MultiTouchPinch {
            center_x: 5.0,
            center_y: 5.0,
            scale: 1.5,
        },
    ]);
    fake.script(vec![
        InputEvent::KeyDown {
            code: 30,
            name: "Unknown".into(),
        },
        InputEvent::KeyUp {
            code: 30,
            name: "Unknown".into(),
        },
    ]);
    fake.release();

    // ── read what the client actually received ─────────────────────────────
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut touch_ops: Vec<u16> = Vec::new();
    let mut down: Option<(u32, i32, f64, f64)> = None;
    let mut motion: Option<(i32, f64, f64)> = None;
    let mut up_id: Option<i32> = None;
    let mut frames = 0usize;
    let mut presses: Vec<(u32, u32)> = Vec::new();

    while frames == 0 || presses.len() < 2 {
        assert!(
            Instant::now() < deadline,
            "timed out; touch ops {touch_ops:?}, frames {frames}, keys {presses:?}"
        );
        let (obj, op, body, _fds) = c.recv().expect("client read");
        if obj == touch {
            touch_ops.push(op);
            match op {
                touch_ev::DOWN => {
                    let args = wire::decode_body("uuoiff", &body, &[]).unwrap();
                    down = Some((
                        args[2].as_u32().unwrap(),
                        args[3].as_i32().unwrap(),
                        args[4].as_f64().unwrap(),
                        args[5].as_f64().unwrap(),
                    ));
                }
                touch_ev::MOTION => {
                    let args = wire::decode_body("uiff", &body, &[]).unwrap();
                    motion = Some((
                        args[1].as_i32().unwrap(),
                        args[2].as_f64().unwrap(),
                        args[3].as_f64().unwrap(),
                    ));
                }
                touch_ev::UP => {
                    let args = wire::decode_body("uui", &body, &[]).unwrap();
                    up_id = args[2].as_i32();
                }
                touch_ev::FRAME => frames += 1,
                other => panic!("unexpected touch opcode {other}"),
            }
        } else if obj == keyboard && op == keyboard_ev::KEY {
            let args = wire::decode_body("uuuu", &body, &[]).unwrap();
            presses.push((args[2].as_u32().unwrap(), args[3].as_u32().unwrap()));
        }
    }

    // Exactly one batch carried touch, so exactly one frame closes it. The
    // untracked-id batch and the gesture batch contributed nothing.
    assert_eq!(
        touch_ops,
        vec![
            touch_ev::DOWN,
            touch_ev::MOTION,
            touch_ev::UP,
            touch_ev::FRAME
        ],
        "one framed down/move/up sample, and no gesture-derived contacts"
    );
    assert_eq!(frames, 1, "one wl_touch.frame per polled touch batch");

    let (surface_object, id, x, y) = down.expect("a touch down");
    assert_eq!(surface_object, surface, "down names the hit surface");
    assert_eq!(id, 0);
    assert!((x - 64.0).abs() < 0.01, "x scaled to {x}, expected 64");
    assert!((y - 64.0).abs() < 0.01, "y scaled to {y}, expected 64");

    let (motion_id, mx, my) = motion.expect("a touch motion");
    assert_eq!(motion_id, 0);
    assert!(
        (mx - 1200.0 / 1080.0 * 128.0).abs() < 0.01,
        "motion x was {mx}"
    );
    assert!(
        (my - 1200.0 / 2340.0 * 128.0).abs() < 0.01,
        "motion y was {my}"
    );
    assert_eq!(up_id, Some(0));

    // The server subtracts 8 from the Linux key code; KEY_A(30) -> 22.
    let states: Vec<u32> = presses.iter().map(|(_, s)| *s).collect();
    assert_eq!(presses[0].0, 22, "key code on the wire");
    assert_eq!(
        states,
        vec![keyboard_key_state::PRESSED, keyboard_key_state::RELEASED],
        "press then release"
    );

    // ── a second client must see none of it ────────────────────────────────
    let mut other = Client::connect(&dir.path("wayland-0"));
    let (_c2, _s2, seat2) = bind_core(&mut other);
    let touch2 = other.alloc_id();
    get_touch(&mut other, seat2, touch2);
    other
        .stream
        .set_read_timeout(Some(Duration::from_millis(400)))
        .unwrap();
    match other.recv() {
        Err(e) => assert!(
            matches!(
                e.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ),
            "the second client's read failed for an unexpected reason: {e}"
        ),
        Ok((obj, op, _, _)) => {
            panic!("the second client received an event it must not have: object {obj} opcode {op}")
        }
    }

    // ── shutdown ───────────────────────────────────────────────────────────
    stop.store(true, Ordering::SeqCst);
    bridge.join().expect("the bridge thread must exit cleanly");
    server.shutdown();
    let _ = accept.join();
    drop(fake);
}

#[test]
fn an_absent_inputd_retries_and_does_not_block_shutdown() {
    let dir = TempDir::new("absent");
    let output = OutputInfo {
        width: 128,
        height: 128,
        refresh_mhz: 60_000,
    };
    let server =
        Arc::new(WaylandServer::bind(dir.path("wayland-0"), output).expect("bind compositor"));
    let stop = Arc::new(AtomicBool::new(false));

    // Nothing is listening on this path.
    let handle = inputd::spawn(
        Arc::clone(&server),
        dir.path("missing-input.sock"),
        output,
        Layout::Fullscreen,
        Arc::clone(&stop),
    )
    .expect("spawn bridge");

    // It must still be retrying rather than having panicked or exited, and the
    // first backoff has had time to run.
    std::thread::sleep(Duration::from_millis(350));
    assert!(
        !handle.is_finished(),
        "the bridge gave up instead of retrying an absent inputd"
    );

    stop.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !handle.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        handle.is_finished(),
        "the bridge did not notice the stop flag within two seconds"
    );
    handle.join().expect("the bridge thread must exit cleanly");
    server.shutdown();
}
