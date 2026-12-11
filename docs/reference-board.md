# Reference Board (D1)

> **Status:** factual as of this document's creation. Nothing in this file
> claims real-hardware validation. See the maturity rule in `AGENTS.md` §4:
> code presence (a trait, a driver file, a `.so`) is **not** evidence that a
> feature works on any device.

This document names **one** reference bring-up target and records exactly what
is and is not verified, so the project stops treating a collection of HAL
traits as if it were hardware support.

---

## 1. The reference target

**Primary reference target: QEMU, x86_64 (the `qemu-system-x86_64` default
machine).** All existing, runnable boot tooling and the CI boot smoke test
target x86_64. Automated boot smoke testing passes green in CI.

**Secondary reference target: QEMU `virt` on aarch64 (`qemu-system-aarch64 -M virt`).**
The bring-up tooling is implemented in `build/qemu-aarch64.sh` / `.ps1`, `build/mkinitramfs.py --arch aarch64`,
`build/mkdisk.py`, and `build/qemu-smoke.py --arch aarch64`. The CI job is wired in `.github/workflows/linux-qemu.yml`.
Physical ARM64 smartphone hardware is **NOT YET RUN**.

**Hosted runtime target: Samsung Galaxy S25 (`android-host-arm64`).**
Documented under `docs/s25-hosted-runtime.md` and ADR-0001. Runs as an Android APK hosting the
Onuron shell UI and JNI bridge. It is explicitly a hosted evaluation track, not bare-metal native OS.

**Physical native bring-up candidate (planned, not validated): OnePlus 6T (`fajita`, Snapdragon 845).**
Selected under ADR-0007 as the primary physical bring-up candidate due to unlockable bootloader,
EDL disaster recovery, and established community mainline Linux baseline. The target spec,
kernel pin, config fragment, firmware manifest and boot-image pipeline now exist under
`targets/oneplus-fajita/` and `build/fajita/` (ADR-0029), and the packer/pipeline are verified in
software. **No physical device is flashed or booted yet; status remains PLANNED / NOT RUN.**

**Second physical bring-up candidate (planned, not validated): Xiaomi POCO F1 (`beryllium`, Snapdragon 845).**
Added 2026-12-10 (ADR-0043) on the same generic SDM845 pipeline: spec, dual-panel DTB variants
(`tianma`/`ebbg` — `--dtb-variant` is mandatory), appended-DTB layout per its deviceinfo, kernel
lock, config fragment and 15-file firmware manifest under `targets/poco-f1/`. Fajita remains the
primary reference; beryllium is a second candidate, not a second support claim. EBBG touch has no
driver symbol in the pinned 6.11 config (open gap, §4b rung 6).

> **One image per phone (and per panel).** `out/oneplus-fajita/boot.img` is for the OnePlus 6T
> only; `out/poco-f1/boot.img` is for a POCO F1 of the panel variant recorded in its build
> manifest only. Neither boots the OnePlus 6 (`enchilada`), carrier/regional variants, the other
> phone, or the other panel — DTB, partition table, bootloader and firmware differ. There is no
> "generic ARM64 phone image".


> Invariant: QEMU is the CI reference target. A physical device is only claimed
> once the hardware test matrix below has been executed **on that device** and
> recorded as VALIDATED.

---

## 2. Exact build + QEMU invocation (as it exists in the repo)

Do not treat the snippets below as aspirational — they are the real arguments
used by the checked-in scripts.

### 2.1 Build / package

