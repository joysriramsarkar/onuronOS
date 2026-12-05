#!/usr/bin/env python3
"""build/android/container-boot-test.py — container launch under nilinit (QEMU).

The launch harness (`container-launch-test.py`) runs nilandroidd from a test
process. This one boots the real image and lets **nilinit (PID 1)** start the
container through a supervised service:

  initramfs /init = nilinit
  /etc/nilos/services.toml gains:  android-smoke = nilandroidd --launch-once /android
  /android/{rootfs,system,data}   = stub container layout baked into the image

It then asserts the guest serial console shows the container init as PID 1 with
the stub rootfs/system/data and a clean reap. That is ADR-0017's "supervised by
the OS init" step, still with a stub rootfs (no Android userspace).

Exit codes: 0 verified, 1 failed, 77 host/image cannot run it (not a pass).

Usage:
  python3 build/android/container-boot-test.py
  python3 build/android/container-boot-test.py --kernel out/qemu-x86_64/vmlinuz-virt \
      --initramfs out/qemu-x86_64/nilos-initramfs.cpio.gz
"""
import argparse
import gzip
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)

import cpio_newc  # noqa: E402  (local helper module next to this file)

INIT_SOURCE = os.path.join(HERE, "container-init.c")
BOOTSTRAP_SOURCE = os.path.join(HERE, "container-bootstrap.c")
SERVICES_SRC = os.path.join(TOP, "etc", "nilos", "services.toml")
STUB_BASE = "android-src"
SERVICE_NAME = "android-smoke"

EXIT_OK = 0
EXIT_FAIL = 1
EXIT_SKIP = 77

ROOTFS_MARKER = "stub-android-rootfs"
SYSTEM_MARKER = "stub-system-image"


def services_with_smoke(repo_services_text, allow_no_userns=False):
    """The repo's real service topology plus the one-shot smoke service."""
    extra = " --allow-no-userns" if allow_no_userns else ""
    entry = (
        "\n[[services]]\n"
        f'name = "{SERVICE_NAME}"\n'
        f'exec = "/usr/bin/container-bootstrap{extra}"\n'
        'restart = "never"\n'
    )
    return repo_services_text.rstrip() + "\n" + entry


def stub_entries(init_bytes, bootstrap_bytes, services_text):
    """Image entries that add the stub container layout and the service."""
    return [
        cpio_newc.dir_entry(f"{STUB_BASE}"),
        cpio_newc.dir_entry(f"{STUB_BASE}/rootfs"),
        cpio_newc.dir_entry(f"{STUB_BASE}/system"),
        cpio_newc.dir_entry(f"{STUB_BASE}/vendor"),
        cpio_newc.dir_entry(f"{STUB_BASE}/data"),
        cpio_newc.file_entry(f"{STUB_BASE}/rootfs/init", init_bytes, 0o100755),
        cpio_newc.file_entry(
            f"{STUB_BASE}/rootfs/rootfs-marker", (ROOTFS_MARKER + "\n").encode()
        ),
        cpio_newc.file_entry(
            f"{STUB_BASE}/system/marker", (SYSTEM_MARKER + "\n").encode()
        ),
        cpio_newc.file_entry(f"{STUB_BASE}/data/host-marker", b"seeded-by-host\n"),
        cpio_newc.file_entry("usr/bin/container-bootstrap", bootstrap_bytes, 0o100755),
        cpio_newc.file_entry("etc/nilos/services.toml", services_text.encode()),
    ]


def parse_output(text):
    parsed = {}
    for line in text.splitlines():
        for prefix in ("CONTAINER", "LAUNCH"):
            marker = prefix + ":"
            if line.startswith(marker):
                body = line[len(marker):].strip()
                if "=" in body:
                    key, _, value = body.partition("=")
                    parsed.setdefault(prefix, {})[key.strip()] = value.strip()
    return parsed


def evaluate(text, parsed, allow_no_userns=False, allow_unenforced=False):
    checks = []

    def check(name, ok, detail=""):
        checks.append({"name": name, "ok": bool(ok), "detail": detail})

    container = parsed.get("CONTAINER", {})
    launch = parsed.get("LAUNCH", {})

    check("nilinit booted (PID 1)", "[nilinit" in text, "serial console")
    check(
        "boot completed with core services",
        "Onuron OS boot completed" in text,
        "nilinit readiness line",
    )
    check(
        "service ran the container",
        launch.get("started", "").isdigit(),
        f"pid={launch.get('started', 'missing')}",
    )
    check(
        "container init is PID 1",
        container.get("pid") == "1",
        f"pid={container.get('pid', 'missing')}",
    )
    check(
        "pivot_root (rootfs marker)",
        container.get("rootfs_marker") == ROOTFS_MARKER,
        container.get("rootfs_marker", "missing"),
    )
    check(
        "system bind mount",
        container.get("system_marker") == SYSTEM_MARKER,
        container.get("system_marker", "missing"),
    )
    check("data read/write", container.get("data") == "ok", container.get("data", "missing"))
    userns_warn = "user namespaces unavailable" in text
    check(
        "user namespaces active",
        userns_warn == allow_no_userns,
        "degraded warning present" if allow_no_userns else "no degraded warning",
    )
    selinux_warn = "booting WITHOUT SELinux" in text
    check(
        "SELinux state reported",
        selinux_warn == allow_unenforced,
        "opted out via onuron.selinux=off" if allow_unenforced else "not opted out",
    )
    check(
        "service reaped it",
        launch.get("state", "").startswith("STOPPED"),
        launch.get("state", "missing"),
    )
    return checks


