// runtime/nilui-gpu/src/wayland/protocol.rs — Wayland core object model
//
// Object ids are allocated by the client for requests that carry a `new_id`
// argument and by the server for events that do. Getting this backwards is a
// classic Wayland bug, so the direction is stated at each call site.
//
// Only the subset of `wayland.xml` a buffer-passing compositor needs is
// implemented: wl_display, wl_registry, wl_compositor, wl_region, wl_surface,
// wl_shm, wl_shm_pool, wl_buffer, wl_callback, wl_output, wl_seat, wl_touch,
// wl_pointer and wl_keyboard.
//
// On top of the core protocol, the minimal desktop role from
// `xdg-shell.xml` (wayland-protocols, stable) is implemented: `xdg_wm_base`,
// `xdg_positioner`, `xdg_surface`, `xdg_toplevel` and a minimal `xdg_popup`,
// all advertised at version 1. Popups get a configure with the positioner's
// placement and a `popup_done` on dismissal; grabs and repositioning are
// version 3 features and are not implemented (see ADR-0026 and ADR-0030).
//
// `wl_seat` is advertised at version 7, which is the version where a client
// creates its `wl_pointer`/`wl_keyboard`/`wl_touch` objects at the seat's
// version. That makes `wl_pointer.frame` (v5), `wl_pointer.axis_source` (v5),
// `wl_pointer.axis_discrete` (v5), `wl_keyboard.repeat_info` (v4) and
// `wl_touch.shape`/`.orientation` (v6) part of the contract. Frame,
// axis_source, axis_discrete and repeat_info are sent; shape/orientation are
// optional events for touchscreens that report a contact shape and are not
// sent (see ADR-0030).
//
// Opcodes below are transcribed from `wayland.xml` / `xdg-shell.xml` and
// asserted by tests, so a typo fails the test run rather than silently
// mis-dispatching.

use std::os::fd::RawFd;

use super::wire::Encoder;

// ─── Interface names ─────────────────────────────────────────────────────────

pub const WL_DISPLAY: &str = "wl_display";
pub const WL_REGISTRY: &str = "wl_registry";
pub const WL_COMPOSITOR: &str = "wl_compositor";
pub const WL_SURFACE: &str = "wl_surface";
pub const WL_SHM: &str = "wl_shm";
pub const WL_SHM_POOL: &str = "wl_shm_pool";
pub const WL_BUFFER: &str = "wl_buffer";
pub const WL_CALLBACK: &str = "wl_callback";
pub const WL_OUTPUT: &str = "wl_output";
pub const WL_SEAT: &str = "wl_seat";
pub const WL_TOUCH: &str = "wl_touch";
pub const WL_POINTER: &str = "wl_pointer";
pub const WL_KEYBOARD: &str = "wl_keyboard";
pub const WL_REGION: &str = "wl_region";

pub const XDG_WM_BASE: &str = "xdg_wm_base";
pub const XDG_POSITIONER: &str = "xdg_positioner";
pub const XDG_SURFACE: &str = "xdg_surface";
pub const XDG_TOPLEVEL: &str = "xdg_toplevel";
pub const XDG_POPUP: &str = "xdg_popup";

// ─── Versions we advertise ───────────────────────────────────────────────────
//
// These are the versions whose request signatures we actually implement. A
// client is free to bind a lower version; binding a higher one is clamped.

pub const VERSION_DISPLAY: u32 = 1;
pub const VERSION_REGISTRY: u32 = 1;
pub const VERSION_COMPOSITOR: u32 = 4;
pub const VERSION_SURFACE: u32 = 4;
pub const VERSION_SHM: u32 = 1;
pub const VERSION_SHM_POOL: u32 = 1;
pub const VERSION_BUFFER: u32 = 1;
pub const VERSION_CALLBACK: u32 = 1;
pub const VERSION_OUTPUT: u32 = 2;
// A seat's version caps the version of the `wl_pointer`, `wl_keyboard` and
// `wl_touch` objects a client creates from it: there is no separate global, so
// the seat version is the only advertisement those interfaces get. Version 7
// is the highest one whose events this server actually sends (see the module
// comment above and ADR-0030).
pub const VERSION_SEAT: u32 = 7;
pub const VERSION_TOUCH: u32 = 7;
pub const VERSION_POINTER: u32 = 7;
pub const VERSION_KEYBOARD: u32 = 7;

// xdg-shell is advertised at version 1. Everything above version 1 (popups,
// reactive positioners, configure_bounds, wm_capabilities, suspended state)
// is absent, so claiming a higher version would promise events we never send.
// A client that binds a higher version is clamped by `bind_global`.
pub const VERSION_XDG_WM_BASE: u32 = 1;
pub const VERSION_XDG_POSITIONER: u32 = 1;
pub const VERSION_XDG_SURFACE: u32 = 1;
pub const VERSION_XDG_TOPLEVEL: u32 = 1;
pub const VERSION_XDG_POPUP: u32 = 1;

// ─── wl_display ──────────────────────────────────────────────────────────────

pub mod display_req {
    pub const SYNC: u16 = 0;
    pub const GET_REGISTRY: u16 = 1;
}

pub mod display_ev {
    pub const ERROR: u16 = 0;
    pub const DELETE_ID: u16 = 1;
}

pub mod display_error {
    pub const INVALID_OBJECT: u32 = 0;
    pub const INVALID_METHOD: u32 = 1;
    pub const NO_MEMORY: u32 = 2;
    pub const IMPLEMENTATION: u32 = 3;
}

// ─── wl_registry ─────────────────────────────────────────────────────────────

pub mod registry_req {
    pub const BIND: u16 = 0;
    pub const DESTROY: u16 = 1;
}

pub mod registry_ev {
    pub const GLOBAL: u16 = 0;
    pub const GLOBAL_REMOVE: u16 = 1;
}

// ─── wl_compositor ───────────────────────────────────────────────────────────

pub mod compositor_req {
    pub const CREATE_SURFACE: u16 = 0;
    pub const CREATE_REGION: u16 = 1;
}

// ─── wl_region ───────────────────────────────────────────────────────────────

/// `wl_region` requests. A region has no events: it is a display-side set of
/// rectangles that `wl_surface.set_opaque_region` / `.set_input_region` copy
/// into the surface state.
pub mod region_req {
    pub const DESTROY: u16 = 0;
    pub const ADD: u16 = 1;
    pub const SUBTRACT: u16 = 2;
}

// ─── wl_surface ──────────────────────────────────────────────────────────────

pub mod surface_req {
    pub const DESTROY: u16 = 0;
    pub const ATTACH: u16 = 1;
    pub const DAMAGE: u16 = 2;
    pub const FRAME: u16 = 3;
    pub const SET_OPAQUE_REGION: u16 = 4;
    pub const SET_INPUT_REGION: u16 = 5;
    pub const COMMIT: u16 = 6;
    pub const SET_BUFFER_TRANSFORM: u16 = 7;
    pub const SET_BUFFER_SCALE: u16 = 8;
    pub const DAMAGE_BUFFER: u16 = 9;
}

pub mod surface_ev {
    pub const ENTER: u16 = 0;
    pub const LEAVE: u16 = 1;
    pub const PREFERRED_BUFFER_SCALE: u16 = 2;
    pub const PREFERRED_BUFFER_TRANSFORM: u16 = 3;
}

