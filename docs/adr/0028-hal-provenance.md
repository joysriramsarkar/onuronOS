# ADR-0028: NilHAL reports provenance, never a placeholder as `Available`

## Status

Accepted (provenance contract; physical hardware still unvalidated)

## Context

An external review of `runtime/nilhal` found that the Linux backend mixed two
very different behaviours behind the same infallible trait getters:

- some operations correctly returned `HalError::BackendUnavailable` /
  `DeviceNotFound` / `UnsupportedOperation` when no device existed;
- others returned plausible constants that a caller could not distinguish from
  a hardware reading: `LinuxDisplay` reported a fixed 1080x2400@60 panel,
  `get_brightness()` returned 80 when `/sys/class/backlight` was absent or
  unreadable, and `LinuxInput::poll_events()` returned a local `Vec` that no
  evdev device ever filled.

That is the same failure mode the battery path already fixed with
`HalBatteryInfo::is_simulated`, and that `runtime/nilpower` / `runtime/nilnet`
fixed with an infallible (simulated-flagged) accessor plus a strict `try_*`
accessor. A placeholder that reads as telemetry is worse than an error: it
cannot be detected by a caller, a test, or a user.

## Decision

**Every value that can come from hardware carries its provenance, and a
placeholder is never reported as `Available`.**

1. `nilhal::value` defines `Provenance { Available, Simulated, Unavailable }`
   and `HalValue<T> { Available(T), Simulated(T), Unavailable }`, with
   `is_available`, `as_ref`, `provenance`, `value`, `available` and
   `unwrap_or_simulated`. `unwrap_or_simulated` exists for drawing defaults
   only; it must not be used to re-label a fallback as a reading.
2. The existing infallible trait methods keep their signatures. Provenance is
   reported by added methods with an `Unavailable` default, so an implementation
   that has not probed anything cannot accidentally claim hardware:
   `DisplayHal::{dimensions_status, refresh_rate_status, brightness_status}` and
   `InputHal::input_status`.
   - `get_dimensions()` returns `(0, 0)` and `get_refresh_rate()` returns `0`
     when unknown; `0` is "unknown", never a 60 Hz claim.
   - `get_brightness()` returns `0` when unavailable. `0` is also a real
     reading (backlight off), so a caller that presents it must read
     `brightness_status()`.
3. `LinuxDisplay` probes instead of assuming:
   - `/sys/class/drm/*/status == "connected"`, then the first parsable
     `WxH` line of `/sys/class/drm/<connector>/modes`;
   - fallback `/sys/class/graphics/fb0/virtual_size` (`"W,H"`).
   Zero, negative, non-numeric and absurd dimensions are ignored. Refresh rate
   is not exposed by those sysfs files, so `refresh_rate_status()` is always
   `Unavailable` on Linux.
4. `LinuxInput` opens the real `/dev/input/event*` nodes non-blocking, probes
   them with `EVIOCGBIT` / `EVIOCGABS` / `EVIOCGNAME`, and decodes 24-byte
   (64-bit) / 16-byte (32-bit) `struct input_event` records into
   `HalInputEvent`s (keys, Multi-Touch Protocol B, legacy `ABS_X`/`ABS_Y` +
   `BTN_TOUCH`). Coordinates stay in raw evdev units and the axis ranges travel
   in `InputDeviceInfo`; scaling/calibration is policy above the HAL boundary.
   An empty `poll_events()` means "nothing pending"; `input_status()` says
   whether a device is open. `send_event` remains synthetic injection and is
   not reported as device input.
5. Each backend exposes `capability_matrix()` (and `NilHal::capability_matrix()`)
   with one entry per subsystem, derived from live probes: `Available` only
   when something was actually read/opened, `Simulated` for the Fake/QEMU/
   Android-scaffold backends, `Unavailable` otherwise. `halctl capabilities`
   prints it as JSON.

**Display presentation stays with `runtime/nilui-gpu`.** `DrmDevice` /
`KmsPresenter` own the DRM/KMS present path and its page-flip wait. NilHAL
reports the display capability and the backlight, and
`LinuxDisplay::present_frame` continues to return `BackendUnavailable`
instead of pretending a frame was shown.

## Alternatives considered

- **Change the infallible getters to return `HalValue`/`Result`.** Cleaner, but
  it breaks every implementor and caller of the `DisplayHal`/`InputHal` traits
  (including `android-host`) for a lane whose contract is the trait boundary.
  Default methods plus `0`/`(0, 0)` sentinels keep the ABI and still deny a
  placeholder the `Available` label.
- **Keep returning the old constants and only document them.** Rejected: the
  review's point was that a caller cannot tell 80 from a reading.
- **Make `LinuxInput` a thin queue and declare evdev out of scope.** Rejected
  for the display/input backends because the empty queue read as "the device
  reported nothing". The reader is small, and its ABI (record size, ioctl
  numbers, bitmap decoding) is asserted by tests. `services/inputd` remains the
  supervised input service with gesture recognition and calibration.

## Consequences

- A UI can still draw (infallible getters keep working) but now has a flag to
  render `[SIMULATED]` / "unavailable" instead of presenting a constant as a
  reading.
- `halctl capabilities` and the capability matrix give the review and bring-up
  work an executable answer to "is this value real?".
- Tests for the Linux probe use an injected `sysfs_root` / `input_root`, so
  absent, malformed and well-formed trees are exercised without root and
  without touching the real `/sys` or writing hardware.

## Limits (do not overclaim)

- No physical panel, touchscreen or backlight has been exercised in this
  container. The sysfs probe and the evdev reader are verified against fake
  trees and decoded records, not against a real driver.
- Refresh rate is not discoverable from `modes`/`virtual_size`; the matrix says
  `Unavailable` rather than guessing.
- The capability matrix's camera/audio/telephony/Bluetooth/sensor entries stay
  `Unavailable`: device nodes may exist, but no capture/mixer/modem/BlueZ/IIO
  backend is implemented. `LinuxAudio::get_master_volume()` remains a
  documented `80` placeholder because that trait getter has no provenance
  method yet; the matrix flags it `Unavailable` rather than implying a reading.
- `LinuxInput` reports raw evdev coordinates; consumers that need pixels must
  scale with `InputDeviceInfo::{x_range, y_range}`.
- `services/inputd` also reads evdev for the supervised input path (gesture
  recognition, calibration). NilHAL's reader is the library-level device
  boundary; consolidating the two into one implementation is a follow-up, not
  something this ADR claims.
- `NilHal::capability_matrix()` re-probes at call time; it is a diagnostic
  snapshot, not a hot-plug event stream.