def build_qemu_cmd(qemu, kernel, initrd, memory_mb=1024, allow_unenforced=False):
    cmdline = "console=ttyS0 panic=-1 onuron.readiness_ms=45000"
    if allow_unenforced:
        cmdline += " onuron.selinux=off"
    return [
        qemu,
        "-m",
        str(memory_mb),
        "-kernel",
        kernel,
        "-initrd",
        initrd,
        "-append",
        cmdline,
        "-nographic",
        "-no-reboot",
        "-cpu",
        "max",
    ]


def find_qemu():
    found = shutil.which("qemu-system-x86_64")
    if found:
        return found
    default = os.path.join(
        os.environ.get("ProgramFiles", r"C:\Program Files"), "qemu", "qemu-system-x86_64.exe"
    )
    return default if os.path.exists(default) else None


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--kernel", default=os.path.join(TOP, "out", "qemu-x86_64", "vmlinuz-virt"))
    parser.add_argument(
        "--initramfs",
        default=os.path.join(TOP, "out", "qemu-x86_64", "nilos-initramfs.cpio.gz"),
    )
    parser.add_argument("--qemu")
    parser.add_argument("--cc", default="gcc")
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument(
        "--allow-no-userns",
        action="store_true",
        help="let the service opt into nilandroidd's degraded no-userns mode",
    )
    parser.add_argument(
        "--allow-unenforced",
        action="store_true",
        help="boot with onuron.selinux=off (kernel has SELinux, image has no policy)",
    )
    parser.add_argument("--workdir", help="keep the boot image here")
    parser.add_argument("--keep", action="store_true")
    options = parser.parse_args(argv)

    if sys.platform != "linux":
        print("skip: needs QEMU on Linux (run it in WSL/CI); host is " + sys.platform)
        return EXIT_SKIP
    for path, what in ((options.kernel, "kernel"), (options.initramfs, "initramfs")):
        if not os.path.isfile(path):
            print(f"skip: {what} missing at {path}")
            print("      build it with: python3 build/mkinitramfs.py --target qemu-x86_64")
            return EXIT_SKIP
    if not shutil.which(options.cc):
        print(f"skip: no C compiler ({options.cc})")
        return EXIT_SKIP
    qemu = options.qemu or find_qemu()
    if not qemu:
        print("skip: qemu-system-x86_64 not found")
        return EXIT_SKIP

    workdir = options.workdir or tempfile.mkdtemp(prefix="onuron-container-boot-")
    os.makedirs(workdir, exist_ok=True)
    try:
        init_bin = os.path.join(workdir, "init.bin")
        compiled = subprocess.run(
            [options.cc, "-static", "-O2", "-o", init_bin, INIT_SOURCE],
            capture_output=True,
            text=True,
        )
        if compiled.returncode != 0:
            print("FAIL: stub init compile failed:\n" + compiled.stderr)
            return EXIT_FAIL

        with open(options.initramfs, "rb") as handle:
            base_entries = cpio_newc.read_newc(gzip.decompress(handle.read()))
        names = {name for name, _, _ in base_entries}
        for required in ("init", "usr/bin/nilinit", "usr/bin/nilandroidd"):
            if required not in names:
                print(f"skip: initramfs has no {required}; rebuild it (mkinitramfs.py)")
                return EXIT_SKIP

        with open(SERVICES_SRC, encoding="utf-8") as handle:
            services_text = services_with_smoke(handle.read(), options.allow_no_userns)
        with open(init_bin, "rb") as handle:
            init_bytes = handle.read()

        bootstrap_bin = os.path.join(workdir, "container-bootstrap")
        bootstrap = subprocess.run(
            [options.cc, "-static", "-O2", "-o", bootstrap_bin, BOOTSTRAP_SOURCE],
            capture_output=True,
            text=True,
        )
        if bootstrap.returncode != 0:
            print("FAIL: bootstrap compile failed:\n" + bootstrap.stderr)
            return EXIT_FAIL
        with open(bootstrap_bin, "rb") as handle:
            bootstrap_bytes = handle.read()

        merged = cpio_newc.merge(
            base_entries, stub_entries(init_bytes, bootstrap_bytes, services_text)
        )
        boot_initrd = os.path.join(workdir, "nilos-initramfs.cpio.gz")
        with gzip.open(boot_initrd, "wb", compresslevel=6) as handle:
            handle.write(cpio_newc.write_newc(merged))

        cmd = build_qemu_cmd(qemu, options.kernel, boot_initrd, allow_unenforced=options.allow_unenforced)
        print(f"==> booting {options.kernel} with the supervised-service image")
        try:
            result = subprocess.run(cmd, capture_output=True, text=True, timeout=options.timeout)
            serial = (result.stdout or "") + (result.stderr or "")
        except subprocess.TimeoutExpired as expired:
            def to_text(value):
                if value is None:
                    return ""
                return value.decode(errors="replace") if isinstance(value, bytes) else value

            serial = to_text(expired.stdout) + to_text(expired.stderr)
            print(f"==> QEMU stopped at the {options.timeout}s timeout")

        parsed = parse_output(serial)
        checks = evaluate(serial, parsed, options.allow_no_userns, options.allow_unenforced)
        print()
        for item in checks:
            print(f"  {item['name']:32} {'OK' if item['ok'] else 'FAIL'}  {item['detail']}")
        failed = [item["name"] for item in checks if not item["ok"]]
        print()
        if failed:
            print("verdict: FAILED — " + ", ".join(failed))
            tail = [line for line in serial.splitlines() if line.strip()][-40:]
            print("---- serial tail ----")
            print("\n".join(tail))
            return EXIT_FAIL
        print("verdict: container launched by nilinit and verified (PID 1, mounts, reap)")
        return EXIT_OK
    finally:
        if options.keep or options.workdir:
            print("artifacts:", workdir)
        else:
            shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())


