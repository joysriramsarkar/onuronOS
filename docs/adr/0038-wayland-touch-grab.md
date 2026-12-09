# ADR-0038: Wayland Touch and the Implicit Grab

## Status

Accepted (2026-12-09), compositor protocol surface; deliberately incomplete

## Context

ADR-0030 made the pointer and keyboard usable, but left touch as a capability
without an event source. `wl_seat` advertised `touch`, `wl_seat.get_touch`
created a real `wl_touch` object, and ADR-0030 §7 named the gap:

> Touch has no event source yet. The seat advertises the touch capability and
> `get_touch` creates a real object, but nothing calls `wl_touch.down/up/motion`;
> `services/inputd` will need an `inject_touch` before that capability is honest
> for a real panel.

On a phone the touchscreen is the primary input path, so a client that bound
`wl_touch` and waited for a contact waited forever. The rest of the constraints
are unchanged: the server speaks the wire protocol by hand, no `libwayland`, no
new crate, and the compositor never opens `/dev/input` — `services/inputd` owns
evdev and calls the injection API.

Touch is not a pointer with a different name. The protocol defines a per-contact
**implicit grab**: `wl_touch.down` names the surface under the contact, and the
same contact's `motion`/`up` must keep going to that surface even when the
finger moves outside it. `wl_touch.frame` groups all contacts sampled together,
and `wl_touch.cancel` abandons the whole sequence. A model that re-hit-tests
every motion would hand a drag to whichever surface the finger happened to pass
over.

## Decision

### 1. One injection model: `TouchInput`

`runtime/nilui-gpu/src/wayland/input.rs` owns the state and
`runtime/nilui-gpu/src/wayland/server.rs` owns the socket, as for pointer and
keyboard. The caller injects:

```rust
server.inject_touch(TouchInput::Down { target, id: 0, x: 120.0, y: 540.0 })?;
server.inject_touch(TouchInput::Motion { id: 0, x: 140.0, y: 560.0 })?;
server.inject_touch(TouchInput::Up { id: 0 })?;
server.inject_touch(TouchInput::Frame)?;

server.inject_touch(TouchInput::Cancel)?;
server.set_device_present(Device::Touch, false)?;
```

Coordinates are **surface-local**, supplied by the caller. The compositor does
not scale, rotate or calibrate them; that is the input layer's job, and keeping
it out of the protocol code avoids a second place where a transform can drift.

`Down` names a `SurfaceKey`. An unmapped surface (no committed frame) is not
under the finger and the call is a no-op, matching pointer `Enter`. `Motion` and
`Up` carry only the touch id: the grab, not a new hit test, decides the surface.

### 2. The implicit grab

`InputState` keeps a seat-wide `touches: HashMap<i32, SurfaceKey>`.

- `Down` starts a grab only when the id is not already down **and** the target
  client has a live `wl_touch`. Without an object there is nothing to receive
  `down`, so a grab that could only leak a later `motion` is not recorded.
- `Motion`/`Up` read the grab and are delivered to the surface that `down`
  selected, even when the coordinate is outside that surface's geometry.
- A duplicate `Down` for an id that is already down, and `Motion`/`Up` for an id
  that is not down, are no-ops. They are never delivered to another client's
  surface, and they never panic.
- `Cancel` ends every active grab and reports each distinct owning client once.
- The grab is dropped when its `wl_touch` is released, when the client releases
  the seat or disconnects, when the grabbed surface is destroyed, and when the
  touch device is removed. No grab can outlive the object that receives it.

The injection ids are seat-wide (one `down` per id across all clients). Wayland
touch ids are only unique within one `wl_touch` object; a future multi-device
input layer must allocate the seat-wide id it passes here. That is a stated
limit, not hidden behaviour.

### 3. Events, serials and framing

Sent: `down`, `up`, `motion`, `frame`, `cancel`.

| Event | Serial | Time | Other arguments |
| --- | --- | --- | --- |
| `down` | yes, from the seat counter | yes | surface, id, x, y |
| `up` | yes, from the seat counter | yes | id |
| `motion` | no (protocol defines none) | yes | id, x, y |
| `frame` | no | no | none |
| `cancel` | no | no | none |

There is still **one** serial counter for the whole seat, so a touch serial can
be compared with a pointer or keyboard serial. `down` and `up` draw from it;
`motion` does not, exactly as `wayland.xml` defines. The `time` argument is
`now_ms()`, the same monotonic millisecond clock the pointer and keyboard paths
use.

Framing is caller-driven because a touch sample can contain several contacts and
several events. `down`/`motion`/`up` put their event on the wire as they are
injected; `Frame` sends one `wl_touch.frame` to every client that received a
touch event since the previous frame. This keeps the batching explicit and
matches the protocol rather than inventing one frame per event:

```
down(0)  down(1)  frame      // one two-finger sample
motion(0) motion(1) frame
up(0) up(1) frame
```

