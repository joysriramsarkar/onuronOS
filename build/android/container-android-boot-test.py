#!/usr/bin/env python3
"""build/android/container-android-boot-test.py — real Android userspace boot attempt (QEMU).

The stub harness (`container-boot-test.py`) proves nilinit can launch a
container whose init is a test C program. This harness does the same
supervision with a **real** Android userspace: an extracted x86_64
system+vendor image (Waydroid LineageOS 20) baked into the initramfs as
the container layout, launched by nilinit through container-bootstrap →
nilandroidd --launch-once. Android's own /system/bin/init runs as the
container PID 1.

This is an attempt-and-record harness, not a compatibility claim: it
reports how far Android init gets (banner lines, first failures) and
exits 0 only when Android init demonstrably started under supervision.
Reaching "zygote started" would still not be Android compatibility
(no graphics bridge, no binder device wiring proof, no APK) — see
docs/android-compatibility.md.

Exit codes: 0 Android init started, 1 launch failed before that, 77 host
cannot run it (not a pass).

Usage:
  python3 build/android/container-android-boot-test.py \
      --kernel ~/kbuild-binderfs/bzImage \
      --rootfs-dir ~/android-img/system \
      --system-dir ~/android-img/system/system \
      --vendor-dir ~/android-img/vendor

`--rootfs-dir` is the extracted image *root* (the tree containing
`init`, `debug_ramdisk`, `second_stage_resources`, ...). A hand-made
skeleton rootfs is not enough: first-stage init aborts when its
expected root dirs are missing (measured directly as guest PID 1).
The image's own `system/`/`vendor/` subtrees are pruned from the
rootfs walk — the bind mounts provide them.
"""
import argparse
import gzip
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)

import cpio_newc  # noqa: E402  (local helper module next to this file)

BOOTSTRAP_SOURCE = os.path.join(HERE, "container-bootstrap.c")
SERVICES_SRC = os.path.join(TOP, "etc", "nilos", "services.toml")
STUB_BASE = "android-src"
SERVICE_NAME = "android-real"

EXIT_OK = 0
EXIT_FAIL = 1
EXIT_SKIP = 77

# Rootfs entries pruned from the image-root walk: provided by the
# /system and /vendor bind mounts (and their symlinks) at launch.
ROOTFS_PRUNE = {"system", "vendor", "product", "system_ext"}


def tree_entries(src_dir, prune_top=(), owners=None):
    """cpio entries for a whole extracted image tree (files/dirs/symlinks).

    `owners` maps relpath -> {"uid","gid","mode"} from the image
    (extract-image.py --owners); entries become 5-tuples carrying
    uid/gid for the cpio header. Without a manifest entry, uid/gid
    default to 0 and the mode comes from the extracted tree."""
    owners = owners or {}
    entries = []
    for dirpath, dirnames, filenames in os.walk(src_dir):
        dirnames.sort()
        rel = os.path.relpath(dirpath, src_dir)
        if rel == ".":
            dirnames[:] = [d for d in dirnames if d not in prune_top]
        for name in sorted(dirnames + filenames):
            full = os.path.join(dirpath, name)
            arc = name if rel == "." else f"{rel}/{name}"
            st = os.lstat(full)
            own = owners.get(arc)
            uid = own["uid"] if own else 0
            gid = own["gid"] if own else 0

            def mode_with(type_bits, fallback):
                perm = own["mode"] if own else (st.st_mode & fallback)
                return type_bits | perm

            if stat.S_ISLNK(st.st_mode):
                e = cpio_newc.symlink_entry(arc, os.readlink(full))
                entries.append((e[0], mode_with(stat.S_IFLNK, 0o777), e[2], uid, gid))
            elif stat.S_ISDIR(st.st_mode):
                entries.append((cpio_newc.os_path(arc), mode_with(stat.S_IFDIR, 0o777), b"", uid, gid))
            elif stat.S_ISREG(st.st_mode):
                # Lazy file source: the tree is multi-GB; materialising
                # every body in RAM OOMs a small dev host (measured).
                # write_entries_gz streams these from disk.
                entries.append((cpio_newc.os_path(arc), mode_with(stat.S_IFREG, 0o7777), ("__file__", full), uid, gid))
            # device nodes/fifos in an image tree are not carried; the
            # container creates its own /dev entries deliberately.
    return entries


