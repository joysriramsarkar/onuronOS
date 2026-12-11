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
  python3 build/permission-mediation-test.py --arch aarch64 \
      --kernel out/qemu-aarch64/vmlinuz-virt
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

EXIT_OK, EXIT_FAIL, EXIT_SKIP = 0, 1, 77

ARCHES = {
    "x86_64": {
        "triple": "x86_64-unknown-linux-musl",
        "qemu": "qemu-system-x86_64",
        "kernel_default": "~/kbuild-binderfs/bzImage",
        "console": "ttyS0",
    },
    "aarch64": {
        "triple": "aarch64-unknown-linux-musl",
        "qemu": "qemu-system-aarch64",
        "kernel_default": "out/qemu-aarch64/vmlinuz-virt",
        "console": "ttyAMA0",
    },
}


def find_artifact(triple, name):
    # Prefer the plain bin artifact (target/<triple>/release/<dashed-name>):
    # deps/ also contains libtest harnesses built from the same bin
    # source, and picking one as /init runs 0 tests then panics
    # "Attempted to kill init" (measured).
    dashed = name.replace("_", "-")
    plain = os.path.join(TOP, "target", triple, "release", dashed)
    if os.path.isfile(plain) and os.access(plain, os.X_OK):
        return plain
    hits = glob.glob(os.path.join(TOP, "target", triple, "release", "deps", f"{name}-*"))
    hits = [h for h in hits if os.path.isfile(h) and os.access(h, os.X_OK)]
    # Newest by mtime: stale hashes accumulate across rebuilds and a
    # lexicographic pick can silently run an old binary.
    return max(hits, key=os.path.getmtime) if hits else None


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--arch", choices=sorted(ARCHES), default="x86_64")
    parser.add_argument("--kernel", help="default: per-arch pinned kernel (see ARCHES)")
    parser.add_argument("--timeout", type=int, default=600)
    parser.add_argument("--qemu")
    parser.add_argument("--workdir", help="keep the boot image + serial log here")
    options = parser.parse_args(argv)

    arch = ARCHES[options.arch]
    kernel = options.kernel or os.path.expanduser(arch["kernel_default"])
    if not os.path.isabs(kernel):
        kernel = os.path.join(TOP, kernel)

    if sys.platform != "linux":
        print("skip: needs QEMU on Linux; host is " + sys.platform)
        return EXIT_SKIP
    if not os.path.isfile(kernel):
        print(f"skip: kernel missing at {kernel}")
        return EXIT_SKIP
    if options.arch == "aarch64":
        # Verify the pinned Alpine kernel against targets/qemu-aarch64.
        import hashlib
        import tomllib

        with open(os.path.join(TOP, "targets", "qemu-aarch64", "target.toml"), "rb") as fh:
            pinned = tomllib.load(fh)["kernel"]["sha256"]
        digest = hashlib.sha256(open(kernel, "rb").read()).hexdigest()
        if digest != pinned:
            print(f"skip: aarch64 kernel sha256 {digest[:12]} != pinned {pinned[:12]}")
            return EXIT_SKIP
    qemu = options.qemu or shutil.which(arch["qemu"]) or os.path.expanduser(
        f"~/toolchain/root/usr/bin/{arch['qemu']}"
    )
    if not (qemu and os.path.exists(qemu)):
        print(f"skip: {arch['qemu']} not found")
        return EXIT_SKIP

    triple = arch["triple"]
    test_bin = find_artifact(triple, "permission_mediation")
    probe_bin = find_artifact(triple, "nilrt_permission_probe")
    init_bin = find_artifact(triple, "nilrt_mediate_init")
    if not test_bin or not probe_bin or not init_bin:
        print("skip: musl test binaries not built; run:")
        print(f"  cargo build --release --target {triple} -p nilrt --tests --bins")
        return EXIT_SKIP

    workdir = options.workdir or tempfile.mkdtemp(prefix="onuron-mediation-")
    os.makedirs(workdir, exist_ok=True)
    try:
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

        if options.arch == "aarch64":
            cmd = [
                qemu, "-m", "1024",
                "-machine", "virt",
                "-cpu", "cortex-a72",
                "-kernel", kernel,
                "-initrd", initrd,
                "-append", f"console={arch['console']} panic=-1 audit=1",
                "-nographic", "-no-reboot", "-smp", "2",
            ]
        else:
            cmd = [
                qemu, "-m", "1024",
                "-kernel", kernel,
                "-initrd", initrd,
                "-append", f"console={arch['console']} panic=-1",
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