/// `wl_surface.transform` values (from `wayland.xml`).
pub mod transform {
    pub const NORMAL: u32 = 0;
    pub const ROTATE_90: u32 = 1;
    pub const ROTATE_180: u32 = 2;
    pub const ROTATE_270: u32 = 3;
    pub const FLIPPED: u32 = 4;
    pub const FLIPPED_90: u32 = 5;
    pub const FLIPPED_180: u32 = 6;
    pub const FLIPPED_270: u32 = 7;
}

// ─── wl_shm ──────────────────────────────────────────────────────────────────

pub mod shm_req {
    pub const CREATE_POOL: u16 = 0;
}

pub mod shm_ev {
    pub const FORMAT: u16 = 0;
}

/// `wl_shm.format` values. Only the two 32-bit packed formats are advertised,
/// because those are the ones the DRM dumb-buffer path can scan out directly
/// without a colour conversion.
pub mod shm_format {
    pub const ARGB8888: u32 = 0;
    pub const XRGB8888: u32 = 1;
}

pub mod shm_error {
    pub const INVALID_FORMAT: u32 = 0;
    pub const INVALID_STRIDE: u32 = 1;
    pub const INVALID_FD: u32 = 2;
}

// ─── wl_shm_pool ─────────────────────────────────────────────────────────────

pub mod shm_pool_req {
    pub const CREATE_BUFFER: u16 = 0;
    pub const DESTROY: u16 = 1;
    pub const RESIZE: u16 = 2;
}

// ─── wl_buffer ───────────────────────────────────────────────────────────────

pub mod buffer_req {
    pub const DESTROY: u16 = 0;
}

pub mod buffer_ev {
    pub const RELEASE: u16 = 0;
}

// ─── wl_callback ─────────────────────────────────────────────────────────────

pub mod callback_ev {
    pub const DONE: u16 = 0;
}

// ─── wl_output ───────────────────────────────────────────────────────────────

pub mod output_req {
    pub const RELEASE: u16 = 0;
}

pub mod output_ev {
    pub const GEOMETRY: u16 = 0;
    pub const MODE: u16 = 1;
    pub const DONE: u16 = 2;
    pub const SCALE: u16 = 3;
}

pub mod output_mode {
    pub const CURRENT: u32 = 0x1;
    pub const PREFERRED: u32 = 0x2;
}

/// `wl_output.subpixel` values.
pub mod subpixel {
    pub const UNKNOWN: i32 = 0;
}

// ─── wl_seat ─────────────────────────────────────────────────────────────────

pub mod seat_req {
    pub const GET_POINTER: u16 = 0;
    pub const GET_KEYBOARD: u16 = 1;
    pub const GET_TOUCH: u16 = 2;
    pub const RELEASE: u16 = 3;
}

pub mod seat_ev {
    pub const CAPABILITIES: u16 = 0;
    pub const NAME: u16 = 1;
}

pub mod seat_capability {
    pub const POINTER: u32 = 0x1;
    pub const KEYBOARD: u32 = 0x2;
    pub const TOUCH: u32 = 0x4;

    /// Every capability this server can advertise. All three are present at
    /// startup; the compositor can remove one with
    /// `WaylandServer::set_device_present`, which re-sends `capabilities`.
    pub const ALL: u32 = POINTER | KEYBOARD | TOUCH;
}

/// `wl_seat.error` values.
///
/// The protocol has a single error code. Upstream libwayland-server also uses
/// it for a second `get_pointer`/`get_keyboard`/`get_touch`, so this server
/// does too: a client that asks for two pointer objects on one seat has asked
/// for something the seat cannot provide.
pub mod seat_error {
    pub const MISSING_CAPABILITY: u32 = 0;
}

// ─── wl_pointer ──────────────────────────────────────────────────────────────

pub mod pointer_req {
    pub const SET_CURSOR: u16 = 0;
    pub const RELEASE: u16 = 1;
}

pub mod pointer_ev {
    pub const ENTER: u16 = 0;
    pub const LEAVE: u16 = 1;
    pub const MOTION: u16 = 2;
    pub const BUTTON: u16 = 3;
    pub const AXIS: u16 = 4;
    pub const FRAME: u16 = 5;
    pub const AXIS_SOURCE: u16 = 6;
    pub const AXIS_STOP: u16 = 7;
    pub const AXIS_DISCRETE: u16 = 8;
}

/// `wl_pointer.button.state` values.
pub mod pointer_button_state {
    pub const RELEASED: u32 = 0;
    pub const PRESSED: u32 = 1;
}

/// `wl_pointer.axis` values. The values are a 256ths-of-a-step count; the sign
/// is the direction the surface content moves, so positive vertical scroll
/// means "the document scrolls down".
pub mod pointer_axis {
    pub const VERTICAL_SCROLL: u32 = 0;
    pub const HORIZONTAL_SCROLL: u32 = 1;
}

/// `wl_pointer.axis_source` values.
pub mod pointer_axis_source {
    pub const WHEEL: u32 = 0;
    pub const FINGER: u32 = 1;
    pub const CONTINUOUS: u32 = 2;
    pub const WHEEL_TILT: u32 = 3;
}

// ─── wl_keyboard ─────────────────────────────────────────────────────────────

pub mod keyboard_req {
    pub const RELEASE: u16 = 0;
}

pub mod keyboard_ev {
    pub const KEYMAP: u16 = 0;
    pub const ENTER: u16 = 1;
    pub const LEAVE: u16 = 2;
    pub const KEY: u16 = 3;
    pub const MODIFIERS: u16 = 4;
    pub const REPEAT_INFO: u16 = 5;
}

/// `wl_keyboard.keymap_format` values. `NO_KEYMAP` is not offered: a client
/// that never receives a keymap cannot translate a keycode, so this server
/// always sends an XKB v1 map.
pub mod keyboard_keymap_format {
    pub const NO_KEYMAP: u32 = 0;
    pub const XKB_V1: u32 = 1;
}

/// `wl_keyboard.key.state` values.
pub mod keyboard_key_state {
    pub const RELEASED: u32 = 0;
    pub const PRESSED: u32 = 1;
}

/// `wl_keyboard.modifiers` modifier bits, matching XKB's core modifier mask.
pub mod keyboard_modifier {
    pub const SHIFT: u32 = 0x01;
    pub const CAPS: u32 = 0x02;
    pub const CTRL: u32 = 0x04;
    pub const ALT: u32 = 0x08;
    pub const MOD2: u32 = 0x10;
    pub const MOD3: u32 = 0x20;
    pub const LOGO: u32 = 0x40;
    pub const MOD5: u32 = 0x80;
}

// ─── wl_touch ────────────────────────────────────────────────────────────────

pub mod touch_req {
    pub const RELEASE: u16 = 0;
}

pub mod touch_ev {
    pub const DOWN: u16 = 0;
    pub const UP: u16 = 1;
    pub const MOTION: u16 = 2;
    pub const FRAME: u16 = 3;
    pub const CANCEL: u16 = 4;
}

// ─── xdg_wm_base ─────────────────────────────────────────────────────────────

pub mod xdg_wm_base_req {
    pub const DESTROY: u16 = 0;
    pub const CREATE_POSITIONER: u16 = 1;
    pub const GET_XDG_SURFACE: u16 = 2;
    pub const PONG: u16 = 3;
}

pub mod xdg_wm_base_ev {
    pub const PING: u16 = 0;
}

/// `xdg_wm_base.error` values (stable xdg-shell version 1 subset).
pub mod xdg_wm_base_error {
    pub const ROLE: u32 = 0;
    pub const DEFUNCT_SURFACES: u32 = 1;
}

// ─── xdg_positioner ──────────────────────────────────────────────────────────

