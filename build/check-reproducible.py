#!/usr/bin/env python3
"""F1 — Reproducible image gate.

Builds the artifacts that *can* be built deterministically twice from the same
inputs in-process and asserts the SHA-256 digests match:

  * the initramfs (gzip-compressed cpio) via ``mkinitramfs.serialize_initramfs``;
  * the data-partition disk image via ``mkdisk.build_synthetic_image``;
  * optionally (``--real-disk``) a real ``mke2fs`` ext4 image from a small
    fixture tree, via ``mkdisk.build_real_image``.

The initramfs check needs a rootfs directory (``--rootfs``, defaulting to the
generated ``out/x86_64-generic/rootfs``); it needs neither QEMU nor the network,
and ``--skip-initramfs`` drops that requirement entirely. The real-disk check
builds its own fixture tree, so it needs no cargo build and no ``out/`` tree; it
auto-skips when ``mke2fs``/``debugfs`` are missing, and reports "not
deterministic on this host" when ``mke2fs`` predates ``-E hash_seed``.

Still NOT covered here (documented in docs/reproducibility.md):
  * the Linux kernel download — pinned by per-target ``sha256`` (verify before
    claiming; the gate does not fetch it);
  * toolchain variation — Rust binaries are opaque bytes to the initramfs.

Usage:
    python build/check-reproducible.py [--rootfs DIR] [--skip-initramfs]
                                       [--skip-disk] [--disk-size-mb N]
                                       [--real-disk] [--real-disk-size-mb N]
"""
import argparse
import hashlib
import importlib.util
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
REAL_DISK_DEFAULT_MB = 16


def _load(name, filename):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, filename))
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


mkinitramfs = _load("mkinitramfs", "mkinitramfs.py")
mkdisk = _load("mkdisk", "mkdisk.py")


def sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def check_initramfs(root_dir):
    """Return (ok, first_hash, second_hash) for two in-memory builds."""
    return mkinitramfs.check_reproducible(root_dir)


def check_synthetic_disk(size_mb):
    """Return (ok, first_hash, second_hash) for two synthetic disk images."""
    with tempfile.TemporaryDirectory() as tmp:
        first = os.path.join(tmp, "first.img")
        second = os.path.join(tmp, "second.img")
        mkdisk.build_synthetic_image(first, size_mb=size_mb)
        mkdisk.build_synthetic_image(second, size_mb=size_mb)
        first_hash = sha256_file(first)
        second_hash = sha256_file(second)
    return (first_hash == second_hash, first_hash, second_hash)


def make_real_disk_fixture(root):
    """Create the small tree used for the real-ext4 determinism check.

    Deliberately covers nested directories, mixed file modes, an empty file and
    a symlink, because those are the inputs whose order/ownership used to leak
    into the image.
    """
    layout = {
        "config/oobe_done": b"true\n",
        "config/device.toml": b'name = "Onuron Reproducible Fixture"\n',
        "contacts/contacts.json": b'[{"name":"Ada Lovelace"}]\n',
        "deep/a/b/c.txt": b"nested\n",
        "empty": b"",
        "run/script.sh": b"#!/bin/sh\necho hi\n",
    }
    os.makedirs(root, exist_ok=True)
    for rel, content in layout.items():
        path = os.path.join(root, rel.replace("/", os.sep))
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "wb") as f:
            f.write(content)
    os.chmod(os.path.join(root, "run", "script.sh"), 0o755)
    os.symlink("config/oobe_done", os.path.join(root, "link"))
    return root


def mke2fs_version(mkfs):
    """Return the first line of ``mke2fs -V`` (best effort)."""
    try:
        proc = subprocess.run([mkfs, "-V"], stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT, text=True)
    except OSError:
        return "unknown version"
    lines = [line.strip() for line in proc.stdout.splitlines() if line.strip()]
    return lines[0] if lines else "unknown version"


