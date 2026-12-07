# 🔌 Onuron OS Hardware Support & HAL Architecture

To support a wide range of modern mobile hardware without requiring vendor-specific rewrites, Onuron OS uses upstream Linux LTS drivers and Android Treble modularity. Halium/libhybris bridging is a **planned** path, not a working component: nothing in the QEMU image loads a Bionic vendor blob today.

Official architectural ecosystem:
> **"Onuron OS — powered by NilLang + Alap"**

---

## 1. Hardware Abstraction Topology

```
┌────────────────────────────────────────────────────────────┐
│                  Onuron OS Userspace Daemons               │
│         (audiod, camerad, inputd, powerd, nilshell)        │
└─────────────────────────────┬──────────────────────────────┘
                               │ Safe Rust Wrapper
                               ▼
┌────────────────────────────────────────────────────────────┐
│                       nilhal (Rust)                        │
│            Safe dlopen loader and device probing           │
└─────────────────────────────┬──────────────────────────────┘
                               │ C-ABI Dynamic Linkage
                               ▼
┌────────────────────────────────────────────────────────────┐
│                   NilHAL C Interface (hal/)                │
│    libnilhal_display.so · libnilhal_sensor.so · ...        │
└──────────────┬──────────────────────────────┬──────────────┘
                │ Native Linux Driver          │ Proprietary Vendor Blob
                ▼                              ▼
┌────────────────────────────┐ ┌─────────────────────────────┐
│ Upstream Linux Subsystems  │ │ Halium/libhybris (PLANNED)  │
│ DRM/KMS · PipeWire · evdev │ │ Bionic → Glibc / Musl Shim  │
└──────────────┬─────────────┘ └──────────────┬──────────────┘
                │                              │
                ▼                              ▼
┌────────────────────────────────────────────────────────────┐
│                 Linux LTS Kernel + Android GKI             │
└────────────────────────────────────────────────────────────┘
```

---

## 2. Kernel Baseline & Single Reference Target Strategy

1. **Linux LTS Kernel (6.6 LTS)**:
   - Onuron OS maintains minimal defconfig fragments (`kernel/nilos_defconfig`, `kernel/nilos_x86.defconfig`, `kernel/nilos-halium.defconfig`). No build script consumes them yet.
   - Android Generic Kernel Image (GKI) support ensures core kernel updates do not break vendor-specific loadable kernel modules (LKM).

2. **Phase 3 Single Reference Hardware Target — NOT VALIDATED**:
   - **No physical device has been validated.** ADR-0007 names the **OnePlus 6T (`fajita`, Snapdragon 845)** as the primary physical bring-up candidate; the PinePhone (Allwinner A64 / Mali-400 MP2) references elsewhere in this repository are an earlier alternative, not a second supported target. Reconcile the two in a new ADR before claiming a reference device.
   - The only executed platform is **ARM64 QEMU (`-M virt`)** in CI.
   - The hardware interfaces below describe the PinePhone candidate path and remain untested on hardware:
     - Display: Direct DRM/KMS (`sun4i-drm`)
     - Touch: Goodix GT917-based `evdev` touch controller
     - Power: AXP803 PMIC power supply subsystem (`/sys/class/power_supply/axp20x-battery`)

---

## 3. The NilHAL C-ABI Interface

The core HAL specification resides in `hal/`:
- `hal_display.h`: Mode setting, vsync callbacks, buffer presentation.
- `hal_sensors.h`: Accelerometer, gyroscope, proximity, ambient light.
- `hal_audio.h`: Audio routing, output volume, sample rate conversion.
- `hal_camera.h`: Camera sensor exposure, focus, frame streaming.

### Safe Rust Loader (`nilhal`)
The `runtime/nilhal` crate wraps these C interfaces in memory-safe Rust lifetimes:
```rust
use nilhal::display::DisplayDevice;

let display = DisplayDevice::load("/vendor/lib/nilhal/libnilhal_display.so")
    .expect("Failed to load display HAL module");
display.set_refresh_rate(60);
```

---

## 4. Proprietary Vendor Driver Bridging (Halium & libhybris) — PLANNED

When porting Onuron OS to existing Android devices where vendor blobs are compiled exclusively against the Android Bionic C runtime:
- **libhybris (planned)**: would provide dynamic linker translation between host GNU/Musl libc and Android Bionic libraries (`/vendor/lib64/*`).
- This is **not implemented**. The earlier `build/build-libhybris.sh` only printed `[OK] libhybris compiled` without compiling anything and has been removed. `runtime/nilhal` has a C-ABI `dlopen` fallback for its own reference shims, which is not a Bionic bridge.
- A real implementation must build libhybris, ship it, and prove a vendor blob loads on a device before this section can claim support.
