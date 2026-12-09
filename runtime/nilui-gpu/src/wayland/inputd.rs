// runtime/nilui-gpu/src/wayland/inputd.rs — the bridge from `services/inputd`
// to the Wayland seat.
//
// `services/inputd` owns `/dev/input`, decodes evdev and publishes recognised
// events over framed `nilprotocol` IPC on `/run/onuron/input.sock`. The
// compositor has `WaylandServer::inject_touch`/`inject_key` but until this module
// nothing connected the two: only the `--input-demo` synthetic burst ever
// produced a `wl_touch` event. This is the real source.
//
// This crate still never opens `/dev/input`. The daemon is the hardware owner;
// this is only a client, exactly as ADR-0030/ADR-0038/ADR-0040 require.
//
// Translation contract (ADR-0040):
//
//   * one event model — `nilprotocol::InputEvent`, not a copy;
//   * inputd answers `InputGeometryRequest` with the pixel size its tracker was
//     configured for, and every coordinate is scaled from that geometry to this
//     output before it is hit-tested;
//   * `TouchDown` hit-tests with `compose::surface_at` and names the surface;
//     `TouchMove`/`TouchUp` carry only the id and ride the server's implicit
//     grab. A motion/up for an id this session never sent down is dropped here as
//     well as by the server;
//   * coordinates passed to `inject_touch` are surface-local (what `wl_touch`
//     defines), obtained from the same fit-and-centre transform compositing uses;
//     when a surface fills the output that mapping is the identity;
//   * gestures (`Tap`, `Swipe`, `Drag`, `Pinch`, …) are ignored. inputd already
//     emitted the raw contacts; injecting the summary too would report one
//     finger twice;
//   * `KeyDown`/`KeyUp` become `KeyInput::Key`; the server subtracts 8 for the
//     wire code;
//   * a polled batch that carried a touch event is closed with exactly one
//     `wl_touch.frame`;
//   * if inputd is absent or dies the bridge backs off and retries forever. It
//     never takes the compositor down and never blocks shutdown.

use std::collections::HashMap;
use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use nilprotocol::{
    Frame, InputEvent, InputGeometryPayload, MessageType, HEADER_SIZE, MAX_PAYLOAD_SIZE,
    PROTOCOL_MAGIC,
};

use super::compose::{output_to_surface, surface_at, Layout};
use super::input::{KeyInput, TouchInput};
use super::server::{OutputInfo, SurfaceKey, WaylandServer};

/// Where `services/inputd` listens by default.
pub const DEFAULT_INPUT_SOCKET: &str = "/run/onuron/input.sock";

/// The display size `services/inputd` configures its tracker with
/// (`MultiTouchTracker::new(1080.0, 2340.0)`).
///
/// This is **not** a coordinate assumption. It is only used to decide whether a
/// geometry-less inputd can be trusted at this output size (see
/// [`fallback_scale`]). The normal path asks the daemon.
pub const INPUTD_DEFAULT_GEOMETRY: (f32, f32) = (1080.0, 2340.0);

/// How far the output may differ from [`INPUTD_DEFAULT_GEOMETRY`] when inputd
/// cannot answer the geometry request. Beyond this an unscaled coordinate would
/// be visibly wrong, so touch is refused rather than guessed.
const UNVERIFIED_GEOMETRY_TOLERANCE_PX: f32 = 2.0;

/// How often the bridge asks for an event batch.
const POLL_INTERVAL: Duration = Duration::from_millis(8);

/// Socket read timeout, so a stop request is noticed even when inputd has
/// nothing to say. Partial frames are buffered, so a timeout never desynchronises
/// the stream.
const READ_TIMEOUT: Duration = Duration::from_millis(200);

const RETRY_MIN: Duration = Duration::from_millis(100);
const RETRY_MAX: Duration = Duration::from_secs(2);

/// The pixel geometry inputd coordinates are expressed in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    pub width: f32,
    pub height: f32,
}

impl Geometry {
    /// A geometry we can divide by. Zero, negative and non-finite sizes cannot
    /// be scaled from, so they are treated as "no geometry".
    pub fn usable(self) -> Option<Self> {
        if self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.0
            && self.height > 0.0
        {
            Some(self)
        } else {
            None
        }
    }
}