pub mod xdg_positioner_req {
    pub const DESTROY: u16 = 0;
    pub const SET_SIZE: u16 = 1;
    pub const SET_ANCHOR_RECT: u16 = 2;
    pub const SET_ANCHOR: u16 = 3;
    pub const SET_GRAVITY: u16 = 4;
    pub const SET_CONSTRAINT_ADJUSTMENT: u16 = 5;
    pub const SET_OFFSET: u16 = 6;
}

pub mod xdg_positioner_error {
    pub const INVALID_INPUT: u32 = 0;
}

/// `xdg_positioner.anchor` / `.gravity` values, which share a numbering.
///
/// The full stable enum is listed because the values are a bitfield: `top` is
/// 1, `bottom` 2, `left` 4, `right` 8. `bottom_right` is therefore 10, not 8 —
/// a transposition here silently misplaces every popup.
pub mod xdg_positioner_anchor {
    pub const NONE: u32 = 0;
    pub const TOP: u32 = 1;
    pub const BOTTOM: u32 = 2;
    pub const LEFT: u32 = 4;
    pub const RIGHT: u32 = 8;
    pub const TOP_LEFT: u32 = TOP | LEFT; // 5
    pub const BOTTOM_LEFT: u32 = BOTTOM | LEFT; // 6
    pub const TOP_RIGHT: u32 = TOP | RIGHT; // 9
    pub const BOTTOM_RIGHT: u32 = BOTTOM | RIGHT; // 10

    /// A legal anchor/gravity has at most one horizontal and one vertical bit.
    /// `top|bottom` and `left|right` are contradictory, not "both edges".
    pub fn valid(value: u32) -> bool {
        value & !0xF == 0
            && (value & TOP == 0 || value & BOTTOM == 0)
            && (value & LEFT == 0 || value & RIGHT == 0)
    }
}

// ─── xdg_surface ─────────────────────────────────────────────────────────────

pub mod xdg_surface_req {
    pub const DESTROY: u16 = 0;
    pub const GET_TOPLEVEL: u16 = 1;
    pub const GET_POPUP: u16 = 2;
    pub const SET_WINDOW_GEOMETRY: u16 = 3;
    pub const ACK_CONFIGURE: u16 = 4;
}

pub mod xdg_surface_ev {
    pub const CONFIGURE: u16 = 0;
}

/// `xdg_surface.error` values (stable xdg-shell).
pub mod xdg_surface_error {
    pub const NOT_CONSTRUCTED: u32 = 1;
    pub const ALREADY_CONSTRUCTED: u32 = 2;
    pub const UNCONFIGURED_BUFFER: u32 = 3;
    pub const INVALID_SERIAL: u32 = 4;
    pub const INVALID_SIZE: u32 = 5;
    pub const DEFUNCT_ROLE_OBJECT: u32 = 6;
}

// ─── xdg_toplevel ────────────────────────────────────────────────────────────

pub mod xdg_toplevel_req {
    pub const DESTROY: u16 = 0;
    pub const SET_PARENT: u16 = 1;
    pub const SET_TITLE: u16 = 2;
    pub const SET_APP_ID: u16 = 3;
    pub const SHOW_WINDOW_MENU: u16 = 4;
    pub const MOVE: u16 = 5;
    pub const RESIZE: u16 = 6;
    pub const SET_MAX_SIZE: u16 = 7;
    pub const SET_MIN_SIZE: u16 = 8;
    pub const SET_MAXIMIZED: u16 = 9;
    pub const UNSET_MAXIMIZED: u16 = 10;
    pub const SET_FULLSCREEN: u16 = 11;
    pub const UNSET_FULLSCREEN: u16 = 12;
    pub const SET_MINIMIZED: u16 = 13;
}

pub mod xdg_toplevel_ev {
    pub const CONFIGURE: u16 = 0;
    pub const CLOSE: u16 = 1;
}

pub mod xdg_toplevel_error {
    pub const INVALID_RESIZE_EDGE: u32 = 0;
    pub const INVALID_PARENT: u32 = 1;
    pub const INVALID_SIZE: u32 = 2;
}

// ─── xdg_popup ───────────────────────────────────────────────────────────────

pub mod xdg_popup_req {
    pub const DESTROY: u16 = 0;
    // `grab` (1) and `reposition` (2) were added at xdg-shell version 3 and are
    // not advertised, so a v1 client must not send them.
}

pub mod xdg_popup_ev {
    pub const CONFIGURE: u16 = 0;
    pub const POPUP_DONE: u16 = 1;
}

pub mod xdg_popup_error {
    pub const INVALID_GRAB: u32 = 0;
}

/// A global the compositor offers through `wl_registry.global`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Global {
    pub name: u32,
    pub interface: String,
    pub version: u32,
}

/// Server-side object kinds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectKind {
    Display,
    Registry,
    Compositor,
    Surface,
    Shm,
    ShmPool,
    Buffer,
    Callback,
    Output,
    Seat,
    Touch,
    /// A `wl_pointer`, created through `wl_seat.get_pointer`.
    Pointer,
    /// A `wl_keyboard`, created through `wl_seat.get_keyboard`.
    Keyboard,
    /// A `wl_region`. Tracks a display-side set of rectangles; copied into a
    /// surface's opaque/input region on `set_*_region`.
    Region,
    /// An `xdg_wm_base` global.
    XdgWmBase,
    /// An `xdg_positioner`. Tracked so popup-less clients can still create and
    /// destroy one; `get_popup` itself is refused (see ADR-0026).
    XdgPositioner,
    /// An `xdg_surface`: the role base bound to one `wl_surface`.
    XdgSurface,
    /// An `xdg_toplevel` role object.
    XdgToplevel,
    /// An `xdg_popup` role object (a menu, tooltip or dropdown).
    XdgPopup,
}

/// Build a `wl_display.error` event.
///
/// The event is sent to `wl_display` (object 1); `offending_object` is the
/// object the client misused and travels as the event's first *argument*. A
/// client that sees an error on the display but no offending object cannot tell
/// which request it got wrong.
pub fn display_error_event(
    display_id: u32,
    offending_object: u32,
    code: u32,
    message: &str,
) -> Encoder {
    let mut e = Encoder::begin(display_id, display_ev::ERROR);
    e.put_object(offending_object)
        .put_uint(code)
        .put_string(message);
    e
}

/// Build a `wl_display.delete_id` event.
pub fn delete_id_event(object_id: u32, id: u32) -> Encoder {
    let mut e = Encoder::begin(object_id, display_ev::DELETE_ID);
    e.put_uint(id);
    e
}

/// Build a `wl_registry.global` event.
pub fn global_event(object_id: u32, g: &Global) -> Encoder {
    let mut e = Encoder::begin(object_id, registry_ev::GLOBAL);
    e.put_uint(g.name)
        .put_string(&g.interface)
        .put_uint(g.version);
    e
}

/// Build a `wl_registry.global_remove` event.
pub fn global_remove_event(object_id: u32, name: u32) -> Encoder {
    let mut e = Encoder::begin(object_id, registry_ev::GLOBAL_REMOVE);
    e.put_uint(name);
    e
}

/// Build a `wl_shm.format` event.
pub fn shm_format_event(object_id: u32, format: u32) -> Encoder {
    let mut e = Encoder::begin(object_id, shm_ev::FORMAT);
    e.put_uint(format);
    e
}

/// Build a `wl_buffer.release` event.
pub fn buffer_release_event(object_id: u32) -> Encoder {
    Encoder::begin(object_id, buffer_ev::RELEASE)
}

/// Build a `wl_callback.done` event.
pub fn callback_done_event(object_id: u32, callback_data: u32) -> Encoder {
    let mut e = Encoder::begin(object_id, callback_ev::DONE);
    e.put_uint(callback_data);
    e
}

