// runtime/nilui-gpu/src/wayland/input.rs — seat input state and the XKB keymap
//
// The compositor has no input device of its own: `services/inputd` owns evdev
// and will call `WaylandServer::inject_*` (ADR-0030). This module is the state
// those calls mutate, kept separate from the socket code so it can be tested
// without a client:
//
//   * which client owns which seat child object (`get_pointer`, `get_keyboard`,
//     `get_touch`), so an event is only ever addressed to a live object;
//   * pointer and keyboard focus (surface keys), the last surface-local pointer
//     position, pressed buttons and keys, and modifier state;
//   * the seat-wide serial counter. `wl_pointer.enter/leave/button` and every
//     `wl_keyboard` serial come from this one counter, so serials are monotonic
//     across the whole seat, which is what a client uses to order input;
//   * the capability mask, so a device can appear or disappear and be reported
//     through `wl_seat.capabilities`.
//
// Nothing here writes to a socket. The server builds events from this state and
// owns all the I/O.

use std::collections::HashMap;
use std::io;
use std::os::fd::RawFd;

use super::protocol::seat_capability;
use super::server::SurfaceKey;

/// Modifier state as `wl_keyboard.modifiers` reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub depressed: u32,
    pub latched: u32,
    pub locked: u32,
    pub group: u32,
}

/// A seat capability that can appear or disappear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Device {
    Pointer,
    Keyboard,
    Touch,
}

impl Device {
    pub fn capability(self) -> u32 {
        match self {
            Device::Pointer => seat_capability::POINTER,
            Device::Keyboard => seat_capability::KEYBOARD,
            Device::Touch => seat_capability::TOUCH,
        }
    }
}

/// The seat child objects one client created.
///
/// Object ids are client-local, so this is keyed by the server's client id. A
/// client that binds the seat twice still has one entry: there is one physical
/// seat, and a second `get_pointer` is refused per that seat.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClientInput {
    pub seat: Option<u32>,
    pub pointer: Option<u32>,
    pub keyboard: Option<u32>,
    pub touch: Option<u32>,
}

/// One pointer event to inject, in surface-local coordinates.
///
/// `Enter` is also how the caller says "the surface under the pointer is now
/// this one": the server generates `leave` for the old focus before `enter` for
/// the new, which is the ordering the protocol requires.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PointerInput {
    Enter {
        target: SurfaceKey,
        x: f64,
        y: f64,
    },
    /// Move inside the current focus. A no-op when nothing is focused.
    Motion {
        x: f64,
        y: f64,
    },
    /// The pointer left the focused surface.
    Leave,
    /// A button state change. `button` is a Linux input code (BTN_LEFT =
    /// 0x110, BTN_RIGHT = 0x111, BTN_MIDDLE = 0x112).
    Button {
        button: u32,
        pressed: bool,
    },
    /// A wheel axis step. `value` is in 256ths of a detent, positive for
    /// down/right; `discrete` is the whole detent count reported to v5+ clients
    /// through `axis_discrete`.
    Axis {
        axis: u32,
        value: f64,
        discrete: i32,
    },
}

/// One keyboard event to inject.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyInput {
    /// A key transition. `keycode` is the Linux input code (`KEY_A` = 30); the
    /// wire value is that code minus 8, as the protocol requires.
    Key { keycode: u32, pressed: bool },
    /// Replace the whole modifier state.
    Modifiers(Modifiers),
}