/// A linear map from inputd geometry to compositor output pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scale {
    sx: f64,
    sy: f64,
}

impl Scale {
    /// Build the scale from a real geometry reply and the output it must reach.
    /// `None` for a degenerate input or output: never invent a divisor.
    pub fn new(geometry: Geometry, output: OutputInfo) -> Option<Self> {
        let geometry = geometry.usable()?;
        if output.width == 0 || output.height == 0 {
            return None;
        }
        Some(Self {
            sx: output.width as f64 / geometry.width as f64,
            sy: output.height as f64 / geometry.height as f64,
        })
    }

    /// Scale one inputd coordinate into output space.
    pub fn apply(&self, x: f32, y: f32) -> (f64, f64) {
        (x as f64 * self.sx, y as f64 * self.sy)
    }
}

/// The scale to assume when inputd will not answer `InputGeometryRequest`.
///
/// The only coordinate space that can be *proved* safe without a reply is the
/// one where no scaling is needed. inputd's tracker is configured for
/// [`INPUTD_DEFAULT_GEOMETRY`], so an output within
/// [`UNVERIFIED_GEOMETRY_TOLERANCE_PX`] of that size may use the identity map
/// (again: the output size, not the default, is what a coordinate is interpreted
/// in). Anything else returns `None` — a wrong-coordinate touch is worse than no
/// touch.
pub fn fallback_scale(output: OutputInfo) -> Option<Scale> {
    let (w, h) = INPUTD_DEFAULT_GEOMETRY;
    let dx = (output.width as f32 - w).abs();
    let dy = (output.height as f32 - h).abs();
    if dx <= UNVERIFIED_GEOMETRY_TOLERANCE_PX && dy <= UNVERIFIED_GEOMETRY_TOLERANCE_PX {
        Scale::new(
            Geometry {
                width: output.width as f32,
                height: output.height as f32,
            },
            output,
        )
    } else {
        None
    }
}

/// Start the input bridge on its own thread.
///
/// This is the only entry point the binary and the tests use, so the code under
/// test is the code that runs. The thread reconnects with exponential backoff
/// (100 ms → 2 s) for as long as `stop` is false, and returns promptly once it is
/// set; it never blocks shutdown waiting for a daemon that is not there.
pub fn spawn(
    server: Arc<WaylandServer>,
    socket: PathBuf,
    output: OutputInfo,
    layout: Layout,
    stop: Arc<AtomicBool>,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("inputd-bridge".to_string())
        .spawn(move || run(server, socket, output, layout, stop))
}

fn run(
    server: Arc<WaylandServer>,
    socket: PathBuf,
    output: OutputInfo,
    layout: Layout,
    stop: Arc<AtomicBool>,
) {
    let mut backoff = RETRY_MIN;
    // `Some(true)` = connected, `Some(false)` = unavailable, `None` = no
    // transition logged yet. One log per transition, never one per poll.
    let mut last: Option<bool> = None;

    while !stop.load(Ordering::SeqCst) {
        match session(&server, &socket, output, layout, &stop, &mut last) {
            Ok(()) => return, // stop requested while connected
            Err(reason) => {
                if last != Some(false) {
                    last = Some(false);
                    eprintln!(
                        "[inputd] unavailable: {reason}; retrying (input stays disabled meanwhile)"
                    );
                }
                sleep_unless_stopped(&stop, backoff);
                backoff = (backoff * 2).min(RETRY_MAX);
            }
        }
    }
}