A `motion` after `up` in the same batch is dropped because `up` already removed
the grab. `cancel` is not framed: it ends the sequence instead of closing a
sample, and it clears any frame batch that was pending.

### 4. Targeting and lifetime discipline

- Events are addressed only to a client whose `InputState` registration names a
  live `wl_touch` (the object table still holds `ObjectKind::Touch`). A client
  that never called `get_touch` receives nothing.
- Delivery is grouped by client and written under that client's writer lock, so
  touch events cannot interleave with an event the client thread is writing.
  A write failure closes only that client's socket, as for pointer/keyboard.
- `wl_touch.release` unregisters the object **and** drops the client's grabs.
  Destroying the grabbed surface drops the grabs that started on it.
  `wl_seat.release`, disconnect and `set_device_present(Device::Touch, false)`
  do the same. There is no path that writes to a destroyed object id.
- Removing the device sends `wl_touch.cancel` for active contacts **before** the
  reduced `wl_seat.capabilities`, then retires the object registrations. That is
  the same ordering rule as pointer `leave` before a capability change: after
  the capability event a client may destroy its object, so nothing may follow.

### 5. Capabilities stay honest

`get_touch` was already refused with `wl_seat.error.missing_capability` when the
device was absent; that is unchanged. The server now also produces real events,
so advertising `touch` through `set_device_present(Device::Touch, true)` is the
only way a client can receive them. While the capability is absent, injected
touch events are no-ops. The client can create a fresh `wl_touch` after the
device is re-added; an object created before the latest capability-add stays
retired, as the v5+ rule requires.

## Validation

`CI=true cargo test -p nilui-gpu` passes. The touch evidence:

- `input::tests::touch_grab_keeps_the_down_surface_for_motion_and_up` — the grab
  survives an id reuse attempt and `up` releases it.
- `input::tests::touch_down_without_a_live_object_is_not_grabbed`,
  `touch_grabs_are_dropped_per_client_and_per_surface`,
  `cancelling_touches_names_each_client_once_and_releases_every_grab`,
  `one_frame_batch_lists_each_client_once` — grab lifecycle and batching.
- `server::tests::touch_down_motion_up_are_one_framed_batch` — a real socket
  client reads `down`/`motion`/`up`/`frame` in order, checks the serial, id and
  fixed-point position, and proves a post-`up` motion is dropped.
- `server::tests::two_contacts_share_one_frame` — one frame closes two contacts.
- `server::tests::a_touch_drag_outside_the_surface_stays_with_the_grabbed_client`
  — a motion outside a 1x1 committed surface still reaches the grab owner.
- `server::tests::a_second_client_never_receives_another_clients_touch` — the
  other connection stays silent.
- `server::tests::touch_up_routes_by_grab_and_unknown_ids_are_no_ops` — two ids
  down on two clients are released on their own surfaces; an unknown id sends
  nothing.
- `server::tests::cancelling_a_touch_releases_the_grab` — `cancel` arrives, the
  id stops producing motion, and can start a fresh contact.
- `server::tests::releasing_the_touch_object_mid_grab_stops_events` and
  `destroying_the_surface_mid_grab_stops_events` — object/surface teardown
  never writes to a dead id.
- `server::tests::removing_the_touch_device_cancels_contact_then_drops_the_capability`
  — `cancel` before the reduced mask, re-add restores `touch` and a fresh object
  receives input; `get_touch_is_refused_without_the_touch_capability` and
  `a_second_get_touch_is_a_protocol_error` — capability and single-object rules.

These tests use the real Unix socket and the repo's own client harness. They
need no `/dev/input`, GPU or panel; they run headless. The existing pointer,
keyboard, damage-limited redraw byte-equality and cross-process input tests
remain green.

## Limits

- **The real source is ADR-0040.** This ADR defines the injection model only;
  the `services/inputd` bridge that calls it, and the geometry contract it uses,
  live there.
- **No physical panel or touchscreen has run this.** No real finger, controller
  or evdev report has reached `inject_touch`. The claim is "a client that binds
  `wl_touch` receives correctly serialled, framed, surface-local events".
- **No touchpad gestures.** The `zwp_pointer_gestures_v1`/touchpad gesture
  protocol is not implemented; a touchpad is not modelled at all.
- **No palm rejection, pressure, contact shape or orientation.**
  `wl_touch.shape`/`orientation` (v6) remain unsent; there is no `pressure`
  field in the core protocol.
- **No calibration or transform.** Coordinates are surface-local values supplied
  by the caller. Device orientation, panel offsets and clamping belong to
  `services/inputd`, not this layer.
- **Ids are seat-wide in the injection API.** Per-`wl_touch` id namespaces and
  multiple simultaneous touch devices are not modelled.
- **Frame is caller-driven.** `inputd` (or the demo driver) must inject `Frame`
  at the end of a sample; events sent without a frame are still valid wire
  traffic but a client that batches on `frame` will not dispatch them yet.
- **No stock toolkit has been run against this**, and the compositor still does
  not open `/dev/input`.
