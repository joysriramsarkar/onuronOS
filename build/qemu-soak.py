#!/usr/bin/env python3
"""build/qemu-soak.py — QEMU endurance/soak gate (F3).

Boots the normal initramfs with `onuron.soak_secs=<n>`. nilinit starts
`/usr/bin/nilsoak`, which samples system-wide RSS, open descriptors and process
count from /proc, prints machine-readable lines, then powers the guest off:

    SOAK t=<secs> rss_kb=<n> fds=<n> procs=<n>
    SOAK DONE

The host asserts that the final samples have not grown without bound relative
to the early samples. The bounds are deliberately loose for the short CI smoke;
a 4h scheduled run (or a 24h self-hosted run) is where a real leak shows up.

Usage:
    python3 build/qemu-soak.py --duration 45 --interval 5
    python3 build/qemu-soak.py --duration 14400 --interval 30   # scheduled
"""

from __future__ import annotations

import argparse
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(HERE)
OUT = os.path.join(TOP, "out", "qemu-x86_64")
sys.path.insert(0, HERE)
import mkinitramfs  # noqa: E402  (path is set above for the build helpers)
INITRD = os.path.join(OUT, "nilos-initramfs.cpio.gz")
KERNEL = os.path.join(OUT, "vmlinuz-virt")

SOAK_RE = re.compile(
    r"SOAK t=(\d+) rss_kb=(\d+) fds=(\d+) procs=(\d+)"
)


def find_prereqs(args):
    missing = []
    for name, path in (("initramfs", args.initrd), ("kernel", args.kernel)):
        if not os.path.isfile(path):
            missing.append(f"{name}: {path}")
    if not shutil.which("qemu-system-x86_64"):
        missing.append("qemu-system-x86_64")
    return missing


def make_disk(path):
    sys.path.insert(0, HERE)
    try:
        import mkdisk
    except ImportError:
        return False
    if mkdisk.mke2fs_path() is None:
        print("[qemu-soak] mke2fs absent; booting with the tmpfs /data fallback")
        return False
    mkdisk.build_real_image(path, size_mb=64)
    print(f"[qemu-soak] disk: {path} (64 MiB ext4)")
    return True


def run_qemu(args, disk_path):
    append = (
        "console=ttyS0 init=/init panic=-1 "
        f"onuron.readiness_ms=45000 onuron.soak_secs={args.duration} "
        f"onuron.soak_interval={args.interval}"
    )
    cmd = [
        "qemu-system-x86_64",
        "-m", "1024",
        "-smp", "2",
        "-cpu", "max",
        "-kernel", args.kernel,
        "-initrd", args.initrd,
        "-append", append,
        "-display", "none",
        "-monitor", "none",
        "-serial", "stdio",
        "-no-reboot",
    ]
    if disk_path:
        cmd += [
            "-drive", f"file={disk_path},format=raw,if=none,id=vda_disk,cache=writeback",
            "-device", "virtio-blk-pci,drive=vda_disk,id=vda",
        ]
    timeout = args.duration + 180
    print(
        f"[qemu-soak] booting for {args.duration}s (interval {args.interval}s, "
        f"host timeout {timeout}s)"
    )
    try:
        result = subprocess.run(
            cmd,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            timeout=timeout,
        )
        return result.stdout.decode("utf-8", errors="replace"), False
    except subprocess.TimeoutExpired as exc:
        text = (exc.stdout or b"").decode("utf-8", errors="replace")
        print("[qemu-soak] QEMU timed out before the guest powered off", file=sys.stderr)
        return text, True


def median_tail(samples, count):
    part = samples[:count] if len(samples) > count else samples
    return (
        statistics.median(s[1] for s in part),
        statistics.median(s[2] for s in part),
        statistics.median(s[3] for s in part),
    )