def android_entries(rootfs_dir, system_dir, vendor_dir, bootstrap_bytes, services_text, diagnostic_launcher=False, owners_by_tree=None):
    # Parent dirs must exist as entries: the kernel initramfs unpacker
    # aborts the whole unpack at the first entry whose parent is missing
    # (measured: no error line, base system boots, tail entries absent).
    entries = [
        cpio_newc.dir_entry(STUB_BASE),
        cpio_newc.dir_entry(f"{STUB_BASE}/system"),
        cpio_newc.dir_entry(f"{STUB_BASE}/vendor"),
        cpio_newc.dir_entry(f"{STUB_BASE}/rootfs"),
    ]
    # Real image root as the container rootfs (pruned of the subtrees
    # the bind mounts provide). Its `init` symlink is replaced by a
    # file copy: nilandroidd's host-side probe needs an executable
    # init under rootfs, and the interpreter resolves inside the
    # container from the /system bind mount.
    owners_by_tree = owners_by_tree or {}
    for entry in tree_entries(rootfs_dir, prune_top=ROOTFS_PRUNE, owners=owners_by_tree.get("rootfs")):
        name, mode, body = entry[0], entry[1], entry[2]
        if name == "init":
            continue
        entries.append((f"{STUB_BASE}/rootfs/{name}", mode, body, *entry[3:]))
    if diagnostic_launcher:
        # /init is a diagnostic front-end that probes then execs init.
        launcher_src = os.path.join(HERE, "container-launcher.c")
        with tempfile.TemporaryDirectory(prefix="onuron-launcher-") as td:
            launcher_bin = os.path.join(td, "container-launcher")
            subprocess.run(["gcc", "-static", "-O2", "-o", launcher_bin, launcher_src], check=True)
            with open(launcher_bin, "rb") as handle:
                init_body = handle.read()
    else:
        with open(os.path.join(system_dir, "bin", "init"), "rb") as handle:
            init_body = handle.read()
    init_own = (owners_by_tree.get("system") or {}).get("bin/init")
    init_entry = cpio_newc.file_entry(f"{STUB_BASE}/rootfs/init", init_body, 0o100755)
    if init_own and not diagnostic_launcher:
        entries.append((init_entry[0], init_entry[1], init_entry[2], init_own["uid"], init_own["gid"]))
    else:
        entries.append(init_entry)
    entries.append(cpio_newc.dir_entry(f"{STUB_BASE}/data"))
    entries.append(cpio_newc.file_entry("usr/bin/container-bootstrap", bootstrap_bytes, 0o100755))
    entries.append(cpio_newc.file_entry("etc/nilos/services.toml", services_text.encode()))
    for prefix, src in (("system", system_dir), ("vendor", vendor_dir)):
        for entry in tree_entries(src, owners=owners_by_tree.get(prefix)):
            name, mode, body = entry[0], entry[1], entry[2]
            entries.append((f"{STUB_BASE}/{prefix}/{name}", mode, body, *entry[3:]))
    return entries


def write_entries_gz(path, entries):
    """Stream entries [(name, mode, bytes | ("__file__", path))] as a
    gzip-compressed newc archive without holding bodies in RAM.
    Header layout mirrors cpio_newc.write_newc exactly."""
    ino = 1

    def header(name, mode, size, uid=0, gid=0):
        name_bytes = name.encode("utf-8") + b"\0"
        hdr = cpio_newc.MAGIC + b"".join(
            f"{v:08x}".encode()
            for v in (ino, mode, uid, gid, 1, 0, size, 0, 0, 0, 0, len(name_bytes), 0)
        )
        pad = b"\0" * (cpio_newc._align4(len(hdr) + len(name_bytes)) - (len(hdr) + len(name_bytes)))
        return hdr + name_bytes + pad

    def pad4(out, size):
        n = cpio_newc._align4(size) - size
        if n:
            out.write(b"\0" * n)

    with open(path, "wb") as raw:
        with gzip.GzipFile(filename="", mode="wb", fileobj=raw, compresslevel=6) as out:
            for entry in entries:
                name, mode, body = entry[0], entry[1], entry[2]
                uid, gid = (entry[3], entry[4]) if len(entry) > 4 else (0, 0)
                if isinstance(body, tuple):  # ("__file__", path)
                    size = os.path.getsize(body[1])
                    out.write(header(name, mode, size, uid, gid))
                    with open(body[1], "rb") as handle:
                        while True:
                            chunk = handle.read(1 << 20)
                            if not chunk:
                                break
                            out.write(chunk)
                else:
                    out.write(header(name, mode, len(body), uid, gid))
                    out.write(body)
                    size = len(body)
                pad4(out, size)
                ino += 1
            # trailer
            tname = b"TRAILER!!!\0"
            thdr = cpio_newc.MAGIC + b"".join(
                f"{v:08x}".encode() for v in (0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, len(tname), 0)
            )
            out.write(thdr + tname)
            pad4(out, len(thdr) + len(tname))


