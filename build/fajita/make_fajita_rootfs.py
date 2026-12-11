#!/usr/bin/env python3
"""build/fajita/make_fajita_rootfs.py — assemble the fajita-specific rootfs.

Bring-up ladder rung 14 (docs/reference-board.md): the generic arm64
initramfs (mkinitramfs --target qemu-aarch64) is not a fajita rootfs.
This staging step copies that base tree and overlays what the device
needs:

  * firmware files from --firmware-dir at their manifest paths
    (hash-verified through build_fajita.resolve_firmware; absent
    firmware is recorded as absent — a parts-only staging, never a
    fabricated complete rootfs),
  * device mountpoints (/data, /mnt/vendor/op2, /persist),
  * optional kernel modules under /lib/modules/fajita-kernel (the
    pinned config builds UFS/DRM/ext4/f2fs in, so boot should not
    need them; recorded honestly either way).

The output directory is passed to build-fajita.sh as --rootfs. This
script does not claim the result boots (no device has run it); it
makes the rootfs input to rung 12's boot.img assembly reproducible
and inspectable. A sibling `<out>.manifest.json` records exactly
what was staged.

Usage:
  python3 build/fajita/make_fajita_rootfs.py \
      --base-rootfs out/qemu-aarch64/rootfs \
      --out out/oneplus-fajita/rootfs \
      [--firmware-dir DIR] [--modules-dir DIR]
"""
import argparse
import importlib.util
import json
import os
import shutil
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(os.path.dirname(HERE))

sys.path.insert(0, HERE)

DEVICE_DIRS = ["data", "mnt/vendor/op2", "persist"]


def _load_build_fajita():
    spec = importlib.util.spec_from_file_location(
        "build_fajita", os.path.join(HERE, "build_fajita.py")
    )
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def assemble_rootfs(base_rootfs, out_dir, firmware_dir=None, firmware_records=None,
                    modules_dir=None, firmware_mode="partitions", device="oneplus-fajita"):
    """Copy base -> out, overlay device dirs, place firmware/modules.

    `firmware_records` is the list returned by
    build_fajita.resolve_firmware (path/sha256 per file). Modes:

    * ``partitions`` (default): firmware files are NOT copied into
      the ramdisk (the full set does not fit boot_a — measured
      102,772,736 B image vs the 67,108,864 B bound). Instead each
      top directory under ``lib/firmware/`` becomes a symlink to
      ``/mnt/vendor/firmware/<top>``, where nilinit mounts the
      vendor partition at runtime. The per-file partition mapping
      inside the vendor image is device-side knowledge and stays
      unverified until hardware answers it.
    * ``ramdisk``: copy every file into the staging rootfs at its
      manifest path (fits only small vendor sets; kept for
      comparison and QEMU experiments).

    Returns the staging manifest dict."""
    if os.path.exists(out_dir) and os.listdir(out_dir):
        raise FileExistsError(f"output dir not empty: {out_dir} (refusing to overwrite)")
    os.makedirs(out_dir, exist_ok=True)
    shutil.copytree(base_rootfs, out_dir, symlinks=True, dirs_exist_ok=True)

    overlays = []
    for rel in DEVICE_DIRS:
        target = os.path.join(out_dir, rel)
        os.makedirs(target, exist_ok=True)
        overlays.append(rel)

    firmware_manifest = {"status": "absent", "mode": firmware_mode, "files": [], "links": []}
    firmware_manifest_links = []
    if firmware_records is not None:
        if not firmware_dir:
            raise ValueError("firmware_records given without firmware_dir")
        if firmware_mode == "ramdisk":
            for rec in firmware_records:
                src = os.path.join(firmware_dir, rec["path"])
                dst = os.path.join(out_dir, rec["path"])
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                shutil.copy2(src, dst)
        elif firmware_mode == "partitions":
            # No symlinks in the staging tree: mkinitramfs deliberately
            # rejects symlinks in an initramfs rootfs. nilinit creates
            # /lib/firmware/<top> -> /mnt/vendor/firmware/<top> links
            # at boot once the vendor partition is mounted (only for
            # tops actually present there). Stage empty placeholder
            # dirs so the layout is discoverable in the manifest.
            tops = sorted({rec["path"].split("/")[2] for rec in firmware_records
                           if rec["path"].startswith("lib/firmware/")})
            for top in tops:
                os.makedirs(os.path.join(out_dir, "lib", "firmware", top), exist_ok=True)
            firmware_manifest_links = tops
        else:
            raise ValueError(f"unknown firmware mode: {firmware_mode}")
        firmware_manifest = {
            "status": "present",
            "mode": firmware_mode,
            "files": firmware_records,
            "links": firmware_manifest_links,
        }

    modules_manifest = {"status": "absent"}
    if modules_dir:
        dst = os.path.join(out_dir, "lib", "modules", "fajita-kernel")
        shutil.copytree(modules_dir, dst, symlinks=True)
        count = sum(len(files) for _, _, files in os.walk(dst))
        modules_manifest = {"status": "present", "path": "lib/modules/fajita-kernel", "files": count}

    return {
        "device": device,
        "base_rootfs": os.path.abspath(base_rootfs),
        "overlays": overlays,
        "firmware": firmware_manifest,
        "modules": modules_manifest,
    }


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base-rootfs", required=True,
                        help="generic arm64 rootfs (out/qemu-aarch64/rootfs)")
    parser.add_argument("--out", required=True, help="staging rootfs directory to create")
    parser.add_argument("--firmware-dir", help="directory containing the manifest-listed firmware files")
    parser.add_argument("--firmware-mode", choices=["partitions", "ramdisk"], default="partitions",
                        help="partitions: symlink lib/firmware tops to /mnt/vendor/firmware (default; ramdisk injection does not fit boot_a)")
    parser.add_argument("--modules-dir", help="kernel modules tree (optional; config builds core in)")
    parser.add_argument("--spec", default=os.path.join(TOP, "targets", "oneplus-fajita", "target.toml"))
    args = parser.parse_args(argv)

    bf = _load_build_fajita()
    try:
        spec = bf.load_spec(args.spec)
        records = None
        if args.firmware_dir:
            resolved = bf.resolve_firmware(spec, args.firmware_dir)
            records = resolved["files"]
        manifest = assemble_rootfs(
            os.path.abspath(args.base_rootfs),
            os.path.abspath(args.out),
            firmware_dir=os.path.abspath(args.firmware_dir) if args.firmware_dir else None,
            firmware_records=records,
            modules_dir=os.path.abspath(args.modules_dir) if args.modules_dir else None,
            firmware_mode=args.firmware_mode,
            device=spec["device"].get("codename", "oneplus-fajita"),
        )
    except (bf.BuildError, FileExistsError, ValueError) as exc:
        print(f"FAIL: {exc}")
        return 1

    manifest_path = os.path.abspath(args.out) + ".manifest.json"
    with open(manifest_path, "w", encoding="utf-8") as fh:
        json.dump(manifest, fh, indent=2, sort_keys=True)
    print(f"[OK] fajita rootfs staged at {args.out}")
    print(f"     firmware: {manifest['firmware']['status']} "
          f"({len(manifest['firmware']['files'])} files), modules: {manifest['modules']['status']}")
    print(f"     manifest: {manifest_path}")
    print("     build with: build/fajita/build-fajita.sh --rootfs <out> ...")
    return 0


if __name__ == "__main__":
    sys.exit(main())
