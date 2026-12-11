#!/usr/bin/env python3
"""build/permission-mediation-test.py — permission-mediation proof in QEMU (P0-2.3).

The mediation integration test (`runtime/nilrt/tests/permission_mediation.rs`)
needs root to unshare namespaces for a seccomp-notify supervisor, which
the unprivileged dev container cannot provide (tests skip there). This
harness builds the musl test + probe binaries, bakes them into an
initramfs whose PID 1 (build/mediate-init.c) mounts the basic
filesystems and runs the test binary as guest root, boots the
binderfs compat kernel, and reports the verdict. It covers all three
cases: deny, camera, and the pivot_root rootfs launch (P0-2.3).

Exit codes: 0 verified, 1 failed, 77 host/image cannot run it (not a pass).

Usage:
  python3 build/permission-mediation-test.py \
      --kernel ~/kbuild-binderfs/bzImage
"""
import argparse
import glob
import gzip
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(TOP, "build", "android"))

import cpio_newc  # noqa: E402  (shared with the Android harnesses)

INIT_SOURCE = os.path.join(HERE, "mediate-init.c")
EXIT_OK, EXIT_FAIL, EXIT_SKIP = 0, 1, 77


def find_artifact(name):
    hits = glob.glob(os.path.join(TOP, "target", "x86_64-unknown-linux-musl", "release", "deps", f"{name}-*"))
    hits = [h for h in hits if os.path.isfile(h) and os.access(h, os.X_OK)]
    return sorted(hits)[-1] if hits else None


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--kernel", default=os.path.expanduser("~/kbuild-binderfs/bzImage"))
    parser.add_argument("--timeout", type=int, default=600)
    parser.add_argument("--qemu")
    parser.add_argument("--workdir", help="keep the boot image + serial log here")
    options = parser.parse_args(argv)

    if sys.platform != "linux":
        print("skip: needs QEMU on Linux; host is " + sys.platform)
        return EXIT_SKIP
    if not os.path.isfile(options.kernel):
        print(f"skip: kernel missing at {options.kernel} (build via build/android/build-binderfs-kernel.sh)")
        return EXIT_SKIP
    qemu = options.qemu or shutil.which("qemu-system-x86_64")
    if not qemu:
        print("skip: qemu-system-x86_64 not found")
        return EXIT_SKIP

    test_bin = find_artifact("permission_mediation")
    probe_bin = find_artifact("nilrt_permission_probe")
    if not test_bin or not probe_bin:
        print("skip: musl test binaries not built; run:")
        print("  cargo build --release --target x86_64-unknown-linux-musl \\")
        print("      -p nilrt --tests --bins")
        return EXIT_SKIP

    workdir = options.workdir or tempfile.mkdtemp(prefix="onuron-mediation-")
    os.makedirs(workdir, exist_ok=True)
    try:
        init_bin = os.path.join(workdir, "mediate-init")
        compiled = subprocess.run(
            ["gcc", "-static", "-O2", "-o", init_bin, INIT_SOURCE],
            capture_output=True, text=True,
        )
        if compiled.returncode != 0:
            print("FAIL: mediate-init compile failed:\n" + compiled.stderr)
            return EXIT_FAIL

        def entry(path):
            with open(path, "rb") as fh:
                return fh.read()

        entries = [
            cpio_newc.dir_entry("proc"),
            cpio_newc.dir_entry("sys"),
            cpio_newc.dir_entry("dev"),
            cpio_newc.dir_entry("var"),
            cpio_newc.dir_entry("var/tmp"),
            cpio_newc.dir_entry("tmp"),
            cpio_newc.dir_entry("testbin"),
            cpio_newc.file_entry("init", entry(init_bin), 0o100755),
            cpio_newc.file_entry("testbin/permission_mediation", entry(test_bin), 0o100755),
            cpio_newc.file_entry("nilrt-permission-probe", entry(probe_bin), 0o100755),
        ]
        initrd = os.path.join(workdir, "mediation-initrd.cpio.gz")
        with gzip.open(initrd, "wb", compresslevel=6) as fh:
            fh.write(cpio_newc.write_newc(entries))

        cmd = [
            qemu, "-m", "1024",
            "-kernel", options.kernel,
            "-initrd", initrd,
            "-append", "console=ttyS0 panic=-1",
            "-nographic", "-no-reboot", "-cpu", "max", "-smp", "2",
        ]
        print("==> booting mediation test as guest root")
        try:
            result = subprocess.run(cmd, capture_output=True, text=True, timeout=options.timeout)
            serial = (result.stdout or "") + (result.stderr or "")
        except subprocess.TimeoutExpired as expired:
            def to_text(v):
                if v is None:
                    return ""
                return v.decode(errors="replace") if isinstance(v, bytes) else v
            serial = to_text(expired.stdout) + to_text(expired.stderr)
            print(f"==> QEMU stopped at the {options.timeout}s timeout")

        log_path = os.path.join(workdir, "serial.log")
        with open(log_path, "w", encoding="utf-8") as fh:
            fh.write(serial)

        checks = []

        def check(name, ok, detail=""):
            checks.append({"name": name, "ok": bool(ok), "detail": detail})

        for case in ("deny", "camera", "rootfs"):
            check(f"case {case}: deny-suite/allow-device SAFE",
                  f"mediation case {case}" in serial and "ESCAPED" not in serial
                  and f"case {case}" in serial,
                  "" if f"mediation case {case}" in serial else "case output missing")
        check("pivot_root case ran", "mediation case rootfs" in serial)
        check("guest test binary exited 0", "MEDIATION_RC=0" in serial)
        check("no test failures", "test result: ok" in serial and "FAILED" not in serial)

        print()
        for item in checks:
            print(f"  {item['name']:42} {'OK' if item['ok'] else 'FAIL'}  {item['detail']}")
        print()
        probe_lines = [ln for ln in serial.splitlines() if ln.startswith("PROBE")]
        print("---- probe lines ----")
        print("\n".join(probe_lines) if probe_lines else "(none)")
        print(f"---- full serial log: {log_path} ----")
        failed = [c["name"] for c in checks if not c["ok"]]
        if failed:
            print("verdict: FAILED — " + ", ".join(failed))
            return EXIT_FAIL
        print("verdict: permission mediation proven in guest (deny, camera, pivot_root rootfs)")
        return EXIT_OK
    finally:
        if options.workdir:
            print("artifacts:", workdir)
        else:
            shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
