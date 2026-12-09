# ADR-0030: Seat Input (Pointer and Keyboard) and Minimal Popups

## Status

Accepted (compositor protocol surface; deliberately incomplete)

## Context

ADR-0026 gave the hand-rolled compositor a stable-xdg-shell toplevel, so a
toolkit could create, configure and map a window. It could not be *used*:
`wl_seat` advertised only `touch`, and `wl_seat.get_pointer` / `get_keyboard`
returned inert placeholder objects that never sent an event. A window that
cannot receive a click or a keystroke is not interactive, whatever its pixels
look like.

The project constraints do not change: no `libwayland`, no
`wayland-protocols` scanner, no new crate. The wire format is spoken directly,
as `wire.rs`, `drm.rs` and the existing xdg-shell code already do.

Two details make seat input harder than touch:

- A seat's child objects are **not globals**. A client creates `wl_pointer`,
  `wl_keyboard` and `wl_touch` at the **seat resource's version**, so the seat
  version is the only version advertisement those interfaces get. Advertising
  seat v7 therefore promises the v7 event set: `wl_pointer.frame` and
  `axis_source`/`axis_discrete`, and `wl_keyboard.repeat_info`.
- There is no device in this process. `services/inputd` owns evdev. The
  compositor needs an explicit entry point that both the future evdev path and
  the tests call, or the two drift.

## Decision

### 1. Seat capabilities and object ownership

`wl_seat` is advertised at **version 7**. On bind it sends
`wl_seat.capabilities` with `pointer | keyboard | touch`, then `wl_seat.name`.
`WaylandServer::set_device_present(Device, bool)` updates the mask and
re-broadcasts `capabilities` to every client that bound the seat (at startup
all three devices are present).

- `get_pointer`, `get_keyboard` and `get_touch` are refused with
  `wl_seat.error.missing_capability` when the corresponding device is absent.
- A **second** pointer/keyboard/touch object for the same seat is refused with
  the same error and a "called twice" message. Upstream libwayland-server does
  the same: one physical device, one object. The check is per client, because
  the object ids are client-local.
- `wl_seat.release` cascades to the client's pointer/keyboard/touch objects and
  unregisters them, so no id names a child of a released seat.
- An invalid or already-used `new_id` is `wl_display.error.invalid_object`.

### 2. `wl_pointer`

Sent: `enter`, `leave`, `motion`, `button`, `axis`, `frame`, `axis_source`,
`axis_discrete`. `axis_stop` is not sent because the only source implemented is
a wheel, for which the protocol does not use it.

- `enter`/`leave` carry the serial, surface and surface-local 24.8 fixed-point
  coordinates. `motion` carries no serial (the protocol does not define one).
- Focus follows the surface under the pointer. Moving to a different surface
  sends `leave` for the old surface **before** `enter` for the new one.
  Entering the already-focused surface is a `motion`, not a duplicate `enter`.
- `button` uses Linux input codes (`BTN_LEFT` = 0x110, `BTN_RIGHT` = 0x111,
  `BTN_MIDDLE` = 0x112) and reports the pressed set, so a button held across a
  focus change comes back on the next `enter` as held.
- A wheel axis step is sent as `axis_source(wheel)`, optional
  `axis_discrete(axis, detents)`, `axis(axis, 256ths)`, then `frame`. Positive
  vertical scroll means "scroll down".
- `set_cursor` is accepted and ignored: there is no cursor sprite path yet.
  Refusing it would disconnect every toolkit on its first `enter`.
- `release` destroys the object; after the server has processed it, no event is
  ever addressed to that id again.

### 3. `wl_keyboard`

Sent: `keymap`, `enter`, `leave`, `key`, `modifiers`, `repeat_info`.

- `keymap` carries `format = xkb_v1`, a **descriptor**, and `size`. The
  descriptor is a memfd holding a self-contained XKB v1 map plus its NUL.
  Self-contained is deliberate: an unexpanded map that `include`s the client's
  `/usr/share/x11/xkb` tree fails on a system without that tree, and an empty
  map cannot translate a keycode. The map is US QWERTY (letters, numbers, the
  punctuation on those rows, modifiers, editing and arrow keys) and is a
  bring-up layout, not a national layout. It was compiled with the host's
  libxkbcommon during validation (see below).
- `enter` carries the serial, the surface and the array of keycodes currently
  held (Linux code minus 8), so a focus change mid-press is recoverable.
  `leave` names the surface. Both are sent on focus-follows-pointer moves, in
  the same order as the pointer's leave/enter.
- `key` carries the serial, timestamp, **Linux input code minus 8** and state.
  The client adds 8 back before XKB translation, which is why the keymap's
  keycodes are the evdev numbering (`<AC01> = 38`).
- `modifiers` carries the depressed/latched/locked mask and group. It is
  seat-wide: every client with a keyboard object receives it, focused or not,
  so an unfocused indicator does not lie.
- `repeat_info` advertises rate 25/s and delay 600 ms. Key repeat itself is the
  client's job on Wayland; the compositor does not synthesise repeats.
