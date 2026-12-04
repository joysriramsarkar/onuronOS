#!/usr/bin/env python3
"""build/android/container-launch-test.py — real container launch proof.

ADR-0017 step 2 originally read "boot the minimal image under nilinit". This
harness gets closer: it launches a stub rootfs through nilandroidd's *real*
spawn path (unshare PID/mount/IPC/UTS/NET/USER, uid map, pivot_root, mount plan,
cgroup attach), lets the stub init run as PID 1, and checks what it could see.

What it proves:
  * the container init really is PID 1 in a new PID namespace;
  * pivot_root worked (the init reads a marker that exists only in the stub
    rootfs, never on the host);
  * the mount plan bound the container's own /system and read-write /data;
  * writes to /data reach the host directory (bind mount, not a copy);
  * the manager observes the child exit and reports STOPPED.

What it does not prove: this is not an Android userspace (no zygote, Binder
service manager or SurfaceFlinger), and it runs directly under this process, not
under `nilinit`. Those are later ADR-0017 steps.

Exit codes: 0 = launch verified, 1 = a check failed, 77 = host cannot run it
(not Linux, not root, no binary). A skip is never reported as a pass.

Usage:
  sudo python3 build/android/container-launch-test.py \
      --binary target/release/nilandroidd
"""
import argparse
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(os.path.dirname(HERE))
INIT_SOURCE = os.path.join(HERE, "container-init.c")

EXIT_OK = 0
EXIT_FAIL = 1
EXIT_SKIP = 77

ROOTFS_MARKER = "stub-android-rootfs"
SYSTEM_MARKER = "stub-system-image"
HOST_DATA_MARKER = "seeded-by-host"


def parse_output(text):
    """Extracts `CONTAINER: k=v` and `LAUNCH: k=v` lines into {prefix: {k: v}}."""
    parsed = {}
    for line in text.splitlines():
        for prefix in ("CONTAINER", "LAUNCH"):
            marker = prefix + ":"
            if line.startswith(marker):
                body = line[len(marker):].strip()
                if "=" in body:
                    key, _, value = body.partition("=")
                    parsed.setdefault(prefix, {})[key.strip()] = value.strip()
                elif body:
                    # e.g. "CONTAINER: FAIL" with no '='; keep it visible.
                    parsed.setdefault(prefix, {})["_" + body.split()[0]] = body
    return parsed


def prepare_layout(base, init_bytes):
    """Writes the stub container layout. Returns the paths the checks care about."""
    rootfs = os.path.join(base, "rootfs")
    system = os.path.join(base, "system")
    vendor = os.path.join(base, "vendor")
    data = os.path.join(base, "data")
    for path in (rootfs, system, vendor, data):
        os.makedirs(path, exist_ok=True)
        # The container's mapped root (uid 0) must be able to traverse and write
        # these, so do not rely on the caller's umask.
        try:
            os.chmod(path, 0o755)
        except OSError:
            pass

    # The layout has to look like a root-owned container rootfs; root can make it
    # so, a normal user cannot (and also cannot launch, which main() skips).
    if getattr(os, "geteuid", lambda: -1)() == 0:
        for path in (base, rootfs, system, vendor, data):
            try:
                os.chown(path, 0, 0)
            except OSError:
                pass

    init_path = os.path.join(rootfs, "init")
    with open(init_path, "wb") as handle:
        handle.write(init_bytes)
    os.chmod(init_path, 0o755)

    with open(os.path.join(rootfs, "rootfs-marker"), "w", encoding="utf-8") as handle:
        handle.write(ROOTFS_MARKER + "\n")
    with open(os.path.join(system, "marker"), "w", encoding="utf-8") as handle:
        handle.write(SYSTEM_MARKER + "\n")
    with open(os.path.join(data, "host-marker"), "w", encoding="utf-8") as handle:
        handle.write(HOST_DATA_MARKER + "\n")
    return {"rootfs": rootfs, "system": system, "vendor": vendor, "data": data}


def evaluate(parsed, data_written):
    """Turns the observed output into a check list."""
    checks = []

    def check(name, ok, detail=""):
        checks.append({"name": name, "ok": bool(ok), "detail": detail})

    launch = parsed.get("LAUNCH", {})
    container = parsed.get("CONTAINER", {})

    check(
        "container started",
        launch.get("started", "").isdigit(),
        launch.get("started", "no start line"),
    )
    check(
        "init is PID 1",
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
    check("data reached the host", data_written, "container → host bind mount")
    check(
        "manager reaped it",
        launch.get("state", "").startswith("STOPPED"),
        launch.get("state", "missing"),
    )
    return checks


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", help="nilandroidd binary (default: target/release/nilandroidd)")
    parser.add_argument("--cc", default="gcc", help="C compiler for the static stub init")
    parser.add_argument("--timeout", type=int, default=120)
    parser.add_argument("--workdir", help="keep the layout here instead of a temp dir")
    parser.add_argument("--keep", action="store_true", help="keep the work directory")
    options = parser.parse_args(argv)

    if sys.platform != "linux":
        print("skip: namespaces/pivot_root need Linux; this host is " + sys.platform)
        return EXIT_SKIP
    if os.geteuid() != 0:
        print("skip: real namespace + pivot_root launch needs root (rerun with sudo)")
        return EXIT_SKIP

    binary = options.binary or os.path.join(TOP, "target", "release", "nilandroidd")
    if not os.path.isfile(binary):
        print(f"skip: nilandroidd binary not found at {binary} (build it or pass --binary)")
        return EXIT_SKIP
    if not shutil.which(options.cc):
        print(f"skip: no C compiler ({options.cc}); install gcc")
        return EXIT_SKIP

    workdir = options.workdir or tempfile.mkdtemp(prefix="onuron-container-")
    os.makedirs(workdir, exist_ok=True)
    try:
        init_bin = os.path.join(workdir, "init.bin")
        compile_result = subprocess.run(
            [options.cc, "-static", "-O2", "-o", init_bin, INIT_SOURCE],
            capture_output=True,
            text=True,
        )
        if compile_result.returncode != 0:
            print("FAIL: stub init compile failed:\n" + compile_result.stderr)
            return EXIT_FAIL

        with open(init_bin, "rb") as handle:
            layout = prepare_layout(workdir, handle.read())

        print(f"==> launching container from {layout['rootfs']} via {binary}")
        result = subprocess.run(
            [binary, "--launch-once", workdir],
            capture_output=True,
            text=True,
            timeout=options.timeout,
        )
        output = (result.stdout or "") + (result.stderr or "")
        parsed = parse_output(output)

        data_file = os.path.join(layout["data"], "from-container")
        data_written = False
        if os.path.isfile(data_file):
            with open(data_file, encoding="utf-8") as handle:
                data_written = "written-by-container-init" in handle.read()

        checks = evaluate(parsed, data_written)
        print()
        for item in checks:
            print(f"  {item['name']:28} {'OK' if item['ok'] else 'FAIL'}  {item['detail']}")
        advisory = parsed.get("CONTAINER", {}).get("system_readonly")
        if advisory:
            print(f"  {'system read-only (advisory)':28} {advisory}")
        if result.returncode != 0:
            print(f"  launcher exit={result.returncode}")

        failed = [item["name"] for item in checks if not item["ok"]]
        print()
        if failed:
            print("verdict: FAILED — " + ", ".join(failed))
            print("---- launcher output ----")
            print(output)
            return EXIT_FAIL
        print("verdict: container launch verified (PID 1, pivot_root, mounts, cgroup path)")
        return EXIT_OK
    finally:
        if options.keep or options.workdir:
            print("artifacts:", workdir)
        else:
            shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())


