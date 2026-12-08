# ADR-0026: Minimal xdg-shell for Toolkit Windows

## Status
Accepted (compositor protocol surface; deliberately incomplete)

## Context

The hand-rolled compositor spoke the core protocol (`wl_compositor`,
`wl_shm`, `wl_surface`, `wl_output`, `wl_seat`, `wl_touch`). That is enough
for `SurfaceProducer`, an in-tree client that knows exactly which requests to
send, but not for any real desktop toolkit: GTK, Qt, SDL and winit create a
window by binding `xdg_wm_base`, turning a `wl_surface` into an `xdg_surface`,
assigning the `xdg_toplevel` role, committing without a buffer, and waiting for
`xdg_surface.configure` before they draw. Without xdg-shell a toolkit surface
can never be mapped, so "the compositor accepts third-party clients" was not
true in practice.

The project constraint is unchanged: no `libwayland` dependency, no
`wayland-protocols` scanner, no generated bindings. The wire format is spoken
directly, as `wire.rs` and `drm.rs` already do.

## Decision

**Implement the stable `xdg-shell.xml` subset needed to configure and map a
toplevel window, at version 1, by hand.**

1. `xdg_wm_base` is advertised as a registry global at version 1. Binding it
   creates an `ObjectKind::XdgWmBase`; `create_positioner`, `get_xdg_surface`,
   `pong` and `destroy` are dispatched against tables transcribed from
   `xdg-shell.xml` and asserted by tests in `protocol.rs`.
2. `xdg_positioner` is created, validated (`set_size`/`set_anchor_rect`,
   anchor/gravity ranges), stored, and destroyed. It is not used for placement
   yet, because `get_popup` is refused (see limits).
3. `xdg_surface` tracks its `wl_surface`, its role object, its window geometry
   and the configure serial awaiting an ack. `get_toplevel` assigns the role;
   a second role object on the same xdg_surface is `already_constructed`, and a
   second xdg_surface for the same wl_surface is the wm_base `role` error.
4. `xdg_toplevel` stores title, app id, min/max size and parent, validates resize
   edges and size constraints, and accepts the state requests it cannot yet
   honour (`move`, `resize`, `show_window_menu`, maximize/fullscreen/minimize)
   as no-ops. A compositor without a pointer cannot start a grab, and claiming
   otherwise would be a lie the client acts on.