/// One touch event to inject, in surface-local coordinates.
///
/// A `Down` names the surface under the finger and starts an **implicit grab**
/// for `id`: every later `Motion`/`Up` for that id is delivered to the same
/// surface even if the point moves outside it. That is the `wl_touch` contract,
/// not a policy choice. `Motion`/`Up` for an id that is not down are no-ops.
///
/// Framing is caller-driven, like the protocol: send the events that belong to
/// one input sample, then a single [`Frame`](TouchInput::Frame). Multiple
/// contacts can share a frame. `Cancel` ends every active grab without a frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TouchInput {
    /// A new contact. `id` is the client-facing touch id and must be unique
    /// among the contacts currently down.
    Down {
        target: SurfaceKey,
        id: i32,
        x: f64,
        y: f64,
    },
    /// Move an already-down contact. Ignored for an unknown id.
    Motion { id: i32, x: f64, y: f64 },
    /// End an already-down contact. Ignored for an unknown id.
    Up { id: i32 },
    /// End the current input sample (one `wl_touch.frame` per client that
    /// received events since the previous frame).
    Frame,
    /// Abandon every active contact (`wl_touch.cancel`).
    Cancel,
}

/// Everything a seat remembers between injected events.
pub struct InputState {
    capabilities: u32,
    clients: HashMap<u64, ClientInput>,
    /// The surface the pointer is over, across all clients.
    pub pointer_focus: Option<SurfaceKey>,
    /// The surface that receives key events. This compositor uses
    /// focus-follows-pointer, so it moves with `pointer_focus`; the field is
    /// separate because a future shell may move keyboard focus on its own.
    pub keyboard_focus: Option<SurfaceKey>,
    /// Last surface-local pointer position.
    pub pointer_pos: (f64, f64),
    /// Buttons currently held, in press order.
    pub pressed_buttons: Vec<u32>,
    /// Keys currently held, in press order, as Linux input codes.
    pub pressed_keys: Vec<u32>,
    pub modifiers: Modifiers,
    /// Active implicit touch grabs, keyed by touch id. `down` writes an entry;
    /// `motion`/`up` read it so the contact stays with the surface it started
    /// on even when the coordinate leaves that surface.
    pub touches: HashMap<i32, SurfaceKey>,
    /// Clients that received touch events since the last `Frame`, so one frame
    /// closes the sample instead of one per event.
    touch_frame_clients: Vec<u64>,
    serial: u32,
}

impl Default for InputState {
    fn default() -> Self {
        Self {
            // Every device starts present: the compositor's input source is
            // injection, not a device that may or may not be probed.
            capabilities: seat_capability::ALL,
            clients: HashMap::new(),
            pointer_focus: None,
            keyboard_focus: None,
            pointer_pos: (0.0, 0.0),
            pressed_buttons: Vec::new(),
            pressed_keys: Vec::new(),
            modifiers: Modifiers::default(),
            touches: HashMap::new(),
            touch_frame_clients: Vec::new(),
            serial: 1,
        }
    }
}

impl InputState {
    pub fn capabilities(&self) -> u32 {
        self.capabilities
    }

    pub fn has_device(&self, device: Device) -> bool {
        self.capabilities & device.capability() != 0
    }

    /// Add or remove a device. Returns whether the mask actually changed, so a
    /// caller does not re-broadcast an identical `capabilities` event.
    ///
    /// Removing a device also drops the input state that only that device could
    /// have produced. A key that was held when the keyboard disappeared is not
    /// still held when it comes back, and reporting it as held would make the
    /// client's modifier and repeat state wrong.
    pub fn set_present(&mut self, device: Device, present: bool) -> bool {
        let before = self.capabilities;
        if present {
            self.capabilities |= device.capability();
        } else {
            self.capabilities &= !device.capability();
            match device {
                Device::Pointer => self.pressed_buttons.clear(),
                Device::Keyboard => {
                    self.pressed_keys.clear();
                    self.modifiers = Modifiers::default();
                }
                Device::Touch => {}
            }
        }
        self.capabilities != before
    }

    pub fn client(&self, client: u64) -> ClientInput {
        self.clients.get(&client).copied().unwrap_or_default()
    }

    pub fn client_mut(&mut self, client: u64) -> &mut ClientInput {
        self.clients.entry(client).or_default()
    }

    /// Every connected client's seat object, for a `capabilities` broadcast.
    pub fn seats(&self) -> Vec<(u64, u32)> {
        self.clients
            .iter()
            .filter_map(|(id, c)| c.seat.map(|seat| (*id, seat)))
            .collect()
    }