| Artifact / step | Script | What it actually does |
|---|---|---|
| Workspace build + image | `build/build.py` (default target `qemu-x86_64`) | Runs `cargo build --release --workspace` for the target triple, **fails** if any `build/mkinitramfs.py` `SHIPPED_BINS` entry is missing from the cargo output, packages the canonical `out/<target>/rootfs` via `build/mkinitramfs.py`, installs the required + optional binaries from the same imported lists, repackages the initramfs, and writes a truthful `build_manifest.json` (QEMU boot, AVB and hardware validation are `not_run`). A target whose `image_format` is not `initramfs` (fajita, android-host) is refused. |
| Bash entry point | `build/build.sh` (default target `qemu-x86_64`) | Thin wrapper: `exec python3 build/build.py "$@"`. No separate build logic. |
| Manual disk/AVB tools | `build/mkimage-x86.sh`, `build/mkvbmeta.sh` | Not called by `build.py`. `mkimage-x86.sh` creates an empty GPT A/B disk (`nilos-disk.raw`); `mkvbmeta.sh` signs an existing `system_a.img`. Neither is required for a bootable QEMU initramfs. |
| Kernel | `build/mkinitramfs.py` | Downloads the pinned Alpine kernel (`vmlinuz-virt`) into `out/<target>/` and verifies its SHA-256 from `targets/*/target.toml`. Both `qemu-x86_64` and `qemu-aarch64` targets are pinned; a mismatch is refused. |
| Initramfs | `build/mkinitramfs.py` | Rebuilds `out/<target>/rootfs` from a clean tree (stale binaries are removed) and packages it into `nilos-initramfs.cpio.gz` (SVR4 cpio, gzip). `SHIPPED_BINS` is the single source of truth and every entry is mandatory: a missing binary is `[FAIL]` with its name and expected path, and no image is written. `OPTIONAL_BINS` (demos/tools) may be absent only with a `[WARN]` and a manifest record. `build/test_mkinitramfs.py` enforces `SHIPPED_BINS` = supervised services + required tools, and that no service is optional. |
| Data disk | `build/mkdisk.py` | Creates a 256 MB sparse ext2 image `out/x86_64-generic/nilos.img` (mounted at `/dev/vda` → `/data` on first boot).

### 2.2 QEMU invocations present in the repo

- **`build/qemu-boot.sh`** (Linux/macOS/WSL) and **`build/qemu-boot.ps1`**
  (Windows) — interactive boot:

  ```
  qemu-system-x86_64 -m 1024 -smp 2 \
    -kernel out/x86_64-generic/vmlinuz-lts \
    -initrd out/x86_64-generic/nilos-initramfs.cpio.gz \
    -append "console=ttyS0 console=tty0 init=/init panic=10 rw" \
    -drive file=out/x86_64-generic/nilos.img,format=raw,if=none,id=vda_disk,cache=writeback \
    -device virtio-blk-pci,drive=vda_disk,id=vda \
    -netdev user,id=net0 -device virtio-net-pci,netdev=net0 \
    -vga std -serial stdio        # or: -nographic -serial mon:stdio
  ```

- **`build/qemu-smoke.py`** — the headless CI boot test:
  `qemu-system-x86_64 -m 1024 -smp 2 -kernel ... -initrd ...
  -append "console=ttyS0 init=/init panic=-1" -display none -monitor none
  -serial stdio -no-reboot -no-shutdown`.
  It succeeds only when the guest prints `Onuron OS boot completed`.
- **`build/qemu-run.sh`** — a development helper (not CI). It boots
  `out/x86_64-generic/nilos-disk.raw` with `-enable-kvm`, virtio-vga-gl, a
  virtio tablet/keyboard, and hostfwd `tcp::2222-:22`. It depends on KVM and on
  a disk image produced manually by `build/mkimage-x86.sh`.

### 2.3 CI

`.github/workflows/linux-qemu.yml` runs on `ubuntu-latest` and, in order:
`cargo test --workspace --all-targets`, the initramfs builder unit tests,
`cargo clippy`, a `x86_64-unknown-linux-musl` release build,
`python3 build/mkinitramfs.py`, image reproducibility check, persistent-data validation harness,
and finally `python3 build/qemu-smoke.py`.
It targets **x86_64 musl** and executes automated headless QEMU boot verification.

> Status: The automated x86_64 QEMU boot smoke test and persistent-data harness are **VALIDATED IN CI**.
> Physical mobile hardware (OnePlus 6T / SDM845) remains unexecuted (**NOT RUN**).
>
> The reference device is the OnePlus 6T (`fajita`) per ADR-0007. PinePhone
> references in older documents are historical, not a second target. The matrix
> below is the OnePlus 6T candidate and every physical row is NOT RUN.