- `release` destroys the object with the same lifetime rule as the pointer.

### 4. Serial rules

There is **one** serial counter for the whole seat, in `InputState`, starting
at 1. `wl_pointer.enter`/`leave`/`button` and `wl_keyboard.enter`/`leave`/`key`/
`modifiers` all draw from it under the seat lock. Motion carries no serial. A
client can therefore compare a keyboard serial with a pointer serial and get a
real ordering; the two-client test asserts the leave serial is below the new
surface's enter serial across two sockets. A call-level mutex is held across
building and writing an injection, so if two threads do inject at once the wire
order still matches the counter.

### 5. The injection API

`services/inputd` is the owner of `/dev/input`; this crate never opens it. The
compositor's input loop calls:

```rust
server.inject_pointer(PointerInput::Enter { target, x, y })?;
server.inject_pointer(PointerInput::Motion { x, y })?;
server.inject_pointer(PointerInput::Leave)?;
server.inject_pointer(PointerInput::Button { button: 0x110, pressed: true })?;
server.inject_pointer(PointerInput::Axis { axis: 0, value: 15.0, discrete: 1 })?;
server.inject_key(KeyInput::Key { keycode: 30, pressed: true })?;
server.inject_key(KeyInput::Modifiers(modifiers))?;
server.set_device_present(Device::Touch, false)?;
server.dismiss_popup(client_id, popup_id)?;
```

Semantics:

- `Enter` names a `SurfaceKey` and surface-local coordinates. An unmapped
  surface (no committed frame) is not focusable and the call is a no-op.
- Focus, pressed buttons/keys and modifier state are retained globally, so a
  client that creates a pointer/keyboard object while the pointer is already
  over one of its surfaces immediately receives `enter` with the pressed set.
- Events are written under the owning client's writer lock, so they cannot
  interleave with an event its own thread is writing. A write failure shuts
  **that client's** socket down (its reader sees EOF and the session ends) and
  is returned; the compositor keeps serving everyone else.
- Surface destruction clears focus without sending `leave`: the client is
  destroying the object, and an event naming a destroyed object is invalid.
- `set_device_present(.., false)` sends `leave` **before** the `capabilities`
  event that tells the client to destroy the object. Sending them the other way
  round could deliver `leave` to an object the client has just released. The
  device's object is then retired: it stays in the object table so its `release`
  is still accepted, but it receives no events, and a later capability-add lets
  the client create a fresh object. That is the v5+ rule — an object created
  before the latest capability-add must not start producing events again.
- `--input-demo` on `wayland_compositor` is a development/CI driver for these
  same functions. It injects one pointer and keyboard burst into the first
  committed surface, reads no device, and is off unless asked for.

### 6. Minimal `xdg_popup`

With the seat usable, the last gate for a stock toolkit's menus was
`xdg_surface.get_popup`, which ADR-0026 refused. This ADR supersedes that
refusal with a **version-1 minimal** popup:

- `get_popup(id, parent, positioner)` requires a live parent `xdg_surface`, a
  live positioner with a positive `set_size`, and an xdg_surface with no role
  yet (`already_constructed` otherwise). A null parent is refused; it is a
  version 3 feature and xdg-shell is advertised at version 1.
- The positioner is resolved once, at creation: anchor picks a point on the
  anchor rectangle (or its centre), gravity puts the matching popup edge on it
  (or centres the popup), and the offset is added. `constraint_adjustment` is
  stored and validated but **not** applied, so a menu at the screen edge is not
  flipped back on screen yet.
- A bufferless commit emits `xdg_popup.configure(x, y, width, height)` followed
  by `xdg_surface.configure(serial)`, the same one-configure-per-ack cycle as a
  toplevel.
- `WaylandServer::dismiss_popup(client, popup)` sends `xdg_popup.popup_done`
  once. It refuses an id that is not a live popup, so it cannot race a client
  destroy into a reused id. The object and its surface stay alive until the
  client destroys them.
- Destroying a popup cascades to popups parented to its surface; destroying an
  `xdg_surface` cascades to its role and to popups whose parent it was; a
  `wl_surface` destroy cascades the whole xdg chain. The cascade is iterative,
  not recursive, because nesting depth is client-controlled.
- `grab` and `reposition` are version 3 requests and are not advertised; a
  client that sends them gets `invalid_method`, never a silent no-grab.

The positioner enum was also wrong in the pre-existing code: `bottom_right` is
**10** (`bottom 2 | right 8`), not 8. That constant is now the full bitfield
with a `valid()` check, so anchor/gravity validation and popup placement agree.

### 7. Delivery and lifetime discipline

No event is ever addressed to an object the server has not been told is alive:

- pointer/keyboard/touch registrations are removed on `release`, on seat
  release, on capability removal (retired without destroying the object), and
  when the client disconnects;
- focus keys are cleared when their surface is destroyed or their client
  disconnects;