    /// Every `wl_keyboard` object, for a seat-wide `modifiers` broadcast.
    pub fn keyboards(&self) -> Vec<(u64, u32)> {
        self.clients
            .iter()
            .filter_map(|(id, c)| c.keyboard.map(|keyboard| (*id, keyboard)))
            .collect()
    }

    /// Stop addressing events to the objects of `device` without destroying
    /// them.
    ///
    /// `wl_seat.capabilities` tells a client to release its pointer/keyboard
    /// when the device disappears, and a v5+ object created before the device
    /// was re-added must not receive events afterwards. Keeping the object in
    /// the client's object table lets its `release` still be accepted, while
    /// clearing the registration both stops events and lets a fresh
    /// `get_pointer`/`get_keyboard` be honoured after the capability returns.
    pub fn retire(&mut self, device: Device) {
        if device == Device::Touch {
            // A retired touchscreen has no contacts: drop the grabs and the
            // frame batches that belonged to them.
            self.touches.clear();
            self.touch_frame_clients.clear();
        }
        for client in self.clients.values_mut() {
            match device {
                Device::Pointer => client.pointer = None,
                Device::Keyboard => client.keyboard = None,
                Device::Touch => client.touch = None,
            }
        }
    }

    /// Forget a disconnected client. Focus that belonged to it is cleared: a
    /// later injection must not address a socket that is gone.
    pub fn remove_client(&mut self, client: u64) {
        self.clients.remove(&client);
        if self.pointer_focus.map(|f| f.client) == Some(client) {
            self.pointer_focus = None;
        }
        if self.keyboard_focus.map(|f| f.client) == Some(client) {
            self.keyboard_focus = None;
        }
        self.drop_touches_for_client(client);
    }

    /// The next seat-wide input serial.
    ///
    /// One counter for pointer and keyboard, so a client can compare serials
    /// between the two objects. Starting at 1 keeps zero out of real events.
    pub fn next_serial(&mut self) -> u32 {
        let serial = self.serial;
        self.serial = self.serial.wrapping_add(1);
        serial
    }

    /// Start an implicit grab for `id`. Returns `false` when the id is already
    /// down (a duplicate `down` is not a second contact) or when the touch
    /// object that should receive it no longer exists.
    pub fn begin_touch(&mut self, id: i32, target: SurfaceKey) -> bool {
        if self.touches.contains_key(&id) {
            return false;
        }
        if self.client(target.client).touch.is_none() {
            // No object to receive `down`, so a later `motion` must not appear
            // without it. Do not record a grab that can never fire.
            return false;
        }
        self.touches.insert(id, target);
        true
    }

    /// The surface a touch id is grabbed by, if it is down.
    pub fn touch_target(&self, id: i32) -> Option<SurfaceKey> {
        self.touches.get(&id).copied()
    }

    /// End the grab for `id` and return the surface it belonged to.
    pub fn end_touch(&mut self, id: i32) -> Option<SurfaceKey> {
        self.touches.remove(&id)
    }

    /// Abandon every active grab and return the distinct clients that owned
    /// one, so the server can send each a single `wl_touch.cancel`.
    pub fn cancel_touches(&mut self) -> Vec<u64> {
        let mut clients: Vec<u64> = self.touches.values().map(|t| t.client).collect();
        clients.sort_unstable();
        clients.dedup();
        self.touches.clear();
        // `cancel` is not framed: the sample it would have closed is gone.
        self.touch_frame_clients.clear();
        clients
    }

    /// Drop the grabs owned by `client` without sending anything. Used when a
    /// client destroys its `wl_touch`, releases the seat, or disconnects: a
    /// grab must never outlive the object that could receive its events.
    pub fn drop_touches_for_client(&mut self, client: u64) {
        self.touches.retain(|_, target| target.client != client);
        self.touch_frame_clients.retain(|c| *c != client);
    }