/// One connection: geometry, then poll/translate until inputd goes away or a
/// stop is requested. `Ok(())` means "stop", not "connected forever".
fn session(
    server: &WaylandServer,
    socket: &Path,
    output: OutputInfo,
    layout: Layout,
    stop: &AtomicBool,
    last: &mut Option<bool>,
) -> Result<(), String> {
    let mut conn = Framed::connect(socket)
        .map_err(|e| format!("could not connect to {}: {e}", socket.display()))?;

    if *last != Some(true) {
        *last = Some(true);
        println!("[inputd] connected: {}", socket.display());
    }

    let scale = match conn.request_geometry(stop) {
        Ok(Some(geometry)) => match Scale::new(geometry, output) {
            Some(scale) => Some(scale),
            None => {
                eprintln!(
                    "[inputd] geometry {:?} is unusable; refusing to forward touch",
                    geometry
                );
                None
            }
        },
        Ok(None) => return Ok(()), // stop during the handshake
        Err(e) => {
            eprintln!("[inputd] geometry request failed: {e}");
            match fallback_scale(output) {
                Some(scale) => {
                    eprintln!(
                        "[inputd] output {}x{} is within {UNVERIFIED_GEOMETRY_TOLERANCE_PX}px of \
                         inputd's default {}x{}; using the identity geometry",
                        output.width,
                        output.height,
                        INPUTD_DEFAULT_GEOMETRY.0,
                        INPUTD_DEFAULT_GEOMETRY.1
                    );
                    Some(scale)
                }
                None => {
                    eprintln!(
                        "[inputd] output {}x{} differs from inputd's default {}x{} and no geometry \
                         was answered; refusing to forward touch (a wrong coordinate is worse than \
                         none)",
                        output.width, output.height, INPUTD_DEFAULT_GEOMETRY.0, INPUTD_DEFAULT_GEOMETRY.1
                    );
                    None
                }
            }
        }
    };

    let mut tracked: HashMap<i32, SurfaceKey> = HashMap::new();
    let mut logged_injection_error = false;

    loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let events = match conn.poll_events(stop) {
            Ok(Some(events)) => events,
            Ok(None) => return Ok(()),
            Err(e) => return Err(format!("poll failed: {e}")),
        };

        match translate_batch(server, output, layout, scale, &events, &mut tracked) {
            Ok(true) => {
                // One frame closes the sample. `inject_touch` addresses one
                // `wl_touch.frame` per client that received an event.
                if let Err(e) = server.inject_touch(TouchInput::Frame) {
                    if !logged_injection_error {
                        logged_injection_error = true;
                        eprintln!("[inputd] frame delivery failed: {e}");
                    }
                }
            }
            Ok(false) => {}
            Err(e) => {
                // A client write failure must not tear down the bridge: the
                // compositor keeps serving everyone else.
                if !logged_injection_error {
                    logged_injection_error = true;
                    eprintln!("[inputd] event delivery failed: {e}");
                }
            }
        }

        sleep_unless_stopped(stop, POLL_INTERVAL);
    }
}

