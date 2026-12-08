// runtime/nilhal/src/backends/evdev.rs — real Linux evdev reader for NilHAL.
//
// `LinuxInput` used to return a local, always-empty `Vec`, which reads as
// "the device reported nothing". This module opens the real `/dev/input/event*`
// nodes instead: capability probing via EVIOCGBIT/EVIOCGABS/EVIOCGNAME, and
// non-blocking record reads decoded into `HalInputEvent`s.
//
// It is deliberately small and library-shaped. The supervised input service
// (`services/inputd`) owns gesture recognition and calibration on the product
// path; NilHAL's port is the hardware boundary itself and reports raw axis
// units (see `InputDeviceInfo::x_range`/`y_range`) rather than inventing a
// pixel convention.
//
// Kernel ABI facts (also recorded in AGENTS.md):
//   * `struct input_event` is 24 bytes on 64-bit Linux, 16 on 32-bit.
//   * `EVIOCGBIT(0, 8) == 0x80084520`, `EVIOCGABS(0) == 0x80184540`,
//     `EVIOCGNAME(256) == 0x81004506`.
// Getting either wrong silently misparses every event, so both are asserted in
// tests below.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::{AsRawFd, RawFd};
use std::path::{Path, PathBuf};

use crate::traits::{HalInputEvent, InputDeviceInfo};

use super::key_name;

// ─── Linux input subsystem constants ─────────────────────────────────────────

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;

pub const SYN_REPORT: u16 = 0;

const EV_MAX: u16 = 0x1f;
const ABS_MAX: u16 = 0x3f;

const BTN_TOUCH: u16 = 0x14a;
const BTN_TOOL_FINGER: u16 = 0x145;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_MT_SLOT: u16 = 0x2f;
const ABS_MT_POSITION_X: u16 = 0x35;
const ABS_MT_POSITION_Y: u16 = 0x36;
const ABS_MT_TRACKING_ID: u16 = 0x39;

// ioctl request encoders (asm-generic, valid for x86_64 and aarch64).
// The request word is `libc::Ioctl`: `c_ulong` on glibc, `c_int` on musl.
const IOC_NRBITS: u32 = 8;
const IOC_TYPEBITS: u32 = 8;
const IOC_SIZEBITS: u32 = 14;
const IOC_NRSHIFT: u32 = 0;
const IOC_TYPESHIFT: u32 = IOC_NRSHIFT + IOC_NRBITS;
const IOC_SIZESHIFT: u32 = IOC_TYPESHIFT + IOC_TYPEBITS;
const IOC_DIRSHIFT: u32 = IOC_SIZESHIFT + IOC_SIZEBITS;
const IOC_READ: u32 = 2;

const fn ioc(dir: u32, ty: u32, nr: u32, size: u32) -> libc::Ioctl {
    ((dir << IOC_DIRSHIFT) | (ty << IOC_TYPESHIFT) | (nr << IOC_NRSHIFT) | (size << IOC_SIZESHIFT))
        as libc::Ioctl
}

/// EVIOCGBIT(ev, len): bitmap of event types (ev == 0) or codes for `ev`.
pub const fn eviocgbit(ev: u32, len: u32) -> libc::Ioctl {
    ioc(IOC_READ, b'E' as u32, 0x20 + ev, len)
}

/// EVIOCGABS(abs): `struct input_absinfo` for one absolute axis.
pub const fn eviocgabs(abs: u32) -> libc::Ioctl {
    ioc(
        IOC_READ,
        b'E' as u32,
        0x40 + abs,
        std::mem::size_of::<InputAbsInfo>() as u32,
    )
}

/// EVIOCGNAME(len): the device's kernel name.
pub const fn eviocgname(len: u32) -> libc::Ioctl {
    ioc(IOC_READ, b'E' as u32, 0x06, len)
}

/// `struct input_absinfo` — 6 x i32.
#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct InputAbsInfo {
    pub value: i32,
    pub minimum: i32,
    pub maximum: i32,
    pub fuzz: i32,
    pub flat: i32,
    pub resolution: i32,
}

/// `struct input_event`. On 64-bit Linux `timeval` is two i64s (16 bytes), so
/// the record is 24 bytes; on 32-bit it is two i32s and the record is 16 bytes.
///
/// The timestamps are part of the kernel ABI but NilHAL does not use them; the
/// fields exist to make the size and the decoded offsets correct.
#[cfg(target_pointer_width = "64")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
#[allow(dead_code)]
pub struct InputEventRaw {
    pub tv_sec: i64,
    pub tv_usec: i64,
    pub type_: u16,
    pub code: u16,
    pub value: i32,
}