    /// Drop grabs that started on `surface` (the surface is being destroyed).
    pub fn drop_touches_for_surface(&mut self, surface: SurfaceKey) {
        self.touches.retain(|_, target| *target != surface);
    }

    /// Remember that `client` received a touch event that a `frame` will close.
    pub fn mark_touch_frame(&mut self, client: u64) {
        if !self.touch_frame_clients.contains(&client) {
            self.touch_frame_clients.push(client);
        }
    }

    /// Take the clients that need a `frame`, clearing the batch.
    pub fn take_touch_frame_clients(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.touch_frame_clients)
    }

    /// Record a button transition. Returns whether the set actually changed.
    pub fn set_button(&mut self, button: u32, pressed: bool) -> bool {
        if pressed {
            if self.pressed_buttons.contains(&button) {
                return false;
            }
            self.pressed_buttons.push(button);
            true
        } else if let Some(pos) = self.pressed_buttons.iter().position(|b| *b == button) {
            self.pressed_buttons.remove(pos);
            true
        } else {
            false
        }
    }

    /// Record a key transition. Returns whether the set actually changed.
    pub fn set_key(&mut self, keycode: u32, pressed: bool) -> bool {
        if pressed {
            if self.pressed_keys.contains(&keycode) {
                return false;
            }
            self.pressed_keys.push(keycode);
            true
        } else if let Some(pos) = self.pressed_keys.iter().position(|k| *k == keycode) {
            self.pressed_keys.remove(pos);
            true
        } else {
            false
        }
    }

    /// The `wl_keyboard.enter` keys array: Linux input codes minus 8.
    pub fn pressed_keycodes_on_wire(&self) -> Vec<u32> {
        self.pressed_keys
            .iter()
            .map(|k| k.saturating_sub(8))
            .collect()
    }
}

// ─── the keymap ──────────────────────────────────────────────────────────────

