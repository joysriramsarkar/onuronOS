#!/usr/bin/env python3
"""build/qemu-boot-manifest-test.py — P1-1.1/P1-1.5 boot-manifest gate.

Builds the initramfs with a signed boot manifest (Ed25519, the
TEST-ONLY fixture seed derived at runtime exactly like
build/test_release_signing.py — no key material is stored), then
boots QEMU three times playing the bootloader role:

  1. good image        -> "Boot manifest verified" + boot completes
  2. tampered content  -> content-digest mismatch -> recovery refusal
  3. wrong-key manifest-> signature invalid -> recovery refusal

The kernel command line carries `onuron.initramfs_sha256=<content
digest>` (the bootloader anchor). In QEMU the harness is the
bootloader, so a pass proves the checking code and tamper evidence,
not a hardware root of trust (ADR-0046 honesty rule).

Exit 0 pass / 1 fail / 77 skip (no kernel or QEMU on this host).
Requires the musl binaries to exist (run build/build.py first, as
the other QEMU harnesses' CI jobs do).
"""
import hashlib
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BASE_CMDLINE = "console=ttyS0 init=/init panic=-1 onuron.readiness_ms=45000"
TEST_KEY_LABEL = b"OnuronOS TEST-ONLY-NOT-A-RELEASE-KEY v1"
BOOT_TIMEOUT = 150


