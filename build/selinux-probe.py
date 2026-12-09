#!/usr/bin/env python3
"""build/selinux-probe.py — does this kernel really support SELinux?

`nilinit` already refuses to boot unenforced when a policy is shipped, and
`security/selinux/build.sh` compiles the policy. What has never been proven is
the kernel contract: can the pinned QEMU kernel mount `selinuxfs`, load
`policy.33`, be switched to enforcing, and store a `security.selinux` xattr?

This harness boots `build/selinux/selinux-probe.c` as a static PID 1 with the
compiled policy inside the initramfs and reports what the kernel did:

  READY            -> exit 0
  NO_SELINUX       -> exit 77 (skipped) and names the config symbols to add;
                      `--require-ready` turns that into exit 1
  LOAD/ENFORCE/XATTR failure -> exit 1

It never prints a successful boot it did not observe. The product image's own
enforcing boot is a separate harness; this one only answers the kernel
question, which is the prerequisite.
"""
import argparse
import gzip
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(HERE)
PROBE_SOURCE = os.path.join(HERE, "selinux", "selinux-probe.c")
BUILD_SH = os.path.join(TOP, "security", "selinux", "build.sh")
NEEDED_CONFIG = (
    "CONFIG_SECURITY_SELINUX=y, CONFIG_SECURITY_SELINUX_BOOTPARAM=y, "
    "CONFIG_SECURITYFS=y, CONFIG_AUDIT=y, CONFIG_TMPFS_XATTR=y"
)

EXIT_READY = 0
EXIT_NOT_READY = 1
EXIT_SKIP = 77


def _load_binder_probe():
    """Reuse the QEMU/cpio helpers instead of keeping a second implementation."""
    path = os.path.join(HERE, "binderfs-probe.py")
    spec = importlib.util.spec_from_file_location("binderfs_probe", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def parse_probe_output(text):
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
    verdict = probe.get("VERDICT", {}).get("status", "")
    if verdict == "READY":
        return EXIT_READY, "SELinux is available: policy loaded, enforcing, xattr written"

    mount = probe.get("selinuxfs_mount", {})
    if mount.get("status") == "FAIL":
        detail = mount.get("detail", "")
        message = (
            "kernel has no SELinux: selinuxfs mount failed (%s); needs %s"
            % (detail or "no detail", NEEDED_CONFIG)
        )
        return (EXIT_NOT_READY if require_ready else EXIT_SKIP), message

    failed = [key for key, value in probe.items() if value.get("status") == "FAIL"]
    if failed:
        return EXIT_NOT_READY, "SELinux contract failed: " + ", ".join(sorted(failed))
    return EXIT_NOT_READY, "probe produced no verdict (boot did not reach the probe)"


def compile_probe(workdir, cc):
    if not shutil.which(cc):
        raise SystemExit(f"no C compiler found ({cc}); install gcc or pass --cc")
    out = os.path.join(workdir, "init")
    result = subprocess.run(
        [cc, "-static", "-O2", "-o", out, PROBE_SOURCE],
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        raise SystemExit(f"probe compile failed:\n{result.stderr}")
    return out


def build_policy(workdir):
    """Compiles the real policy with the real build script."""
    rootfs = os.path.join(workdir, "policy-root")
    result = subprocess.run(
        ["bash", BUILD_SH, rootfs], capture_output=True, text=True
    )
    policy = os.path.join(rootfs, "etc", "selinux", "targeted", "policy", "policy.33")
    if result.returncode != 0 or not os.path.isfile(policy):
        raise SystemExit(
            "could not compile the SELinux policy:\n"
            + (result.stdout or "")
            + (result.stderr or "")
        )
    with open(policy, "rb") as handle:
        return handle.read()


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--kernel", help="kernel image to boot (default: the repo's pinned kernel)")
    parser.add_argument("--qemu", help="qemu-system-x86_64 binary")
    parser.add_argument("--cc", default="gcc", help="C compiler for the static probe")
    parser.add_argument("--timeout", type=int, default=180, help="QEMU timeout in seconds")
    parser.add_argument("--append", default="console=ttyS0 panic=-1",
                        help="extra kernel cmdline (default: console=ttyS0 panic=-1)")
    parser.add_argument("--require-ready", action="store_true", help="treat a kernel without SELinux as a failure")
    options = parser.parse_args(argv)

    binder = _load_binder_probe()
    workdir = tempfile.mkdtemp(prefix="onuron-selinux-probe-")
    try:
        kernel, pin = binder.ensure_kernel(
            argparse.Namespace(kernel=options.kernel), workdir
        )
        print(f"==> kernel: {kernel}" + (f" (sha256 {pin[:16]}...)" if pin else ""))
        policy = build_policy(workdir)
        print(f"==> policy: {len(policy)} bytes")
        init = compile_probe(workdir, options.cc)

        initrd = os.path.join(workdir, "selinux-probe.cpio.gz")
        archive = binder.newc_archive(
            {
                "init": (0o100755, open(init, "rb").read()),
                "policy.33": (0o100644, policy),
            }
        )
        with gzip.open(initrd, "wb", compresslevel=9) as handle:
            handle.write(archive)

        qemu = options.qemu or binder.find_qemu()
        if not qemu:
            raise SystemExit("qemu-system-x86_64 not found; install QEMU or pass --qemu")
        cmd = binder.build_qemu_cmd(qemu, kernel, initrd, 512, options.timeout)
        # build_qemu_cmd hardcodes a minimal append; replace it when the caller
        # needs to reproduce a real image's cmdline (root=, rootfstype=, …).
        if options.append:
            idx = cmd.index("-append")
            cmd[idx + 1] = options.append
        print("==> booting:", " ".join(cmd[:6]), "...")
        started = time.time()
        try:
            result = subprocess.run(cmd, capture_output=True, text=True, timeout=options.timeout)
            serial = (result.stdout or "") + (result.stderr or "")
        except subprocess.TimeoutExpired as expired:
            serial = ((expired.stdout or "") if isinstance(expired.stdout, str)
                      else (expired.stdout or b"").decode(errors="replace"))
            serial += ((expired.stderr or "") if isinstance(expired.stderr, str)
                       else (expired.stderr or b"").decode(errors="replace"))
            print(f"==> QEMU timed out after {options.timeout}s")
        print(f"==> boot finished in {time.time() - started:.1f}s")

        probe = parse_probe_output(serial)
        for key in sorted(probe):
            value = probe[key]
            print(f"  {key:<18} {value['status']:<6} {value['detail']}".rstrip())
        code, message = classify(probe, options.require_ready)
        if code != EXIT_READY:
            # The kernel's own reason for a rejected policy is in its log; keep
            # it next to the verdict instead of hiding it behind PROBE lines.
            interesting = [
                line for line in serial.splitlines()
                if ("SELinux" in line or "selinux" in line or "audit" in line.lower())
                and "PROBE:" not in line
            ]
            if interesting:
                print("==> kernel audit/SELinux lines:")
                for line in interesting[-20:]:
                    print("   ", line.strip())
        print(("[OK] " if code == EXIT_READY else "[SKIP] " if code == EXIT_SKIP else "[FAIL] ") + message)
        if code == EXIT_SKIP:
            print("       The pinned Alpine kernel has no SELinux. Build one with")
            print("       `bash build/selinux/build-selinux-kernel.sh` and pass --kernel.")
        return code
    finally:
        shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
