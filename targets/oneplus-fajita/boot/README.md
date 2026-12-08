# fajita boot artifacts — what each image is

> **One device, one image.** Everything here is for the **OnePlus 6T only**
> (`fajita`, Qualcomm SDM845). The DTB, partition table, bootloader and firmware
> differ from the OnePlus 6 (`enchilada`), carrier variants, and every other
> phone. Flashing this image to a different device will not boot it; it may
> brick it.

This directory documents the artifacts of `build/fajita/build-fajita.sh`
(spec: `targets/oneplus-fajita/target.toml`). It does **not** contain images.
No image in this repository has been flashed or booted on a phone.

## Artifacts

| File (in `out/oneplus-fajita/`) | What it is | Written to | Produced here? |
|---|---|---|---|
| `boot.img` | Android boot header **v2**, 4096-byte pages, containing `Image.gz`, the initramfs, and `sdm845-oneplus-fajita.dtb` in the v2 `dtb` field | `boot_a` (or `boot_b` for the inactive slot) | **Yes**, and only when every required input exists |
| `Image.gz` | Compressed arm64 kernel (`make ARCH=arm64 Image.gz`) | inside `boot.img` | Yes, from the pinned kernel tree |
| `initramfs.cpio.gz` | SVR4 newc cpio, gzip, packaged from a supplied fajita rootfs (reuses `build/mkinitramfs.py`) | inside `boot.img` | Yes, from `--rootfs`; no rootfs is fabricated |
| `sdm845-oneplus-fajita.dtb` | Device tree blob built from `arch/arm64/boot/dts/qcom/sdm845-oneplus-fajita.dts` | inside `boot.img` | Yes, from the pinned kernel tree |
| `dtbo.img` | Android device-tree overlay image | `dtbo_a` / `dtbo_b` | **No.** This pipeline does not produce one. Do not flash a random/stock DTBO expecting it to help a mainline boot. |
| `vbmeta.img` | Android verified-boot metadata | `vbmeta_a` / `vbmeta_b` | **No.** AVB signing is not implemented; this is not a verified-boot path. |
| `system.img`, `vendor.img`, `userdata.img` | Root/vendor/data images | `system_a/b`, `vendor_a/b`, `userdata` | **No.** A fajita userspace image does not exist yet. |

`boot.img` is the *only* flashable artifact this pipeline produces. A complete
phone boot also needs a userspace rootfs (and later a vendor/firmware partition
story); the pipeline takes the rootfs as an input rather than pretending to
build one.

Firmware (`firmware/manifest.toml`) is a required build input: the pipeline
refuses to run if a listed file is missing, and records each file's SHA-256 in
`build_manifest.json`. It does **not** inject firmware into the initramfs; the
supplied rootfs must contain the files at their manifest paths for runtime
loading. `verified = false` stays in the static manifest because no checksum has
been pinned; the build manifest records what it actually hashed.

## Boot header facts

- Header version **2** (the repacked AOSP layout with `dtb_size`/`dtb_addr`).
- Page size **4096** (`deviceinfo_flash_pagesize` for `oneplus-fajita`).
- Load addresses from postmarketOS `device-oneplus-fajita/deviceinfo`:
  base `0x00000000`, kernel `0x00008000`, ramdisk `0x01000000`,
  second `0x00f00000`, tags `0x00000100`.
- DTB address `0x01f00000` is the AOSP `mkbootimg` default, **not** a value from
  the deviceinfo. It is labelled unverified in the target spec.
- Command line: `console=ttyMSM0,115200`, copied verbatim from
  `deviceinfo_kernel_cmdline`.
- SHA-1 `id` is computed over kernel/ramdisk/second/recovery_dtbo/dtb with their
  size fields, exactly as AOSP `mkbootimg.py` does.

The fajita bootloader has **not** been tested with the v2 `dtb` field. The
postmarketOS deviceinfo appends the DTB to the kernel instead
(`deviceinfo_append_dtb="true"`). If the bootloader ignores `dtb_addr`, the
next experiment is to append the DTB to `Image.gz` and repack; that is recorded
in `docs/adr/0029-fajita-boot-image.md`, not silently assumed to work.
