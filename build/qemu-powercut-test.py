#!/usr/bin/env python3
"""F3/P0-3.4 — real power-cut matrix for nilupd payload apply.

The unit-test matrix panics at durable boundaries, but the host page cache is
never lost. This harness boots a throwaway QEMU guest whose PID 1 mounts a real
ext4 disk, runs the *actual* `nilupd` binary built with the `powercut` feature,
halts at a named boundary, and then the host SIGKILLs QEMU (disk `cache=none`,
so unsynced writes are genuinely lost). A second boot verifies that the active
slot is still a complete system (old or new, never a mix).

The same guest binary also runs the ADR-0046 downgraded-slot
scenario (pc_phase=downgrade): apply a signed payload, roll back,
tamper the recorded boot digest in slot metadata, and assert the
next rollback is refused with the previous slot still active.

Usage:
    python3 build/qemu-powercut-test.py [--points Point1,Point2] [--keep]

Exit 0 = every boundary recovered to a complete active slot.
Exit 77 = environment missing (qemu, kernel, musl-gcc, release binaries).
"""

import argparse
import gzip
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(HERE)
OUT = os.path.join(TOP, "out", "qemu-x86_64")
KERNEL = os.path.join(OUT, "vmlinuz-virt")
MUSL_TARGET = "x86_64-unknown-linux-musl"
POINTS = [
    "AfterFetch",
    "AfterManifestSignature",
    "MidFileWrite",
    "AfterFileFsync",
    "AfterSlotDirFsync",
    "AfterJournalWrite",
    "BeforeTreeRename",
    "AfterTreeRename",
    "AfterActiveFlip",
    "AfterJournalCommit",
]


def load_module(name, filename):
    import importlib.util

    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, filename))
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    spec.loader.exec_module(mod)
    return mod


mkinitramfs = load_module("mkinitramfs", "mkinitramfs.py")
mkdisk = load_module("mkdisk", "mkdisk.py")


def need(binary):
    found = shutil.which(binary)
    if not found:
        print(f"[SKIP] {binary} not found", file=sys.stderr)
        return None
    return found


def cargo_build(args):
    cargo = need("cargo")
    if not cargo:
        return False
    subprocess.run([cargo, *args], cwd=TOP, check=True)
    return True


def build_guest_binaries(work):
    if not cargo_build([
        "build", "-p", "nilupd", "--features", "powercut", "--release",
        "--target", MUSL_TARGET,
    ]):
        return None
    guest = os.path.join(TOP, "target", MUSL_TARGET, "release", "nilupd")
    if not os.path.isfile(guest):
        print(f"[FAIL] guest nilupd missing: {guest}", file=sys.stderr)
        return None

    cc = need("musl-gcc") or need("gcc")
    if not cc:
        return None
    init = os.path.join(work, "init")
    subprocess.run(
        [cc, "-static", "-O2", "-o", init, os.path.join(HERE, "powercut-probe.c")],
        check=True,
    )
    return init, guest