/// Build a `wl_surface.enter` event.
pub fn surface_enter_event(object_id: u32, output_id: u32) -> Encoder {
    let mut e = Encoder::begin(object_id, surface_ev::ENTER);
    e.put_object(output_id);
    e
}

/// Build a `wl_output.geometry` event.
#[allow(clippy::too_many_arguments)]
pub fn output_geometry_event(
    object_id: u32,
    x: i32,
    y: i32,
    physical_width_mm: i32,
    physical_height_mm: i32,
    subpixel: i32,
    make: &str,
    model: &str,
    transform: i32,
) -> Encoder {
    let mut e = Encoder::begin(object_id, output_ev::GEOMETRY);
    e.put_int(x)
        .put_int(y)
        .put_int(physical_width_mm)
        .put_int(physical_height_mm)
        .put_int(subpixel)
        .put_string(make)
        .put_string(model)
        .put_int(transform);
    e
}

/// Build a `wl_output.mode` event.
pub fn output_mode_event(
    object_id: u32,
    flags: u32,
    width: i32,
    height: i32,
    refresh_mhz: i32,
) -> Encoder {
    let mut e = Encoder::begin(object_id, output_ev::MODE);
    e.put_uint(flags)
        .put_int(width)
        .put_int(height)
        .put_int(refresh_mhz);
    e
}

/// Build a `wl_output.scale` event.
pub fn output_scale_event(object_id: u32, factor: i32) -> Encoder {
    let mut e = Encoder::begin(object_id, output_ev::SCALE);
    e.put_int(factor);
    e
}

/// Build a `wl_output.done` event.
pub fn output_done_event(object_id: u32) -> Encoder {
    Encoder::begin(object_id, output_ev::DONE)
}

/// Build a `wl_seat.capabilities` event.
pub fn seat_capabilities_event(object_id: u32, caps: u32) -> Encoder {
    let mut e = Encoder::begin(object_id, seat_ev::CAPABILITIES);
    e.put_uint(caps);
    e
}

/// Build a `wl_seat.name` event.
pub fn seat_name_event(object_id: u32, name: &str) -> Encoder {
    let mut e = Encoder::begin(object_id, seat_ev::NAME);
    e.put_string(name);
    e
}

/// Build a `wl_touch.down` event.
pub fn touch_down_event(
    object_id: u32,
    serial: u32,
    time: u32,
    surface_id: u32,
    id: i32,
    x: f64,
    y: f64,
) -> Encoder {
    let mut e = Encoder::begin(object_id, touch_ev::DOWN);
    e.put_uint(serial)
        .put_uint(time)
        .put_object(surface_id)
        .put_int(id)
        .put_fixed(x)
        .put_fixed(y);
    e
}

/// Build a `wl_touch.up` event.
pub fn touch_up_event(object_id: u32, serial: u32, time: u32, id: i32) -> Encoder {
    let mut e = Encoder::begin(object_id, touch_ev::UP);
    e.put_uint(serial).put_uint(time).put_int(id);
    e
}

/// Build a `wl_touch.motion` event.
pub fn touch_motion_event(object_id: u32, time: u32, id: i32, x: f64, y: f64) -> Encoder {
    let mut e = Encoder::begin(object_id, touch_ev::MOTION);
    e.put_uint(time).put_int(id).put_fixed(x).put_fixed(y);
    e
}

/// Build a `wl_touch.frame` event.
pub fn touch_frame_event(object_id: u32) -> Encoder {
    Encoder::begin(object_id, touch_ev::FRAME)
}

/// Build a `wl_touch.cancel` event.
pub fn touch_cancel_event(object_id: u32) -> Encoder {
    Encoder::begin(object_id, touch_ev::CANCEL)
}

/// Build a `wl_pointer.enter` event.
///
/// `x`/`y` are surface-local and encoded as 24.8 fixed point by `put_fixed`.
pub fn pointer_enter_event(
    object_id: u32,
    serial: u32,
    surface_id: u32,
    x: f64,
    y: f64,
) -> Encoder {
    let mut e = Encoder::begin(object_id, pointer_ev::ENTER);
    e.put_uint(serial)
        .put_object(surface_id)
        .put_fixed(x)
        .put_fixed(y);
    e
}

/// Build a `wl_pointer.leave` event.
pub fn pointer_leave_event(object_id: u32, serial: u32, surface_id: u32) -> Encoder {
    let mut e = Encoder::begin(object_id, pointer_ev::LEAVE);
    e.put_uint(serial).put_object(surface_id);
    e
}

/// Build a `wl_pointer.motion` event. Motion carries no serial.
pub fn pointer_motion_event(object_id: u32, time: u32, x: f64, y: f64) -> Encoder {
    let mut e = Encoder::begin(object_id, pointer_ev::MOTION);
    e.put_uint(time).put_fixed(x).put_fixed(y);
    e
}

/// Build a `wl_pointer.button` event. `button` is a Linux input code such as
/// `BTN_LEFT` (0x110).
pub fn pointer_button_event(
    object_id: u32,
    serial: u32,
    time: u32,
    button: u32,
    state: u32,
) -> Encoder {
    let mut e = Encoder::begin(object_id, pointer_ev::BUTTON);
    e.put_uint(serial)
        .put_uint(time)
        .put_uint(button)
        .put_uint(state);
    e
}

/// Build a `wl_pointer.axis` event.
pub fn pointer_axis_event(object_id: u32, time: u32, axis: u32, value: f64) -> Encoder {
    let mut e = Encoder::begin(object_id, pointer_ev::AXIS);
    e.put_uint(time).put_uint(axis).put_fixed(value);
    e
}

/// Build a `wl_pointer.frame` event, the batching boundary for v5+ clients.
pub fn pointer_frame_event(object_id: u32) -> Encoder {
    Encoder::begin(object_id, pointer_ev::FRAME)
}

/// Build a `wl_pointer.axis_source` event.
pub fn pointer_axis_source_event(object_id: u32, source: u32) -> Encoder {
    let mut e = Encoder::begin(object_id, pointer_ev::AXIS_SOURCE);
    e.put_uint(source);
    e
}

/// Build a `wl_pointer.axis_discrete` event, which tells a v5+ client how many
/// whole wheel detents a scroll was so it can scroll line-wise.
pub fn pointer_axis_discrete_event(object_id: u32, axis: u32, discrete: i32) -> Encoder {
    let mut e = Encoder::begin(object_id, pointer_ev::AXIS_DISCRETE);
    e.put_uint(axis).put_int(discrete);
    e
}

/// Build a `wl_keyboard.keymap` event.
///
/// The descriptor is passed by SCM_RIGHTS and therefore adds no bytes to the
/// message body; [`super::wire::Encoder::put_fd`] records it for the sender.
/// `size` is the byte length of the mapping the client should read.
pub fn keyboard_keymap_event(object_id: u32, format: u32, fd: RawFd, size: u32) -> Encoder {
    let mut e = Encoder::begin(object_id, keyboard_ev::KEYMAP);
    e.put_uint(format).put_fd(fd).put_uint(size);
    e
}

/// Build a `wl_keyboard.enter` event.
///
/// `keys` is the set of keycodes (Linux input code minus 8) currently held
/// down. It is an array of native-endian `u32`, like every Wayland array.
pub fn keyboard_enter_event(object_id: u32, serial: u32, surface_id: u32, keys: &[u32]) -> Encoder {
    let mut e = Encoder::begin(object_id, keyboard_ev::ENTER);
    e.put_uint(serial).put_object(surface_id);
    let mut bytes = Vec::with_capacity(keys.len() * 4);
    for key in keys {
        bytes.extend_from_slice(&key.to_ne_bytes());
    }
    e.put_array(&bytes);
    e
}