def check_real_disk(size_mb):
    """Return a dict describing the real-ext4 determinism check.

    ``status`` is one of ``ok``, ``fail``, ``skip`` (no e2fsprogs) or
    ``unsupported`` (mke2fs lacks ``-E hash_seed``: not deterministic here).
    """
    mkfs = mkdisk.mke2fs_path()
    debugfs = mkdisk.debugfs_path()
    result = {"status": "skip", "mke2fs": mkfs, "debugfs": debugfs,
              "version": mke2fs_version(mkfs) if mkfs else None}
    if not mkfs or not debugfs:
        return result
    if not mkdisk.hash_seed_supported(mkfs):
        result["status"] = "unsupported"
        return result
    with tempfile.TemporaryDirectory(prefix="onuron-real-disk-fixture-") as tmp:
        fixture = make_real_disk_fixture(os.path.join(tmp, "populate"))
        ok, first, second = mkdisk.check_real_image_reproducible(
            fixture, size_mb=size_mb)
    result.update({"status": "ok" if ok else "fail",
                   "first": first, "second": second})
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rootfs", default=None,
                        help="rootfs tree to package (default: out/qemu-x86_64/rootfs)")
    parser.add_argument("--skip-initramfs", action="store_true",
                        help="do not check the initramfs (no rootfs required)")
    parser.add_argument("--skip-disk", action="store_true",
                        help="do not check the synthetic disk image")
    parser.add_argument("--disk-size-mb", type=int, default=mkdisk.DISK_SIZE_MB,
                        help="size of the synthetic disk image used for the check")
    parser.add_argument("--real-disk", action="store_true",
                        help="also check a real mke2fs ext4 image from a fixture tree")
    parser.add_argument("--real-disk-size-mb", type=int, default=REAL_DISK_DEFAULT_MB,
                        help="size of the real ext4 image used for the check")
    args = parser.parse_args(argv)

    failures = []

    if not args.skip_initramfs:
        root_dir = args.rootfs or mkinitramfs.ROOTFS
        if not os.path.isdir(root_dir):
            print(f"[FAIL] rootfs directory not found: {root_dir}", file=sys.stderr)
            print("       Build it first (python build/mkinitramfs.py) or pass --rootfs "
                  "or --skip-initramfs.", file=sys.stderr)
            return 1

        print(f"==> Checking initramfs reproducibility from {root_dir}")
        ok, first, second = check_initramfs(root_dir)
        print(f"    build #1 sha256: {first}")
        print(f"    build #2 sha256: {second}")
        if ok:
            print("[OK] initramfs is byte-for-byte reproducible")
        else:
            print("[FAIL] initramfs differs between builds", file=sys.stderr)
            failures.append("initramfs")

    if not args.skip_disk:
        print(f"==> Checking synthetic disk image reproducibility ({args.disk_size_mb} MB)")
        ok, first, second = check_synthetic_disk(args.disk_size_mb)
        print(f"    build #1 sha256: {first}")
        print(f"    build #2 sha256: {second}")
        if ok:
            print("[OK] synthetic nilos.img is byte-for-byte reproducible")
        else:
            print("[FAIL] synthetic disk image differs between builds", file=sys.stderr)
            failures.append("disk image")

    if args.real_disk:
        print(f"==> Checking real ext4 disk image reproducibility ({args.real_disk_size_mb} MB)")
        result = check_real_disk(args.real_disk_size_mb)
        if result["status"] == "skip":
            print("[SKIP] real ext4 disk image: mke2fs/debugfs not available on this host")
            print(f"[SKIP]   mke2fs:  {result['mke2fs'] or 'not found'}")
            print(f"[SKIP]   debugfs: {result['debugfs'] or 'not found'}")
            print("[SKIP] Install e2fsprogs (mke2fs + debugfs) to check the real image.")
        elif result["status"] == "unsupported":
            print(f"[SKIP] real ext4 disk image is NOT deterministic on this host: "
                  f"{result['version']} does not accept -E hash_seed.")
            print("[SKIP] No reproducibility claim is made for this host; "
                  "upgrade e2fsprogs (>= 1.43) to run the check.")
        else:
            print(f"    mke2fs: {result['version']}")
            print(f"    build #1 sha256: {result['first']}")
            print(f"    build #2 sha256: {result['second']}")
            if result["status"] == "ok":
                print("[OK] real ext4 nilos.img is byte-for-byte reproducible")
            else:
                print("[FAIL] real ext4 disk image differs between builds",
                      file=sys.stderr)
                failures.append("real disk image")

    if failures:
        print(f"[FAIL] not reproducible: {', '.join(failures)}", file=sys.stderr)
        return 1
    print("[OK] All checked artifacts are reproducible.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
