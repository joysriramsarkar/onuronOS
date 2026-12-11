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

## Firmware-present staging + assembly attempt (2026-12-11)

- Firmware fetched from the manifest's pinned upstream commit
  (`firmware-oneplus-sdm845` @ `176ca713…`, gitlab archive tarball,
  57,944,020 B): all **19/19 manifest files present** (85.6 MB).
- Hashes pinned into `targets/oneplus-fajita/firmware/manifest.toml`
  via `build/record-firmware.py` (19 sha256 lines inserted;
  `verified` left `false` — flipping it is the human review step,
  rung 13 half-done). `--check` passes.
- Staging rerun with `--firmware-dir`: rootfs 156 MB,
  `firmware: present (19 files)` in the staging manifest.
- Full assembly attempted with the real prebuilt kernel/DTB
  (sha256 re-verified against kernel-build.md), the staged rootfs
  and the firmware dir:

  ```
  [FAIL] boot.img is 102772736 bytes, larger than boot_a
  (67108864 bytes from LineageOS BOARD_BOOTIMAGE_PARTITION_SIZE ...)
  ```

  The pipeline refused and wrote no `boot.img` (fail-closed, as
  designed). Conclusion: **firmware does not fit in the ramdisk**
  under the boot_a bound. The runtime home for these files must be
  the firmware partitions (`modem`/`dsp`/`bluetooth`/`vendor`
  roles in target.toml) mounted by nilinit and linked from
  `/lib/firmware` — that mounting/symlink contract is the next
  design step before any flashable image (rung 15) can exist.
  The 88,737,264 B `initramfs.cpio.gz` intermediate from the
  attempt remains in `out/oneplus-fajita/` (uncommitted).

## Still open for rung 14 to close

- Reviewed firmware set injected (rung 13: hashes recorded via
  `build/record-firmware.py` after source review; `verified` flip
  is a human step).
- On-device proof that nilinit mounts UFS `userdata` at `/data`
  and services start from it (rung 20/25).
