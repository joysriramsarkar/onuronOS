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

## Partitions-mode assembly (2026-12-11, second attempt)

Firmware moved out of the ramdisk: staging `--firmware-mode
partitions` (default) copies no payload files; it stages empty
placeholder dirs `lib/firmware/{qcom,qca,postmarketos}` and records
the expected runtime links in the staging manifest. (Symlinks
cannot be staged: `build/mkinitramfs.py` deliberately rejects
symlinks in an initramfs rootfs.) nilinit now mounts the active
slot's `vendor` partition read-only at `/mnt/vendor`
(`mount_firmware_partitions`, slot from
`androidboot.slot_suffix=`, best-effort with honest logs) and
creates `/lib/firmware/<top>` → `/mnt/vendor/firmware/<top>` links
for tops the mounted vendor actually provides.

Assembly with the real kernel/DTB + partitions-mode staging:

```
boot.img : out/oneplus-fajita/boot.img (64802816 bytes)
sha256   : 3910fd28b25b09d2dbfaaf7cdac29152e56d53833cf49513cea0a48b72eb2099
verification: boot_image_parse=passed, device_boot=not_run
[OK] header v2, page 4096, kernel 13910273, ramdisk 50766092, dtb 111249
[OK] id matches the payload
```

64,802,816 B < boot_a bound 67,108,864 B. This image is still NOT
flashable by our own gates: no vbmeta (rung 15), DTB field layout
unverified on hardware (rung 19), firmware partition contents
unverified (the vendor-partition firmware layout on a real fajita
is the open device question), `flashing_allowed = false`.

## vbmeta + append-DTB assembly (2026-12-11)

Pipeline gained `--vbmeta` (official AOSP `avbtool`, not vendored;
located via `--avbtool`/`$AVBTOOL`/`PATH`/`~/toolchain/avb/`):
hash-footer on a boot copy + chained vbmeta.img
(`SHA256_RSA2048`, rollback slot 2), verified end-to-end with
`avbtool verify_image --follow_chain_partitions` inside the build
(fail-closed: any avbtool error removes boot.img and fails).
Signing key is caller-supplied and never recorded beyond its
public-key digest — the locally used key is a throwaway test key
outside the repo; a real trust decision is rung 15's remaining half.

Spec default flipped to `append_dtb = true` (postmarketOS appends
the DTB for fajita; ADR-0029). Final assembly:

```
boot.img : out/oneplus-fajita/boot.img (64798720 bytes, append-dtb layout)
sha256   : a5f27339913f64908fdd86ee262ca26a7dc4c6f36977fca3e40032c8fd824a10
vbmeta.img: 1728 bytes, chained boot descriptor, verify passed
verification: boot_image_parse=passed, device_boot=not_run
```

Still NOT flashable by our gates: vbmeta partition size is
`unknown` (GPT unread), no vbmeta is flashed, `flashing_allowed`
stays `false`.

## Still open for rung 14 to close

- Reviewed firmware set (`verified` flip after source review —
  hashes are pinned, rung 13 half-done) and its runtime partition
  layout proven on a device.
- On-device proof that nilinit mounts UFS `userdata` at `/data`
  and services start from it (rung 20/25).
