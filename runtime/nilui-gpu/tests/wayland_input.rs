#![cfg(unix)]
// runtime/nilui-gpu/tests/wayland_input.rs — cross-process pointer/keyboard test
//
// The unit tests in `src/wayland/server.rs` drive the server in the same
// process. This test proves the input path through the *real* compositor
// binary and a *real* socket, including the SCM_RIGHTS keymap descriptor:
//
//   test process (client)  --get_pointer/get_keyboard-->  wayland_compositor
//                          <--enter/motion/button/key----  (--input-demo)
//
// `--input-demo` is a development driver for the same `inject_pointer`/
// `inject_key` functions `services/inputd` will call. It reads no device.

use std::io::Read;
use std::os::fd::RawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nilui_gpu::wayland::input::KEYMAP_XKB_V1;
use nilui_gpu::wayland::protocol::*;
use nilui_gpu::wayland::server::{recv_with_fds, send_with_fds};
use nilui_gpu::wayland::wire::{self, Encoder};

/// A unique runtime directory, removed on drop.
struct TempRuntime {
    dir: PathBuf,
}

impl TempRuntime {
    fn new(tag: &str) -> Self {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("onuron-wl-input-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create runtime dir");
        Self { dir }
    }

    fn socket(&self) -> PathBuf {
        self.dir.join("wayland-0")
    }
}

impl Drop for TempRuntime {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Kills a child process on drop, so a failed assertion cannot leak a process.
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if predicate() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    predicate()
}

/// A raw Wayland client with just enough code to bind a seat and read events.
struct Client {
    stream: UnixStream,
    buf: Vec<u8>,
    pending_fds: Vec<RawFd>,
    next_id: u32,
}