---

## 3. Hardware test matrix

Legend:
- **VALIDATED (CI/QEMU)** — automated execution succeeds in CI, with verifiable logs.
- **NOT RUN** — script/support exists in repo but has not been executed on target hardware.
- **PLANNED** — architectural target, not yet wired.

| Capability | QEMU-ci (x86_64) | Physical (OnePlus 6T candidate) | Notes |
|---|---|---|---|
| Boot to `nilinit` completion | VALIDATED (CI/QEMU) | NOT RUN | `build/qemu-smoke.py` asserts `Onuron OS boot completed` and verifies all core services are healthy. Passes green in CI. |
| Display on/off | NOT RUN | NOT RUN | `-vga std` exists; automated DRM/KMS presentation assertion pending. |
| Touch / input events | NOT RUN | NOT RUN | `services/inputd` reads `/dev/input/event*`; automated hardware evdev loop pending. |
| Battery read | NOT RUN | NOT RUN | QEMU has no battery; synthetic battery values provided. Real gauge requires physical PMIC bring-up. |
| Suspend / resume | PLANNED | PLANNED | Writing `/sys/power/state` on mobile hardware not implemented. |
| Storage (`/data`) | VALIDATED (CI/QEMU) | NOT RUN | `build/persistent-data-test.py` validates write → reboot → read persistence on virtio-blk/ext4 image. |
| Networking | NOT RUN | NOT RUN | `netd` reads interfaces; automated external internet routing assertion pending. |

---

## 4. Bring-up ladder (OnePlus 6T / fajita)

Legend: `[x]` means **software-verified in this repository**; `[ ]` means not
done. A ticked rung never means "the phone did it". The evidence column gives a
file, test or command that a reader can run.

