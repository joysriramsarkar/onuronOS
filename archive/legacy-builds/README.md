# Archived legacy build scripts

Everything in this directory is **archived reference material**. It is not part
of the build, no workflow or documented flow calls it, and it is not a supported
OnuronOS path. Nothing here may be used as evidence of hardware support.

## `mkiso-fajita.py`

- **Status:** archived, unmaintained, unreferenced.
- **What it claimed to do:** build a OnePlus 6T (`fajita`) ISO plus fastboot
  images, including a DTB and an ARM64 UEFI/ISO layout.
- **Why it is archived:** it does **not** produce a bootable OnePlus 6T image.
  The device tree is a synthetic minimal FDT (no SDM845 buses, regulators,
  clocks, GPIO, panel, touch, PMIC, storage, modem, IOMMU or reserved memory) and
  the EFI/ISO layout is fabricated. No physical `fajita` unit has ever run the
  result, and ADR-0007 still calls the device a **candidate**, not a supported
  target.
- **Do not use it to claim hardware support.** It is not boot validation, not a
  device bring-up, and not a flashable release.

The canonical image path is:

```
build/build.sh  ->  build/build.py  ->  build/mkinitramfs.py
```

which assembles the QEMU initramfs targets and writes an honest
`build_manifest.json` (see `docs/packaging.md`). A target whose `image_format`
is not `initramfs` is refused rather than turned into a mislabelled artifact.

The script's earlier location is recorded in git history; use
`git log --follow archive/legacy-builds/mkiso-fajita.py` if you need it.