impl Client {
    fn connect(path: &std::path::Path) -> Self {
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

    fn recv(&mut self) -> (u32, u16, Vec<u8>, Vec<RawFd>) {
        loop {
            if self.buf.len() >= wire::HEADER_SIZE {
                let size = wire::declared_size(&self.buf).expect("framing");
                if self.buf.len() >= size {
                    let msg: Vec<u8> = self.buf.drain(..size).collect();
                    let (obj, op, body) = wire::decode_message(&msg).expect("decode");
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
            assert!(n > 0, "the compositor closed the connection");
            self.buf.extend_from_slice(&chunk[..n]);
            self.pending_fds.extend(fds);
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

    /// Read until one message matches, so unrelated events are skipped.
    fn recv_until(
        &mut self,
        mut want: impl FnMut(u32, u16) -> bool,
    ) -> (u32, u16, Vec<u8>, Vec<RawFd>) {
        loop {
            let event = self.recv();
            if want(event.0, event.1) {
                return event;
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        for fd in self.pending_fds.drain(..) {
            // SAFETY: the descriptor arrived over SCM_RIGHTS and is ours.
            unsafe { libc::close(fd) };
        }
    }
}

#[test]
fn compositor_delivers_pointer_and_keyboard_events_to_a_separate_client() {
    let rt = TempRuntime::new("events");
    let compositor_bin = env!("CARGO_BIN_EXE_wayland_compositor");

    let log_path = rt.dir.join("compositor.log");
    let log = std::fs::File::create(&log_path).expect("create log");
    let compositor = Command::new(compositor_bin)
        .args(["--width", "128", "--height", "128", "--input-demo"])
        .env("XDG_RUNTIME_DIR", &rt.dir)
        .stdout(Stdio::from(log))
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn compositor");
    let _guard = ChildGuard(compositor);

    assert!(
        wait_until(Duration::from_secs(10), || {
            rt.socket().exists()
                && std::fs::read_to_string(&log_path)
                    .map(|s| s.contains("event loop ready"))
                    .unwrap_or(false)
        }),
        "compositor did not reach its event loop"
    );

    // ── Handshake ───────────────────────────────────────────────────────────
    let mut c = Client::connect(&rt.socket());
    let registry = c.alloc_id();
    let mut e = Encoder::begin(1, display_req::GET_REGISTRY);
    e.put_new_id(registry);
    c.send(e);

    // A sync bounds the registry burst without counting globals.
    const SYNC_ID: u32 = 0x4000_0000;
    let mut e = Encoder::begin(1, display_req::SYNC);
    e.put_new_id(SYNC_ID);
    c.send(e);

    let mut names: Vec<(String, u32)> = Vec::new();
    loop {
        let (obj, op, body, _) = c.recv();
        if obj == registry && op == registry_ev::GLOBAL {
            let args = wire::decode_body("usu", &body, &[]).unwrap();
            names.push((
                args[1].as_str().unwrap().to_string(),
                args[0].as_u32().unwrap(),
            ));
        }
        if obj == 1 && op == display_ev::DELETE_ID {
            break;
        }
    }
    let global = |iface: &str| {
        names
            .iter()
            .find(|(name, _)| name == iface)
            .unwrap_or_else(|| panic!("missing global {iface}"))
            .1
    };

    let compositor = c.alloc_id();
    let shm = c.alloc_id();
    let seat = c.alloc_id();
    c.bind(
        registry,
        global(WL_COMPOSITOR),
        WL_COMPOSITOR,
        VERSION_COMPOSITOR,
        compositor,
    );
    c.bind(registry, global(WL_SHM), WL_SHM, VERSION_SHM, shm);
    c.bind(registry, global(WL_SEAT), WL_SEAT, VERSION_SEAT, seat);

    // Drain the events the binds produce, and assert the capability mask really
    // advertises all three devices on the wire.
    let mut formats = 0;
    let mut capabilities = None;
    let mut named = false;
    while formats < 2 || capabilities.is_none() || !named {
        let (obj, op, body, _) = c.recv();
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

    // ── Pointer and keyboard objects ────────────────────────────────────────
    let pointer = c.alloc_id();
    let keyboard = c.alloc_id();
    let mut e = Encoder::begin(seat, seat_req::GET_POINTER);
    e.put_new_id(pointer);
    c.send(e);
    let mut e = Encoder::begin(seat, seat_req::GET_KEYBOARD);
    e.put_new_id(keyboard);
    c.send(e);

    // The keymap must arrive as a descriptor, and its contents must be the
    // real XKB map. This is the cross-process SCM_RIGHTS proof.
    let (obj, op, body, fds) = c.recv_until(|o, op| o == keyboard && op == keyboard_ev::KEYMAP);
    assert_eq!((obj, op), (keyboard, keyboard_ev::KEYMAP));
    let args = wire::decode_body("uhu", &body, &fds).expect("keymap args");
    assert_eq!(args[0].as_u32(), Some(keyboard_keymap_format::XKB_V1));
    let fd = args[1].as_fd().expect("keymap descriptor");
    let size = args[2].as_u32().unwrap();
    // SAFETY: the descriptor arrived over SCM_RIGHTS and is ours.
    let mut keymap = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
    let mut text = String::new();
    keymap.read_to_string(&mut text).expect("read keymap");
    assert_eq!(text, format!("{KEYMAP_XKB_V1}\0"));
    assert_eq!(size as usize, text.len());
    assert!(text.starts_with("xkb_keymap {"));

    // ── A mapped surface for the compositor to inject into ──────────────────
    let surface = c.alloc_id();
    let mut e = Encoder::begin(compositor, compositor_req::CREATE_SURFACE);
    e.put_new_id(surface);
    c.send(e);

    let pool = 0x300;
    let buffer = 0x301;
    let pool_fd = nilui_gpu::wayland::shm::create_pool_fd(4).expect("memfd");
    let mut e = Encoder::begin(shm, shm_req::CREATE_POOL);
    e.put_new_id(pool).put_fd(pool_fd).put_int(4);
    c.send(e);
    let mut e = Encoder::begin(pool, shm_pool_req::CREATE_BUFFER);
    e.put_new_id(buffer)
        .put_int(0)
        .put_int(1)
        .put_int(1)
        .put_int(4)
        .put_uint(shm_format::ARGB8888);
    c.send(e);
    let mut e = Encoder::begin(surface, surface_req::ATTACH);
    e.put_object(buffer).put_int(0).put_int(0);
    c.send(e);
    c.send(Encoder::begin(surface, surface_req::COMMIT));

    // ── Collect the injected burst ──────────────────────────────────────────
    let mut pointer_enter = false;
    let mut motion = false;
    let mut button_pressed = false;
    let mut button_released = false;
    let mut keyboard_enter = false;
    let mut key_pressed = false;
    let mut key_released = false;
    let mut serials: Vec<u32> = Vec::new();
    let mut deadline = Instant::now() + Duration::from_secs(10);

    while !(pointer_enter
        && motion
        && button_pressed
        && button_released
        && keyboard_enter
        && key_pressed
        && key_released)
    {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the input burst (enter={pointer_enter} motion={motion} \
             press={button_pressed} release={button_released} keyboard={keyboard_enter} \
             key={key_pressed}/{key_released})"
        );
        let (obj, op, body, _fds) = c.recv();
        if obj == 1 && op == display_ev::ERROR {
            let args = wire::decode_body("ous", &body, &[]).unwrap();
            panic!(
                "compositor sent a protocol error on object {:?}: {}",
                args[0].as_u32(),
                args[2].as_str().unwrap_or("")
            );
        }
        if obj != pointer && obj != keyboard {
            continue;
        }
        match (obj, op) {
            (p, pointer_ev::ENTER) if p == pointer => {
                let args = wire::decode_body("uoff", &body, &[]).unwrap();
                assert_eq!(
                    args[1].as_u32(),
                    Some(surface),
                    "enter names the client's surface"
                );
                assert_eq!(args[2].as_f64(), Some(10.5));
                assert_eq!(args[3].as_f64(), Some(20.25));
                serials.push(args[0].as_u32().unwrap());
                pointer_enter = true;
            }
            (p, pointer_ev::MOTION) if p == pointer => {
                let args = wire::decode_body("uff", &body, &[]).unwrap();
                assert_eq!(args[1].as_f64(), Some(12.0));
                assert_eq!(args[2].as_f64(), Some(22.0));
                motion = true;
            }
            (p, pointer_ev::BUTTON) if p == pointer => {
                let args = wire::decode_body("uuuu", &body, &[]).unwrap();
                assert_eq!(args[2].as_u32(), Some(0x110), "BTN_LEFT");
                match args[3].as_u32() {
                    Some(pointer_button_state::PRESSED) => button_pressed = true,
                    Some(pointer_button_state::RELEASED) => button_released = true,
                    other => panic!("unexpected button state {other:?}"),
                }
                serials.push(args[0].as_u32().unwrap());
            }
            (k, keyboard_ev::ENTER) if k == keyboard => {
                let args = wire::decode_body("uoa", &body, &[]).unwrap();
                assert_eq!(args[1].as_u32(), Some(surface));
                serials.push(args[0].as_u32().unwrap());
                keyboard_enter = true;
            }
            (k, keyboard_ev::KEY) if k == keyboard => {
                let args = wire::decode_body("uuuu", &body, &[]).unwrap();
                assert_eq!(args[2].as_u32(), Some(22), "KEY_A(30) - 8");
                match args[3].as_u32() {
                    Some(keyboard_key_state::PRESSED) => key_pressed = true,
                    Some(keyboard_key_state::RELEASED) => key_released = true,
                    other => panic!("unexpected key state {other:?}"),
                }
                serials.push(args[0].as_u32().unwrap());
            }
            (k, keyboard_ev::MODIFIERS) if k == keyboard => {
                let args = wire::decode_body("uuuuu", &body, &[]).unwrap();
                serials.push(args[0].as_u32().unwrap());
            }
            // Frames, axis and repeat_info are expected but not the point here.
            _ => {}
        }
        deadline = Instant::now() + Duration::from_secs(10);
    }

    assert!(
        serials.windows(2).all(|w| w[1] > w[0]),
        "input serials must increase across the seat, got {serials:?}"
    );

    // The compositor must have reported injecting through the shared API.
    // Poll instead of reading once: the demo line is printed by the
    // compositor thread after the burst is delivered, so a single read
    // races it under load (measured CI failure, 2026-12-14).
    let injected_logged = wait_until(Duration::from_secs(5), || {
        let mut log_text = String::new();
        if let Ok(mut f) = std::fs::File::open(&log_path) {
            let _ = f.read_to_string(&mut log_text);
        }
        log_text.contains("input demo: injected pointer and key events")
    });
    let mut log_text = String::new();
    if let Ok(mut f) = std::fs::File::open(&log_path) {
        let _ = f.read_to_string(&mut log_text);
    }
    assert!(
        injected_logged,
        "the compositor did not run the input demo\nlog:\n{log_text}"
    );
}
