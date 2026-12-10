# beryllium boot artifacts — what each image is

> **One model, two panels.** Everything here is for the **Xiaomi POCO F1
> only** (`beryllium`, Qualcomm SDM845), and each `boot.img` only for the
> panel variant it was built with (`tianma` or `ebbg`). Flashing a `tianma`
> image to an `ebbg` unit (or the reverse) gives a wrong DTB and a blank
> panel.

This directory documents the artifacts of
`build/fajita/build-beryllium.sh` (spec: `targets/poco-f1/target.toml`). It
does **not** contain images. No image in this repository has been flashed or
booted on a phone.

## Artifacts

| File (in `out/poco-f1/`) | What it is | Written to | Produced here? |
|---|---|---|---|
| `boot.img` | Android boot header **v2**, 4096-byte pages, containing `Image.gz` **with the variant DTB appended**, and the initramfs (`dtb_size = 0`) | `boot_a` (or `boot_b`) | **Yes**, only when every required input exists and `--dtb-variant` names the panel |
| `Image.gz` | Compressed arm64 kernel | inside `boot.img`, DTB appended at build time | Yes, from the pinned kernel tree |
| `initramfs.cpio.gz` | SVR4 newc cpio, gzip, packaged from a supplied rootfs | inside `boot.img` | Yes, from `--rootfs`; no rootfs is fabricated |
| `sdm845-xiaomi-beryllium-{tianma,ebbg}.dtb` | DTB built from the pinned DTS variant (+ common dtsi) | appended inside `boot.img` | Yes, from the pinned kernel tree |
| `dtbo.img`, `vbmeta.img`, `system.img`, `vendor.img`, `userdata.img` | Android stock images | respective partitions | **No.** (vbmeta: ADR-0039 — deliberately not produced.) |

`boot.img` is the *only* flashable artifact this pipeline produces.

Firmware (`firmware/manifest.toml`, 15 files from
`firmware-xiaomi-beryllium`) is a required build input: the pipeline refuses
to run if a listed file is missing, verifies any recorded `sha256`, and
records each file's SHA-256 in `build_manifest.json` (`verified = false`
until a maintainer reviews the source and records hashes with
`build/record-firmware.py`). Firmware is validated and hashed, not injected
into the initramfs; the supplied rootfs must contain the files at runtime.

## Boot header facts

- Header version **2**, page size **4096** (postmarketOS
  `device-xiaomi-beryllium/deviceinfo`).
- Load addresses from the same deviceinfo: base `0x00000000`, kernel
  `0x00008000`, ramdisk `0x01000000`, second `0x00f00000`, tags `0x00000100`.
- **Append-DTB layout:** `deviceinfo_append_dtb="true"` — the variant DTB is
  concatenated onto `Image.gz` and the v2 `dtb` field is empty. `dtb_offset`
  in the spec is therefore unused and stays at the AOSP default, labelled
  unverified.
- Command line: `console=ttyMSM0,115200`, verbatim from
  `deviceinfo_kernel_cmdline`.
- SHA-1 `id` is computed over kernel (incl. appended DTB)/ramdisk/second/
  recovery_dtbo/(empty dtb) with their size fields, as AOSP does.

## Panel variants (why `--dtb-variant` is mandatory)

| Variant | Panel compatible | Touch compatible | Touch driver in pinned 6.11 config |
|---|---|---|---|
| `tianma` | `tianma,fhd-video`, `novatek,nt36672a` | `novatek,nvt-ts` | `CONFIG_TOUCHSCREEN_NOVATEK_NVT_TS` =y in fragment |
| `ebbg` | `ebbg,ft8719` | `focaltech,ft8719` | **none** — no dedicated symbol in the postmarketOS 6.11 config; open gap |

Identify the variant of the physical unit before building (postmarketOS wiki
for POCO F1); the build manifest records the variant it packed.