def services_with_android(repo_services_text, display_bridge=False):
    bridge = " --display-bridge" if display_bridge else ""
    entry = (
        "\n[[services]]\n"
        f'name = "{SERVICE_NAME}"\n'
        f'exec = "/usr/bin/container-bootstrap --allow-no-userns --no-copy{bridge}"\n'
        'restart = "never"\n'
    )
    return repo_services_text.rstrip() + "\n" + entry


def find_qemu():
    found = shutil.which("qemu-system-x86_64")
    if found:
        return found
    return None


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--kernel", default=os.path.expanduser("~/kbuild-binderfs/bzImage"))
    parser.add_argument(
        "--initramfs",
        default=os.path.join(TOP, "out", "qemu-x86_64", "nilos-initramfs.cpio.gz"),
    )
    parser.add_argument("--rootfs-dir", required=True, help="extracted image root tree (outer system.img root)")
    parser.add_argument("--system-dir", required=True, help="extracted Android system/ tree (inner partition)")
    parser.add_argument("--vendor-dir", required=True, help="extracted Android vendor/ tree")
    parser.add_argument("--rootfs-owners", help="owners manifest JSON for the rootfs tree (extract-image.py --owners)")
    parser.add_argument("--system-owners", help="owners manifest JSON for the system tree")
    parser.add_argument("--vendor-owners", help="owners manifest JSON for the vendor tree")
    parser.add_argument("--qemu")
    parser.add_argument("--cc", default="gcc")
    parser.add_argument("--timeout", type=int, default=300)
    # 8 GiB default is load-bearing: at 4 GiB the kernel initramfs
    # unpacker stops mid-archive (~1.8 GiB of ramfs: compressed initrd
    # buffer + unpacked files exceed guest RAM) and silently boots a
    # partial rootfs — the vendor block never lands (measured).
    parser.add_argument("--memory-mb", type=int, default=8192)
    parser.add_argument("--diagnostic-launcher", action="store_true",
                        help="bake container-launcher.c as rootfs /init (probes, then execs Android init)")
    parser.add_argument("--display-bridge", action="store_true",
                        help="opt-in: nilandroidd spawns the host Wayland compositor and binds its socket into the container (Waydroid hwcomposer)")
    parser.add_argument("--workdir", help="keep the boot image + serial log here")
    parser.add_argument("--keep", action="store_true")
    options = parser.parse_args(argv)

    if sys.platform != "linux":
        print("skip: needs QEMU on Linux (run it in WSL/CI); host is " + sys.platform)
        return EXIT_SKIP
    for path, what in (
        (options.kernel, "binderfs kernel"),
        (options.initramfs, "initramfs"),
        (options.rootfs_dir, "Android image root"),
        (os.path.join(options.system_dir, "bin", "init"), "Android system image"),
        (options.vendor_dir, "Android vendor image"),
    ):
        if not os.path.exists(path):
            print(f"skip: {what} missing at {path}")
            return EXIT_SKIP
    if not shutil.which(options.cc):
        print(f"skip: no C compiler ({options.cc})")
        return EXIT_SKIP
    qemu = options.qemu or find_qemu()
    if not qemu:
        print("skip: qemu-system-x86_64 not found")
        return EXIT_SKIP

    workdir = options.workdir or tempfile.mkdtemp(prefix="onuron-android-boot-")
    os.makedirs(workdir, exist_ok=True)
    try:
        bootstrap_bin = os.path.join(workdir, "container-bootstrap")
        compiled = subprocess.run(
            [options.cc, "-static", "-O2", "-o", bootstrap_bin, BOOTSTRAP_SOURCE],
            capture_output=True,
            text=True,
        )
        if compiled.returncode != 0:
            print("FAIL: bootstrap compile failed:\n" + compiled.stderr)
            return EXIT_FAIL
        with open(bootstrap_bin, "rb") as handle:
            bootstrap_bytes = handle.read()

        with open(options.initramfs, "rb") as handle:
            base_entries = cpio_newc.read_newc(gzip.decompress(handle.read()))
        names = {name for name, _, _ in base_entries}
        for required in ("init", "usr/bin/nilinit", "usr/bin/nilandroidd"):
            if required not in names:
                print(f"skip: initramfs has no {required}; rebuild it (mkinitramfs.py)")
                return EXIT_SKIP

        with open(SERVICES_SRC, encoding="utf-8") as handle:
            services_text = services_with_android(handle.read(), options.display_bridge)

        print("==> baking Android tree into initramfs (this takes a while)...")
        def load_owners(path):
            if not path:
                return None
            with open(path, encoding="utf-8") as fh:
                return json.load(fh)

        owners_by_tree = {
            "rootfs": load_owners(options.rootfs_owners),
            "system": load_owners(options.system_owners),
            "vendor": load_owners(options.vendor_owners),
        }
        merged = cpio_newc.merge(
            base_entries,
            android_entries(
                options.rootfs_dir,
                options.system_dir,
                options.vendor_dir,
                bootstrap_bytes,
                services_text,
                diagnostic_launcher=options.diagnostic_launcher,
                owners_by_tree=owners_by_tree,
            ),
        )
        boot_initrd = os.path.join(workdir, "android-initramfs.cpio.gz")
        write_entries_gz(boot_initrd, merged)
        print(f"==> initramfs: {os.path.getsize(boot_initrd) / 1e6:.0f} MB")

        cmd = [
            qemu,
            "-m",
            str(options.memory_mb),
            "-kernel",
            options.kernel,
            "-initrd",
            boot_initrd,
            "-append",
            # selinux=0 (kernel-level) on top of nilinit's onuron.selinux=off:
            # container-bootstrap runs in init_t and the OnuronOS policy
            # denies it lnk_file create on tmpfs (measured AVC), which
            # aborts the layout copy. Bring-up attempt only; Android init
            # loads its own policy inside the container. Product images
            # must not use selinux=0.
            # printk.devkmsg=on: /dev/kmsg writes are otherwise
            # per-opener ratelimited (5s/10) regardless of the
            # printk_ratelimit sysctl, hiding init's trailing logs.
            "console=ttyS0 panic=-1 onuron.readiness_ms=45000 onuron.selinux=off selinux=0 printk.devkmsg=on androidboot.hardware=waydroid_x86_64",
            "-nographic",
            "-no-reboot",
            "-cpu",
            "max",
            "-smp",
            "4",
        ]
        print("==> booting; Android init output goes to the serial log")
        # Poll the serial output and stop QEMU as soon as nilandroidd
        # reports the container's final state — otherwise a container
        # that exited in seconds leaves the guest idling to timeout.
        serial = ""
        # errors="replace": guest output can contain raw bytes (boot
        # animation frames on the serial console crashed the harness
        # with UnicodeDecodeError once the boot got far enough).
        proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")
        try:
            assert proc.stdout is not None
            import time

            deadline = time.time() + options.timeout
            while time.time() < deadline:
                if proc.poll() is not None:
                    break
                line = proc.stdout.readline()
                if not line:
                    continue
                serial += line
                if "LAUNCH: state=" in line:
                    # give Android init a brief grace window for late lines
                    time.sleep(3)
                    proc.terminate()
                    break
            else:
                print(f"==> QEMU stopped at the {options.timeout}s timeout")
                proc.terminate()
            try:
                rest, _ = proc.communicate(timeout=15)
                serial += rest or ""
            except subprocess.TimeoutExpired:
                proc.kill()
                rest, _ = proc.communicate()
                serial += rest or ""
        finally:
            if proc.poll() is None:
                proc.kill()

        log_path = os.path.join(workdir, "serial.log")
        with open(log_path, "w", encoding="utf-8", errors="replace") as handle:
            handle.write(serial)

        checks = []

        def check(name, ok, detail=""):
            checks.append({"name": name, "ok": bool(ok), "detail": detail})

        check("nilinit booted (PID 1)", "Run /init as init process" in serial or "[nilinit" in serial, "serial console")
        check("boot completed with core services", "Onuron OS boot completed" in serial)
        started = None
        for line in serial.splitlines():
            if line.startswith("LAUNCH: started="):
                started = line.split("=", 1)[1].strip()
        check("nilandroidd launched container", started is not None, f"pid={started or 'missing'}")
        # Android init's own first-stage banner (klog line). If init never
        # got that far, its failure lines still land in the log excerpt.
        banner = [ln for ln in serial.splitlines() if "first stage" in ln]
        check("Android init first stage started", bool(banner), banner[0][:110] if banner else "no banner in serial")
        zygote = [ln for ln in serial.splitlines() if "zygote" in ln.lower()]
        check("zygote mentioned (informational)", bool(zygote), zygote[0][:110] if zygote else "not reached")

        print()
        for item in checks:
            print(f"  {item['name']:38} {'OK' if item['ok'] else 'FAIL'}  {item['detail']}")
        print()
        hard = [c["name"] for c in checks if not c["ok"] and "informational" not in c["name"]]
        late = [ln for ln in serial.splitlines() if "init:" in ln or "SELinux" in ln][-25:]
        print("---- Android init lines (tail) ----")
        print("\n".join(late) if late else "(none)")
        print(f"---- full serial log: {log_path} ----")
        if hard:
            print("verdict: FAILED before Android init started — " + ", ".join(hard))
            return EXIT_FAIL
        print("verdict: Android init started under nilinit supervision (see log for how far it got)")
        return EXIT_OK
    finally:
        if options.keep or options.workdir:
            print("artifacts:", workdir)
        else:
            shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