def evaluate(text, args, timed_out=False):
    if timed_out:
        print(
            "[qemu-soak] [FAILED] QEMU timed out; a printed 'SOAK DONE' is not a "
            "clean poweroff",
            file=sys.stderr,
        )
        return 1
    lines = [line for line in text.splitlines() if line.startswith("SOAK ")]
    for line in lines:
        print(line)
    samples = []
    for line in lines:
        match = SOAK_RE.search(line)
        if match:
            samples.append(tuple(int(v) for v in match.groups()))
    if "SOAK DONE" not in text:
        print("[qemu-soak] [FAILED] guest did not finish the soak (no 'SOAK DONE')", file=sys.stderr)
        print("---- console tail ----", file=sys.stderr)
        print(text[-6000:], file=sys.stderr)
        return 1
    if len(samples) < 3:
        print(
            f"[qemu-soak] [FAILED] only {len(samples)} sample(s); is nilsoak in the initramfs?",
            file=sys.stderr,
        )
        return 1

    base_rss, base_fds, base_procs = median_tail(samples, 3)
    last_rss, last_fds, last_procs = median_tail(list(reversed(samples)), 3)
    reasons = []
    if last_procs > base_procs + 2:
        reasons.append(f"process count grew {base_procs:.0f} -> {last_procs:.0f}")
    if last_fds > max(base_fds * 1.5, base_fds + 64):
        reasons.append(f"open descriptors grew {base_fds:.0f} -> {last_fds:.0f}")
    if last_rss > base_rss * 1.5 + 16 * 1024:
        reasons.append(f"RSS grew {base_rss:.0f} kB -> {last_rss:.0f} kB")
    if reasons:
        print("[qemu-soak] [FAILED] " + "; ".join(reasons), file=sys.stderr)
        return 1

    print(
        f"[qemu-soak] [PASS] {len(samples)} samples: RSS {base_rss:.0f}->{last_rss:.0f} kB, "
        f"FDs {base_fds:.0f}->{last_fds:.0f}, procs {base_procs:.0f}->{last_procs:.0f}"
    )
    if args.duration < 3600:
        print(
            "[qemu-soak] note: a short smoke run; the 4h scheduled run / 24h "
            "self-hosted run is the real leak detector"
        )
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description="QEMU soak / endurance gate")
    parser.add_argument("--duration", type=int, default=60, help="guest soak seconds")
    parser.add_argument("--interval", type=int, default=5, help="sample interval seconds")
    parser.add_argument("--initrd", default=INITRD)
    parser.add_argument(
        "--kernel",
        default=None,
        help="explicit kernel image (default: the SHA-256-pinned target kernel)",
    )
    parser.add_argument("--allow-skip", action="store_true", help="exit 77 if prerequisites are missing")
    args = parser.parse_args(argv)
    args.duration = max(5, min(args.duration, 172_800))
    args.interval = max(1, min(args.interval, 3_600))

    # `ensure_kernel` verifies the pinned SHA-256 (downloading only if needed).
    if not args.kernel:
        try:
            args.kernel = mkinitramfs.ensure_kernel(arch="x86_64", out_dir=OUT)
        except Exception as exc:
            message = f"cannot resolve the pinned kernel: {exc}"
            if args.allow_skip:
                print(f"[qemu-soak] SKIP: {message}")
                return 77
            print(f"[qemu-soak] [FAILED] {message}", file=sys.stderr)
            return 1

    missing = find_prereqs(args)
    if missing:
        message = "missing prerequisites: " + ", ".join(missing)
        if args.allow_skip:
            print(f"[qemu-soak] SKIP: {message}")
            return 77
        print(f"[qemu-soak] [FAILED] {message}", file=sys.stderr)
        print("Build first: cargo build --release --workspace --target "
              "x86_64-unknown-linux-musl && python3 build/mkinitramfs.py", file=sys.stderr)
        return 1

    work_dir = tempfile.mkdtemp(prefix="onuron-soak-")
    try:
        disk = os.path.join(work_dir, "data.img")
        has_disk = make_disk(disk)
        text, timed_out = run_qemu(args, disk if has_disk else None)
        return evaluate(text, args, timed_out)
    finally:
        shutil.rmtree(work_dir, ignore_errors=True)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print(f"[ERROR] qemu-soak failed: {exc}", file=sys.stderr)
        sys.exit(1)