| # | Rung | Done? | Evidence |
|---|---|---|---|
| 1 | Machine-checked fajita target spec (arm64, boot.img, partition map) | [x] | `targets/oneplus-fajita/target.toml`; `build/fajita/build_fajita.py --check` |
| 2 | Kernel source pinned (repo, tag, commit, DTS path) | [x] | `targets/oneplus-fajita/kernel/source.lock` (sdm845-6.11, commit `2fa43795…`); `--check` validates the pin format |
| 3 | SDM845 config fragment that merges on `defconfig` | [x] | `targets/oneplus-fajita/kernel/config.fragment`; symbols match the cited upstream sdm845 config |
| 4 | Android boot header v2 packer with exact AOSP offsets | [x] | `build/fajita/mkbootimg.py`; `build/test_fajita_bootimg.py` |
| 5 | Packer round-trip, ID hash, page alignment, determinism, truncation rejection | [x] | `build/test_fajita_bootimg.py` |
| 6 | Pipeline produces a `boot.img` + manifest from **synthetic** kernel/rootfs/firmware inputs | [x] | `build/test_fajita_pipeline.py::SuccessPathTests` |
| 7 | Missing toolchain or firmware, and unknown `boot_a` size, leave no `boot.img` | [x] | `build/test_fajita_pipeline.py::FailurePathTests`, `SuccessPathTests` |
| 8 | Fastboot dry-run plan verifies SHA-256/product/slot and never flashes by default | [x] | `build/fajita/flash-fajita.sh`; `test_fajita_pipeline.py::FlashScriptTests` |
| 9 | A real arm64 kernel built from the pinned tree | [x] | `docs/evidence/oneplus-fajita/kernel-build.md`: Linux 6.11.0 `Image.gz`, `24318393…0611688`, clang 19.1.7 + LLD 19.1.7, DTS sha256 matched the lock |
| 10 | The fajita DTB built from the pinned DTS | [x] | same evidence file: `sdm845-oneplus-fajita.dtb`, `e90732b3…0fabf377` |
| 11 | An arm64 userspace initramfs packaged | [x] | `build/mkinitramfs.py --target qemu-aarch64` (41,931,395 B, `2ccce2b5…747f2`); this is the generic arm64 flavour, not a fajita rootfs |
| 12 | `boot.img` assembled from real kernel + DTB + arm64 initramfs | [x] | `out/oneplus-fajita/boot-parts-only.img` (55,967,744 B) verifies with `mkbootimg.py verify`; it is parts-only and not flashable |
| 13 | Firmware blobs with recorded checksums | [ ] | all 19 files fetched from the pinned upstream commit (gitlab archive `176ca713…`) and sha256-pinned into `firmware/manifest.toml` via `build/record-firmware.py` (2026-12-11, `--check` passes); `verified` still `false` pending human source review — the flip is a deliberate human step |
| 14 | A fajita-specific rootfs (`/data` on UFS, device services, firmware in the image) | [ ] | staging assembler (`build/fajita/make_fajita_rootfs.py`) + partitions-mode firmware (symlink placeholders; nilinit mounts vendor slot partition at `/mnt/vendor` and links `/lib/firmware/<top>` at boot): boot.img assembled at 64,802,816 B < boot_a bound, mkbootimg verify passes, `device_boot=not_run`. Still open: firmware partition contents/layout on a real device + UFS/`/data` proof (rung 25) |
| 15 | A flashable image (firmware + `vbmeta`/AVB decision) | [ ] | pipeline `--vbmeta` now builds a real AVB vbmeta.img (chained boot, SHA256_RSA2048, official avbtool, verify passes; signing key caller-supplied, never committed/recorded) + AVB-footered boot copy — software half done. Still blocked: GPT vbmeta partition size unread (unknown), test-key trust decision, and any device flash (rung 17) |
| 16 | Bootloader unlock on the device | [ ] | not run; carrier variants may refuse; unlock wipes userdata |
| 17 | Flash `boot.img` to the inactive slot | [ ] | not run; `FLASHING.md` describes the sequence, no device |
| 18 | Kernel boots and prints on `ttyMSM0` | [ ] | not run |
| 19 | fajita bootloader honours the v2 `dtb` field | [ ] | unknown on hardware; postmarketOS appends the DTB instead (ADR-0029), so the fajita spec default is now `append_dtb = true` (field layout still available via `--no-append-dtb`, tested in `test_fajita_bootimg.py::AppendDtbTests`) — rung 19 stays open until a device answers it |
| 20 | initramfs reaches `nilinit` | [ ] | not run |
| 21 | Display panel lights via msm DPU/DSI | [ ] | not run; no `/dev/dri` panel has been driven (AGENTS.md §13) |
| 22 | Synaptics RMI4 touch events reach `inputd` | [ ] | not run; DTS uses `rmi4_f12` |
| 23 | Battery gauge read through `powerd` | [ ] | not run |
| 24 | Wi-Fi / Bluetooth / modem | [ ] | not run; firmware loading unproven |
| 25 | Suspend/resume, persistent `/data` | [ ] | not run |
| 26 | Recovery / EDL restore path exercised | [ ] | not run; EDL needs an authenticated firehose (do not promise it) |

Rungs 1–12 are software claims: the spec, packer, real kernel/DTB build, arm64
initramfs and the assembled (parts-only) image. Rung 14 has a staging
assembler + synthetic tests; its firmware/UFS halves stay open with
rungs 13/25. Nothing above rung 12 has run on a phone, and
`docs/adr/0029-fajita-boot-image.md` lists what is still missing.

## 4b. Bring-up ladder (Xiaomi POCO F1 / beryllium, ADR-0043)

Same legend. Beryllium shares fajita's generic pipeline; the differences are
the two panel variants and the appended-DTB layout.