#[cfg(target_pointer_width = "32")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
#[allow(dead_code)]
pub struct InputEventRaw {
    pub tv_sec: i32,
    pub tv_usec: i32,
    pub type_: u16,
    pub code: u16,
    pub value: i32,
}

pub const INPUT_EVENT_SIZE: usize = std::mem::size_of::<InputEventRaw>();

// ─── Capability probing ──────────────────────────────────────────────────────

/// What a device node is able to report. Decided from EVIOCGBIT, not its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceClass {
    /// Absolute X/Y digitiser (multi-touch protocol B or legacy single-touch).
    Touchscreen,
    /// Hardware key / button source (power, volume, ...).
    Keys,
}

fn read_bits(fd: RawFd, ev: u32, nbits: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; nbits.div_ceil(8)];
    // SAFETY: buf is a writable slice of exactly the length encoded in the
    // request, which is what the kernel expects for EVIOCGBIT.
    let rc = unsafe { libc::ioctl(fd, eviocgbit(ev, buf.len() as u32), buf.as_mut_ptr()) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(buf)
}

fn bit_set(bits: &[u8], idx: u16) -> bool {
    let byte = (idx / 8) as usize;
    byte < bits.len() && (bits[byte] >> (idx % 8)) & 1 == 1
}

fn read_abs(fd: RawFd, axis: u32) -> io::Result<InputAbsInfo> {
    let mut info = InputAbsInfo::default();
    // SAFETY: info is a properly aligned input_absinfo matching the request size.
    let rc = unsafe { libc::ioctl(fd, eviocgabs(axis), &mut info) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn read_name(fd: RawFd) -> String {
    let mut buf = [0u8; 256];
    // SAFETY: buf is 256 writable bytes and the request length matches.
    let rc = unsafe { libc::ioctl(fd, eviocgname(buf.len() as u32), buf.as_mut_ptr()) };
    if rc <= 0 {
        return "unknown".to_string();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

/// Classify a node from its capability bitmaps.
///
/// Fails when the node cannot even report its event types (e.g. a regular
/// file that happens to be named `event0`), in which case the caller must not
/// pretend it is an input device.
pub fn classify(fd: RawFd) -> io::Result<DeviceClass> {
    let ev_bits = read_bits(fd, 0, (EV_MAX + 1) as usize)?;
    if bit_set(&ev_bits, EV_ABS) {
        let abs_bits = read_bits(fd, EV_ABS as u32, (ABS_MAX + 1) as usize)?;
        let multitouch =
            bit_set(&abs_bits, ABS_MT_POSITION_X) && bit_set(&abs_bits, ABS_MT_POSITION_Y);
        let legacy = bit_set(&abs_bits, ABS_X) && bit_set(&abs_bits, ABS_Y);
        if multitouch || legacy {
            return Ok(DeviceClass::Touchscreen);
        }
    }
    if bit_set(&ev_bits, EV_KEY) {
        return Ok(DeviceClass::Keys);
    }
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "evdev node reports no key or absolute-axis capability",
    ))
}

// ─── Record decoding ────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Default)]
struct Slot {
    x: f32,
    y: f32,
    down: bool,
    announced: bool,
    last_x: f32,
    last_y: f32,
}

/// Per-device protocol state: Multi-Touch Protocol B slots and the legacy
/// single-touch `ABS_X`/`ABS_Y` + `BTN_TOUCH` pair.
///
/// Coordinates stay in raw evdev units. Scaling and calibration are policy and
/// live above the HAL boundary; the axis ranges travel with the device info.
#[derive(Debug)]
pub struct DeviceState {
    class: DeviceClass,
    current_slot: u32,
    slots: HashMap<u32, Slot>,
    legacy: Slot,
}

impl DeviceState {
    pub fn new(class: DeviceClass) -> Self {
        Self {
            class,
            current_slot: 0,
            slots: HashMap::new(),
            legacy: Slot::default(),
        }
    }

    /// Feed one kernel record, appending any decoded HAL events.
    pub fn push(&mut self, ev: InputEventRaw, out: &mut Vec<HalInputEvent>) {
        match ev.type_ {
            EV_ABS => self.abs(ev.code, ev.value, out),
            EV_KEY => self.key(ev.code, ev.value, out),
            EV_SYN if ev.code == SYN_REPORT => self.sync(out),
            _ => {}
        }
    }

    fn abs(&mut self, code: u16, value: i32, out: &mut Vec<HalInputEvent>) {
        if self.class != DeviceClass::Touchscreen {
            return;
        }
        match code {
            ABS_MT_SLOT => self.current_slot = value.max(0) as u32,
            ABS_MT_TRACKING_ID => {
                if value >= 0 {
                    let slot = self.slots.entry(self.current_slot).or_default();
                    slot.down = true;
                    slot.announced = false;
                } else if let Some(slot) = self.slots.remove(&self.current_slot) {
                    if slot.down {
                        // A removed contact is an up event, not a silent gap.
                        out.push(HalInputEvent::TouchUp {
                            id: self.current_slot,
                        });
                    }
                }
            }
            ABS_MT_POSITION_X => {
                self.slots.entry(self.current_slot).or_default().x = value as f32;
            }
            ABS_MT_POSITION_Y => {
                self.slots.entry(self.current_slot).or_default().y = value as f32;
            }
            ABS_X => self.legacy.x = value as f32,
            ABS_Y => self.legacy.y = value as f32,
            _ => {}
        }
    }

    fn key(&mut self, code: u16, value: i32, out: &mut Vec<HalInputEvent>) {
        if code == BTN_TOUCH {
            if self.class != DeviceClass::Touchscreen {
                return;
            }
            if value == 1 && !self.legacy.down {
                self.legacy.down = true;
                self.legacy.announced = false;
            } else if value == 0 && self.legacy.down {
                self.legacy.down = false;
                self.legacy.announced = false;
                out.push(HalInputEvent::TouchUp { id: 0 });
            }
            return;
        }
        if code == BTN_TOOL_FINGER {
            // Companion to BTN_TOUCH; the contact itself is BTN_TOUCH.
            return;
        }
        match value {
            0 => out.push(HalInputEvent::KeyUp {
                code: code as u32,
                name: key_name(code),
            }),
            // 1 = press, 2 = autorepeat; both are real key activity.
            1 | 2 => out.push(HalInputEvent::KeyDown {
                code: code as u32,
                name: key_name(code),
            }),
            _ => {}
        }
    }

    fn sync(&mut self, out: &mut Vec<HalInputEvent>) {
        if self.class != DeviceClass::Touchscreen {
            return;
        }

        let mut slots: Vec<u32> = self
            .slots
            .iter()
            .filter(|(_, s)| s.down)
            .map(|(id, _)| *id)
            .collect();
        slots.sort_unstable();
        for id in slots {
            let slot = match self.slots.get_mut(&id) {
                Some(s) => s,
                None => continue,
            };
            if !slot.announced {
                out.push(HalInputEvent::TouchDown {
                    id,
                    x: slot.x,
                    y: slot.y,
                });
                slot.announced = true;
                slot.last_x = slot.x;
                slot.last_y = slot.y;
            } else if slot.x != slot.last_x || slot.y != slot.last_y {
                out.push(HalInputEvent::TouchMove {
                    id,
                    x: slot.x,
                    y: slot.y,
                });
                slot.last_x = slot.x;
                slot.last_y = slot.y;
            }
        }

        if self.legacy.down {
            if !self.legacy.announced {
                out.push(HalInputEvent::TouchDown {
                    id: 0,
                    x: self.legacy.x,
                    y: self.legacy.y,
                });
                self.legacy.announced = true;
                self.legacy.last_x = self.legacy.x;
                self.legacy.last_y = self.legacy.y;
            } else if self.legacy.x != self.legacy.last_x || self.legacy.y != self.legacy.last_y {
                out.push(HalInputEvent::TouchMove {
                    id: 0,
                    x: self.legacy.x,
                    y: self.legacy.y,
                });
                self.legacy.last_x = self.legacy.x;
                self.legacy.last_y = self.legacy.y;
            }
        }
    }
}

// ─── Devices ────────────────────────────────────────────────────────────────

/// One open evdev node.
pub struct EvdevDevice {
    file: File,
    info: InputDeviceInfo,
    state: DeviceState,
}

impl EvdevDevice {
    /// Open `path` and probe it. `Ok(None)` means the node exists but nothing
    /// here consumes it (or it cannot report capabilities).
    pub fn open(path: &Path) -> io::Result<Option<Self>> {
        let file = OpenOptions::new()
            .read(true)
            // Non-blocking so `poll_events` never parks on an idle device.
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        let fd = file.as_raw_fd();

        let class = match classify(fd) {
            Ok(class) => class,
            Err(_) => return Ok(None),
        };
        let name = read_name(fd);

        let (x_range, y_range) = if class == DeviceClass::Touchscreen {
            let abs_bits = read_bits(fd, EV_ABS as u32, (ABS_MAX + 1) as usize).unwrap_or_default();
            let multitouch = bit_set(&abs_bits, ABS_MT_SLOT);
            let (x_axis, y_axis) = if multitouch {
                (ABS_MT_POSITION_X as u32, ABS_MT_POSITION_Y as u32)
            } else {
                (ABS_X as u32, ABS_Y as u32)
            };
            let range = |axis| {
                read_abs(fd, axis)
                    .map(|i| (i.minimum, i.maximum))
                    .unwrap_or((0, 0))
            };
            (range(x_axis), range(y_axis))
        } else {
            ((0, 0), (0, 0))
        };

        let info = InputDeviceInfo {
            path: path.display().to_string(),
            name,
            class: match class {
                DeviceClass::Touchscreen => "touchscreen".to_string(),
                DeviceClass::Keys => "keys".to_string(),
            },
            x_range,
            y_range,
        };

        Ok(Some(Self {
            file,
            info,
            state: DeviceState::new(class),
        }))
    }

    pub fn info(&self) -> &InputDeviceInfo {
        &self.info
    }

    /// Read every pending record and decode it.
    ///
    /// Returns `Err` when the node is gone (unplugged); the caller drops it.
    pub fn drain(&mut self, out: &mut Vec<HalInputEvent>) -> io::Result<()> {
        let mut raw = [0u8; 64];
        assert!(
            INPUT_EVENT_SIZE <= raw.len(),
            "input_event must fit in the read buffer"
        );

        loop {
            match self.file.read(&mut raw[..INPUT_EVENT_SIZE]) {
                Ok(0) => break,
                Ok(n) if n < INPUT_EVENT_SIZE => {
                    // A short record can only happen at device removal.
                    break;
                }
                Ok(_) => {
                    // SAFETY: the kernel wrote INPUT_EVENT_SIZE bytes into raw;
                    // InputEventRaw is repr(C) with that exact size. read_unaligned
                    // keeps that true on architectures with aligned u64 loads.
                    let ev: InputEventRaw =
                        unsafe { std::ptr::read_unaligned(raw.as_ptr() as *const InputEventRaw) };
                    self.state.push(ev, out);
                }
                Err(err) => match err.kind() {
                    io::ErrorKind::WouldBlock => break,
                    io::ErrorKind::Interrupted => continue,
                    _ => return Err(err),
                },
            }
        }
        Ok(())
    }
}

/// Enumerate an input directory and open every consumable device, sorted by
/// path so the reported source list is deterministic.
pub fn open_all(dir: &Path) -> Vec<EvdevDevice> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };

    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("event"))
                .unwrap_or(false)
        })
        .collect();
    paths.sort();

    let mut devices = Vec::new();
    for path in paths {
        if let Ok(Some(dev)) = EvdevDevice::open(&path) {
            devices.push(dev);
        }
    }
    devices
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: u16, value: i32) -> InputEventRaw {
        InputEventRaw {
            type_: EV_KEY,
            code,
            value,
            ..Default::default()
        }
    }

    fn abs(code: u16, value: i32) -> InputEventRaw {
        InputEventRaw {
            type_: EV_ABS,
            code,
            value,
            ..Default::default()
        }
    }

    fn syn() -> InputEventRaw {
        InputEventRaw {
            type_: EV_SYN,
            code: SYN_REPORT,
            value: 0,
            ..Default::default()
        }
    }

    #[test]
    fn input_event_layout_matches_kernel_abi() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(INPUT_EVENT_SIZE, 24);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(INPUT_EVENT_SIZE, 16);
    }

    #[test]
    fn ioctl_requests_match_linux_uapi() {
        // Cross-checked against <linux/input.h>:
        //   EVIOCGBIT(0, 8)  == 0x80084520
        //   EVIOCGABS(0)     == 0x80184540
        //   EVIOCGNAME(256)  == 0x81004506
        assert_eq!(eviocgbit(0, 8) as u32, 0x80084520);
        assert_eq!(eviocgabs(0) as u32, 0x80184540);
        assert_eq!(eviocgname(256) as u32, 0x81004506);
    }

    #[test]
    fn multitouch_protocol_b_decodes_down_move_up() {
        let mut state = DeviceState::new(DeviceClass::Touchscreen);
        let mut out = Vec::new();

        state.push(abs(ABS_MT_SLOT, 2), &mut out);
        state.push(abs(ABS_MT_TRACKING_ID, 7), &mut out);
        state.push(abs(ABS_MT_POSITION_X, 400), &mut out);
        state.push(abs(ABS_MT_POSITION_Y, 800), &mut out);
        state.push(syn(), &mut out);
        assert_eq!(
            out,
            vec![HalInputEvent::TouchDown {
                id: 2,
                x: 400.0,
                y: 800.0
            }]
        );

        out.clear();
        state.push(abs(ABS_MT_POSITION_X, 420), &mut out);
        state.push(syn(), &mut out);
        assert_eq!(
            out,
            vec![HalInputEvent::TouchMove {
                id: 2,
                x: 420.0,
                y: 800.0
            }]
        );

        // A report with no position change must not fabricate a move.
        out.clear();
        state.push(syn(), &mut out);
        assert!(out.is_empty());

        state.push(abs(ABS_MT_TRACKING_ID, -1), &mut out);
        assert_eq!(out, vec![HalInputEvent::TouchUp { id: 2 }]);
    }

    #[test]
    fn legacy_single_touch_decodes_btn_touch() {
        let mut state = DeviceState::new(DeviceClass::Touchscreen);
        let mut out = Vec::new();

        state.push(abs(ABS_X, 100), &mut out);
        state.push(abs(ABS_Y, 200), &mut out);
        state.push(key(BTN_TOUCH, 1), &mut out);
        state.push(syn(), &mut out);
        assert_eq!(
            out,
            vec![HalInputEvent::TouchDown {
                id: 0,
                x: 100.0,
                y: 200.0
            }]
        );

        out.clear();
        state.push(key(BTN_TOUCH, 0), &mut out);
        assert_eq!(out, vec![HalInputEvent::TouchUp { id: 0 }]);
        // Releasing twice must not emit twice.
        out.clear();
        state.push(key(BTN_TOUCH, 0), &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn hardware_keys_map_to_key_events() {
        let mut state = DeviceState::new(DeviceClass::Keys);
        let mut out = Vec::new();

        state.push(key(116, 1), &mut out);
        state.push(key(116, 0), &mut out);
        assert_eq!(
            out,
            vec![
                HalInputEvent::KeyDown {
                    code: 116,
                    name: "Power".to_string()
                },
                HalInputEvent::KeyUp {
                    code: 116,
                    name: "Power".to_string()
                }
            ]
        );
    }

    #[test]
    fn unknown_records_are_ignored_not_guessed() {
        let mut state = DeviceState::new(DeviceClass::Touchscreen);
        let mut out = Vec::new();
        state.push(
            InputEventRaw {
                type_: 0x04, // EV_MSC
                code: 0,
                value: 12345,
                ..Default::default()
            },
            &mut out,
        );
        state.push(
            InputEventRaw {
                type_: EV_ABS,
                code: ABS_MT_POSITION_X,
                value: 5,
                ..Default::default()
            },
            &mut out,
        );
        // Axis without a contact and without SYN: no event invented.
        assert!(out.is_empty());
    }

    #[test]
    fn open_all_returns_empty_for_missing_directory() {
        assert!(open_all(Path::new("/definitely/not/an/input/dir")).is_empty());
    }

    #[test]
    fn a_regular_file_is_not_an_input_device() {
        let dir = std::env::temp_dir().join(format!(
            "nilhal-evdev-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("event0");
        std::fs::write(&path, b"not a device").unwrap();
        // The ioctl probe must fail rather than assume capabilities.
        assert!(classify_file(&path).is_none());
        assert!(open_all(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn classify_file(path: &Path) -> Option<DeviceClass> {
        let file = OpenOptions::new().read(true).open(path).ok()?;
        classify(file.as_raw_fd()).ok()
    }
}
