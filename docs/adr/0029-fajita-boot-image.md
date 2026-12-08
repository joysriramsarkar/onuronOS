# ADR-0029: fajita boot image — Android header v2, one device, no device boot yet

## Status

**Proposed.** The packer and the build pipeline are verified in software
(unit tests + `--check`). **No OnePlus 6T has been flashed or booted.** Nothing
in this ADR is hardware validation.

## Context

Before this decision the repository had no supported way to produce an
OnePlus 6T (`fajita`, SDM845) artifact:

- `build/build.py` deliberately refuses every target whose `image_format` is not
  `initramfs`, so `oneplus-fajita` produced no image at all;
- `build/mkbootimg.py` supports header v0–v4 and several device profiles, but it
  is a generic tool: it does not enforce v2, does not require a DTB, has no
  `--verify` mode, and its fajita profile used an un-sourced Android cmdline;
- `targets/oneplus-fajita/target.toml` named the device but had no partition
  map, no kernel pin, no config fragment and no firmware manifest;
- `docs/reference-board.md` called the device a candidate, which was correct,
  but there was no way to tell a real artifact from a placeholder.

At the same time the project needs a controlled hardware bring-up path
(AGENTS.md §7) with one reference device, and it must not fake a boot to get
one. The boot image is the first artifact that can be built and verified without
the phone, so it is the right place to start.

## Decision

### 1. One target, one image

`targets/oneplus-fajita/` is the only fajita builder. The image is for the
**OnePlus 6T (`fajita`) only**. It does not boot the OnePlus 6 (`enchilada`), a
carrier/regional variant with a different bootloader, or any other SDM845
phone: the DTB (`qcom/sdm845-oneplus-fajita.dtb`), the partition table and the
firmware are device-specific. Docs say this next to every flashing instruction.

### 2. Android boot header v2 only

`build/fajita/mkbootimg.py` emits **header v2** and rejects v0, v1, v3 and v4.
The layout and the `id` hash follow the AOSP UAPI:

- `system/tools/mkbootimg/include/bootimg/bootimg.h`,
  commit `d2bb0af5ba6d3198a3e99529c97eda1be0b5a093`:
  https://android.googlesource.com/platform/system/tools/mkbootimg/+/d2bb0af5ba6d3198a3e99529c97eda1be0b5a093/include/bootimg/bootimg.h
- `system/tools/mkbootimg/mkbootimg.py` at the same commit, for
  `update_sha()` / `write_header()`.

Fields are written at fixed offsets (kernel size `0x08`, ramdisk `0x10`,
second `0x18`, tags `0x20`, page size `0x24`, header version `0x28`, os version
`0x2C`, name `0x30`, cmdline `0x40`, id `0x240`, extra cmdline `0x260`,
recovery dtbo `0x660`/`0x664`, header size `0x66C`, dtb size `0x670`, dtb
address `0x674`). The v2 struct is 1660 bytes (`0x67C`), written into a
0x680-byte span, then page-aligned. The `id` is SHA-1 over each of
kernel/ramdisk/second/recovery_dtbo/dtb followed by its little-endian size,
zero-padded to 32 bytes. Output has no timestamps, so two runs on the same
inputs are byte-identical.

Page size is 4096. `--verify` parses a produced image back and rejects bad
magic, a non-v2 version, a non-4096 page size, misaligned component offsets,
zero kernel/ramdisk/DTB, a wrong `id`, truncation and trailing bytes.

### 3. Device values are sourced or explicitly unknown

- Kernel/ramdisk/second/tags load offsets, base, page size and the cmdline come
  from postmarketOS `device-oneplus-fajita/deviceinfo` at pmaports commit
  `817ed870e92a64963d926354fb74c75090811fcc`:
  https://gitlab.com/postmarketOS/pmaports/-/blob/817ed870e92a64963d926354fb74c75090811fcc/device/community/device-oneplus-fajita/deviceinfo
- The DTB name and path are from the pinned kernel tree; the Makefile contains
  `dtb-$(CONFIG_ARCH_QCOM) += sdm845-oneplus-fajita.dtb`.
- The DTB load address `0x01f00000` is the **AOSP mkbootimg default**
  (`--dtb_offset`), not a value named by the deviceinfo. It is labelled
  unverified in the spec.
- Partition sizes are Android `BOARD_*IMAGE_PARTITION_SIZE` values from the
  LineageOS sdm845-common tree (commit
  `2783dfbe9280d98666e6adb2d2b08c60accf6af3`). They are **build-time image-size
  bounds, not GPT reads**, and the spec says so. Sizes with no upstream source
  (`vbmeta_a/b`, `persist`, `userdata`, `modem_a/b`, `dsp_a/b`,
  `bluetooth_a/b`, `op2`, `misc`) are `"unknown"` with the
  `fastboot getvar partition-size:<name>` command that would resolve them.
  Packaging fails when `boot_a`/`boot_b` are unknown.
- The complete GPT is **not** enumerated; the listed partitions are the ones the
  boot path and the cited fstab/BoardConfig use. A full `fastboot getvar all` /
  GPT dump is a bring-up task.

### 4. A/B policy: build once, flash the inactive slot

The image is slot-neutral. `FLASHING.md` and `flash-fajita.sh` require an
explicit `--slot a|b`, verify `fastboot getvar current-slot`, and never bake a
slot suffix into the image. The intended sequence is: flash the **inactive**
slot, then `fastboot set_active <slot>`. Flashing the active slot is how you
lose the last working boot.

### 5. Kernel pin and config