5. **Configure cycle.** A commit of a surface with an xdg role object and no
   buffer emits `xdg_toplevel.configure` followed by `xdg_surface.configure`
   with a fresh serial, and records that serial as outstanding. While a serial
   is outstanding no further configure is sent, so there is exactly one
   configure per ack cycle. `ack_configure` consumes only the outstanding
   serial; any other serial is `xdg_surface.invalid_serial`.
   The configured size is the last committed buffer divided by its buffer scale,
   or the output size before the first buffer (`0` would mean "compositor has no
   preference", which makes a toolkit pick an arbitrary size).
6. **Ping.** `WaylandServer::ping(client_id, wm_base_id, serial)` sends
   `xdg_wm_base.ping` to a connected client. Each client's write side is an
   `Arc<Mutex<UnixStream>>` shared with the accept path, so a ping from another
   thread cannot interleave bytes with an event the client thread is writing.
   `xdg_wm_base.pong` is accepted unconditionally and recorded; an unexpected
   serial is not fatal because the protocol only asks the client to answer, not
   the server to validate.
7. **Lifetime.** Destroying an `xdg_toplevel` clears the xdg_surface's role and
   its outstanding configure. Destroying an `xdg_surface` also destroys its role
   object, and destroying a `wl_surface` destroys its whole xdg chain, so no id
   names a dead object. A later request on a destroyed id, or a double destroy,
   is the existing `wl_display.error` `invalid_object`. `xdg_wm_base.destroy`
   with live `xdg_surface` children is `defunct_surfaces`.
8. `xdg_surface.get_popup` fails the connection with `invalid_method` and a
   message naming this ADR. A popup needs a positioner, a configure with
   coordinates, and grab semantics; half-implementing it would let a client map
   a menu that ignores input and never dismisses.

`request_signature` is now the only signature table. `Client::signature` looks
requests up there instead of keeping a second copy, so the two cannot drift.

## Validation

`cargo test -p nilui-gpu`: 111 library tests and 2 cross-process integration
tests pass. The xdg-shell evidence:

- `protocol::tests::xdg_shell_opcodes_match_the_protocol` — every request and
  event opcode against `xdg-shell.xml`.
- `protocol::tests::xdg_error_values_match_the_protocol` — every error code used
  in `wl_display.error`.
- `protocol::tests::xdg_toplevel_configure_encodes_size_and_state_array` — the
  size hint and the native-endian states array (including the empty array).
- `protocol::tests::xdg_configure_and_ping_carry_a_serial`.
- `server::tests::xdg_toplevel_is_configured_after_a_bufferless_commit` — a real
  socket client binds the globals, creates the role chain, commits without a
  buffer, and receives toplevel configure then surface configure, in that order,
  with the output size.
- `server::tests::xdg_configure_is_sent_once_per_ack_cycle` — a second
  bufferless commit while the first configure is unacked sends nothing, and the
  ack opens exactly one new configure with a new serial.
- `server::tests::xdg_ack_with_an_unknown_serial_is_a_protocol_error` — the
  error names the xdg_surface and carries `invalid_serial`.
- `server::tests::xdg_ping_is_answered_by_pong_without_an_error` — the client
  receives the ping, answers, and still completes a sync.
- `server::tests::xdg_toplevel_metadata_is_stored_and_destroy_clears_the_chain`
  — title/app id/min/max stored; role error, popup refusal, positioner
  validation, `defunct_surfaces`, and use-after-destroy/double-destroy.
- `server::tests::xdg_role_destroy_resets_the_configure_cycle` — a recreated
  role is configured without a stale ack.
- The existing `wl_surface`/`wl_shm` end-to-end test and the cross-process
  compositor test are unchanged and still pass.

The global-draining test helpers now read until a `wl_display.sync` round trip
instead of counting globals. Counting broke the moment a fifth global appeared:
the leftover `global` event was decoded against the next test's signature.

## Limits

No stock GTK/Qt client has run against this. The dev container has no Wayland
client toolkit and no panel, so the claim here is "a client that speaks these
requests is configured", not "GTK applications run". What a stock toolkit still
needs:

- **Popups** (`xdg_popup`, positioner placement, grabs) for menus, tooltips and
  dialogs. `get_popup` currently kills the connection, so any client that opens
  a popup menu cannot continue. This is the largest gap.
- **Pointer and keyboard** (`wl_seat` advertises touch only; `get_pointer` and
  `get_keyboard` return inert objects with no events). A toolkit window that
  cannot receive input is not usable.
- **Server-side decoration negotiation** (`xdg-decoration`) or a working
  client-side decoration path. GTK/Qt will draw their own title bars and expect
  a shell/session to tell them whether to; neither exists yet.
- **`wl_dmabuf`/EGL buffer import.** Every frame must be `wl_shm`, so a
  hardware-rendered toolkit has to read pixels back on the CPU. This is a
  performance wall, not yet a functional one.
- **`xdg-shell` versions above 1**: `configure_bounds` (v4),
  `wm_capabilities` (v5), tiled/suspended/constrained states (v2/v6/v7) are not
  sent and must not be claimed. Clients that bind a higher version are clamped
  by `bind_global`.
- **Enforced `unconfigured_buffer`.** Attaching a buffer before the first
  configure is accepted rather than refused. Spec-compliant toolkits do not do
  it; the check is left out rather than risk killing a client over an ordering
  race in this minimal server.
- **`defunct_role_object`.** Destroying an xdg_surface before its role is
  cascaded instead of raising the error; the observable result (no dangling id)
  is the same, but the error a strict client expects is not sent.
- Window state is stored nowhere: maximize/fullscreen/minimize are accepted and
  forgotten, and configure never carries a state bit, including `activated`.
- `set_window_geometry` is stored but not used to clip or place anything, and
  `xdg_positioner` has no consumer.

This is a bring-up boundary, not a desktop-shell claim. A toolkit can now create,
configure and commit a toplevel; input, popups, decorations and GPU buffers are
the next gates.