/// Build a `wl_keyboard.leave` event.
pub fn keyboard_leave_event(object_id: u32, serial: u32, surface_id: u32) -> Encoder {
    let mut e = Encoder::begin(object_id, keyboard_ev::LEAVE);
    e.put_uint(serial).put_object(surface_id);
    e
}

/// Build a `wl_keyboard.key` event. `key` is the Linux input code minus 8,
/// which is the number the client adds 8 to before XKB translation.
pub fn keyboard_key_event(object_id: u32, serial: u32, time: u32, key: u32, state: u32) -> Encoder {
    let mut e = Encoder::begin(object_id, keyboard_ev::KEY);
    e.put_uint(serial)
        .put_uint(time)
        .put_uint(key)
        .put_uint(state);
    e
}

/// Build a `wl_keyboard.modifiers` event.
pub fn keyboard_modifiers_event(
    object_id: u32,
    serial: u32,
    depressed: u32,
    latched: u32,
    locked: u32,
    group: u32,
) -> Encoder {
    let mut e = Encoder::begin(object_id, keyboard_ev::MODIFIERS);
    e.put_uint(serial)
        .put_uint(depressed)
        .put_uint(latched)
        .put_uint(locked)
        .put_uint(group);
    e
}

/// Build a `wl_keyboard.repeat_info` event (version 4+).
pub fn keyboard_repeat_info_event(object_id: u32, rate: i32, delay: i32) -> Encoder {
    let mut e = Encoder::begin(object_id, keyboard_ev::REPEAT_INFO);
    e.put_int(rate).put_int(delay);
    e
}

/// Build an `xdg_wm_base.ping` event.
pub fn xdg_wm_base_ping_event(object_id: u32, serial: u32) -> Encoder {
    let mut e = Encoder::begin(object_id, xdg_wm_base_ev::PING);
    e.put_uint(serial);
    e
}

/// Build an `xdg_surface.configure` event.
///
/// This is the event that closes a configure sequence: every role-specific
/// configure event for the surface must be sent *before* it.
pub fn xdg_surface_configure_event(object_id: u32, serial: u32) -> Encoder {
    let mut e = Encoder::begin(object_id, xdg_surface_ev::CONFIGURE);
    e.put_uint(serial);
    e
}

/// Build an `xdg_toplevel.configure` event.
///
/// `states` is the array of `xdg_toplevel.state` values. It is encoded as
/// 32-bit native-endian integers, which is what the protocol specifies; an
/// empty array means "no state changes".
pub fn xdg_toplevel_configure_event(
    object_id: u32,
    width: i32,
    height: i32,
    states: &[u32],
) -> Encoder {
    let mut e = Encoder::begin(object_id, xdg_toplevel_ev::CONFIGURE);
    e.put_int(width).put_int(height);
    let mut bytes = Vec::with_capacity(states.len() * 4);
    for state in states {
        bytes.extend_from_slice(&state.to_ne_bytes());
    }
    e.put_array(&bytes);
    e
}

/// Build an `xdg_toplevel.close` event.
pub fn xdg_toplevel_close_event(object_id: u32) -> Encoder {
    Encoder::begin(object_id, xdg_toplevel_ev::CLOSE)
}