The kernel is pinned in `targets/oneplus-fajita/kernel/source.lock` to the tree
the postmarketOS package builds: `https://gitlab.com/sdm845-mainline/linux`
tag `sdm845-6.11`, commit `2fa43795f607c67020ac78662e12ecb89a9d737c`. The
fragment `kernel/config.fragment` merges on
`arch/arm64/configs/defconfig`. Every symbol in the fragment exists in the
upstream sdm845 config package (cited in the file).

### 6. Firmware is declared, never invented

`firmware/manifest.toml` lists the files installed by
`firmware-oneplus-sdm845` (pmaports), each with its source package and
`verified = false`. The pipeline hashes whatever it is given and records the
digests, but it does not download firmware, and it does not turn an unverified
download into a trusted blob. Missing files fail the build with their full
paths.

### 7. What the pipeline does not produce

It produces `boot.img` only. It does **not** produce `dtbo.img`, `vbmeta.img`,
`system.img`, `vendor.img`, `userdata.img` or a rootfs. The userspace rootfs is
an input (`--rootfs`/`--initramfs`), because `build/build.py` refuses this
target and a fabricated initramfs would be a lie. AVB signing is not
implemented; the flashing doc uses `--disable-verity --disable-verification` on
a vbmeta image the user must supply, and warns that this is not verified boot.

## Rejected alternatives

- **Header v0/v1 with the DTB appended to the kernel** is what postmarketOS does
  (`deviceinfo_append_dtb="true"`, `BOARD_KERNEL_IMAGE_NAME := Image.gz-dtb` in
  the LineageOS tree). It is a plausible fallback if the fajita bootloader
  ignores the v2 `dtb` field, but it hides the DTB inside an opaque kernel blob,
  complicates verification and was not the requested format. The fallback is
  documented, not implemented.
- **Header v3/v4** requires a `vendor_boot` image and a bootloader that consumes
  it; there is no evidence fajita's ABL supports that path.
- **Reusing `build/mkbootimg.py`** would keep two code paths with different
  rules (it accepts v0–v4 and ignores a missing DTB). The fajita path needs the
  strict verifier; the generic tool stays for other layouts.
- **Emitting a zero-filled or placeholder `boot.img`** when inputs are missing
  is forbidden by AGENTS.md §13. The pipeline removes a stale `boot.img` at the
  start and writes the new one only after packing and verifying in memory.

## Consequences

- The repository can now build a byte-reproducible fajita boot image **if** a
  pinned kernel, a rootfs and the firmware files are supplied. None of those
  are present in this environment, so no image is checked in.
- `--check` is what CI runs: it validates the spec, the kernel lock, the config
  fragment, the firmware manifest and a packer round-trip without a toolchain,
  a kernel tree, network or device.
- The flash script is read-only by default. It prints the commands and requires
  `--confirm` **and** `--execute` **and** `flashing_allowed = true` before any
  write; the current spec keeps `flashing_allowed = false`.

## Validation (software only)

| What is proven | Evidence |
|---|---|
| v2 field offsets match the AOSP UAPI | `build/test_fajita_bootimg.py::FieldLayoutTests` |
| Round-trip, cmdline split, `id` hash | `test_fajita_bootimg.py::RoundTripTests` |
| One changed payload byte changes the `id`; corruption is detected | `test_fajita_bootimg.py::IdSensitivityTests` |
| Non-page-multiple inputs are page-aligned | `test_fajita_bootimg.py::AlignmentTests` |
| v0/v1/v3/v4 and wrong page size are rejected | `test_fajita_bootimg.py::RejectionTests` |
| Two runs are byte-identical | `test_fajita_bootimg.py::DeterminismTests` |
| Truncated and trailing-byte images are rejected | `test_fajita_bootimg.py::TruncationTests` |
| Fake kernel/rootfs/firmware produce a verified `boot.img` + manifest | `build/test_fajita_pipeline.py::SuccessPathTests` |
| Missing toolchain/firmware leave no `boot.img` | `test_fajita_pipeline.py::FailurePathTests`, `SuccessPathTests` |
| Unknown `boot_a` size blocks packaging | `test_fajita_pipeline.py::FailurePathTests` |
| Dry run never calls `fastboot flash` | `test_fajita_pipeline.py::FlashScriptTests` |
| Spec/packer self-check | `python3 build/fajita/build-fajita.sh --check` |

## Evidence still missing (do not claim a boot)

1. **A device boot.** No OnePlus 6T is available in this environment. The
   image has never been flashed or started.
2. **Does the fajita bootloader honour the v2 `dtb` field?** postmarketOS
   appends the DTB instead. If `dtb_addr` is ignored, the kernel gets no DTB and
   the next experiment is the appended-DTB fallback.
3. **Bootloader unlock and AVB.** `fastboot oem unlock` wipes userdata; some
   carrier/regional variants refuse it. Disabling verity/verification needs a
   vbmeta image this project does not build.
4. **Firmware loading.** No blob in `firmware/manifest.toml` has been loaded by
   a mainline kernel on this phone, and none has a recorded checksum yet
   (`verified = false`).
5. **Display/touch/power/network.** The msm DPU/DSI panel, Synaptics RMI4
   touch, PMIC gauge, modem and WLAN have not run on hardware. See the ladder in
   `docs/reference-board.md`.
6. **A userspace rootfs.** No fajita aarch64 rootfs exists; the pipeline takes
   one as an input.
7. **Partition sizes.** `boot_a/boot_b` and `dtbo_a/b` are Android build bounds,
   not GPT reads. The rest are `unknown` until read from the device.
8. **EDL/MSM recovery.** Requires an authenticated firehose; it is a documented
   caveat, not a promise.