def load_mkinitramfs():
    spec = importlib.util.spec_from_file_location(
        "onuron_mkinitramfs", os.path.join(TOP, "build", "mkinitramfs.py"))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def boot_once(kernel, initrd, digest, want, reject):
    """Boot once; return (ok, serial_text). `want`/`reject` may each
    be a marker string or a list of markers: polls until every
    `want` marker is present or any `reject` marker appears (or the
    timeout expires). A single-marker break is wrong for the good
    case, where "Boot manifest verified" precedes boot completion
    by seconds of service startup."""
    append = f"{BASE_CMDLINE} onuron.initramfs_sha256={digest}"
    with tempfile.TemporaryDirectory(prefix="boot-manifest-") as tmp:
        serial = os.path.join(tmp, "serial.log")
        cmd = [
            "qemu-system-x86_64", "-m", "1024", "-smp", "2", "-cpu", "max",
            "-kernel", kernel, "-initrd", initrd,
            "-append", append,
            "-display", "none", "-monitor", "none",
            "-serial", f"file:{serial}",
            "-no-reboot", "-no-shutdown",
        ]
        proc = subprocess.Popen(
            cmd, stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        wants = [want] if isinstance(want, str) else list(want)
        rejects = [reject] if isinstance(reject, str) else list(reject)
        text = ""
        deadline = time.monotonic() + BOOT_TIMEOUT
        try:
            while time.monotonic() < deadline:
                if os.path.exists(serial):
                    with open(serial, errors="replace") as fh:
                        text = fh.read()
                    if all(w in text for w in wants):
                        break
                    if any(r in text for r in rejects):
                        break
                if proc.poll() is not None:
                    break
                time.sleep(2)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait(timeout=10)
        if os.path.exists(serial):
            with open(serial, errors="replace") as fh:
                text = fh.read()
        ok = all(w in text for w in wants) and not any(r in text for r in rejects)
        return ok, text


def main():
    out_dir = os.path.join(TOP, "out", "qemu-x86_64")
    kernel = os.path.join(out_dir, "vmlinuz-virt")
    initrd = os.path.join(out_dir, "nilos-initramfs.cpio.gz")
    staging = os.path.join(out_dir, "rootfs")
    if not os.path.isfile(kernel) or shutil.which("qemu-system-x86_64") is None:
        print("SKIP: no pinned kernel or QEMU on this host")
        return 77

    mk = load_mkinitramfs()
    # nilinit must be rebuilt: mkinitramfs only packages whatever
    # release binaries exist, and a stale nilinit (no verify hook)
    # would boot unverified and fail every case below confusingly.
    cargo = shutil.which("cargo")
    if cargo:
        print("==> rebuilding nilinit (musl release)...")
        built = subprocess.run(
            [cargo, "build", "--release", "--target",
             "x86_64-unknown-linux-musl", "-p", "nilinit"],
            cwd=TOP, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            text=True, timeout=1200)
        if built.returncode != 0:
            print(built.stdout[-3000:])
            print("FAIL: nilinit rebuild failed")
            return 1
    seed = hashlib.sha256(TEST_KEY_LABEL).hexdigest()
    env = dict(os.environ)
    env.update({
        "ONURON_BOOT_SIGN_SEED_HEX": seed,
        "ONURON_BOOT_SIGNER_ID": "TEST-ONLY-NOT-A-RELEASE-KEY",
        "ONURON_BOOT_CMDLINE": BASE_CMDLINE,
        "CI": "true",
    })
    print("==> building signed initramfs (mkinitramfs.py)...")
    build = subprocess.run(
        [sys.executable, os.path.join(TOP, "build", "mkinitramfs.py"),
         "--target", "qemu-x86_64"],
        env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        text=True, timeout=1200)
    if build.returncode != 0:
        print(build.stdout[-3000:])
        print("FAIL: signed initramfs build failed")
        return 1

    manifest_path = os.path.join(staging, "etc", "nilos", "boot-manifest.json")
    with open(manifest_path, encoding="utf-8") as fh:
        manifest = json.load(fh)
    digest = manifest["content_sha256"]
    print(f"==> content_sha256={digest[:16]}… signer={manifest['signer']}")

    failures = []

    ok, text = boot_once(kernel, initrd, digest,
                         ["Boot manifest verified", "Onuron OS boot completed"],
                         "Boot manifest verification failed")
    completed = "Onuron OS boot completed" in text
    print(f"[{'OK' if ok and completed else 'FAIL'}] good image boots verified "
          f"(verified={'Boot manifest verified' in text}, completed={completed})")
    if not (ok and completed):
        failures.append("good")
        print(text[-3000:])

    # Tamper: flip one byte of a shipped binary inside the staging
    # tree, repack (manifest/sig untouched), boot with the original
    # bootloader digest. The live content digest must mismatch.
    victim = os.path.join(staging, "usr", "bin", "nilshell")
    original = open(victim, "rb").read()
    tampered_initrd = os.path.join(tempfile.mkdtemp(prefix="boot-tamper-"), "initrd.gz")
    try:
        with open(victim, "ab") as fh:
            fh.write(b"X")
        with open(tampered_initrd, "wb") as fh:
            fh.write(mk.serialize_initramfs(staging))
        ok, text = boot_once(kernel, tampered_initrd, digest,
                             ["Boot manifest verification failed",
                              "Entering recovery mode"],
                             "Onuron OS boot completed")
        refused = "Entering recovery mode" in text
        print(f"[{'OK' if ok and refused else 'FAIL'}] tampered content refused "
              f"(refused={ok}, recovery={refused})")
        if not (ok and refused):
            failures.append("tamper")
            print(text[-3000:])
    finally:
        with open(victim, "wb") as fh:
            fh.write(original)

    # Wrong key: corrupt the manifest after signing (signer char flip
    # invalidates the Ed25519 signature; content digest excludes the
    # manifest files, isolating the signature check).
    mpath = os.path.join(staging, "etc", "nilos", "boot-manifest.json")
    original_manifest = open(mpath, "rb").read()
    wrongkey_initrd = os.path.join(tempfile.mkdtemp(prefix="boot-wrongkey-"), "initrd.gz")
    try:
        doctored = original_manifest.replace(b"TEST-ONLY", b"TEST-ONLY-X", 1)
        assert doctored != original_manifest
        with open(mpath, "wb") as fh:
            fh.write(doctored)
        with open(wrongkey_initrd, "wb") as fh:
            fh.write(mk.serialize_initramfs(staging))
        ok, text = boot_once(kernel, wrongkey_initrd, digest,
                             ["signature invalid", "Entering recovery mode"],
                             "Onuron OS boot completed")
        print(f"[{'OK' if ok else 'FAIL'}] wrong-key manifest refused (signature invalid)")
        if not ok:
            failures.append("wrongkey")
            print(text[-3000:])
    finally:
        with open(mpath, "wb") as fh:
            fh.write(original_manifest)

    if failures:
        print(f"verdict: FAILED ({', '.join(failures)})")
        return 1
    print("verdict: boot manifest verified for good image; tampered and "
          "wrong-key images refused to recovery (P1-1.1/P1-1.5 QEMU slice)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