/// A self-contained XKB v1 keymap.
///
/// It has no `include` statements on purpose: an unexpanded keymap that relies
/// on the client's `/usr/share/X11/xkb` tree fails on a system without it, and
/// this image does not ship one. The types and interpretations a client needs
/// to turn keycodes into keysyms are defined here, so the map is valid on its
/// own.
///
/// Scope, so this is not mistaken for a full keyboard layout: US QWERTY letters
/// and numbers, the punctuation on those rows, and the modifier, editing and
/// arrow keys. There is no AltGr level, no dead keys, no compose sequence and no
/// national layout. Adding a layout means emitting a different map, not editing
/// the server.
pub const KEYMAP_XKB_V1: &str = "\
xkb_keymap {
    xkb_keycodes \"onuron\" {
        minimum = 8;
        maximum = 255;
        <ESC> = 9;
        <AE01> = 10;
        <AE02> = 11;
        <AE03> = 12;
        <AE04> = 13;
        <AE05> = 14;
        <AE06> = 15;
        <AE07> = 16;
        <AE08> = 17;
        <AE09> = 18;
        <AE10> = 19;
        <AE11> = 20;
        <AE12> = 21;
        <BKSP> = 22;
        <TAB> = 23;
        <AD01> = 24;
        <AD02> = 25;
        <AD03> = 26;
        <AD04> = 27;
        <AD05> = 28;
        <AD06> = 29;
        <AD07> = 30;
        <AD08> = 31;
        <AD09> = 32;
        <AD10> = 33;
        <AD11> = 34;
        <AD12> = 35;
        <RTRN> = 36;
        <LCTL> = 37;
        <AC01> = 38;
        <AC02> = 39;
        <AC03> = 40;
        <AC04> = 41;
        <AC05> = 42;
        <AC06> = 43;
        <AC07> = 44;
        <AC08> = 45;
        <AC09> = 46;
        <AC10> = 47;
        <AC11> = 48;
        <TLDE> = 49;
        <LFSH> = 50;
        <BKSL> = 51;
        <AB01> = 52;
        <AB02> = 53;
        <AB03> = 54;
        <AB04> = 55;
        <AB05> = 56;
        <AB06> = 57;
        <AB07> = 58;
        <AB08> = 59;
        <AB09> = 60;
        <AB10> = 61;
        <RTSH> = 62;
        <LALT> = 64;
        <SPCE> = 65;
        <CAPS> = 66;
        <UP> = 111;
        <LEFT> = 113;
        <RGHT> = 114;
        <DOWN> = 116;
        <RCTL> = 105;
        <RALT> = 108;
    };

    xkb_types \"onuron\" {
        type \"ONE_LEVEL\" {
            modifiers = none;
            map[none] = Level1;
            level_name[Level1] = \"Any\";
        };
        type \"TWO_LEVEL\" {
            modifiers = Shift;
            map[Shift] = Level2;
            level_name[Level1] = \"Base\";
            level_name[Level2] = \"Shift\";
        };
        type \"ALPHABETIC\" {
            modifiers = Shift+Lock;
            map[Shift] = Level2;
            map[Lock] = Level2;
            level_name[Level1] = \"Base\";
            level_name[Level2] = \"Caps\";
        };
    };

    xkb_compat \"onuron\" {
        interpret Shift_L+AnyOfOrNone(all) { action = SetMods(modifiers=Shift); };
        interpret Shift_R+AnyOfOrNone(all) { action = SetMods(modifiers=Shift); };
        interpret Control_L+AnyOfOrNone(all) { action = SetMods(modifiers=Control); };
        interpret Control_R+AnyOfOrNone(all) { action = SetMods(modifiers=Control); };
        interpret Alt_L+AnyOfOrNone(all) { action = SetMods(modifiers=Mod1); };
        interpret Alt_R+AnyOfOrNone(all) { action = SetMods(modifiers=Mod1); };
        interpret Caps_Lock+AnyOfOrNone(all) { action = LockMods(modifiers=Lock); };
    };

    xkb_symbols \"onuron\" {
        key <ESC>  { [ Escape ] };
        key <AE01> { [ 1, exclam ] };
        key <AE02> { [ 2, at ] };
        key <AE03> { [ 3, numbersign ] };
        key <AE04> { [ 4, dollar ] };
        key <AE05> { [ 5, percent ] };
        key <AE06> { [ 6, asciicircum ] };
        key <AE07> { [ 7, ampersand ] };
        key <AE08> { [ 8, asterisk ] };
        key <AE09> { [ 9, parenleft ] };
        key <AE10> { [ 0, parenright ] };
        key <AE11> { [ minus, underscore ] };
        key <AE12> { [ equal, plus ] };
        key <BKSP> { [ BackSpace ] };
        key <TAB>  { [ Tab ] };
        key <AD01> { [ q, Q ] };
        key <AD02> { [ w, W ] };
        key <AD03> { [ e, E ] };
        key <AD04> { [ r, R ] };
        key <AD05> { [ t, T ] };
        key <AD06> { [ y, Y ] };
        key <AD07> { [ u, U ] };
        key <AD08> { [ i, I ] };
        key <AD09> { [ o, O ] };
        key <AD10> { [ p, P ] };
        key <AD11> { [ bracketleft, braceleft ] };
        key <AD12> { [ bracketright, braceright ] };
        key <RTRN> { [ Return ] };
        key <LCTL> { [ Control_L ] };
        key <AC01> { [ a, A ] };
        key <AC02> { [ s, S ] };
        key <AC03> { [ d, D ] };
        key <AC04> { [ f, F ] };
        key <AC05> { [ g, G ] };
        key <AC06> { [ h, H ] };
        key <AC07> { [ j, J ] };
        key <AC08> { [ k, K ] };
        key <AC09> { [ l, L ] };
        key <AC10> { [ semicolon, colon ] };
        key <AC11> { [ apostrophe, quotedbl ] };
        key <TLDE> { [ grave, asciitilde ] };
        key <LFSH> { [ Shift_L ] };
        key <BKSL> { [ backslash, bar ] };
        key <AB01> { [ z, Z ] };
        key <AB02> { [ x, X ] };
        key <AB03> { [ c, C ] };
        key <AB04> { [ v, V ] };
        key <AB05> { [ b, B ] };
        key <AB06> { [ n, N ] };
        key <AB07> { [ m, M ] };
        key <AB08> { [ comma, less ] };
        key <AB09> { [ period, greater ] };
        key <AB10> { [ slash, question ] };
        key <RTSH> { [ Shift_R ] };
        key <LALT> { [ Alt_L ] };
        key <SPCE> { [ space ] };
        key <CAPS> { [ Caps_Lock ] };
        key <RCTL> { [ Control_R ] };
        key <RALT> { [ Alt_R ] };
        key <UP>   { [ Up ] };
        key <LEFT> { [ Left ] };
        key <RGHT> { [ Right ] };
        key <DOWN> { [ Down ] };
    };
};
";

