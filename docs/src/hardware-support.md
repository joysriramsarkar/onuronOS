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
   - Onuron OS maintains minimal defconfig fragments (`kernel/nilos_defconfig`, `kernel/nilos_x86.defconfig`, `kernel/nilos-halium.defconfig`). No build script consumes these yet.
   - The OnePlus 6T bring-up path has its own pinned tree and fragment: `targets/oneplus-fajita/kernel/source.lock` (sdm845-mainline `sdm845-6.11`) and `targets/oneplus-fajita/kernel/config.fragment`, consumed by `build/fajita/build-fajita.sh` (ADR-0029). That is not a 6.6 LTS pin.
   - Android Generic Kernel Image (GKI) support ensures core kernel updates do not break vendor-specific loadable kernel modules (LKM).

2. **Phase 3 Single Reference Hardware Target — NOT VALIDATED**:
   - **No physical device has been validated.** ADR-0007 names the **OnePlus 6T (`fajita`, Qualcomm Snapdragon 845)** as the single physical bring-up candidate. The PinePhone (Allwinner A64) references in older documents are historical; they are not a second target.
   - The only executed platform is **ARM64 QEMU (`-M virt`)** in CI.
   - **One device, one image.** `out/oneplus-fajita/boot.img` is for the OnePlus 6T only; it will not boot the OnePlus 6 (`enchilada`), carrier/regional variants, or any other SDM845 phone. The DTB (`qcom/sdm845-oneplus-fajita.dtb`), partition table, bootloader and firmware are device-specific.
   - A real boot-image pipeline now exists (ADR-0029): `targets/oneplus-fajita/target.toml` + `build/fajita/build-fajita.sh` build an Android **boot header v2** image with 4096-byte pages, the kernel, the initramfs and the DTB. It refuses to emit an image when the kernel, rootfs, firmware or toolchain is missing. `build/build.py` still (correctly) refuses this `boot.img` target; the fajita path is the only supported builder for it.
   - The hardware interfaces below describe the OnePlus 6T path and remain untested on hardware:
     - Display: Qualcomm `msm` DRM/KMS (panel via the mainline/msm driver; the pinned DTS uses `samsung,s6e3fc2x01`)
     - Touch: **Synaptics RMI4** (`rmi4_f12`) `evdev` touch controller. This corrects an earlier claim of a Goodix controller; the pinned fajita DTS has an `rmi4_f12` node.
     - Power: Qualcomm PMIC power-supply subsystem (`/sys/class/power_supply`)

### 2.1 fajita bring-up ladder (software-verified rungs only)

`[x]` means verified in this repository; `[ ]` means not done. Evidence is a
file, test or command, never a hardware claim. The authoritative, longer ladder
is in `docs/reference-board.md` §4.

| Rung | Done? | Evidence |
|---|---|---|
| Target spec (arm64, `boot.img`, partition map) | [x] | `targets/oneplus-fajita/target.toml`; `build/fajita/build-fajita.sh --check` |
| Kernel pin (repo/tag/commit/DTS path) | [x] | `targets/oneplus-fajita/kernel/source.lock` |
| SDM845 config fragment merged on `defconfig` | [x] | `targets/oneplus-fajita/kernel/config.fragment` |
| Boot header v2 packer + verifier (AOSP offsets, SHA-1 id) | [x] | `build/fajita/mkbootimg.py`; `build/test_fajita_bootimg.py` |
| Pipeline emits/verifies `boot.img` from synthetic inputs | [x] | `build/test_fajita_pipeline.py::SuccessPathTests` |
| Missing inputs leave no `boot.img` | [x] | `build/test_fajita_pipeline.py::FailurePathTests` |
| Fastboot dry-run never flashes by default | [x] | `build/fajita/flash-fajita.sh`; `test_fajita_pipeline.py::FlashScriptTests` |
| Real arm64 kernel + DTB built from the pin | [x] | Linux 6.11.0 with clang 19.1.7/LLD, DTS sha256 matched; `docs/evidence/oneplus-fajita/kernel-build.md` |
| Arm64 userspace initramfs packaged | [x] | generic `qemu-aarch64` flavour, 41,931,395 B; not fajita-specific |
| `boot.img` assembled from real kernel + DTB + arm64 initramfs | [x] | `boot-parts-only.img`, verifies; no firmware, not flashable |
| Fajita-specific rootfs (`/data` on UFS, device services) | [ ] | no fajita rootfs exists; `--rootfs` is an input |
| Firmware blobs with recorded checksums | [ ] | 19 entries, all `verified = false` |
| Bootloader unlock / flash / boot | [ ] | no device; `targets/oneplus-fajita/FLASHING.md` is a plan |
| Display, touch, battery, Wi-Fi/modem, suspend, `/data` | [ ] | not run; see `docs/reference-board.md` |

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
