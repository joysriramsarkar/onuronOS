# OnePlus 6T (`fajita`) — kernel build evidence

> This file records a **software build**, not a device boot. No OnePlus 6T was
> present, unlocked, flashed or booted. Every value below was produced on the
> build host and can be re-derived from the pinned source.

## 1. Source

| Field | Value |
|---|---|
| Repository | `https://gitlab.com/sdm845-mainline/linux` |
| Tag | `sdm845-6.11` |
| Commit | `2fa43795f607c67020ac78662e12ecb89a9d737c` |
| Fetched as | `…/-/archive/2fa43795…/linux-2fa43795….tar.gz` (233 MB) |
| Why this tree | it is what `linux-postmarketos-qcom-sdm845` 6.11.0 builds (`targets/oneplus-fajita/kernel/source.lock`) |

The pin was checked before building:

```
$ sha256sum arch/arm64/boot/dts/qcom/sdm845-oneplus-fajita.dts
9fead969be4a744f1a4eaee59b7afc8a752ad72506e6e298d240e96dfedab096
```

That equals `dts_content_sha256` in `source.lock`, so the DTB was built from the
DTS the lock names.

## 2. Toolchain

| Tool | Version |
|---|---|
| `clang` | Debian clang 19.1.7 (3+b1) |
| `ld.lld` | Debian LLD 19.1.7 |
| `llvm-ar`/`nm`/`objcopy`/`objdump`/`strip` | rustup `llvm-tools` for Rust 1.98.0 |

`LLVM=1` was used (`make ARCH=arm64 LLVM=1 O=…`). `llvm-readelf` was shimmed to
`llvm-readobj --elf-output-style=GNU` because rustup does not ship that symlink.

## 3. Configuration

```
make -s ARCH=arm64 LLVM=1 O=out defconfig
ARCH=arm64 scripts/kconfig/merge_config.sh -m -O out out/.config \
  targets/oneplus-fajita/kernel/config.fragment
make -s ARCH=arm64 LLVM=1 O=out olddefconfig
make -j16 ARCH=arm64 LLVM=1 O=out Image.gz
make -j16 ARCH=arm64 LLVM=1 O=out qcom/sdm845-oneplus-fajita.dtb
```

Kernel release: `6.11.0`.

## 4. Artifacts

| Artifact | Size | SHA-256 |
|---|---|---|
| `Image.gz` | 13,910,273 B | `243183931e4bb96b08c7473e61953f35b641b5d4dc11b8cfb9e6b4e960611688` |
| `sdm845-oneplus-fajita.dtb` | 111,249 B | `e90732b32323f1564c7b58a4e22d5ad29d94293e579a6b733dbd30280fabf377` |
| arm64 initramfs (`build/mkinitramfs.py --target qemu-aarch64`) | 41,931,395 B | `2ccce2b544f0abed18cfb7cb58c6f3d0cfc4330a261943bfb6fa19f5883747f2` |

These are build outputs, not checked-in binaries. Re-running the commands above
on the same toolchain reproduces them.

## 5. Assembled boot image (parts-only)

```
python3 build/fajita/mkbootimg.py pack \
  --kernel Image.gz --ramdisk initramfs.cpio.gz --dtb sdm845-oneplus-fajita.dtb \
  --cmdline "console=ttyMSM0,115200" --name fajita --page-size 4096 \
  --header-version 2 --base 0x0 --kernel-offset 0x8000 --ramdisk-offset 0x1000000 \
  --second-offset 0xf00000 --tags-offset 0x100 --dtb-offset 0x1f00000 \
  -o boot-parts-only.img
```

```
boot-parts-only.img  55,967,744 B
sha256 cf863a30ed387501036f4f45e996c2fae90e8f8f6dd4450a685a86009dd2bce2
header v2, page 4096, id e781852a7702c5820f2f8430030c4d589d96c458
kernel 13,910,273  ramdisk 41,931,395  dtb 111,249
```

`mkbootimg.py verify` round-trips it: offsets, sizes, page alignment and the
SHA-1 `id` all match the payload.

The file is named **parts-only** on purpose. It contains no vendor firmware and
no fajita-specific rootfs, so it is not presented as a flashable system image.
The canonical pipeline (`build/fajita/build_fajita.py`) still refuses to write a
`boot.img` without `--firmware-dir` and a fajita rootfs, and
`flashing_allowed = false`.

## 6. What this proves, and what it does not

**Proven (software):**

- the pinned kernel tree and DTS are real and the DTS matches the lock;
- an arm64 6.11.0 kernel and the fajita DTB build with clang/LLD;
- the workspace cross-builds to aarch64-musl and packages into an arm64
  initramfs;
- the v2 packer assembles those real bytes into a verifiable boot image.

**Not proven:**

- that the image boots: no device was unlocked, flashed or started;
- that the bootloader honours the `dtb` field of header v2 (postmarketOS appends
  the DTB instead — see ADR-0029);
- display, touch, storage, battery, Wi-Fi, Bluetooth, modem, suspend;
- firmware loading: the 19 blobs are still `verified = false`;
- `vbmeta`/AVB: no `vbmeta.img` is produced and verity is not disabled;
- partition sizes: `boot`/`dtbo`/`system`/`vendor` use Android build-time bounds,
  not GPT reads.

`device_boot` remains **NOT RUN**.
