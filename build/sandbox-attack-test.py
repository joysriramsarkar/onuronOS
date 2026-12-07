#!/usr/bin/env python3
"""Adversarial sandbox gate for runtime/nilrt (C2).

Runs `nilrt-sandbox-attack all` as root and verifies that a real sandboxed
process cannot:
  * see host processes (fresh /proc, PID namespace),
  * read host /sys or the host root through the undetached old root,
  * share /tmp or /dev/shm with the host,
  * write outside its allowed paths with strict permissions,
  * open a device it was not granted,
  * reach the host network without the `network` permission,
  * reach a device created *after* the mount plan through a symlink (the
    seccomp user-notification layer, ADR-0022).

It also checks the positive controls (network permission, writable data dir)
and that an unprivileged strict launch fails closed.

Namespaces need CAP_SYS_ADMIN. When not root (or not Linux) this exits 77 and
prints SKIP, matching the other privileged harnesses (binderfs-probe.py,
container-launch-test.py). A SKIP is never a pass; CI runs this under sudo.

Usage:
    cargo build -p nilrt --bin nilrt-sandbox-attack
    sudo python3 build/sandbox-attack-test.py
    sudo python3 build/sandbox-attack-test.py --binary target/debug/nilrt-sandbox-attack
"""

from __future__ import annotations

import argparse
import glob
import os
import shutil
import subprocess
import sys
import tempfile

SKIP = 77
REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DEFAULT_BIN = os.path.join(REPO_ROOT, "target", "debug", "nilrt-sandbox-attack")
HOST_RESIDUE_GLOBS = ("/dev/shm/nilrt-attack-*", "/tmp/nilrt-attack-*")
FAKE_DEVICE = "/dev/video-nilrt-attack"
FAKE_DEVICE_BYTES = b"REALDEVICE"
FAKE_RACE_DEVICE = "/dev/video-nilrt-race"
FAKE_RACE_DEVICE_BYTES = b"RACEDEVICE"


def skip(reason: str) -> int:
    print(f"SKIP: {reason}")
    return SKIP


def cleanup_residue() -> list[str]:
    """Remove host-visible residue from a previous/failed run; return what was
    found (so a leak can be reported instead of silently cleaned)."""
    found: list[str] = []
    for pattern in HOST_RESIDUE_GLOBS:
        for path in glob.glob(pattern):
            found.append(path)
            try:
                if os.path.isdir(path):
                    shutil.rmtree(path)
                else:
                    os.remove(path)
            except OSError as exc:
                print(f"WARN: cannot remove {path}: {exc}")
    # Only remove the stand-in camera node created by the harness: never a real
    # /dev/video* node.
    for device, marker in (
        (FAKE_DEVICE, FAKE_DEVICE_BYTES),
        (FAKE_RACE_DEVICE, FAKE_RACE_DEVICE_BYTES),
    ):
        try:
            if os.path.isfile(device) and not os.path.islink(device):
                with open(device, "rb") as handle:
                    if handle.read() == marker:
                        os.remove(device)
        except OSError:
            pass
    return found


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", default=DEFAULT_BIN)
    parser.add_argument(
        "--build",
        action="store_true",
        help="build the attack binary with cargo if it is missing (run unprivileged)",
    )
    parser.add_argument("--timeout", type=int, default=240)
    args = parser.parse_args()

    if not sys.platform.startswith("linux"):
        return skip("sandbox attack harness is Linux-only")
    if os.geteuid() != 0:
        return skip("needs root for CLONE_NEW* (use sudo; a SKIP is not a pass)")

    binary = os.path.abspath(args.binary)
    if not os.path.isfile(binary):
        if args.build:
            print("[sandbox-attack] binary missing, building with cargo...")
            built = subprocess.run(
                ["cargo", "build", "-p", "nilrt", "--bin", "nilrt-sandbox-attack"],
                cwd=REPO_ROOT,
            )
            if built.returncode != 0:
                print("FAIL: cargo build -p nilrt --bin nilrt-sandbox-attack failed")
                return 1
        else:
            print(f"FAIL: {binary} does not exist")
            print("Build it first: cargo build -p nilrt --bin nilrt-sandbox-attack")
            return 1

    preexisting = cleanup_residue()
    if preexisting:
        print(f"NOTE: removed stale host residue from a previous run: {preexisting}")

    scratch = tempfile.mkdtemp(prefix="nilrt-sandbox-attack-", dir="/var/tmp")
    os.chmod(scratch, 0o777)
    # Run a copy inside the 0777 scratch: the sandboxed probe executes as an
    # unprivileged uid, which must be able to traverse to and execute it no
    # matter how the checkout directory is permissioned.
    attack_bin = os.path.join(scratch, "nilrt-sandbox-attack")
    shutil.copy2(binary, attack_bin)
    os.chmod(attack_bin, 0o755)
    try:
        print(f"[sandbox-attack] binary: {binary}")
        print(f"[sandbox-attack] scratch: {scratch}")
        proc = subprocess.run(
            [attack_bin, "all", scratch],
            capture_output=True,
            text=True,
            timeout=args.timeout,
        )
        sys.stdout.write(proc.stdout)
        sys.stderr.write(proc.stderr)

        leaks = cleanup_residue()
        if leaks:
            print(f"FAIL: host-visible sandbox residue: {leaks}")
            return 1

        passed = sum(
            1
            for line in proc.stdout.splitlines()
            if line.startswith("CASE_RESULT:") and line.rstrip().endswith("PASS")
        )
        if proc.returncode != 0:
            print(f"FAIL: nilrt-sandbox-attack exited {proc.returncode}")
            return 1
        if "SANDBOX ATTACK TEST PASS" not in proc.stdout:
            print("FAIL: harness did not report a pass")
            return 1
        if passed < 6:
            print(f"FAIL: expected at least 6 attack cases, saw {passed}")
            return 1

        print("PASS: sandbox escape-resistance cases all held")
        return 0
    except subprocess.TimeoutExpired:
        print(f"FAIL: sandbox attack harness timed out after {args.timeout}s")
        return 1
    finally:
        cleanup_residue()
        shutil.rmtree(scratch, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