/// Build an `xdg_popup.configure` event, positioned in the parent surface's
/// coordinate space.
pub fn xdg_popup_configure_event(
    object_id: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> Encoder {
    let mut e = Encoder::begin(object_id, xdg_popup_ev::CONFIGURE);
    e.put_int(x).put_int(y).put_int(width).put_int(height);
    e
}

/// Build an `xdg_popup.popup_done` event: the popup has been dismissed and the
/// client must destroy it.
pub fn xdg_popup_popup_done_event(object_id: u32) -> Encoder {
    Encoder::begin(object_id, xdg_popup_ev::POPUP_DONE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wayland::wire::{decode_body, decode_message, Arg, Encoder};

    /// Every opcode asserted against `wayland.xml`. A transposition fails here.
    #[test]
    fn core_request_opcodes_match_wayland_xml() {
        assert_eq!(display_req::SYNC, 0);
        assert_eq!(display_req::GET_REGISTRY, 1);

        assert_eq!(registry_req::BIND, 0);
        assert_eq!(registry_req::DESTROY, 1);

        assert_eq!(compositor_req::CREATE_SURFACE, 0);
        assert_eq!(compositor_req::CREATE_REGION, 1);
        assert_eq!(region_req::DESTROY, 0);
        assert_eq!(region_req::ADD, 1);
        assert_eq!(region_req::SUBTRACT, 2);

        // wl_surface, in the order declared in wayland.xml.
        assert_eq!(surface_req::DESTROY, 0);
        assert_eq!(surface_req::ATTACH, 1);
        assert_eq!(surface_req::DAMAGE, 2);
        assert_eq!(surface_req::FRAME, 3);
        assert_eq!(surface_req::SET_OPAQUE_REGION, 4);
        assert_eq!(surface_req::SET_INPUT_REGION, 5);
        assert_eq!(surface_req::COMMIT, 6);
        assert_eq!(surface_req::SET_BUFFER_TRANSFORM, 7);
        assert_eq!(surface_req::SET_BUFFER_SCALE, 8);
        assert_eq!(surface_req::DAMAGE_BUFFER, 9);

        assert_eq!(shm_req::CREATE_POOL, 0);
        assert_eq!(shm_pool_req::CREATE_BUFFER, 0);
        assert_eq!(shm_pool_req::DESTROY, 1);
        assert_eq!(shm_pool_req::RESIZE, 2);

        assert_eq!(buffer_req::DESTROY, 0);
        assert_eq!(output_req::RELEASE, 0);
        assert_eq!(seat_req::GET_POINTER, 0);
        assert_eq!(seat_req::GET_KEYBOARD, 1);
        assert_eq!(seat_req::GET_TOUCH, 2);
        assert_eq!(seat_req::RELEASE, 3);
        assert_eq!(touch_req::RELEASE, 0);
    }

    #[test]
    fn region_and_damage_requests_round_trip_on_the_wire() {
        // wl_region.add/subtract: four ints. Negative coordinates are legal;
        // a non-positive size is what the client marks as "ignore".
        for opcode in [region_req::ADD, region_req::SUBTRACT] {
            let msg = Encoder::begin(9, opcode)
                .put_int(-4)
                .put_int(30)
                .put_int(200)
                .put_int(120)
                .finish()
                .unwrap();
            let (obj, op, body) = decode_message(&msg.bytes).unwrap();
            assert_eq!((obj, op), (9, opcode));
            let args = decode_body("iiii", body, &[]).unwrap();
            let values: Vec<i32> = args.iter().map(|a| a.as_i32().unwrap()).collect();
            assert_eq!(values, vec![-4, 30, 200, 120]);
        }

        // wl_surface.damage and damage_buffer have the same signature.
        for opcode in [surface_req::DAMAGE, surface_req::DAMAGE_BUFFER] {
            let msg = Encoder::begin(5, opcode)
                .put_int(1)
                .put_int(2)
                .put_int(3)
                .put_int(4)
                .finish()
                .unwrap();
            let (obj, op, body) = decode_message(&msg.bytes).unwrap();
            assert_eq!((obj, op), (5, opcode));
            assert_eq!(
                decode_body("iiii", body, &[]).unwrap(),
                vec![Arg::Int(1), Arg::Int(2), Arg::Int(3), Arg::Int(4)]
            );
        }

        // set_opaque_region / set_input_region carry one object argument.
        for opcode in [
            surface_req::SET_OPAQUE_REGION,
            surface_req::SET_INPUT_REGION,
        ] {
            let msg = Encoder::begin(5, opcode).put_object(11).finish().unwrap();
            let (_, op, body) = decode_message(&msg.bytes).unwrap();
            assert_eq!(op, opcode);
            assert_eq!(decode_body("o", body, &[]).unwrap()[0].as_u32(), Some(11));
        }
    }

    #[test]
    fn xdg_shell_opcodes_match_the_protocol() {
        // xdg_wm_base
        assert_eq!(xdg_wm_base_req::DESTROY, 0);
        assert_eq!(xdg_wm_base_req::CREATE_POSITIONER, 1);
        assert_eq!(xdg_wm_base_req::GET_XDG_SURFACE, 2);
        assert_eq!(xdg_wm_base_req::PONG, 3);
        assert_eq!(xdg_wm_base_ev::PING, 0);

        // xdg_positioner
        assert_eq!(xdg_positioner_req::DESTROY, 0);
        assert_eq!(xdg_positioner_req::SET_SIZE, 1);
        assert_eq!(xdg_positioner_req::SET_ANCHOR_RECT, 2);
        assert_eq!(xdg_positioner_req::SET_ANCHOR, 3);
        assert_eq!(xdg_positioner_req::SET_GRAVITY, 4);
        assert_eq!(xdg_positioner_req::SET_CONSTRAINT_ADJUSTMENT, 5);
        assert_eq!(xdg_positioner_req::SET_OFFSET, 6);

        // xdg_surface
        assert_eq!(xdg_surface_req::DESTROY, 0);
        assert_eq!(xdg_surface_req::GET_TOPLEVEL, 1);
        assert_eq!(xdg_surface_req::GET_POPUP, 2);
        assert_eq!(xdg_surface_req::SET_WINDOW_GEOMETRY, 3);
        assert_eq!(xdg_surface_req::ACK_CONFIGURE, 4);
        assert_eq!(xdg_surface_ev::CONFIGURE, 0);

        // xdg_toplevel
        assert_eq!(xdg_toplevel_req::DESTROY, 0);
        assert_eq!(xdg_toplevel_req::SET_PARENT, 1);
        assert_eq!(xdg_toplevel_req::SET_TITLE, 2);
        assert_eq!(xdg_toplevel_req::SET_APP_ID, 3);
        assert_eq!(xdg_toplevel_req::SHOW_WINDOW_MENU, 4);
        assert_eq!(xdg_toplevel_req::MOVE, 5);
        assert_eq!(xdg_toplevel_req::RESIZE, 6);
        assert_eq!(xdg_toplevel_req::SET_MAX_SIZE, 7);
        assert_eq!(xdg_toplevel_req::SET_MIN_SIZE, 8);
        assert_eq!(xdg_toplevel_req::SET_MAXIMIZED, 9);
        assert_eq!(xdg_toplevel_req::UNSET_MAXIMIZED, 10);
        assert_eq!(xdg_toplevel_req::SET_FULLSCREEN, 11);
        assert_eq!(xdg_toplevel_req::UNSET_FULLSCREEN, 12);
        assert_eq!(xdg_toplevel_req::SET_MINIMIZED, 13);
        assert_eq!(xdg_toplevel_ev::CONFIGURE, 0);
        assert_eq!(xdg_toplevel_ev::CLOSE, 1);

        // xdg_popup: destroy is the only v1 request; configure and popup_done
        // are its events.
        assert_eq!(xdg_popup_req::DESTROY, 0);
        assert_eq!(xdg_popup_ev::CONFIGURE, 0);
        assert_eq!(xdg_popup_ev::POPUP_DONE, 1);
        assert_eq!(xdg_popup_error::INVALID_GRAB, 0);
    }

    #[test]
    fn xdg_positioner_anchor_values_are_a_bitfield() {
        // These are the numbers that place a popup. `bottom_right` being 8
        // instead of 10 was a real transcription bug that put menus in the
        // wrong place.
        assert_eq!(xdg_positioner_anchor::TOP, 1);
        assert_eq!(xdg_positioner_anchor::BOTTOM, 2);
        assert_eq!(xdg_positioner_anchor::LEFT, 4);
        assert_eq!(xdg_positioner_anchor::RIGHT, 8);
        assert_eq!(xdg_positioner_anchor::TOP_LEFT, 5);
        assert_eq!(xdg_positioner_anchor::BOTTOM_LEFT, 6);
        assert_eq!(xdg_positioner_anchor::TOP_RIGHT, 9);
        assert_eq!(xdg_positioner_anchor::BOTTOM_RIGHT, 10);

        for legal in [0, 1, 2, 4, 5, 6, 8, 9, 10] {
            assert!(
                xdg_positioner_anchor::valid(legal),
                "{legal} should be legal"
            );
        }
        // Contradictory sides and out-of-range bits are invalid.
        for illegal in [3, 7, 11, 12, 16, 0xFFFF_FFFF] {
            assert!(
                !xdg_positioner_anchor::valid(illegal),
                "{illegal} should be illegal"
            );
        }
    }

    #[test]
    fn xdg_popup_configure_and_done_round_trip() {
        let ev = xdg_popup_configure_event(12, -4, 30, 200, 120)
            .finish()
            .unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (12, xdg_popup_ev::CONFIGURE));
        let args = decode_body("iiii", body, &[]).unwrap();
        let values: Vec<i32> = args.iter().map(|a| a.as_i32().unwrap()).collect();
        assert_eq!(values, vec![-4, 30, 200, 120]);

        let ev = xdg_popup_popup_done_event(12).finish().unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (12, xdg_popup_ev::POPUP_DONE));
        assert!(body.is_empty());
    }

    #[test]
    fn xdg_error_values_match_the_protocol() {
        // These are sent inside wl_display.error, so a wrong value makes a
        // client report the wrong failure.
        assert_eq!(xdg_wm_base_error::ROLE, 0);
        assert_eq!(xdg_wm_base_error::DEFUNCT_SURFACES, 1);
        assert_eq!(xdg_surface_error::NOT_CONSTRUCTED, 1);
        assert_eq!(xdg_surface_error::ALREADY_CONSTRUCTED, 2);
        assert_eq!(xdg_surface_error::UNCONFIGURED_BUFFER, 3);
        assert_eq!(xdg_surface_error::INVALID_SERIAL, 4);
        assert_eq!(xdg_surface_error::INVALID_SIZE, 5);
        assert_eq!(xdg_toplevel_error::INVALID_RESIZE_EDGE, 0);
        assert_eq!(xdg_toplevel_error::INVALID_PARENT, 1);
        assert_eq!(xdg_toplevel_error::INVALID_SIZE, 2);
        assert_eq!(xdg_positioner_error::INVALID_INPUT, 0);
    }

    #[test]
    fn xdg_toplevel_configure_encodes_size_and_state_array() {
        let ev = xdg_toplevel_configure_event(7, 1080, 2400, &[1, 4])
            .finish()
            .unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (7, xdg_toplevel_ev::CONFIGURE));
        let args = decode_body("iia", body, &[]).unwrap();
        assert_eq!(args[0].as_i32(), Some(1080));
        assert_eq!(args[1].as_i32(), Some(2400));
        let states = args[2].as_array().unwrap();
        assert_eq!(states.len(), 8);
        let decoded: Vec<u32> = states
            .chunks(4)
            .map(|c| u32::from_ne_bytes(c.try_into().unwrap()))
            .collect();
        assert_eq!(decoded, vec![1, 4]);

        // An empty array is still a present array argument (length 0), not an
        // absent one, and must round-trip as such.
        let ev = xdg_toplevel_configure_event(7, 0, 0, &[]).finish().unwrap();
        let (_, _, body) = decode_message(&ev.bytes).unwrap();
        let args = decode_body("iia", body, &[]).unwrap();
        assert_eq!(args[2].as_array(), Some(&[][..]));
    }

    #[test]
    fn xdg_configure_and_ping_carry_a_serial() {
        let ev = xdg_surface_configure_event(6, 99).finish().unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (6, xdg_surface_ev::CONFIGURE));
        assert_eq!(decode_body("u", body, &[]).unwrap()[0].as_u32(), Some(99));

        let ev = xdg_wm_base_ping_event(4, 1234).finish().unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (4, xdg_wm_base_ev::PING));
        assert_eq!(decode_body("u", body, &[]).unwrap()[0].as_u32(), Some(1234));
    }

    #[test]
    fn event_opcodes_match_wayland_xml() {
        assert_eq!(display_ev::ERROR, 0);
        assert_eq!(display_ev::DELETE_ID, 1);
        assert_eq!(registry_ev::GLOBAL, 0);
        assert_eq!(registry_ev::GLOBAL_REMOVE, 1);
        assert_eq!(shm_ev::FORMAT, 0);
        assert_eq!(buffer_ev::RELEASE, 0);
        assert_eq!(callback_ev::DONE, 0);
        assert_eq!(output_ev::GEOMETRY, 0);
        assert_eq!(output_ev::MODE, 1);
        assert_eq!(output_ev::DONE, 2);
        assert_eq!(output_ev::SCALE, 3);
        assert_eq!(seat_ev::CAPABILITIES, 0);
        assert_eq!(seat_ev::NAME, 1);
        assert_eq!(touch_ev::DOWN, 0);
        assert_eq!(touch_ev::UP, 1);
        assert_eq!(touch_ev::MOTION, 2);
        assert_eq!(touch_ev::FRAME, 3);
        assert_eq!(touch_ev::CANCEL, 4);
    }

    #[test]
    fn shm_format_values_match_the_protocol_enum() {
        // These two values are load-bearing: they select the packed 32-bit
        // layout the DRM scanout path expects.
        assert_eq!(shm_format::ARGB8888, 0);
        assert_eq!(shm_format::XRGB8888, 1);
    }

    #[test]
    fn seat_capability_bits_match_the_protocol_enum() {
        assert_eq!(seat_capability::POINTER, 1);
        assert_eq!(seat_capability::KEYBOARD, 2);
        assert_eq!(seat_capability::TOUCH, 4);
    }

    #[test]
    fn global_event_encodes_name_interface_and_version() {
        let g = Global {
            name: 3,
            interface: WL_COMPOSITOR.to_string(),
            version: 4,
        };
        let ev = global_event(2, &g).finish().unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!(obj, 2);
        assert_eq!(op, registry_ev::GLOBAL);
        let args = decode_body("usu", body, &[]).unwrap();
        assert_eq!(args[0], Arg::Uint(3));
        assert_eq!(args[1], Arg::Str("wl_compositor".into()));
        assert_eq!(args[2], Arg::Uint(4));
    }

    #[test]
    fn callback_done_carries_the_serial() {
        let ev = callback_done_event(9, 12345).finish().unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (9, callback_ev::DONE));
        assert_eq!(
            decode_body("u", body, &[]).unwrap()[0].as_u32(),
            Some(12345)
        );
    }

    #[test]
    fn output_mode_event_layout() {
        let flags = output_mode::CURRENT | output_mode::PREFERRED;
        let ev = output_mode_event(5, flags, 1080, 2400, 60000)
            .finish()
            .unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (5, output_ev::MODE));
        let args = decode_body("uiii", body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(3));
        assert_eq!(args[1].as_i32(), Some(1080));
        assert_eq!(args[2].as_i32(), Some(2400));
        assert_eq!(args[3].as_i32(), Some(60000));
    }

    #[test]
    fn touch_down_event_uses_fixed_point_coordinates() {
        let ev = touch_down_event(7, 1, 100, 4, 0, 12.5, 30.25)
            .finish()
            .unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (7, touch_ev::DOWN));
        let args = decode_body("uuoiff", body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(1));
        assert_eq!(args[1].as_u32(), Some(100));
        assert_eq!(args[2].as_u32(), Some(4));
        assert_eq!(args[3].as_i32(), Some(0));
        assert_eq!(args[4].as_f64(), Some(12.5));
        assert_eq!(args[5].as_f64(), Some(30.25));
    }

    #[test]
    fn error_event_encodes_code_and_message() {
        let ev = display_error_event(1, 42, display_error::INVALID_METHOD, "bad opcode")
            .finish()
            .unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (1, display_ev::ERROR));
        let args = decode_body("ous", body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(42));
        assert_eq!(args[1].as_u32(), Some(display_error::INVALID_METHOD));
        assert_eq!(args[2].as_str(), Some("bad opcode"));
    }

    #[test]
    fn seat_capabilities_event_sets_the_touch_bit() {
        let ev = seat_capabilities_event(4, seat_capability::TOUCH)
            .finish()
            .unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (4, seat_ev::CAPABILITIES));
        let args = decode_body("u", body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(4));
    }

    #[test]
    fn pointer_and_keyboard_opcodes_match_wayland_xml() {
        // wl_pointer, in declaration order.
        assert_eq!(pointer_req::SET_CURSOR, 0);
        assert_eq!(pointer_req::RELEASE, 1);
        assert_eq!(pointer_ev::ENTER, 0);
        assert_eq!(pointer_ev::LEAVE, 1);
        assert_eq!(pointer_ev::MOTION, 2);
        assert_eq!(pointer_ev::BUTTON, 3);
        assert_eq!(pointer_ev::AXIS, 4);
        assert_eq!(pointer_ev::FRAME, 5);
        assert_eq!(pointer_ev::AXIS_SOURCE, 6);
        assert_eq!(pointer_ev::AXIS_STOP, 7);
        assert_eq!(pointer_ev::AXIS_DISCRETE, 8);

        // wl_keyboard, in declaration order.
        assert_eq!(keyboard_req::RELEASE, 0);
        assert_eq!(keyboard_ev::KEYMAP, 0);
        assert_eq!(keyboard_ev::ENTER, 1);
        assert_eq!(keyboard_ev::LEAVE, 2);
        assert_eq!(keyboard_ev::KEY, 3);
        assert_eq!(keyboard_ev::MODIFIERS, 4);
        assert_eq!(keyboard_ev::REPEAT_INFO, 5);

        // Enum values used inside those events.
        assert_eq!(pointer_button_state::RELEASED, 0);
        assert_eq!(pointer_button_state::PRESSED, 1);
        assert_eq!(pointer_axis::VERTICAL_SCROLL, 0);
        assert_eq!(pointer_axis::HORIZONTAL_SCROLL, 1);
        assert_eq!(pointer_axis_source::WHEEL, 0);
        assert_eq!(pointer_axis_source::FINGER, 1);
        assert_eq!(pointer_axis_source::CONTINUOUS, 2);
        assert_eq!(keyboard_keymap_format::XKB_V1, 1);
        assert_eq!(keyboard_key_state::RELEASED, 0);
        assert_eq!(keyboard_key_state::PRESSED, 1);
        assert_eq!(keyboard_modifier::SHIFT, 1);
        assert_eq!(keyboard_modifier::CAPS, 2);
        assert_eq!(keyboard_modifier::CTRL, 4);
        assert_eq!(keyboard_modifier::ALT, 8);
        assert_eq!(keyboard_modifier::LOGO, 64);
        assert_eq!(seat_error::MISSING_CAPABILITY, 0);
    }

    #[test]
    fn seat_advertises_all_three_capabilities() {
        // The seat global is created at the version whose child-interface
        // events this server sends.
        assert_eq!(VERSION_SEAT, 7);
        assert_eq!(VERSION_POINTER, 7);
        assert_eq!(VERSION_KEYBOARD, 7);
        assert_eq!(VERSION_TOUCH, 7);
        assert_eq!(
            seat_capability::ALL,
            seat_capability::POINTER | seat_capability::KEYBOARD | seat_capability::TOUCH
        );
    }

    #[test]
    fn pointer_enter_leave_and_motion_round_trip() {
        let ev = pointer_enter_event(9, 3, 7, 12.5, 30.25).finish().unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (9, pointer_ev::ENTER));
        let args = decode_body("uoff", body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(3));
        assert_eq!(args[1].as_u32(), Some(7));
        assert_eq!(args[2].as_f64(), Some(12.5));
        assert_eq!(args[3].as_f64(), Some(30.25));

        let ev = pointer_leave_event(9, 4, 7).finish().unwrap();
        let (_, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!(op, pointer_ev::LEAVE);
        let args = decode_body("uo", body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(4));
        assert_eq!(args[1].as_u32(), Some(7));

        // motion has no serial: time, x, y.
        let ev = pointer_motion_event(9, 100, 1.5, -2.0).finish().unwrap();
        let (_, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!(op, pointer_ev::MOTION);
        let args = decode_body("uff", body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(100));
        assert_eq!(args[1].as_f64(), Some(1.5));
        assert_eq!(args[2].as_f64(), Some(-2.0));
    }

    #[test]
    fn pointer_button_axis_and_frame_round_trip() {
        // BTN_LEFT is 0x110 in Linux input-event-codes.h.
        let ev = pointer_button_event(4, 8, 250, 0x110, pointer_button_state::PRESSED)
            .finish()
            .unwrap();
        let (_, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!(op, pointer_ev::BUTTON);
        let args = decode_body("uuuu", body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(8));
        assert_eq!(args[1].as_u32(), Some(250));
        assert_eq!(args[2].as_u32(), Some(0x110));
        assert_eq!(args[3].as_u32(), Some(pointer_button_state::PRESSED));

        let ev = pointer_axis_event(4, 251, pointer_axis::VERTICAL_SCROLL, 15.0)
            .finish()
            .unwrap();
        let (_, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!(op, pointer_ev::AXIS);
        let args = decode_body("uuf", body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(251));
        assert_eq!(args[1].as_u32(), Some(pointer_axis::VERTICAL_SCROLL));
        assert_eq!(args[2].as_f64(), Some(15.0));

        let ev = pointer_axis_source_event(4, pointer_axis_source::WHEEL)
            .finish()
            .unwrap();
        let (_, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!(op, pointer_ev::AXIS_SOURCE);
        assert_eq!(
            decode_body("u", body, &[]).unwrap()[0].as_u32(),
            Some(pointer_axis_source::WHEEL)
        );

        let ev = pointer_axis_discrete_event(4, pointer_axis::VERTICAL_SCROLL, -2)
            .finish()
            .unwrap();
        let (_, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!(op, pointer_ev::AXIS_DISCRETE);
        let args = decode_body("ui", body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(pointer_axis::VERTICAL_SCROLL));
        assert_eq!(args[1].as_i32(), Some(-2));

        let ev = pointer_frame_event(4).finish().unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (4, pointer_ev::FRAME));
        assert!(body.is_empty());
    }

    #[test]
    fn keyboard_keymap_passes_an_fd_without_body_bytes() {
        // format + fd + size. The fd adds zero bytes; the body is 8 bytes.
        let ev = keyboard_keymap_event(6, keyboard_keymap_format::XKB_V1, 42, 1234)
            .finish()
            .unwrap();
        assert_eq!(ev.fds, vec![42]);
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (6, keyboard_ev::KEYMAP));
        assert_eq!(body.len(), 8, "an fd argument occupies no body bytes");
        let args = decode_body("uhu", body, &[42]).unwrap();
        assert_eq!(args[0].as_u32(), Some(keyboard_keymap_format::XKB_V1));
        assert_eq!(args[1].as_fd(), Some(42));
        assert_eq!(args[2].as_u32(), Some(1234));
    }

    #[test]
    fn keyboard_enter_carries_the_pressed_keys() {
        let ev = keyboard_enter_event(6, 9, 7, &[30, 31, 0x110])
            .finish()
            .unwrap();
        let (obj, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!((obj, op), (6, keyboard_ev::ENTER));
        let args = decode_body("uoa", body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(9));
        assert_eq!(args[1].as_u32(), Some(7));
        let keys: Vec<u32> = args[2]
            .as_array()
            .unwrap()
            .chunks(4)
            .map(|c| u32::from_ne_bytes(c.try_into().unwrap()))
            .collect();
        assert_eq!(keys, vec![30, 31, 0x110]);

        // An empty pressed-key set is an empty array, not an absent one.
        let ev = keyboard_enter_event(6, 9, 7, &[]).finish().unwrap();
        let (_, _, body) = decode_message(&ev.bytes).unwrap();
        let args = decode_body("uoa", body, &[]).unwrap();
        assert_eq!(args[2].as_array(), Some(&[][..]));

        let ev = keyboard_leave_event(6, 10, 7).finish().unwrap();
        let (_, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!(op, keyboard_ev::LEAVE);
        let args = decode_body("uo", body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(10));
        assert_eq!(args[1].as_u32(), Some(7));
    }

    #[test]
    fn keyboard_key_modifiers_and_repeat_info_round_trip() {
        // "a" is Linux input code 30, sent as 30 - 8 = 22.
        let ev = keyboard_key_event(6, 11, 300, 22, keyboard_key_state::PRESSED)
            .finish()
            .unwrap();
        let (_, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!(op, keyboard_ev::KEY);
        let args = decode_body("uuuu", body, &[]).unwrap();
        assert_eq!(args[0].as_u32(), Some(11));
        assert_eq!(args[1].as_u32(), Some(300));
        assert_eq!(args[2].as_u32(), Some(22));
        assert_eq!(args[3].as_u32(), Some(keyboard_key_state::PRESSED));

        let ev = keyboard_modifiers_event(
            6,
            12,
            keyboard_modifier::SHIFT,
            0,
            keyboard_modifier::CAPS,
            0,
        )
        .finish()
        .unwrap();
        let (_, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!(op, keyboard_ev::MODIFIERS);
        let args = decode_body("uuuuu", body, &[]).unwrap();
        assert_eq!(
            args.iter().map(|a| a.as_u32()).collect::<Vec<_>>(),
            vec![Some(12), Some(1), Some(0), Some(2), Some(0)]
        );

        let ev = keyboard_repeat_info_event(6, 25, 600).finish().unwrap();
        let (_, op, body) = decode_message(&ev.bytes).unwrap();
        assert_eq!(op, keyboard_ev::REPEAT_INFO);
        let args = decode_body("ii", body, &[]).unwrap();
        assert_eq!(args[0].as_i32(), Some(25));
        assert_eq!(args[1].as_i32(), Some(600));
    }
}
