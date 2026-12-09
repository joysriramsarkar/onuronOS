# ADR-0040: The inputd-to-Wayland Input Bridge

## Status

Accepted (2026-12-09), native input path; unproven on a physical touchscreen

## Context

ADR-0030 made the pointer and keyboard usable and ADR-0038 gave `wl_touch` a
real event model with an implicit grab. Both stopped at the same boundary: no
code called the injection API except `wayland_compositor --input-demo`, a
synthetic burst. `services/inputd` read evdev and served
`InputEvent::{TouchDown, TouchMove, TouchUp, KeyDown, KeyUp, …}` over framed IPC
on `/run/onuron/input.sock`, but nothing connected the two, so a real finger
still never reached a Wayland client.

Two defects blocked a correct connection:

1. **The event model lived in the daemon's binary crate.** `InputEvent` and
   `SwipeDirection` were declared in `services/inputd/src/main.rs`, so a
   consumer could not name them and had to copy the enum to decode
   `InputEventsBatch`. Two copies drift.
2. **Coordinates were an assumption.** inputd configures its tracker for
   1080x2340 display pixels. The compositor advertises whatever output it was
   started with. Without a geometry contract, a consumer must guess a scale, and
   a wrong guess puts every touch somewhere else.

The architectural constraints are unchanged: `services/inputd` owns `/dev/input`,
`runtime/nilui-gpu` never opens it, and the compositor's input enters through
`WaylandServer::inject_*`.

## Decision

### 1. One canonical event model in `nilprotocol`

`SwipeDirection` and `InputEvent` move to `protocol/src/lib.rs` as public types.
The serde representation is unchanged — `#[serde(tag = "type")]`, the same
variant names and fields — so an old producer and a new consumer still
interoperate. `inputd` re-exports them
(`pub use nilprotocol::{InputEvent, SwipeDirection};`), which keeps the daemon's
existing behaviour and tests intact while making the model nameable everywhere.

### 2. The geometry contract

Two message types join the input range:

| Type | Number | Direction | Payload |
| --- | --- | --- | --- |
| `InputGeometryRequest` | `0x0204` | consumer → inputd | empty |
| `InputGeometryResponse` | `0x0205` | inputd → consumer | `{"width": f32, "height": f32}` |

`InputGeometryPayload` is the payload type in `nilprotocol`. `inputd` answers
from `MultiTouchTracker::dimensions()` — the size its tracker was actually
configured with — not from a constant. That is the whole point: the number a
consumer scales with comes from the process that produced the coordinate.

### 3. Scaling and what happens without geometry

`TouchDown`/`TouchMove` coordinates are in inputd's geometry. The bridge scales
them linearly into the compositor's output:

```
out_x = x * output.width  / geometry.width
out_y = y * output.height / geometry.height
```

The scaled point is what `compose::surface_at` hit-tests, so the surface chosen
is the one a user sees under the finger. The coordinate passed to
`inject_touch` is then mapped into that surface's **local pixel space** with the
same fit-and-centre transform compositing uses
(`compose::output_to_surface`). `wl_touch` coordinates are surface-local; when a
surface fills the output this mapping is the identity, and when the compositor
scales or letterboxes a surface it is not silently treated as output pixels.

If the geometry request fails, the bridge does not guess silently:

- it logs the reason once per session;
- it uses an identity geometry **only** when the output is within
  `UNVERIFIED_GEOMETRY_TOLERANCE_PX` (2 px) of inputd's configured default
  (`INPUTD_DEFAULT_GEOMETRY = 1080x2340`). That is the only case where "no
  scaling" can be proved right to within a rounding pixel;
- otherwise it refuses to forward touch and says so. Keys carry no
  coordinates, so they are still forwarded. A wrong-coordinate touch is worse
  than no touch.

### 4. Hit-testing belongs to the compositor

`wayland/compose.rs` owns the new `surface_at(state, out_w, out_h, layout, x, y)`.
It walks the *same* `plan()` compositing uses, **topmost placement first**, and
tests the rectangle a placement actually paints (after fit-and-centre), not the
unclipped destination. Consequences, all deliberate:

- a surface that was never committed is absent from the plan and cannot be hit;
- a point in the letterbox around a differently-shaped surface hits background;
- when two placements overlap, the one painted last wins, exactly as it does on
  screen;
- a touch that hits nothing is dropped. The bridge never invents a target.

`output_to_surface` is the inverse of the blit's sampling transform. It returns
coordinates outside the surface unchanged (mapped, not clamped), because a
grabbed drag legitimately leaves the surface.

### 5. Gestures are not touch

inputd emits both raw contacts and high-level gestures (`Tap`, `DoubleTap`,
`LongPress`, `Swipe`, `Drag`, `MultiTouchPinch`). The bridge forwards the raw
contacts and **ignores every gesture variant**. A gesture is a summary of a
sequence the bridge has already delivered; injecting a `Tap` as a contact would
report the same finger twice, and the gesture variants carry no contact id to
grab. Gestures are for shell policy (navigation, recents), not for the seat.

### 6. Framing, ids and keys

- A polled batch that produced at least one touch event is closed with exactly
  one `wl_touch.frame`. A batch that produced none sends no frame — an empty
  frame would say "a sample happened" when it did not.
- The bridge keeps `HashMap<i32, SurfaceKey>` of the contacts it has sent
  `Down` for. `TouchMove`/`TouchUp` for any other id are dropped here as well as
  by the server's grab, so a malformed or replayed batch cannot end someone
  else's contact. The map is per connection and is reset on reconnect.
