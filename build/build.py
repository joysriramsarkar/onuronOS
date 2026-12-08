#!/usr/bin/env python3
"""build/build.py — canonical OnuronOS image assembler (initramfs targets).

Target resolution, the shipped-binary spec and the build manifest live here;
``build/build.sh`` is a thin bash entry point so there is exactly one
implementation. The binary lists themselves are imported from
``build/mkinitramfs.py`` (``SHIPPED_BINS``/``OPTIONAL_BINS``), which is the
packager CI invokes directly, so both paths package the same set. A target whose
``image_format`` is not ``initramfs`` is refused instead of being assembled into
a mislabelled artifact.

The manifest this build writes records what happened: which binaries were
actually installed (with paths and hashes), which optional binaries are missing,
and ``not_run`` for QEMU boot, AVB signing and hardware validation.
"""

import argparse
import os
import platform
import shutil
import subprocess
import sys
from datetime import datetime, timezone

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

import build_manifest
import target_registry

TOP = os.path.dirname(HERE)


def _fail(message):
    print(f"[FAIL] {message}", file=sys.stderr)
    return 1


def _build_userspace(triple):
    """Build the workspace and return (release_dir, source_label)."""
    cargo = shutil.which("cargo")
    if not cargo:
        raise RuntimeError(
            "'cargo' not found in PATH. Rust is required to build OnuronOS "
            "(install from https://rustup.rs)."
        )

    target_dir = os.path.join(TOP, "target", triple, "release")
    print(f"==> Compiling workspace for {triple} ...")
    result = subprocess.run(
        [cargo, "build", "--release", "--workspace", "--target", triple], cwd=TOP
    )
    if result.returncode == 0:
        return target_dir, "musl"

    # The historical x86_64 path tolerated a missing musl std by using the host
    # build. Only keep that when the host really is x86_64; the ELF check in
    # build_manifest rejects a silent wrong-architecture fallback.
    host = platform.machine().lower()
    if triple == "x86_64-unknown-linux-musl" and host in ("x86_64", "amd64"):
        print("[WARN] x86_64-musl target unavailable; using the host release output.")
        subprocess.run([cargo, "build", "--release", "--workspace"], cwd=TOP, check=True)
        return os.path.join(TOP, "target", "release"), "host-fallback"

    raise RuntimeError(f"cargo build failed for {triple} (exit {result.returncode})")


def _git_revision():
    try:
        return subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=TOP, text=True, stderr=subprocess.DEVNULL
        ).strip()
    except Exception:
        return "unknown"


def run(raw_target):
    try:
        canonical = target_registry.resolve_target(raw_target)
        info = build_manifest.require_initramfs_target(canonical)
        required, optional = build_manifest.load_binary_spec(canonical)
    except (ValueError, FileNotFoundError) as exc:
        return _fail(str(exc))

    architecture = info.get("architecture", "")
    triple = info.get("target_triple", "")
    out_dir = target_registry.get_target_output_dir(canonical)
    rootfs = os.path.join(out_dir, "rootfs")

    print("=========================================================")
    print(f"       Building OnuronOS for {canonical} ({architecture})")
    print("=========================================================")

    if os.path.exists(out_dir):
        shutil.rmtree(out_dir)

    try:
        cargo_dir, source_label = _build_userspace(triple)
    except (RuntimeError, subprocess.CalledProcessError) as exc:
        return _fail(str(exc))

    # Fail before downloading a kernel or packaging an incomplete image.
    try:
        build_manifest.verify_required(cargo_dir, required, architecture)
    except build_manifest.MissingRequiredBinaries as exc:
        return _fail(str(exc))

    print("==> Packaging the canonical rootfs and initramfs ...")
    mkinitramfs = os.path.join(HERE, "mkinitramfs.py")
    result = subprocess.run([sys.executable, mkinitramfs, "--target", canonical], cwd=TOP)
    if result.returncode != 0:
        return _fail(f"mkinitramfs.py failed with exit {result.returncode}")

    # mkinitramfs now fails on a missing SHIPPED_BINS entry itself; installing
    # from the same imported spec keeps the optional set and the per-binary
    # records (path, sha256, ELF machine) in build_manifest.json consistent.
    print("==> Installing required and optional binaries into the packaged rootfs ...")
    try:
        records = build_manifest.install_binaries(
            cargo_dir, os.path.join(rootfs, "usr", "bin"), required, optional, architecture
        )
    except build_manifest.MissingRequiredBinaries as exc:
        return _fail(str(exc))

    summary = build_manifest.summarize(records)
    print(
        f"[OK] required binaries installed: {summary['required_installed']}/{summary['required_total']}"
    )
    if summary["optional_installed"] or summary["optional_total"]:
        print(
            f"[OK] optional binaries installed: {summary['optional_installed']}/{summary['optional_total']}"
            + (
                f" (missing: {', '.join(summary['optional_missing'])})"
                if summary["optional_missing"]
                else ""
            )
        )

    print("==> Repackaging the initramfs from the final rootfs ...")
    try:
        build_manifest.repack_initramfs(out_dir, rootfs, architecture, records, source_label)
    except (RuntimeError, ValueError) as exc:
        return _fail(str(exc))

    payload = build_manifest.build_manifest_payload(
        target=canonical,
        raw_target=raw_target,
        architecture=architecture,
        target_triple=triple,
        image_format=info.get("image_format", ""),
        git_revision=_git_revision(),
        cargo_output=os.path.relpath(cargo_dir, TOP).replace(os.sep, "/"),
        binary_records=records,
        out_dir=out_dir,
        built_at=datetime.now(timezone.utc).isoformat(),
    )
    manifest_path = build_manifest.write_build_manifest(
        os.path.join(out_dir, "build_manifest.json"), payload
    )
    build_manifest.write_checksums(out_dir)

    print("=========================================================")
    print(f"   OnuronOS image assembled: {out_dir}")
    print(f"   Target: {canonical} ({architecture})")
    print(f"   Binaries: {summary['required_installed']} required, "
          f"{summary['optional_installed']} optional")
    print("   Not run: QEMU boot, AVB signing, hardware validation (see manifest)")
    print(f"   Manifest: {manifest_path}")
    print("=========================================================")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "target",
        nargs="?",
        default="qemu-x86_64",
        help="canonical target or alias (default: qemu-x86_64)",
    )
    args = parser.parse_args(argv)
    return run(args.target)


if __name__ == "__main__":
    sys.exit(main())