- popup ids are removed from the shared registry on destroy, cascade and
  disconnect, and `dismiss_popup` checks that registry first;
- every fd the server hands out goes through the existing `Encoder::put_fd` /
  `Client::send` path, which now closes its copy **on send failure too**
  (previously an early `?` leaked the descriptor).

## Validation

`cargo test -p nilui-gpu` in the dev container: **142 library tests, 2
cross-process tests, 1 new cross-process input test**, all passing. The
relevant evidence:

- `protocol::tests::pointer_and_keyboard_opcodes_match_wayland_xml` — every new
  request/event opcode and enum value against `wayland.xml`.
- `protocol::tests::pointer_*` / `keyboard_*` — encode/decode round trips for
  every new event, including the keymap's fd argument occupying zero body bytes.
- `protocol::tests::xdg_positioner_anchor_values_are_a_bitfield` — `bottom_right
  = 10` and the legal bit combinations.
- `input::tests::serials_are_seat_wide_and_start_at_one`,
  `capabilities_start_complete_and_change_once`,
  `removing_a_client_drops_its_focus_and_objects`,
  `pressed_state_tracks_real_transitions`.
- `input::tests::keymap_memfd_holds_the_exact_text_plus_a_nul` and
  `keymap_is_self_contained_and_names_common_keys`.
- `server::tests::seat_advertises_pointer_keyboard_and_touch_on_bind`.
- `server::tests::keyboard_capability_delivers_a_keymap_fd_then_key_and_modifiers`
  — a real socket client reads the keymap descriptor, checks its exact text and
  size, then receives key/modifiers events whose serials only increase.
- `server::tests::pointer_focus_moves_between_two_clients_with_leave_before_enter`
  — two independent connections; the leave serial on client A is below the
  enter serial on client B, and the unfocused client receives no motion.
- `server::tests::pointer_button_and_axis_are_serialled_and_framed` — button
  state and the wheel's source/discrete/axis/frame sequence.
- `server::tests::releasing_the_pointer_stops_events_to_that_object` and
  `surface_destroy_clears_focus_without_sending_to_the_dead_object` — a sync
  bounds the window and proves nothing was sent to a dead id, with no panic.
- `server::tests::a_second_get_pointer_is_a_protocol_error` and
  `a_second_get_keyboard_is_a_protocol_error`.
- `server::tests::removing_the_pointer_sends_leave_then_a_reduced_capability_mask`.
- `server::tests::xdg_popup_is_configured_from_the_positioner_and_can_be_dismissed`
  — the computed rectangle, configure ordering, `popup_done`, and refusal of a
  second dismissal.
- `server::tests::get_popup_needs_a_sized_positioner_and_a_single_role`,
  `destroying_a_parent_surface_cascades_to_its_popups`.
- `tests/wayland_input.rs` — the real `wayland_compositor --input-demo` binary
  and a separate client process over a real socket: the client binds seat v7,
  reads the keymap fd, commits a surface, and receives enter/motion/button and
  keyboard enter/key events with increasing serials.

Keymap validation outside the test suite: the map was extracted and compiled
with the host's libxkbcommon (`xkb_keymap_new_from_string`, text v1). It
compiled, and keycodes 9/38/24/65/36/22 resolved to Escape/a/q/space/Return/
BackSpace, with the Shift level of `<AC01>` resolving to `A`.

## Limits

- **No stock GTK/Qt/SDL/winit client has run against this.** The dev container
  has no toolkit and no panel. The claim is "a client that speaks these requests
  receives these events", not "applications are usable".
- **No physical panel or touchscreen** has run the compositor, so no real
  pointer movement or key press has ever reached this code.
- No cursor rendering: `set_cursor` is accepted and dropped.
- No grabs: no interactive move/resize, and popups are not dismissed
  automatically on an outside click. The input loop must call `dismiss_popup`.
- Wheel only: no finger/continuous axis source, no `axis_stop`, no
  `axis_value120` (v8) and no `axis_relative_direction` (v9). The seat is v7.
- No `wl_touch.shape`/`orientation` (v6): they are optional for touchscreens
  that report a contact shape, and no such device is modelled.
- **Touch has no event source yet.** The seat advertises the touch capability
  and `get_touch` creates a real object (that was already true before this
  ADR), but nothing calls `wl_touch.down/up/motion`; `services/inputd` will
  need an `inject_touch` before that capability is honest for a real panel.
  *(Superseded: ADR-0038 added `inject_touch`, and ADR-0040 added the real
  `services/inputd` bridge that calls it.)*
- Keyboard focus follows the pointer; there is no click-to-focus policy, no
  focus stack, no keyboard shortcut handling and no key repeat.
- The keymap is US QWERTY only; no AltGr level, dead keys, compose or national
  layout.
- Popup `constraint_adjustment` is not applied, popup grabs/repositioning are
  absent, and popups are not composited as separate surfaces by the presenter.
- `xdg_toplevel` still stores no window state (maximize/fullscreen/minimize are
  accepted and forgotten), as ADR-0026 records.