def prepare_disk(work, host_nilupd, host_nilup):
    """Initialise an install root and a signed payload, then build the disk."""
    initial = os.path.join(work, "initial.bin")
    with open(initial, "wb") as f:
        f.write(b"ONURON-SLOT-A-INITIAL\n")

    key = os.path.join(work, "release.key")
    subprocess.run([host_nilup, "keygen", key], check=True, stdout=subprocess.DEVNULL)

    staging = os.path.join(work, "disk-stage")
    install = os.path.join(staging, "onuron", "system")
    os.makedirs(install, exist_ok=True)
    subprocess.run(
        [host_nilupd, "init-root", install, initial],
        check=True,
        stdout=subprocess.DEVNULL,
    )

    payload_src = os.path.join(work, "payload-src")
    os.makedirs(os.path.join(payload_src, "etc"), exist_ok=True)
    os.makedirs(os.path.join(payload_src, "usr/bin"), exist_ok=True)
    with open(os.path.join(payload_src, "etc/os-release"), "wb") as f:
        f.write(b"NAME=OnuronOS\nVERSION=powercut-test\n")
    tool = os.path.join(payload_src, "usr/bin/tool")
    with open(tool, "wb") as f:
        f.write(b"#!/bin/sh\necho powercut\n")
    os.chmod(tool, 0o755)

    import hashlib

    with open(initial, "rb") as f:
        current = hashlib.sha256(f.read()).hexdigest()
    subprocess.run(
        [
            host_nilup, "payload-pack", payload_src, os.path.join(staging, "payload"),
            "--key", key, "--current-hash", current, "--target-slot", "B",
            "--version", "2.0.0",
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )

    pristine = os.path.join(work, "pristine.img")
    mkdisk.build_real_image(pristine, size_mb=64, populate_dir=staging)

    key_dir = os.path.join(work, "rootfs", "etc", "onuron", "keys", "trusted")
    os.makedirs(key_dir, exist_ok=True)
    os.makedirs(os.path.join(work, "rootfs", "etc", "onuron", "keys", "revoked"), exist_ok=True)
    pub_path = os.path.splitext(key)[0] + ".pub"
    with open(pub_path) as f:
        pub = f.read().strip()
    with open(os.path.join(key_dir, "release.pub"), "w") as f:
        f.write(pub + "\n")
    return pristine


def build_initramfs(work, init, guest):
    root = os.path.join(work, "rootfs")
    os.makedirs(os.path.join(root, "bin"), exist_ok=True)
    shutil.copy2(init, os.path.join(root, "init"))
    shutil.copy2(guest, os.path.join(root, "bin", "nilupd"))
    mods_src = os.path.join(OUT, "rootfs", "lib", "modules", "storage")
    if not os.path.isdir(mods_src):
        mkinitramfs.provision_storage_modules("x86_64", root, OUT)
        mods_src = os.path.join(root, "lib", "modules", "storage")
    mods_dst = os.path.join(root, "lib", "modules", "storage")
    os.makedirs(mods_dst, exist_ok=True)
    for name in mkinitramfs.STORAGE_MODULE_NAMES:
        src = os.path.join(mods_src, name)
        if os.path.isfile(src):
            shutil.copy2(src, os.path.join(mods_dst, name))

    raw = mkinitramfs.build_cpio(root)
    out = os.path.join(work, "initrd.cpio.gz")
    with open(out, "wb") as f:
        f.write(gzip.compress(raw, compresslevel=6, mtime=0))
    return out


def boot(disk, initrd, phase, crash=None, cache="writeback", timeout=90):
    qemu = need("qemu-system-x86_64")
    if not qemu:
        return None
    cmd = [
        qemu, "-M", "q35", "-cpu", "max", "-m", "1024", "-smp", "2",
        "-nographic", "-no-reboot",
        "-kernel", KERNEL, "-initrd", initrd,
        "-drive", f"file={disk},format=raw,if=virtio,cache={cache}",
        "-append",
        f"console=ttyS0 rdinit=/init panic=1 quiet pc_phase={phase}"
        + (f" pc_crash={crash}" if crash else ""),
    ]
    proc = subprocess.Popen(
        cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True
    )
    lines = []
    deadline = time.time() + timeout
    try:
        while time.time() < deadline:
            line = proc.stdout.readline()
            if not line:
                if proc.poll() is not None:
                    break
                time.sleep(0.05)
                continue
            lines.append(line)
            if crash and "POWER_CUT" in line:
                # Hard kill: cache=none means unsynced guest writes are lost.
                proc.kill()
                break
            if "ACTIVE=" in line and "CHECK_B=" in "".join(lines):
                proc.kill()
                break
    finally:
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
    return "".join(lines)


def parse_checks(text):
    active = None
    checks = {}
    for line in text.splitlines():
        if line.startswith("ACTIVE="):
            active = line.split("=", 1)[1].strip()
        elif line.startswith("CHECK_A=") or line.startswith("CHECK_B="):
            key, val = line.split("=", 1)
            checks[key] = int(val.strip())
    return active, checks


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--points", default=None, help="comma-separated subset")
    parser.add_argument("--keep", action="store_true", help="keep the work dir")
    args = parser.parse_args(argv)

    for binary in ("qemu-system-x86_64", "musl-gcc", "cargo", "mke2fs"):
        if not shutil.which(binary):
            print(f"[SKIP] {binary} not available", file=sys.stderr)
            return 77
    if not os.path.isfile(KERNEL):
        print(f"[SKIP] kernel missing: {KERNEL} (run build/mkinitramfs.py)", file=sys.stderr)
        return 77

    points = args.points.split(",") if args.points else POINTS
    work = tempfile.mkdtemp(prefix="onuron-powercut-")
    try:
        host_nilupd = os.path.join(TOP, "target", "debug", "nilupd")
        host_nilup = os.path.join(TOP, "target", "debug", "nilup")
        if not (os.path.isfile(host_nilupd) and os.path.isfile(host_nilup)):
            if not cargo_build(["build", "-p", "nilupd", "-p", "nilup"]):
                return 77

        built = build_guest_binaries(work)
        if not built:
            return 77
        init, guest = built
        pristine = prepare_disk(work, host_nilupd, host_nilup)
        initrd = build_initramfs(work, init, guest)

        failures = []
        for point in points:
            disk = os.path.join(work, f"disk-{point}.img")
            shutil.copyfile(pristine, disk)
            apply_log = boot(disk, initrd, "apply", crash=point, cache="none")
            if apply_log is None:
                return 77
            if f"POWER_CUT {point}" not in apply_log:
                failures.append(f"{point}: guest never reached the crash point")
                print(f"[FAIL] {point}: no POWER_CUT marker\n{apply_log[-2000:]}")
                continue
            verify_log = boot(disk, initrd, "verify", cache="writeback")
            active, checks = parse_checks(verify_log or "")
            ok = active in ("A", "B") and checks.get(f"CHECK_{active}") == 0
            if not ok:
                failures.append(f"{point}: active={active} checks={checks}")
                print(f"[FAIL] {point}: active={active} checks={checks}")
                print((verify_log or "")[-3000:])
            else:
                print(f"[OK] {point}: active slot {active} is complete {checks}")

        # Downgraded-slot case (ADR-0046 slice 2 / P1-1.5): one boot
        # applies the payload, rolls back, tampers slot B's recorded
        # boot digest, and asserts the next rollback is refused.
        disk = os.path.join(work, "disk-downgrade.img")
        shutil.copyfile(pristine, disk)
        dg_log = boot(disk, initrd, "downgrade", cache="writeback")
        if dg_log is None:
            return 77
        m = re.search(r"DOWNGRADE_ROLLBACK2_RC=(\d+)", dg_log)
        dg_ok = (
            "DOWNGRADE_APPLY_RC=0" in dg_log
            and "DOWNGRADE_ROLLBACK1_RC=0" in dg_log
            and "DOWNGRADE_TAMPER=1" in dg_log
            and m is not None
            and int(m.group(1)) != 0
            and "boot digest does not match" in dg_log
            and "ACTIVE=A" in dg_log
        )
        if not dg_ok:
            failures.append("downgrade: tampered boot digest was not refused in-guest")
            print(f"[FAIL] downgrade scenario\n{(dg_log or '')[-3000:]}")
        else:
            print("[OK] downgrade: tampered boot digest refused, slot A still active")

        if failures:
            print(f"[FAIL] {len(failures)} check(s) failed")
            return 1
        print(
            f"[PASS] all {len(points)} power-cut boundaries recovered "
            "+ downgrade scenario refused a tampered slot"
        )
        return 0
    finally:
        if not args.keep:
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