/// Create a memfd holding the keymap plus a NUL terminator, seeked to 0.
///
/// The returned descriptor is owned by the caller. `wl_keyboard.keymap` takes
/// ownership of it, which is why this returns a raw fd and not a `File`.
pub fn create_keymap_memfd() -> io::Result<RawFd> {
    let text = KEYMAP_XKB_V1.as_bytes();
    // libxkbcommon reads the mapping as a NUL-terminated string, so the size
    // includes the terminator; a client that maps only `size` bytes still gets
    // a complete string.
    let size = text.len() + 1;
    // SAFETY: a static NUL-terminated name and valid flags; the descriptor is
    // owned by this function until it is returned.
    let fd = unsafe {
        libc::memfd_create(
            c"onuron-xkb-keymap".as_ptr() as *const libc::c_char,
            libc::MFD_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a live descriptor we own.
    if unsafe { libc::ftruncate(fd, size as libc::off_t) } != 0 {
        let err = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(err);
    }
    let mut written = 0usize;
    let mut data = Vec::with_capacity(size);
    data.extend_from_slice(text);
    data.push(0);
    while written < data.len() {
        // SAFETY: writing our own buffer into a mapping we own.
        let n = unsafe {
            libc::write(
                fd,
                data[written..].as_ptr() as *const libc::c_void,
                data.len() - written,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            unsafe { libc::close(fd) };
            return Err(err);
        }
        written += n as usize;
    }
    // A fresh memfd starts at offset 0, but an explicit seek documents that the
    // client will see the map from the beginning.
    // SAFETY: lseek on a live descriptor we own.
    if unsafe { libc::lseek(fd, 0, libc::SEEK_SET) } < 0 {
        let err = io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(err);
    }
    Ok(fd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wayland::protocol::keyboard_modifier;
    use crate::wayland::protocol::seat_capability;
    use std::io::Read;

    fn key(client: u64, object: u32) -> SurfaceKey {
        SurfaceKey { client, object }
    }

    #[test]
    fn serials_are_seat_wide_and_start_at_one() {
        let mut s = InputState::default();
        assert_eq!(s.next_serial(), 1);
        assert_eq!(s.next_serial(), 2);
        // A pointer event and a keyboard event draw from the same counter, so
        // the second is greater than the first regardless of which object got
        // it.
        let pointer_serial = s.next_serial();
        let keyboard_serial = s.next_serial();
        assert!(keyboard_serial > pointer_serial);
    }

    #[test]
    fn capabilities_start_complete_and_change_once() {
        let mut s = InputState::default();
        assert_eq!(s.capabilities(), seat_capability::ALL);
        assert!(s.has_device(Device::Pointer));
        assert!(s.has_device(Device::Keyboard));
        assert!(s.has_device(Device::Touch));

        assert!(s.set_present(Device::Touch, false));
        assert_eq!(
            s.capabilities(),
            seat_capability::POINTER | seat_capability::KEYBOARD
        );
        // Removing it again is not a change, so nothing is re-broadcast.
        assert!(!s.set_present(Device::Touch, false));
        assert!(s.set_present(Device::Touch, true));
        assert_eq!(s.capabilities(), seat_capability::ALL);
    }

    #[test]
    fn removing_a_device_drops_the_state_only_it_could_produce() {
        let mut s = InputState::default();
        s.set_key(30, true);
        s.set_button(0x110, true);
        s.modifiers = Modifiers {
            depressed: keyboard_modifier::SHIFT,
            ..Default::default()
        };

        s.set_present(Device::Pointer, false);
        assert!(s.pressed_buttons.is_empty());
        assert_eq!(s.pressed_keys, vec![30], "pointer removal keeps keys");

        s.set_present(Device::Keyboard, false);
        assert!(s.pressed_keys.is_empty());
        assert_eq!(s.modifiers, Modifiers::default());
    }

    #[test]
    fn retiring_a_device_stops_events_without_touching_other_devices() {
        let mut s = InputState::default();
        s.client_mut(1).pointer = Some(9);
        s.client_mut(1).keyboard = Some(10);
        s.client_mut(2).pointer = Some(11);

        s.retire(Device::Pointer);
        assert_eq!(s.client(1).pointer, None);
        assert_eq!(s.client(2).pointer, None);
        assert_eq!(
            s.client(1).keyboard,
            Some(10),
            "retiring the pointer must not touch the keyboard"
        );
        assert_eq!(s.capabilities(), seat_capability::ALL);
    }

    #[test]
    fn removing_a_client_drops_its_focus_and_objects() {
        let mut s = InputState::default();
        s.client_mut(1).pointer = Some(9);
        s.client_mut(1).keyboard = Some(10);
        s.pointer_focus = Some(key(1, 5));
        s.keyboard_focus = Some(key(1, 5));
        // Another client is focused as well, which must survive.
        s.client_mut(2).pointer = Some(11);

        s.remove_client(1);
        assert_eq!(s.client(1), ClientInput::default());
        assert!(s.pointer_focus.is_none());
        assert!(s.keyboard_focus.is_none());

        s.pointer_focus = Some(key(2, 6));
        s.remove_client(1);
        assert_eq!(
            s.pointer_focus,
            Some(key(2, 6)),
            "another client's focus must not be cleared"
        );
    }

    #[test]
    fn pressed_state_tracks_real_transitions() {
        let mut s = InputState::default();
        assert!(s.set_key(30, true));
        assert!(!s.set_key(30, true), "a repeat is not a new press");
        assert!(s.set_key(31, true));
        assert_eq!(s.pressed_keys, vec![30, 31]);
        assert_eq!(s.pressed_keycodes_on_wire(), vec![22, 23]);

        assert!(s.set_key(30, false));
        assert!(!s.set_key(30, false));
        assert_eq!(s.pressed_keys, vec![31]);

        assert!(s.set_button(0x110, true));
        assert!(s.set_button(0x111, true));
        assert!(s.set_button(0x110, false));
        assert_eq!(s.pressed_buttons, vec![0x111]);
    }

    #[test]
    fn keymap_memfd_holds_the_exact_text_plus_a_nul() {
        let fd = create_keymap_memfd().expect("memfd");
        // SAFETY: `fd` is a live descriptor we own.
        let mut file = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).expect("read keymap");
        assert_eq!(bytes.len(), KEYMAP_XKB_V1.len() + 1);
        assert_eq!(&bytes[..KEYMAP_XKB_V1.len()], KEYMAP_XKB_V1.as_bytes());
        assert_eq!(*bytes.last().unwrap(), 0, "keymap is NUL-terminated");
        // The size a client is told must be the size it can map, terminator
        // included.
        assert_eq!(bytes.len() as u32, KEYMAP_XKB_V1.len() as u32 + 1);
    }

    #[test]
    fn keymap_is_self_contained_and_names_common_keys() {
        // An `include` would make the map depend on the client's XKB data,
        // which this image does not ship.
        assert!(
            !KEYMAP_XKB_V1.contains("include"),
            "the keymap must not depend on the client's xkb tree"
        );
        // The four sections an XKB v1 keymap needs.
        for section in ["xkb_keycodes", "xkb_types", "xkb_compat", "xkb_symbols"] {
            assert!(KEYMAP_XKB_V1.contains(section), "missing {section}");
        }
        // Every key this server can plausibly receive is declared, and the
        // keycode numbering is the Linux evdev one the `key` event uses.
        for keycode in ["<AC01> = 38", "<AD01> = 24", "<SPCE> = 65", "<RTRN> = 36"] {
            assert!(KEYMAP_XKB_V1.contains(keycode), "missing {keycode}");
        }
    }

    #[test]
    fn touch_grab_keeps_the_down_surface_for_motion_and_up() {
        let mut s = InputState::default();
        s.client_mut(1).touch = Some(11);
        let target = key(1, 5);

        assert!(s.begin_touch(0, target), "the first down grabs");
        assert_eq!(s.touch_target(0), Some(target));
        // A second down for the same id is not a second contact.
        assert!(!s.begin_touch(0, key(1, 6)));
        assert_eq!(
            s.touch_target(0),
            Some(target),
            "a duplicate down must not move the grab"
        );

        // Motion and up read the grab, so the caller does not re-supply the
        // surface: the contact stays with the surface it started on.
        assert_eq!(s.end_touch(0), Some(target));
        assert_eq!(s.touch_target(0), None);
        assert_eq!(s.end_touch(0), None, "up for an unknown id is a no-op");
    }

    #[test]
    fn touch_down_without_a_live_object_is_not_grabbed() {
        let mut s = InputState::default();
        // No client_mut(1).touch: the client has not created a wl_touch.
        assert!(!s.begin_touch(0, key(1, 5)));
        assert_eq!(
            s.touch_target(0),
            None,
            "a grab with no object would leak a later motion"
        );
    }

    #[test]
    fn touch_grabs_are_dropped_per_client_and_per_surface() {
        let mut s = InputState::default();
        s.client_mut(1).touch = Some(11);
        s.client_mut(2).touch = Some(12);
        s.begin_touch(0, key(1, 5));
        s.begin_touch(1, key(2, 6));
        s.begin_touch(2, key(1, 7));

        s.drop_touches_for_surface(key(1, 5));
        assert_eq!(
            s.touch_target(0),
            None,
            "the destroyed surface lost its grab"
        );
        assert_eq!(s.touch_target(1), Some(key(2, 6)));
        assert_eq!(s.touch_target(2), Some(key(1, 7)));

        s.drop_touches_for_client(1);
        assert_eq!(s.touch_target(2), None, "all of client 1's grabs are gone");
        assert_eq!(s.touch_target(1), Some(key(2, 6)));

        // A disconnect is a client drop too.
        s.remove_client(2);
        assert_eq!(s.touch_target(1), None);
    }

    #[test]
    fn cancelling_touches_names_each_client_once_and_releases_every_grab() {
        let mut s = InputState::default();
        s.client_mut(1).touch = Some(11);
        s.client_mut(2).touch = Some(12);
        s.begin_touch(0, key(1, 5));
        s.begin_touch(1, key(1, 6));
        s.begin_touch(2, key(2, 7));
        s.mark_touch_frame(1);

        let mut clients = s.cancel_touches();
        clients.sort_unstable();
        assert_eq!(clients, vec![1, 2], "one cancel per client, not per id");
        assert!(s.touches.is_empty());
        assert!(
            s.take_touch_frame_clients().is_empty(),
            "cancel clears the frame batch"
        );
    }

    #[test]
    fn one_frame_batch_lists_each_client_once() {
        let mut s = InputState::default();
        s.mark_touch_frame(1);
        s.mark_touch_frame(1);
        s.mark_touch_frame(2);
        assert_eq!(s.take_touch_frame_clients(), vec![1, 2]);
        assert!(
            s.take_touch_frame_clients().is_empty(),
            "the batch is consumed"
        );
    }
}
