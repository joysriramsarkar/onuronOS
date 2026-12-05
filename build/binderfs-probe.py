#!/usr/bin/env python3
"""build/binderfs-probe.py — Android compatibility kernel-contract probe.

ADR-0017 decides that Android compatibility runs in a container, which needs
specific kernel features. This harness boots a *minimal* static init in QEMU and
asks the kernel directly:

  1. does binderfs mount, and can a binder device be created and opened?
  2. does cgroup v2 mount and accept a child cgroup?
  3. can a mount namespace be unshared, mounted into and cleaned up?

It reports OK/FAIL per check and a single verdict. It never fakes a result:

  * READY       -> exit 0
  * kernel has no binderfs (ENODEV) -> exit 77 (skipped) and says which kernel
                config symbols the image needs; pass --require-ready to make
                that a hard failure (used by the manual kernel-contract job).
  * anything else -> exit 1

The guest init is `build/android/compat-probe.c`, compiled statically. The
initramfs is written by this script (newc cpio + gzip), so no external cpio
tool is required.

Usage:
  python3 build/binderfs-probe.py                       # repo's pinned kernel
  python3 build/binderfs-probe.py --kernel bzImage --require-ready
"""
import argparse
import gzip
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(HERE)
PROBE_SOURCE = os.path.join(HERE, "android", "compat-probe.c")

DEFAULT_KERNEL_URL = (
    "https://dl-cdn.alpinelinux.org/alpine/v3.19/releases/x86_64/netboot/vmlinuz-virt"
)
DEFAULT_KERNEL_SHA256 = "ea2e787d9d87de78162575567ac8f685d79fbeece88d38024be6816a341c4f7a"
NEEDED_CONFIG = (
    "CONFIG_ANDROID_BINDER_IPC=y, CONFIG_ANDROID_BINDERFS=y, "
    'CONFIG_ANDROID_BINDER_DEVICES="binder"'
)

EXIT_READY = 0
EXIT_NOT_READY = 1
EXIT_SKIP = 77


# ─── Pure helpers (unit-tested without QEMU) ────────────────────────────────

def parse_probe_output(text):
    """Extracts `PROBE: key=value[:detail]` lines into a dict."""
    result = {}
    for line in text.splitlines():
        if not line.startswith("PROBE:"):
            continue
        body = line[len("PROBE:"):].strip()
        if "=" not in body:
            continue
        key, _, value = body.partition("=")
        if ":" in value:
            status, detail = value.split(":", 1)
            result[key.strip()] = {"status": status.strip(), "detail": detail.strip()}
        else:
            result[key.strip()] = {"status": value.strip(), "detail": ""}
    return result


def classify(probe, require_ready=False):
    """Maps a parsed probe result to (exit code, one-line explanation)."""
    verdict = probe.get("VERDICT", {}).get("status", "")
    if verdict == "READY":
        return EXIT_READY, "kernel contract satisfied (binderfs + cgroup2 + mount namespace)"

    binder = probe.get("binderfs_mount", {})
    if binder.get("status") == "FAIL" and "errno=19" in binder.get("detail", ""):
        message = (
            "kernel has no binderfs (ENODEV); the compatibility container needs "
            + NEEDED_CONFIG
        )
        if require_ready:
            return EXIT_NOT_READY, message
        return EXIT_SKIP, message

    failed = [key for key, value in probe.items() if value.get("status") == "FAIL"]
    if failed:
        return EXIT_NOT_READY, "kernel contract failed: " + ", ".join(sorted(failed))
    return EXIT_NOT_READY, "probe produced no verdict (boot did not reach the probe)"


def newc_archive(files):
    """Builds a newc cpio archive. `files` maps name -> (mode, bytes)."""
    out = bytearray()
    ino = 1
    for name, (mode, data) in files.items():
        name_bytes = name.encode() + b"\0"
        header = "070701" + "".join(
            f"{value:08x}"
            for value in (
                ino,
                mode,
                0,  # uid
                0,  # gid
                1,  # nlink
                0,  # mtime
                len(data),
                0,  # devmajor
                0,  # devminor
                0,  # rdevmajor
                0,  # rdevminor
                len(name_bytes),
                0,  # check
            )
        )
        out += header.encode()
        out += name_bytes
        out += b"\0" * ((4 - (len(header) + len(name_bytes)) % 4) % 4)
        out += data
        out += b"\0" * ((4 - len(data) % 4) % 4)
        ino += 1
    # A well-formed trailer carries its own namesize (the kernel's cpio parser
    # reads it; a zero namesize is malformed even though some kernels tolerate
    # it).
    trailer_name = b"TRAILER!!!\0"
    trailer = "070701" + "".join(
        f"{value:08x}"
        for value in (0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, len(trailer_name), 0)
    )
    name = trailer_name
    out += trailer.encode() + name
    out += b"\0" * ((4 - (len(trailer) + len(name)) % 4) % 4)
    return bytes(out)


def build_qemu_cmd(qemu_bin, kernel_path, initrd_path, memory_mb=512, timeout_seconds=180):
    return [
        qemu_bin,
        "-m",
        str(memory_mb),
        "-kernel",
        kernel_path,
        "-initrd",
        initrd_path,
        "-append",
        "console=ttyS0 panic=-1",
        "-nographic",
        "-no-reboot",
        "-cpu",
        "max",
    ]