- `KeyDown`/`KeyUp` become `KeyInput::Key { keycode: code, pressed }`; the
  server subtracts 8 for the wire code, the same as the pointer/keyboard path
  (ADR-0030). The `name` field is informational and is not used for dispatch.

### 7. inputd absent is a reported state, never a crash

The bridge connects, and on any failure (missing socket, refused connect, EOF,
protocol error) logs **once per transition** and retries with exponential
backoff (100 ms → 2 s). It never logs once per poll, never takes the compositor
down, and stops within one read timeout when its stop flag is set. A missing
inputd leaves the seat advertised but silent — the same thing the compositor did
before this ADR, now said out loud.

The connection is an ordinary IPC peer: inputd still applies its
`ipc-policy.toml` uid/gid rule (`allowed_uids = [0, 1000]`). The bridge does not
bypass authentication.

### 8. Binary wiring

`wayland_compositor` gains:

```
--input-socket PATH   default /run/onuron/input.sock
--no-input            do not start the bridge
```

The bridge is started before the event loop and joined after the loop stops but
**before** the server is dropped, because it holds an `Arc<WaylandServer>`.
`--input-demo` remains the opt-in synthetic CI driver; when it is set the real
bridge is not started, so two independent contact streams cannot share one seat.
The binary reports one line: the bridge's own `connected` / `unavailable`
transition, or `disabled` for `--no-input` / `--input-demo`.

## Validation

`CI=true cargo test -p nilui-gpu -p inputd -p nilprotocol` passes. The evidence:

- `nilprotocol::tests::input_message_type_numbers_are_pinned` — `0x0204`/`0x0205`
  and the whole input range.
- `nilprotocol::tests::input_event_json_shape_is_unchanged` — exact JSON bytes
  for `TouchDown` and `Swipe`, so an old producer and a new consumer agree.
- `nilprotocol::tests::touch_down_batch_round_trips_through_a_frame` — a batch
  decodes to the same variants.
- `nilprotocol::tests::input_geometry_payload_round_trips_over_a_frame` — the
  geometry payload and its exact JSON.
- `inputd::tests::test_geometry_request_returns_tracker_dimensions` — the daemon
  answers the geometry request with the tracker it was built with (720x1280),
  not a constant; the other inputd tests are unchanged.
- `wayland::compose::tests::surface_at_*` — fullscreen hit, empty state, an
  unmapped surface, tiled cells, z-order (last committed wins), and the
  letterbox; `output_to_surface_*` — identity and a 2x scale, including a
  grabbed point outside the surface.
- `wayland::inputd::tests::*` — geometry→output scaling, degenerate geometry
  refusal, and the geometry fallback rules.
- `tests/wayland_inputd_bridge.rs::inputd_touch_and_keys_reach_a_real_client_scaled_and_framed`
  — the end-to-end path. A fake inputd speaks real frames over a Unix socket
  (geometry reply, then scripted batches). A real Wayland client binds the seat,
  creates `wl_touch` and `wl_keyboard`, and commits a 128x128 surface. The test
  pins: 540×1170 in a 1080x2340 geometry hits and arrives as 64×64 in a 128x128
  output; a motion outside the surface still arrives through the grab; the batch
  is exactly `down/motion/up/frame`; an untracked id 7 produces nothing; every
  gesture variant produces nothing; `KEY_A(30)` arrives as wire code 22 with
  press then release; and a second client that bound `wl_touch` receives nothing.
- `tests/wayland_inputd_bridge.rs::an_absent_inputd_retries_and_does_not_block_shutdown`
  — a nonexistent socket logs, keeps retrying past the first backoff, and
  notices the stop flag within two seconds.

These run headless: no `/dev/input`, no GPU, no panel, no network.

## Limits

- **No physical touchscreen has run this.** No evdev report from a real panel
  has reached `inject_touch`; the fake daemon proves the wire and translation
  contract, and `inputd`'s own tracker tests prove coordinate production. The
  claim is "the daemon's published events reach a client correctly", not "a
  finger was tracked".
- **Keyboard focus is still the compositor's policy.** Touch does not move
  keyboard focus (ADR-0038 keeps focus-follows-pointer), so a device whose only
  input source is inputd forwards hardware keys but they reach a surface only
  after something sets focus. A touch-to-focus policy is a separate decision.
- **No physical pointer/keyboard hotplug story of its own.** The compositor
  still does not probe devices; `set_device_present` exists but nothing calls it
  from inputd's device list. A device that disappears mid-touch is not reported
  by the bridge.
- **Device rotation is not applied.** inputd's tracker has a rotation field but
  the geometry contract is a width/height pair only; a rotated panel needs a
  transform in the payload (or in inputd's emitted coordinates).
- **Multi-device ids are not namespaced.** The bridge's contact map is
  per-connection; two digitisers merged by inputd share its id space, which is
  inputd's current model.
- **Gestures are not forwarded at all.** A shell that wants `Tap`/`Swipe` must
  subscribe to inputd directly; the compositor is not a gesture bus.
- **No stock toolkit has run against this**, and the compositor still has no
  pointer emulation from touch.
- **No real inputd process is spawned by the test.** The fake speaks the same
  frame format and message numbers; `inputd`'s geometry handler is unit-tested
  in its own crate. Spawning the real daemon would need `/dev/input` and root.