| # | Rung | Done? | Evidence |
|---|---|---|---|
| B1 | Machine-checked beryllium spec (arm64, boot.img, partitions, sourced-or-unknown sizes) | [x] | `targets/poco-f1/target.toml`; `build-beryllium.sh --check` |
| B2 | Two panel DTB variants declared; builder refuses to guess (`--dtb-variant` mandatory) | [x] | `[[variants]] tianma/ebbg`; `test_poco_f1_pipeline.py::VariantRuleTests` |
| B3 | Kernel pinned with both variant DTS hashes (+ common dtsi) | [x] | `targets/poco-f1/kernel/source.lock` (sdm845-mainline `2fa43795…`) |
| B4 | Config fragment with both panel drivers; EBBG-touch gap recorded | [x] | `kernel/config.fragment` (`NT36672A=y`, `EBBG_FT8719=y`; no `focaltech,ft8719` touch symbol in pinned config) |
| B5 | Append-DTB boot image from synthetic inputs, verifying, manifest records variant | [x] | `test_poco_f1_pipeline.py::SuccessPathTests`; `test_fajita_bootimg.py::AppendDtbTests` |
| B6 | Firmware manifest (15 files) with hash recording tooling | [x] tooling / [ ] hashes | `firmware/manifest.toml` (`verified=false`); `build/record-firmware.py` (no reviewed set recorded yet) |
| B7 | Panel variant of the physical unit identified and recorded | [ ] | needs the unit; wiki method in `targets/poco-f1/FLASHING.md` |
| B8 | GPT partition sizes read from the device | [ ] | `build/collect-device-info.py` (output always unreviewed until a maintainer confirms) |
| B9 | Bootloader unlock (Xiaomi Mi Unlock wait, then `fastboot flashing unlock`) | [ ] | not run; erases userdata |
| B10 | Kernel built from the pinned tree for a chosen variant | [x] | `docs/evidence/poco-f1/kernel-build.md`: Image.gz (14,448,226 B) + tianma/ebbg DTBs built from the pinned tree; tianma touch (NOVATEK_NVT_TS) and both panel drivers in config, ebbg touch driver absent; tianma boot.img + chained vbmeta assembled and verified locally (`device_boot=not_run`) |
| B11 | Flash + serial boot to `nilinit` (`console=ttyMSM0,115200`) | [ ] | not run |
| B12 | Panel lights (correct variant), touch events to `inputd` | [ ] | not run; EBBG touch additionally blocked on a driver (B4) |
| B13 | Battery / Wi-Fi / modem / suspend | [ ] | not run |
| B14 | Stock restore path exercised (OTA re-flash; EDL is account-authorised on Xiaomi — do not promise it) | [ ] | not run |

## 5. What remains before the physical target can be claimed supported

At minimum, before "OnePlus 6T (SDM845) is supported" can be written anywhere:

1. Build a **fajita-specific** userspace rootfs: the arm64 initramfs now exists,
   but it has no UFS/`/data` layout, device services or firmware, so the image is
   parts-only. Rungs 14–15.
2. Obtain the firmware package and record real checksums for every blob in
   `targets/oneplus-fajita/firmware/manifest.toml` (`verified = false` today).
3. Fill the missing partition sizes from the device GPT
   (`fastboot getvar partition-size:<name>`) instead of the Android build-time
   bounds currently used for `boot`/`dtbo`/`system`/`vendor`.
4. Flash the image to the inactive slot and capture a boot log. Determine
   whether the bootloader honours the v2 `dtb` field or needs the appended-DTB
   fallback.
5. Display: DRM/KMS bring-up on the actual panel, not a stub
   (`docs/drm-kms-compositor.md` describes intent, not a verified driver).
6. Input: the Synaptics RMI4 touch controller enumerated and delivering events
   to `inputd` from real hardware.
7. Power: a real battery gauge (`/sys/class/power_supply/*`) and a
   suspend/resume path that actually writes `/sys/power/state`.
8. Storage: persistent `/data` verified across a real reboot.
9. Networking: Wi-Fi/cellular, not just a virtio link.
10. Every physical row in the matrix above executed on the device and marked
    VALIDATED with recorded evidence (boot log, kernel version, dmesg excerpt).

Until then, physical phone targets remain **candidate / planned, not validated**, and
QEMU is the validated automated reference target in CI.
