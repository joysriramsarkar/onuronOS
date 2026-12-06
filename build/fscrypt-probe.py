#!/usr/bin/env python3
"""build/fscrypt-probe.py — QEMU gate for fscrypt v2 + nilkeyd unlock/lock.

Builds `nilkeyd` for x86_64 musl, packs it with `build/fscrypt-probe.c` as PID 1
in an initramfs, boots the pinned Alpine kernel with a real ext4
`-O encrypt` virtio disk, and drives the real CLI:

  init -> fscrypt -> write -> unmount/remount -> wrong PIN refused ->
  correct PIN unlocks -> lock while a file is open (reported resident) ->
  lock (key evicted, read denied) -> lock again (idempotent) ->
  correct PIN unlocks again

Outcomes:
  * PROBE: READY -> exit 0
  * PROBE: SKIP  -> exit 77 (kernel or filesystem lacks fscrypt), unless
                    --require-ready is passed
  * anything else -> exit 1

This is the verification behind ADR-0019 / ADR-0023 (C4). It is not part of the
product image and does not claim a physical-device or TEE-backed key.
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(HERE)
sys.path.insert(0, HERE)

try:
    import mkinitramfs
except ImportError as exc:  # pragma: no cover - broken checkout
    print(f"[ERROR] cannot import build/mkinitramfs.py: {exc}", file=sys.stderr)
    sys.exit(1)

PROBE_SOURCE = os.path.join(HERE, "fscrypt-probe.c")
MUSL_TARGET = "x86_64-unknown-linux-musl"
OUT_DIR = os.path.join(TOP, "out", "qemu-x86_64")


def find_compiler():
    for name in ("musl-gcc", "gcc"):
        path = shutil.which(name)
        if path:
            return path
    raise RuntimeError("no static C compiler found (install musl-tools)")


def build_probe(work_dir):
    init_path = os.path.join(work_dir, "init")
    compiler = find_compiler()
    cmd = [compiler, "-static", "-O2", "-Wall", "-Wextra", "-o", init_path, PROBE_SOURCE]
    print(f"[fscrypt-probe] compiling {PROBE_SOURCE} with {os.path.basename(compiler)}")
    result = subprocess.run(cmd, capture_output=True, text=True)
    if result.returncode != 0:
        raise RuntimeError(f"probe compilation failed:\n{result.stdout}{result.stderr}")
    if result.stderr.strip():
        print(result.stderr.strip(), file=sys.stderr)
    return init_path


def build_nilkeyd(explicit):
    if explicit:
        path = os.path.abspath(explicit)
        if not os.path.isfile(path):
            raise RuntimeError(f"--nilkeyd does not exist: {path}")
        return path

    cargo = shutil.which("cargo")
    if not cargo:
        raise RuntimeError("cargo not found; run from the dev shell or pass --nilkeyd")
    print(f"[fscrypt-probe] building nilkeyd for {MUSL_TARGET}")
    result = subprocess.run(
        [cargo, "build", "-p", "nilkeyd", "--release", "--target", MUSL_TARGET],
        cwd=TOP,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        raise RuntimeError(
            "nilkeyd musl build failed; is the target installed?\n"
            f"{result.stdout}{result.stderr}"
        )
    path = os.path.join(TOP, "target", MUSL_TARGET, "release", "nilkeyd")
    if not os.path.isfile(path):
        raise RuntimeError(f"cargo did not produce {path}")

    ldd = subprocess.run(["ldd", path], capture_output=True, text=True)
    text = (ldd.stdout + ldd.stderr).lower()
    if "not a dynamic executable" not in text and "statically linked" not in text:
        raise RuntimeError(
            "nilkeyd is not statically linked; the initramfs has no libc. "
            f"ldd said: {text.strip()}"
        )
    return path


def resolve_kernel(explicit, allow_download):
    if explicit:
        path = os.path.abspath(explicit)
        if not os.path.isfile(path):
            raise RuntimeError(f"--kernel does not exist: {path}")
        return path
    # `ensure_kernel` verifies the cached/downloaded image against the SHA-256
    # pinned in targets/qemu-x86_64/target.toml; never accept a stale kernel.
    return mkinitramfs.ensure_kernel(
        skip_download=not allow_download, arch="x86_64", out_dir=OUT_DIR
    )


def package_initramfs(init_path, nilkeyd_path, archive_path):
    root = tempfile.mkdtemp(prefix="onuron-fscrypt-root-")
    try:
        shutil.copy2(init_path, os.path.join(root, "init"))
        os.chmod(os.path.join(root, "init"), 0o755)
        # bin/ is the prefix mkinitramfs marks executable; /nilkeyd would be 0644.
        os.makedirs(os.path.join(root, "bin"), exist_ok=True)
        shutil.copy2(nilkeyd_path, os.path.join(root, "bin", "nilkeyd"))
        os.chmod(os.path.join(root, "bin", "nilkeyd"), 0o755)
        for directory in ("mnt", "proc", "sys", "dev", "data"):
            os.makedirs(os.path.join(root, directory), exist_ok=True)
        # Alpine ships ext4/virtio_blk as modules; the guest loads them itself.
        mkinitramfs.provision_storage_modules("x86_64", root, OUT_DIR)
        raw = mkinitramfs.build_cpio(root)
        with open(archive_path, "wb") as fh:
            fh.write(mkinitramfs.gzip_compress(raw, compresslevel=6))
    finally:
        shutil.rmtree(root, ignore_errors=True)
    print(f"[fscrypt-probe] initramfs: {archive_path} ({os.path.getsize(archive_path)} bytes)")


def make_disk(path):
    subprocess.run(["truncate", "-s", "128M", path], check=True)
    subprocess.run(["mkfs.ext4", "-q", "-O", "encrypt", "-F", path], check=True)
    print(f"[fscrypt-probe] disk: {path} (ext4, encrypt feature)")


def run_qemu(kernel, initramfs, disk, timeout, phase=None):
    qemu = shutil.which("qemu-system-x86_64")
    if not qemu:
        raise RuntimeError("qemu-system-x86_64 not found in PATH")
    append = "console=ttyS0 rdinit=/init panic=-1"
    if phase:
        append += f" onuron.fscrypt_phase={phase}"
    cmd = [
        qemu,
        "-m", "512",
        "-smp", "1",
        "-cpu", "max",
        "-kernel", kernel,
        "-initrd", initramfs,
        "-drive", f"file={disk},format=raw,if=virtio,cache=writeback",
        "-append", append,
        "-display", "none",
        "-monitor", "none",
        "-serial", "stdio",
        "-no-reboot",
    ]
    print(f"[fscrypt-probe] booting {os.path.basename(kernel)} (timeout {timeout}s)")
    try:
        result = subprocess.run(
            cmd,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=timeout,
        )
        output = result.stdout
        return output.decode("utf-8", errors="replace") if output else "", False
    except subprocess.TimeoutExpired as exc:
        output = exc.stdout or b""
        print(f"[fscrypt-probe] QEMU timed out after {timeout}s", file=sys.stderr)
        return output.decode("utf-8", errors="replace") if output else "", True


def classify(text):
    for line in text.splitlines():
        if "PROBE:" in line:
            print(line.replace("\r", ""))
    if "PROBE: READY" in text:
        return "READY", 0
    if "PROBE: SKIP" in text:
        return "SKIP", 77
    return "FAILED", 1


def main(argv=None):
    parser = argparse.ArgumentParser(description="fscrypt v2 + nilkeyd QEMU gate")
    parser.add_argument("--kernel", default=None, help="kernel image (default: pinned Alpine)")
    parser.add_argument("--nilkeyd", default=None, help="static nilkeyd (default: build musl)")
    parser.add_argument("--no-download", action="store_true")
    parser.add_argument("--require-ready", action="store_true")
    parser.add_argument("--timeout", type=int, default=90)
    parser.add_argument("--keep", default=None, help="keep the generated initramfs here")
    args = parser.parse_args(argv)

    work_dir = tempfile.mkdtemp(prefix="onuron-fscrypt-probe-")
    archive = args.keep or os.path.join(work_dir, "fscrypt-initramfs.cpio.gz")
    try:
        init = build_probe(work_dir)
        nilkeyd = build_nilkeyd(args.nilkeyd)
        package_initramfs(init, nilkeyd, archive)
        kernel = resolve_kernel(args.kernel, allow_download=not args.no_download)
        disk = os.path.join(work_dir, "data.img")
        make_disk(disk)
        text, timed_out = run_qemu(kernel, archive, disk, args.timeout)
        if timed_out:
            print("[fscrypt-probe] [FAILED] QEMU timed out before a clean poweroff", file=sys.stderr)
            return 1
        verdict, code = classify(text)
        if verdict == "READY":
            # Exit 0 alone is not enough for the re-apply: require the
            # GET_POLICY path to have recognised the same key.
            if "already uses this fscrypt v2 key" not in text:
                print(
                    "[fscrypt-probe] [FAILED] idempotent re-apply did not report the "
                    "same key (GET_POLICY check missing?)",
                    file=sys.stderr,
                )
                return 1

            # Lock-time eviction is the point of this gate. Require the guest
            # to have proven: a busy file keeps the key (honest report), a clean
            # lock makes the file unreadable, a second lock is idempotent, and
            # the PIN still unlocks afterwards.
            for needle in (
                "LOCKED (key evicted)",
                "lock while a file is open reports the key is still resident",
                "lock is idempotent",
                "UNLOCKED after eviction",
            ):
                if needle not in text:
                    print(
                        f"[fscrypt-probe] [FAILED] the guest did not report "
                        f"{needle!r}; key-eviction contract not satisfied",
                        file=sys.stderr,
                    )
                    return 1

            # Second, independent disk: create the record/policy with the
            # DEFAULT /data/nilos paths in one boot, then unlock after a real
            # reboot. This is what catches a device secret stored on tmpfs.
            disk2 = os.path.join(work_dir, "reboot.img")
            make_disk(disk2)
            write_text, write_timed_out = run_qemu(
                kernel, archive, disk2, args.timeout, phase="write"
            )
            _, write_code = classify(write_text)
            if write_timed_out or write_code != 0 or "reboot-write phase" not in write_text:
                print("---- reboot write console tail ----", file=sys.stderr)
                print(write_text[-6000:], file=sys.stderr)
                print("[fscrypt-probe] [FAILED] reboot write phase", file=sys.stderr)
                return 1
            verify_text, verify_timed_out = run_qemu(
                kernel, archive, disk2, args.timeout, phase="verify"
            )
            _, verify_code = classify(verify_text)
            if verify_timed_out or verify_code != 0 or "reboot-verify phase" not in verify_text:
                print("---- reboot verify console tail ----", file=sys.stderr)
                print(verify_text[-6000:], file=sys.stderr)
                print(
                    "[fscrypt-probe] [FAILED] the PIN + persistent device secret did "
                    "not unlock the data after a reboot",
                    file=sys.stderr,
                )
                return 1

            print(
                "[fscrypt-probe] [PASS] fscrypt v2 init/apply/lock-time eviction/"
                "unlock verified, including unlock after a real reboot"
            )
            return 0
        if verdict == "SKIP":
            message = (
                "kernel/filesystem lacks fscrypt (CONFIG_FS_ENCRYPTION and an "
                "ext4 -O encrypt filesystem are required)"
            )
            if args.require_ready:
                print(f"[fscrypt-probe] [FAIL] {message}", file=sys.stderr)
                return 1
            print(f"[fscrypt-probe] [SKIP] {message}")
            return 77
        print("---- console tail ----", file=sys.stderr)
        print(text[-8000:], file=sys.stderr)
        print("---- end console tail ----", file=sys.stderr)
        print("[fscrypt-probe] [FAILED] fscrypt/nilkeyd contract not satisfied", file=sys.stderr)
        return 1
    finally:
        shutil.rmtree(work_dir, ignore_errors=True)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print(f"[ERROR] fscrypt probe failed: {exc}", file=sys.stderr)
        sys.exit(1)