def parse_kernel_pin(target_toml_path):
    """Reads the pinned kernel url/sha256 from a target file (best effort)."""
    try:
        with open(target_toml_path, encoding="utf-8") as handle:
            text = handle.read()
    except OSError:
        return None, None
    url = re.search(r'^\s*url\s*=\s*"([^"]+)"', text, re.MULTILINE)
    sha = re.search(r'^\s*sha256\s*=\s*"([0-9a-f]{64})"', text, re.MULTILINE)
    return (url.group(1) if url else None), (sha.group(1) if sha else None)


def find_qemu():
    for candidate in ("qemu-system-x86_64",):
        found = shutil.which(candidate)
        if found:
            return found
    default = os.path.join(
        os.environ.get("ProgramFiles", r"C:\Program Files"), "qemu", "qemu-system-x86_64.exe"
    )
    if os.path.exists(default):
        return default
    return None


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


# ─── Host steps ─────────────────────────────────────────────────────────────

def ensure_kernel(options, workdir):
    if options.kernel:
        path = os.path.abspath(options.kernel)
        if not os.path.isfile(path):
            raise SystemExit(f"kernel not found: {path}")
        return path, None

    url, pin = parse_kernel_pin(os.path.join(TOP, "targets", "qemu-x86_64", "target.toml"))
    url = url or DEFAULT_KERNEL_URL
    pin = pin or DEFAULT_KERNEL_SHA256
    path = os.path.join(workdir, "kernel")
    if not os.path.isfile(path) or sha256_file(path) != pin:
        print(f"==> fetching pinned kernel: {url}")
        urllib.request.urlretrieve(url, path)
    digest = sha256_file(path)
    if digest != pin:
        raise SystemExit(f"kernel checksum mismatch: {digest} != {pin}")
    return path, pin


def compile_probe(workdir, cc):
    if not shutil.which(cc):
        raise SystemExit(f"no C compiler found ({cc}); install gcc or pass --cc")
    out = os.path.join(workdir, "init")
    cmd = [cc, "-static", "-O2", "-o", out, PROBE_SOURCE]
    result = subprocess.run(cmd, capture_output=True, text=True)
    if result.returncode != 0:
        raise SystemExit(f"probe compile failed:\n{result.stderr}")
    return out


def run_qemu(options, kernel, init, workdir):
    initrd = os.path.join(workdir, "probe-initramfs.cpio.gz")
    archive = newc_archive({"init": (0o100755, open(init, "rb").read())})
    with gzip.open(initrd, "wb", compresslevel=9) as handle:
        handle.write(archive)

    qemu = options.qemu or find_qemu()
    if not qemu:
        raise SystemExit("qemu-system-x86_64 not found; install QEMU or pass --qemu")

    cmd = build_qemu_cmd(qemu, kernel, initrd, options.memory_mb, options.timeout)
    print("==> booting:", " ".join(cmd[:6]), "...")
    started = time.time()
    try:
        result = subprocess.run(cmd, capture_output=True, text=True, timeout=options.timeout)
        serial = (result.stdout or "") + (result.stderr or "")
    except subprocess.TimeoutExpired as expired:
        serial = ((expired.stdout or b"").decode(errors="replace") if isinstance(expired.stdout, bytes)
                  else (expired.stdout or ""))
        serial += ((expired.stderr or b"").decode(errors="replace") if isinstance(expired.stderr, bytes)
                   else (expired.stderr or ""))
        print(f"==> QEMU timed out after {options.timeout}s")
    print(f"==> boot finished in {time.time() - started:.1f}s")
    return serial


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--kernel", help="kernel image to boot (default: the repo's pinned kernel)")
    parser.add_argument("--qemu", help="qemu-system-x86_64 binary")
    parser.add_argument("--cc", default="gcc", help="C compiler for the static probe")
    parser.add_argument("--timeout", type=int, default=180, help="QEMU timeout in seconds")
    parser.add_argument("--memory-mb", type=int, default=512)
    parser.add_argument("--workdir", help="keep artifacts here instead of a temp directory")
    parser.add_argument("--keep", action="store_true", help="keep the work directory")
    parser.add_argument(
        "--require-ready",
        action="store_true",
        help="treat 'kernel lacks binderfs' as a failure instead of a skip",
    )
    parser.add_argument("--json", action="store_true", help="print the parsed probe as JSON")
    options = parser.parse_args(argv)

    workdir = options.workdir or tempfile.mkdtemp(prefix="onuron-binderfs-")
    os.makedirs(workdir, exist_ok=True)
    try:
        kernel, pin = ensure_kernel(options, workdir)
        init = compile_probe(workdir, options.cc)
        serial = run_qemu(options, kernel, init, workdir)
        probe = parse_probe_output(serial)
        code, message = classify(probe, options.require_ready)

        if options.json:
            import json

            print(json.dumps(probe, indent=2))
        print()
        print("kernel:", kernel + (f" (sha256 {pin})" if pin else ""))
        for key in (
            "kernel",
            "binderfs_mount",
            "binder_control_open",
            "binder_device_create",
            "binder_device_open",
            "cgroup2",
            "mount_namespace",
            "pid_namespace",
        ):
            if key in probe:
                entry = probe[key]
                detail = f" ({entry['detail']})" if entry["detail"] else ""
                print(f"  {key:22} {entry['status']}{detail}")
        print()
        print("verdict:", message)
        if code == EXIT_SKIP:
            print("skip: this kernel cannot run the container path; not a pass.")
        return code
    finally:
        if options.keep or options.workdir:
            print("artifacts:", workdir)
        else:
            shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
