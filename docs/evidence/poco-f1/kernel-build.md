# POCO F1 (`beryllium`) — kernel + boot image build evidence

> Software builds only. No POCO F1 was present, unlocked, flashed or
> booted. Panel identification (tianma vs ebbg) on a real unit is
> still open; the assembled image below is for the **tianma** variant
> and must not be flashed to an ebbg unit.

## 1. Source

Same pinned tree as fajita (shared sdm845 mainline kernel):
`sdm845-mainline/linux` @ `2fa43795f607c67020ac78662e12ecb89a9d737c`
(`targets/poco-f1/kernel/source.lock`). Both variant DTS sha256 were
verified against the lock before building:

```
735bad95b635fcd3adc66221cf4ccb6f0585d09d7a4668884a70f06eacd1b8f4  sdm845-xiaomi-beryllium-tianma.dts
a374bbbba320e5ea2c4ef0f4029c68c843f46be1654db8c36aeccdbde7202634  sdm845-xiaomi-beryllium-ebbg.dts
```

Toolchain: Debian clang 19.1.7 + LLD (`LLVM=1`), rustup llvm-tools
for `llvm-objcopy` (a missing `llvm-objcopy` on PATH fails the vdso
step first — recorded because it cost a build cycle).

## 2. Configuration

```
make -s ARCH=arm64 LLVM=1 O=out-beryllium defconfig
ARCH=arm64 scripts/kconfig/merge_config.sh -m -O out-beryllium \
  out-beryllium/.config targets/poco-f1/kernel/config.fragment
make -s ARCH=arm64 LLVM=1 O=out-beryllium olddefconfig
make -j ARCH=arm64 LLVM=1 O=out-beryllium Image.gz \
  qcom/sdm845-xiaomi-beryllium-tianma.dtb \
  qcom/sdm845-xiaomi-beryllium-ebbg.dtb
```

Relevant symbols in the built `.config`:

| Symbol | Value |
|---|---|
| `CONFIG_TOUCHSCREEN_NOVATEK_NVT_TS` (tianma touch) | `y` |
| `CONFIG_DRM_PANEL_NOVATEK_NT36672A` (tianma panel) | `y` |
| `CONFIG_DRM_PANEL_EBBG_FT8719` (ebbg panel) | `y` |
| FocalTech FT8719 **touchscreen** driver | **absent** (only unrelated `MOUSE_PS2_FOCALTECH=y`) |

So a tianma unit has panel+touch drivers in-tree; an ebbg unit has
a panel driver but no touch driver in the pinned 6.11 config —
tianma is the only sane first target (matches ADR-0043 guidance).

## 3. Artifacts

| Artifact | Size | SHA-256 |
|---|---|---|
| `Image.gz` | 14,448,226 B | `c30673d4768203d67fd447b6a173b7c42e0295f0f1d522768bdb77bab091edfb` |
| tianma `.dtb` | 108,916 B | `21c0d481b51b8c9ae25411c8181985eb6b14c0a0a35836077b816f05c54a3812` |
| ebbg `.dtb` | 108,896 B | `6f6fdf69005c03bf5605868b14abac27b70dc7c4bd46575b4dc1489604caf882` |

## 4. Assembled boot image (tianma, append-DTB, partitions firmware)

Firmware: `firmware-xiaomi-beryllium` @ `5a797a18…` (15/15 manifest
files present); sha256 pinned into the manifest (verified=false
pending human review, same posture as fajita). Rootfs staged with
`make_fajita_rootfs.py --spec targets/poco-f1/target.toml`
(partitions mode). Assembly via `build-beryllium.sh --vbmeta`:

```
beryllium boot.img assembled (variant tianma, NOT flashed, NOT booted)
boot.img : out/poco-f1/boot.img (65331200 bytes)
sha256   : dde54860a2c5c34b16a0276cbbf3b70dcaa256c141ef9ffc32652e81c0c1e780
verification: boot_image_parse=passed, device_boot=not_run
[OK] header v2, page 4096, kernel 14557142, ramdisk 50766091, dtb 0
```

vbmeta chain verified in-build (`avbtool verify_image
--follow_chain_partitions` passed). Still NOT flashable by our
gates: GPT vbmeta size unread, panel variant of any real unit
unconfirmed, test signing key, `flashing_allowed = false`.

## 5. What this proves, and what it does not

Proves: the pinned kernel builds for beryllium with both panel
DTBs; tianma touch+panel drivers are in the built config, ebbg
touch is not; a tianma boot.img + chained vbmeta assemble and
verify locally. Does not prove: boot on any POCO F1, panel
identification of a real unit, firmware loading, display, touch.
