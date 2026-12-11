# OnePlus 6T (`fajita`) — rootfs staging evidence (ladder rung 14, partial)

> Software staging only. No device was present; nothing here boots.
> Firmware is recorded **absent** in the staging manifest — no
> placeholder firmware is fabricated, and `flashing_allowed` stays
> `false`.

## Tool

`build/fajita/make_fajita_rootfs.py` assembles the fajita rootfs
staging tree from the generic arm64 rootfs
(`build/mkinitramfs.py --target qemu-aarch64` output):

```sh
python3 build/fajita/make_fajita_rootfs.py \
    --base-rootfs out/qemu-aarch64/rootfs \
    --out out/oneplus-fajita/rootfs \
    [--firmware-dir DIR] [--modules-dir DIR]
```

- Copies the base tree (symlinks preserved), refuses a non-empty
  output dir.
- Overlays device mountpoints: `/data`, `/mnt/vendor/op2`, `/persist`
  (nilinit mounts `userdata` on `/data` itself via
  `/dev/disk/by-partlabel/userdata` and creates the hierarchy).
- With `--firmware-dir`: files are verified through
  `build_fajita.resolve_firmware` (sha256 against the manifest when
  recorded; missing/mismatched files fail the build) and copied to
  their manifest paths (`lib/firmware/qcom/sdm845/oneplus6/...`).
- With `--modules-dir`: copied to `/lib/modules/fajita-kernel`.
  The pinned config builds UFS/DRM/ext4/f2fs **in** (`=y`), so
  modules are not needed for the boot path; recorded when supplied.
- Writes `<out>.manifest.json` beside the staging tree recording
  exactly what is present/absent.

## Measured staging (2026-12-11)

```
$ python3 build/fajita/make_fajita_rootfs.py \
    --base-rootfs out/qemu-aarch64/rootfs \
    --out out/oneplus-fajita/rootfs
[OK] fajita rootfs staged at out/oneplus-fajita/rootfs
     firmware: absent (0 files), modules: absent
     manifest: .../out/oneplus-fajita/rootfs.manifest.json
```

Tests: `build/test_fajita_rootfs.py` (5 tests: parts-only staging,
firmware injection at manifest paths against the real fajita
manifest, missing-firmware failure, modules copy, non-empty output
refusal) — all pass.

## Still open for rung 14 to close

- Reviewed firmware set injected (rung 13: hashes recorded via
  `build/record-firmware.py` after source review; `verified` flip
  is a human step).
- On-device proof that nilinit mounts UFS `userdata` at `/data`
  and services start from it (rung 20/25).