/// Translate one polled batch. Returns whether any touch event was injected
/// (i.e. whether a `frame` is owed).
fn translate_batch(
    server: &WaylandServer,
    output: OutputInfo,
    layout: Layout,
    scale: Option<Scale>,
    events: &[InputEvent],
    tracked: &mut HashMap<i32, SurfaceKey>,
) -> io::Result<bool> {
    let mut touch = false;
    let state = server.state();

    for event in events {
        match event {
            InputEvent::TouchDown { id, x, y } => {
                let Some(scale) = scale else {
                    continue;
                };
                // `wl_touch` ids are i32. A value that does not fit is not a
                // contact this bridge can name; do not let it wrap onto an id
                // that is already down.
                let Ok(tid) = i32::try_from(*id) else {
                    continue;
                };
                // A duplicate down is not a second contact.
                if tracked.contains_key(&tid) {
                    continue;
                }
                let (out_x, out_y) = scale.apply(*x, *y);
                let hit = {
                    let st = state.lock().unwrap_or_else(|e| e.into_inner());
                    surface_at(&st, output.width, output.height, layout, out_x, out_y).map(
                        |target| {
                            (
                                target,
                                output_to_surface(
                                    &st,
                                    output.width,
                                    output.height,
                                    layout,
                                    target,
                                    out_x,
                                    out_y,
                                )
                                .unwrap_or((out_x, out_y)),
                            )
                        },
                    )
                };
                let Some((target, (local_x, local_y))) = hit else {
                    // Nothing is under the finger: drop the contact instead of
                    // naming a surface that was never there.
                    continue;
                };
                server.inject_touch(TouchInput::Down {
                    target,
                    id: tid,
                    x: local_x,
                    y: local_y,
                })?;
                tracked.insert(tid, target);
                touch = true;
            }
            InputEvent::TouchMove { id, x, y } => {
                let Some(scale) = scale else {
                    continue;
                };
                let Ok(tid) = i32::try_from(*id) else {
                    continue;
                };
                let Some(&target) = tracked.get(&tid) else {
                    continue; // never sent down by this bridge
                };
                let (out_x, out_y) = scale.apply(*x, *y);
                let (local_x, local_y) = {
                    let st = state.lock().unwrap_or_else(|e| e.into_inner());
                    output_to_surface(
                        &st,
                        output.width,
                        output.height,
                        layout,
                        target,
                        out_x,
                        out_y,
                    )
                    .unwrap_or((out_x, out_y))
                };
                server.inject_touch(TouchInput::Motion {
                    id: tid,
                    x: local_x,
                    y: local_y,
                })?;
                touch = true;
            }
            InputEvent::TouchUp { id } => {
                let Ok(tid) = i32::try_from(*id) else {
                    continue;
                };
                if tracked.remove(&tid).is_none() {
                    continue; // never sent down by this bridge
                }
                server.inject_touch(TouchInput::Up { id: tid })?;
                touch = true;
            }
            InputEvent::KeyDown { code, .. } => {
                server.inject_key(KeyInput::Key {
                    keycode: *code,
                    pressed: true,
                })?;
            }
            InputEvent::KeyUp { code, .. } => {
                server.inject_key(KeyInput::Key {
                    keycode: *code,
                    pressed: false,
                })?;
            }
            // Gestures are a shell-level summary of contacts that were already
            // forwarded as raw touch. Turning one back into a contact would
            // double-report the finger, and these variants carry no contact id
            // to grab. A shell consumer may use them; this bridge must not.
            InputEvent::Tap { .. }
            | InputEvent::DoubleTap { .. }
            | InputEvent::LongPress { .. }
            | InputEvent::Swipe { .. }
            | InputEvent::Drag { .. }
            | InputEvent::MultiTouchPinch { .. } => {}
        }
    }

    Ok(touch)
}

// ─── framed client ──────────────────────────────────────────────────────────

/// A minimal framed `nilprotocol` client with a partial-frame buffer.
///
/// `Frame::read_from` on a socket with a read timeout would discard a partly
/// received frame when the timeout fires. Buffering here means a timeout is
/// just "no reply yet" and the stream stays in sync.
struct Framed {
    stream: UnixStream,
    buf: Vec<u8>,
    next_request: u64,
}

impl Framed {
    fn connect(path: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(path)?;
        stream.set_read_timeout(Some(READ_TIMEOUT))?;
        Ok(Self {
            stream,
            buf: Vec::new(),
            next_request: 1,
        })
    }

    fn send(&mut self, message_type: MessageType, payload: Vec<u8>) -> io::Result<()> {
        let request_id = self.next_request;
        self.next_request = self.next_request.wrapping_add(1);
        Frame::new(message_type, request_id, payload)
            .write_to(&mut self.stream)
            .map_err(to_io)
    }

    fn request_geometry(&mut self, stop: &AtomicBool) -> io::Result<Option<Geometry>> {
        self.send(MessageType::InputGeometryRequest, Vec::new())?;
        let Some(frame) = self.read_frame(stop)? else {
            return Ok(None);
        };
        match MessageType::from(frame.message_type) {
            MessageType::InputGeometryResponse => {
                let payload: InputGeometryPayload = frame.parse_json().map_err(to_io)?;
                Ok(Some(Geometry {
                    width: payload.width,
                    height: payload.height,
                }))
            }
            MessageType::ErrorResponse => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "inputd refused the geometry request: {}",
                    String::from_utf8_lossy(&frame.payload)
                ),
            )),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected InputGeometryResponse, got {other:?}"),
            )),
        }
    }

    fn poll_events(&mut self, stop: &AtomicBool) -> io::Result<Option<Vec<InputEvent>>> {
        self.send(MessageType::InputPollEvents, Vec::new())?;
        let Some(frame) = self.read_frame(stop)? else {
            return Ok(None);
        };
        match MessageType::from(frame.message_type) {
            MessageType::InputEventsBatch => frame.parse_json().map(Some).map_err(to_io),
            MessageType::ErrorResponse => Err(io::Error::new(
                io::ErrorKind::Other,
                format!(
                    "inputd refused a poll: {}",
                    String::from_utf8_lossy(&frame.payload)
                ),
            )),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected InputEventsBatch, got {other:?}"),
            )),
        }
    }

    /// Read one complete frame, or `None` when `stop` was set first.
    fn read_frame(&mut self, stop: &AtomicBool) -> io::Result<Option<Frame>> {
        loop {
            if self.buf.len() >= HEADER_SIZE {
                if self.buf[0..4] != PROTOCOL_MAGIC {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "inputd sent a frame with the wrong magic",
                    ));
                }
                let payload_len = u32::from_be_bytes(self.buf[4..8].try_into().unwrap());
                if payload_len > MAX_PAYLOAD_SIZE {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("inputd frame payload {payload_len} exceeds the protocol maximum"),
                    ));
                }
                let total = HEADER_SIZE + payload_len as usize;
                if self.buf.len() >= total {
                    let bytes: Vec<u8> = self.buf.drain(..total).collect();
                    return Frame::read_from(&mut io::Cursor::new(bytes))
                        .map(Some)
                        .map_err(to_io);
                }
            }

            if stop.load(Ordering::SeqCst) {
                return Ok(None);
            }

            let mut chunk = [0u8; 4096];
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "inputd closed the connection",
                    ))
                }
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) => match e.kind() {
                    io::ErrorKind::WouldBlock
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::Interrupted => continue,
                    _ => return Err(e),
                },
            }
        }
    }
}

fn to_io(error: nilprotocol::IpcError) -> io::Error {
    io::Error::new(io::ErrorKind::Other, error.to_string())
}

/// Sleep for `total`, waking early when `stop` is set (so a backoff of up to
/// two seconds cannot delay shutdown).
fn sleep_unless_stopped(stop: &AtomicBool, total: Duration) {
    let mut left = total;
    while !left.is_zero() && !stop.load(Ordering::SeqCst) {
        let step = left.min(Duration::from_millis(10));
        thread::sleep(step);
        left -= step;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(width: u32, height: u32) -> OutputInfo {
        OutputInfo {
            width,
            height,
            refresh_mhz: 60_000,
        }
    }

    #[test]
    fn geometry_scales_into_output_pixels() {
        let scale = Scale::new(
            Geometry {
                width: 1080.0,
                height: 2340.0,
            },
            output(128, 128),
        )
        .expect("usable geometry");
        let (x, y) = scale.apply(540.0, 1170.0);
        assert!((x - 64.0).abs() < 1e-6, "x was {x}");
        assert!((y - 64.0).abs() < 1e-6, "y was {y}");

        let (x, y) = scale.apply(1080.0, 2340.0);
        assert!((x - 128.0).abs() < 1e-6);
        assert!((y - 128.0).abs() < 1e-6);
    }

    #[test]
    fn degenerate_geometry_is_not_scaled_from() {
        assert!(Scale::new(
            Geometry {
                width: 0.0,
                height: 100.0
            },
            output(10, 10)
        )
        .is_none());
        assert!(Scale::new(
            Geometry {
                width: f32::NAN,
                height: 10.0
            },
            output(10, 10)
        )
        .is_none());
        assert!(Scale::new(
            Geometry {
                width: 10.0,
                height: 10.0
            },
            output(0, 10)
        )
        .is_none());
    }

    #[test]
    fn the_geometry_fallback_only_accepts_a_matching_output() {
        // inputd's tracker is configured for 1080x2340. Without a geometry reply
        // only that output (within the tolerance) can be used unscaled.
        assert!(fallback_scale(output(1080, 2340)).is_some());
        assert!(fallback_scale(output(1082, 2338)).is_some());
        assert!(fallback_scale(output(720, 1280)).is_none());
        assert!(fallback_scale(output(2340, 1080)).is_none());
    }

    #[test]
    fn the_fallback_is_the_identity_map_not_a_guess() {
        let scale = fallback_scale(output(1080, 2340)).unwrap();
        assert_eq!(scale.apply(540.0, 1170.0), (540.0, 1170.0));
    }
}
