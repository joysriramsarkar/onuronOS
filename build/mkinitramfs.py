#!/usr/bin/env python3
"""
build/mkinitramfs.py — Onuron OS Standalone Initramfs & Image Generator
Creates a Linux-compatible SVR4 (070701) cpio.gz initramfs for QEMU x86_64 boot.
Runs completely cross-platform without requiring external 'cpio' or 'mknod'.
"""

import os
import re
import sys
import gzip
import hashlib
import io
import shutil
import struct
import subprocess
import tempfile
import urllib.request
import argparse
import json

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

try:
    import target_registry
except ImportError:
    try:
        from . import target_registry
    except (ImportError, ValueError):
        sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
        import target_registry


def _load_arch_config(target_name, default_initrd):
    canonical = target_registry.resolve_target(target_name, warn=False)
    cfg = target_registry.load_target(canonical, warn=False)
    out_dir = target_registry.get_target_output_dir(canonical)
    kernel_sec = cfg.get("kernel", {})
    target_sec = cfg.get("target", {})
    return {
        "canonical_target": canonical,
        "out_dir": out_dir,
        "kernel_name": kernel_sec.get("name", "vmlinuz-lts"),
        "kernel_url": kernel_sec.get("url", ""),
        "kernel_sha256": kernel_sec.get("sha256", ""),
        "target_triple": target_sec.get("target_triple", ""),
        "initrd_name": default_initrd,
    }


ARCH_CONFIGS = {
    "x86_64": _load_arch_config("qemu-x86_64", "nilos-initramfs.cpio.gz"),
    "aarch64": _load_arch_config("qemu-aarch64", "initramfs.cpio.gz"),
}

# Default authoritative canonical globals for tests
OUT = ARCH_CONFIGS["x86_64"]["out_dir"]
ROOTFS = os.path.join(OUT, "rootfs")
KERNEL_PATH = os.path.join(OUT, ARCH_CONFIGS["x86_64"]["kernel_name"])
INITRD_PATH = os.path.join(OUT, "nilos-initramfs.cpio.gz")
KERNEL_URL = ARCH_CONFIGS["x86_64"]["kernel_url"]

STORAGE_MODULE_NAMES = [
    "virtio_blk.ko",
    "crc32c_generic.ko",
    "libcrc32c.ko",
    "crc16.ko",
    "mbcache.ko",
    "jbd2.ko",
    "ext4.ko",
]

# Every binary the image MUST contain. Rule: anything nilinit may exec from
# etc/nilos/services.toml must be here, or the daemon is silently unavailable on
# a clean image (nilinit only logs "Service ... not available"). A missing entry
# is fatal: prepare_rootfs() refuses to package before it wipes the rootfs, and
# main() exits non-zero, so a renamed or broken binary cannot vanish behind an
# [OK]. A new daemon or app binary must be added to this list;
# build/test_mkinitramfs.py enforces the services.toml subset. Do not list a
# library crate (runtime/nilrt) here: cargo produces no executable with that
# name and a missing entry would now fail the image build.
SHIPPED_BINS = [
    "nilinit", "nild", "nilkeyd", "nilbus", "nilshell",
    "inputd", "netd", "audiod", "powerd", "notifyd", "nilpkg",
    "telephonyd", "camerad", "nilupd", "nilwdt", "authd", "ntpd",
    "settings", "oobe", "hello", "launcher", "nilimed", "nilttsd",
    "logd", "clipd", "btd", "vpnd", "thermald", "alarmd",
    "userd", "crashd", "nilandroidd", "nilinstall", "nilup", "nilperf",
    "nilsoak", "nilrt-sandbox-helper", "nilselinux", "nilipcprobe", "nilapp-probe",
    "appcheck",
    "backupd", "dnsd", "mediad", "nilsr", "nilstore", "niltrace",
    "nilc", "nilrt-launch", "nilrecovery",
    "a11y", "backup", "bluetooth", "browser", "calculator", "camera",
    "display", "files", "language", "messages", "music", "notes",
    "phone", "security", "sound", "sysupdate", "vpn", "wifi",
]

# Explicitly optional extras: demos and developer tools that no supervised
# service and no documented boot flow depends on. A missing optional binary is a
# [WARN] and a manifest record (`optional_not_installed`), never a failed image.
# A service binary must never live here: test_mkinitramfs.py asserts
# SHIPPED_BINS and OPTIONAL_BINS are disjoint and that no services.toml exec is
# optional. Demos that are currently backlogged (lockscreen, nilfastbootd, …)
# are listed so their absence is reported instead of silently skipped.
OPTIONAL_BINS = [
    "animdemo", "bootsplash", "bridgedemo", "busdemo", "camdemo",
    "clockwidget", "halctl", "lockscreen", "nilfastbootd", "nilverify",
    "present_demo", "touch_compositor", "wayland_compositor",
    "wayland_surface_producer",
]

# Binaries that are shipped but not supervised by nilinit: PID 1 itself, package
# and update tools, the sandbox helper, recovery, and the launcher/UI apps.
# SHIPPED_BINS must equal exactly the services.toml set plus this list; the test
# suite asserts the equality in both directions, so a daemon cannot be dropped
# from supervision or a tool silently forgotten.
REQUIRED_NON_SERVICE_BINS = [
    "nilinit", "nilpkg", "settings", "oobe", "hello", "launcher",
    "nilinstall", "nilup", "nilsoak", "nilrt-sandbox-helper", "nilselinux",
    "nilipcprobe", "nilapp-probe", "appcheck",
    "nilc", "nilrt-launch", "nilrecovery",
    "a11y", "backup", "bluetooth", "browser", "calculator", "camera",
    "display", "files", "language", "messages", "music", "notes",
    "phone", "security", "sound", "sysupdate", "vpn", "wifi",
]

SERVICES_TOML = os.path.join(TOP, "etc", "nilos", "services.toml")


class MissingRequiredBinaries(RuntimeError):
    """A required binary is absent from the cargo output; no image is written."""

    def __init__(self, missing, release_dir, fallback_dir=None, fallback_allowed=False):
        self.missing = tuple(missing)
        self.release_dir = release_dir
        lines = [
            f"{len(self.missing)} required initramfs binaries are missing; refusing "
            "to package an incomplete image:",
        ]
        for name in self.missing:
            expected = os.path.join(release_dir, name)
            if fallback_allowed and fallback_dir:
                expected += f" (or host fallback {os.path.join(fallback_dir, name)})"
            lines.append(f"  {name}: expected {expected}")
        lines.append(
            "Run 'cargo build --release --workspace' (or with the target triple) "
            "before packaging the initramfs."
        )
        super().__init__("\n".join(lines))


def load_supervised_bins(services_path=None):
    """Return the binary basenames nilinit execs, parsed from services.toml.

    This is the runtime half of the packaging contract: every name returned here
    must also be in ``SHIPPED_BINS`` or the service fails at boot with only a
    logged "not available". ``prepare_rootfs`` refuses to package such an image.
    """
    path = services_path or SERVICES_TOML
    with open(path, encoding="utf-8") as handle:
        text = handle.read()
    execs = re.findall(r'exec = "([^"]+)"', text)
    if not execs:
        raise RuntimeError(
            f"{path} declares no exec entries; refusing to package an image "
            "nilinit has nothing to supervise"
        )
    # `exec` may carry arguments ("/usr/bin/nilupd daemon"); the shipped binary
    # is the first token, not the whole command line.
    return sorted({os.path.basename(exec_path.split()[0]) for exec_path in execs})


def release_dirs(arch, allow_host_fallback=False):
    """Return ``(primary, fallback, fallback_allowed)`` cargo output directories."""
    norm_arch = "aarch64" if arch in ("aarch64", "arm64") else "x86_64"
    triple = ARCH_CONFIGS[norm_arch]["target_triple"]
    primary = os.path.join(TOP, "target", triple, "release")
    fallback = os.path.join(TOP, "target", "release")
    # A host-fallback copy into an aarch64 image is prohibited unless a test
    # explicitly opts in (it would boot the wrong machine code).
    return primary, fallback, (norm_arch == "x86_64") or allow_host_fallback


def resolve_binaries(names, release_dir, fallback_dir, fallback_allowed):
    """Map each name to ``(source_path, source_label)`` or ``None`` when absent."""
    resolved = {}
    for name in names:
        primary = os.path.join(release_dir, name)
        fallback = os.path.join(fallback_dir, name)
        if os.path.isfile(primary):
            resolved[name] = (primary, "musl")
        elif fallback_allowed and os.path.isfile(fallback):
            resolved[name] = (fallback, "host-fallback")
        else:
            resolved[name] = None
    return resolved


def _install_binary(name, source, label, target_rootfs, arch):
    """Copy one binary to ``usr/bin``+``bin`` and return its manifest record."""
    elf_type = validate_elf_architecture(source, arch)
    target_path = os.path.join(target_rootfs, "usr", "bin", name)
    shutil.copy2(source, target_path)
    shutil.copy2(source, os.path.join(target_rootfs, "bin", name))
    return {
        "path": f"usr/bin/{name}",
        # Hash the packaged bytes, not the source: the manifest describes the
        # image, and a copy that changed on the way in would be visible here.
        "sha256": compute_file_sha256(target_path),
        "elf_machine": elf_type or "script/native",
        "source": label,
        "installed": True,
        "present": True,
        "status": "installed",
    }


def provision_storage_modules(arch, rootfs_dir, out_dir):
    """Ensure kernel storage modules (virtio_blk and ext4 stack) are present in rootfs."""
    norm_arch = "aarch64" if arch in ("aarch64", "arm64") else "x86_64"
    dest_dir = os.path.join(rootfs_dir, "lib", "modules", "storage")
    os.makedirs(dest_dir, exist_ok=True)

    missing = [m for m in STORAGE_MODULE_NAMES if not os.path.exists(os.path.join(dest_dir, m))]
    if not missing:
        return

    modloop_path = os.path.join(out_dir, "modloop-virt")
    if not os.path.exists(modloop_path) or os.path.getsize(modloop_path) < 1000000:
        url = f"https://dl-cdn.alpinelinux.org/alpine/v3.19/releases/{norm_arch}/netboot/modloop-virt"
        print(f"==> Fetching Alpine kernel storage modules ({norm_arch}) from:\n    {url}")
        try:
            urllib.request.urlretrieve(url, modloop_path)
        except Exception as exc:
            print(f"[WARN] Failed downloading modloop-virt ({exc}); checking existing modules...")
            return

    try:
        unsquashfs_bin = shutil.which("unsquashfs")
        if unsquashfs_bin:
            with tempfile.TemporaryDirectory() as tmp_sq:
                subprocess.run(
                    [unsquashfs_bin, "-f", "-d", tmp_sq, modloop_path],
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    check=False,
                )
                for root, _, files in os.walk(tmp_sq):
                    for f in files:
                        if f in STORAGE_MODULE_NAMES:
                            shutil.copy(os.path.join(root, f), os.path.join(dest_dir, f))
        else:
            try:
                from PySquashfsImage import SquashFsImage
                def _collect_entries(entry):
                    if hasattr(entry, "iter"):
                        for child in entry.iter():
                            yield from _collect_entries(child)
                    else:
                        yield entry

                with open(modloop_path, "rb") as f:
                    img = SquashFsImage(f)
                    for item in _collect_entries(img.root):
                        if getattr(item, "name", "") in STORAGE_MODULE_NAMES:
                            target = os.path.join(dest_dir, item.name)
                            with open(target, "wb") as out:
                                out.write(item.read_bytes())
            except ImportError:
                print("[WARN] Neither unsquashfs nor PySquashfsImage available; cannot unpack modloop-virt.")
    except Exception as exc:
        print(f"[WARN] Could not extract storage modules from {modloop_path}: {exc}")

    extracted = [m for m in STORAGE_MODULE_NAMES if os.path.exists(os.path.join(dest_dir, m))]
    if len(extracted) == len(STORAGE_MODULE_NAMES):
        print(f"[OK] Storage kernel modules provisioned in {dest_dir} ({', '.join(extracted)})")
    else:
        print(f"[WARN] Partial storage modules provisioned: {extracted}")


# ---------------------------------------------------------------------------
# Boot manifest (P1-1.1, ADR-0046 slice 1): tamper-evident initramfs/kernel/
# cmdline digests, Ed25519-signed at build time and verified by nilinit when
# the bootloader passes onuron.initramfs_sha256= on the kernel command line.
# Signing happens here (build time only); verification is ed25519-dalek in
# nilinit. The signer below is the compact RFC 8032 construction (stdlib
# hashlib only), pinned by RFC 8032 test vectors in build/test_mkinitramfs.py
# and cross-checked against dalek by the QEMU harness. No seed env var means
# no manifest is embedded and behaviour is unchanged.
# ---------------------------------------------------------------------------

BOOT_MANIFEST_FILES = (
    "etc/nilos/boot-manifest.json",
    "etc/nilos/boot-manifest.sig",
)
# "root" is excluded because the kernel's initramfs unpack creates
# /root in the live tree (measured: the only staging/live divergence).
BOOT_EXCLUDED_TOPDIRS = {"proc", "sys", "dev", "run", "tmp", "data", "root"}


def _ed25519_publickey(seed32):
    q = 2**255 - 19
    l = 2**252 + 27742317777372353535851937790883648493

    def H(m):
        return hashlib.sha512(m).digest()

    def expmod(b, e, m):
        return pow(b, e, m)

    def inv(x):
        return pow(x, q - 2, q)

    d = -121665 * inv(121666) % q
    I = pow(2, (q - 1) // 4, q)

    def xrecover(y):
        xx = (y * y - 1) * inv(d * y * y + 1) % q
        x = pow(xx, (q + 3) // 8, q)
        if (x * x - xx) % q != 0:
            x = (x * I) % q
        if x % 2 != 0:
            x = q - x
        return x

    def encodeint(y):
        bits = [(y >> i) & 1 for i in range(256)]
        return bytes(sum(bits[i * 8 + j] << j for j in range(8)) for i in range(32))

    def encodepoint(p):
        x, y = p
        bits = [(y >> i) & 1 for i in range(255)] + [x & 1]
        return bytes(sum(bits[i * 8 + j] << j for j in range(8)) for i in range(32))

    def bit(h, i):
        return (h[i // 8] >> (i % 8)) & 1

    def isoncurve(p):
        x, y = p
        return (-x * x + y * y - 1 - d * x * x * y * y) % q == 0

    def edwards(p, r):
        # Twisted-Edwards addition for -x^2 + y^2 = 1 + d x^2 y^2:
        # y3 numerator is (y1y2 + x1x2) (a = -1); verified against
        # RFC 8032 vectors and OpenSSL-derived public keys.
        x1, y1 = p
        x2, y2 = r
        x3 = (x1 * y2 + x2 * y1) * inv(1 + d * x1 * x2 * y1 * y2) % q
        y3 = (y1 * y2 + x1 * x2) * inv(1 - d * x1 * x2 * y1 * y2) % q
        return (x3, y3)

    def scalarmult(p, e):
        if e == 0:
            return (0, 1)
        r = scalarmult(p, e // 2)
        r = edwards(r, r)
        if e & 1:
            r = edwards(r, p)
        return r

    By = 4 * inv(5) % q
    Bx = xrecover(By)
    B = (Bx % q, By)
    assert isoncurve(B)

    h = H(seed32)
    a = 2**254 + sum(2**i * bit(h, i) for i in range(3, 254))
    A = scalarmult(B, a)
    return encodepoint(A), a, h


def ed25519_sign(seed32, message):
    """RFC 8032 Ed25519 signing. Returns (publickey32, signature64)."""
    q = 2**255 - 19
    l = 2**252 + 27742317777372353535851937790883648493

    def H(m):
        return hashlib.sha512(m).digest()

    def inv(x):
        return pow(x, q - 2, q)

    d = -121665 * inv(121666) % q

    def xrecover(y):
        xx = (y * y - 1) * inv(d * y * y + 1) % q
        x = pow(xx, (q + 3) // 8, q)
        if (x * x - xx) % q != 0:
            x = (x * 2 ** ((q - 1) // 4) % q) % q
        if x % 2 != 0:
            x = q - x
        return x

    def encodeint(y):
        bits = [(y >> i) & 1 for i in range(256)]
        return bytes(sum(bits[i * 8 + j] << j for j in range(8)) for i in range(32))

    def encodepoint(p):
        x, y = p
        bits = [(y >> i) & 1 for i in range(255)] + [x & 1]
        return bytes(sum(bits[i * 8 + j] << j for j in range(8)) for i in range(32))

    def bit(h, i):
        return (h[i // 8] >> (i % 8)) & 1

    def edwards(p, r):
        # Twisted-Edwards addition for -x^2 + y^2 = 1 + d x^2 y^2:
        # y3 numerator is (y1y2 + x1x2) (a = -1); verified against
        # RFC 8032 vectors and OpenSSL-derived public keys.
        x1, y1 = p
        x2, y2 = r
        x3 = (x1 * y2 + x2 * y1) * inv(1 + d * x1 * x2 * y1 * y2) % q
        y3 = (y1 * y2 + x1 * x2) * inv(1 - d * x1 * x2 * y1 * y2) % q
        return (x3, y3)

    def scalarmult(p, e):
        if e == 0:
            return (0, 1)
        r = scalarmult(p, e // 2)
        r = edwards(r, r)
        if e & 1:
            r = edwards(r, p)
        return r

    By = 4 * inv(5) % q
    B = (xrecover(By) % q, By)
    pub, a, h = _ed25519_publickey(seed32)
    r = int.from_bytes(H(h[32:64] + message), "little") % l
    R = scalarmult(B, r)
    S = (r + int.from_bytes(H(encodepoint(R) + pub + message), "little") * a) % l
    sig = encodepoint(R) + encodeint(S)
    return pub, sig


def boot_content_digest(root_dir):
    """Content digest over a rootfs tree, shared with nilinit (must match
    byte-for-byte): sorted relative paths; ``D <rel>`` for dirs,
    ``F <rel> <size> <sha256hex>`` for files, ``L <rel> <target>`` for
    symlinks; top-level proc/sys/dev/run/tmp/data/root and the
    boot-manifest files themselves are excluded."""
    entries = []

    def walk(rel):
        absdir = os.path.join(root_dir, rel) if rel else root_dir
        for name in sorted(os.listdir(absdir)):
            child = f"{rel}/{name}" if rel else name
            if not rel and name in BOOT_EXCLUDED_TOPDIRS:
                continue
            if child in BOOT_MANIFEST_FILES:
                continue
            path = os.path.join(root_dir, child)
            if os.path.islink(path):
                entries.append((child, f"L {child} {os.readlink(path)}\n"))
            elif os.path.isdir(path):
                entries.append((child, f"D {child}\n"))
                walk(child)
            elif os.path.isfile(path):
                with open(path, "rb") as fh:
                    data = fh.read()
                dig = hashlib.sha256(data).hexdigest()
                entries.append((child, f"F {child} {len(data)} {dig}\n"))
            # sockets/fifos/devices in a staging tree are not part of the
            # measured content (nilinit sees the same exclusions).

    walk("")
    entries.sort(key=lambda e: e[0])
    h = hashlib.sha256()
    for _, line in entries:
        h.update(line.encode("utf-8"))
    return h.hexdigest()


def boot_cmdline_sha256(cmdline):
    """SHA-256 of the kernel command line with any
    onuron.initramfs_sha256= token removed and whitespace collapsed —
    the canonical form both builder and nilinit hash."""
    tokens = [
        tok for tok in cmdline.split()
        if not tok.startswith("onuron.initramfs_sha256=")
    ]
    canonical = " ".join(tokens)
    return hashlib.sha256(canonical.encode("utf-8")).hexdigest()


def maybe_write_boot_manifest(rootfs_dir, kernel_path):
    """Embed a signed boot manifest when ONURON_BOOT_SIGN_SEED_HEX is set.

    Returns the manifest dict or None. The seed is a 32-byte Ed25519
    seed as hex; it is never written into the image. Without the env
    var this is a no-op (legacy builds boot unverified, as before).
    """
    seed_hex = os.environ.get("ONURON_BOOT_SIGN_SEED_HEX", "").strip()
    if not seed_hex:
        return None
    try:
        seed = bytes.fromhex(seed_hex)
    except ValueError as exc:
        raise RuntimeError(f"ONURON_BOOT_SIGN_SEED_HEX is not hex: {exc}") from exc
    if len(seed) != 32:
        raise RuntimeError("ONURON_BOOT_SIGN_SEED_HEX must be a 32-byte seed (64 hex chars)")
    cmdline = os.environ.get(
        "ONURON_BOOT_CMDLINE",
        "console=ttyS0 init=/init panic=-1 onuron.readiness_ms=45000",
    )
    kernel_sha = ""
    if kernel_path and os.path.isfile(kernel_path):
        kernel_sha = compute_file_sha256(kernel_path)
    manifest = {
        "format": 1,
        "signer": os.environ.get("ONURON_BOOT_SIGNER_ID", "unlabelled"),
        "arch": os.environ.get("ONURON_BOOT_ARCH", "x86_64"),
        "pubkey_hex": "",
        "kernel_sha256": kernel_sha,
        "cmdline_sha256": boot_cmdline_sha256(cmdline),
        "content_sha256": boot_content_digest(rootfs_dir),
    }
    # The pubkey is inside the signed manifest (its integrity comes
    # from the signature, and the manifest files themselves are
    # covered indirectly: tampering with them breaks the content
    # comparison the bootloader-anchored digest performs).
    pub = _ed25519_publickey(seed)[0]
    manifest["pubkey_hex"] = pub.hex()
    manifest_bytes = json.dumps(manifest, sort_keys=True, separators=(",", ":")).encode("utf-8")
    pub2, sig = ed25519_sign(seed, manifest_bytes)
    assert pub2 == pub
    etc = os.path.join(rootfs_dir, "etc", "nilos")
    os.makedirs(etc, exist_ok=True)
    with open(os.path.join(etc, "boot-manifest.json"), "wb") as fh:
        fh.write(manifest_bytes)
    with open(os.path.join(etc, "boot-manifest.sig"), "w", encoding="utf-8") as fh:
        fh.write(sig.hex() + "\n")
    print(
        "[OK] Boot manifest signed (signer "
        f"{manifest['signer']}); content_sha256={manifest['content_sha256'][:16]}…"
    )
    return manifest


def compute_file_sha256(filepath):
    """Compute SHA-256 hash of a file."""
    if not os.path.exists(filepath):
        return None
    h = hashlib.sha256()
    with open(filepath, "rb") as f:
        while chunk := f.read(65536):
            h.update(chunk)
    return h.hexdigest()


def get_elf_machine(filepath):
    """Return ELF machine string ('x86_64', 'aarch64', 'arm') or None if not an ELF file."""
    if not os.path.isfile(filepath):
        return None
    try:
        with open(filepath, "rb") as f:
            header = f.read(20)
            if len(header) < 20 or header[:4] != b"\x7fELF":
                return None
            endian = "<" if header[5] == 1 else ">"
            e_machine = struct.unpack(f"{endian}H", header[18:20])[0]
            if e_machine == 0x3E:
                return "x86_64"
            elif e_machine == 0xB7:
                return "aarch64"
            elif e_machine == 0x28:
                return "arm"
            return f"unknown({hex(e_machine)})"
    except Exception:
        return None


def validate_elf_architecture(filepath, expected_arch):
    """Validate that an ELF binary matches expected architecture. Raises RuntimeError on mismatch."""
    elf_arch = get_elf_machine(filepath)
    if elf_arch is None:
        return None
    norm_expected = "aarch64" if expected_arch in ("aarch64", "arm64") else "x86_64"
    if elf_arch != norm_expected:
        raise RuntimeError(
            f"ELF architecture mismatch for {filepath}: "
            f"expected {norm_expected}, got {elf_arch}"
        )
    return elf_arch


def ensure_kernel(skip_download=False, arch="x86_64", out_dir=None):
    norm_arch = "aarch64" if arch in ("aarch64", "arm64") else ("x86_64" if arch in ("x86_64", "amd64") else None)
    if not norm_arch or norm_arch not in ARCH_CONFIGS:
        raise ValueError(f"Unknown or unsupported architecture for kernel: {arch}")
    cfg = ARCH_CONFIGS[norm_arch]
    target_out = out_dir or cfg["out_dir"]
    os.makedirs(target_out, exist_ok=True)
    kernel_path = os.path.join(target_out, cfg["kernel_name"])
    pinned_sha = cfg.get("kernel_sha256")

    if os.path.exists(kernel_path) and os.path.getsize(kernel_path) > 1000000:
        digest = compute_file_sha256(kernel_path)
        if pinned_sha:
            if digest.lower() != pinned_sha.lower():
                raise RuntimeError(
                    f"Kernel integrity verification failed for {kernel_path}!\n"
                    f"  Expected SHA-256: {pinned_sha}\n"
                    f"  Actual SHA-256:   {digest}\n"
                    f"Refusing to boot with unverified or corrupted kernel."
                )
            print(f"[OK] Kernel present: {kernel_path} ({os.path.getsize(kernel_path)} bytes, sha256: {digest[:16]}...)")
            print("[OK] Kernel SHA-256 integrity verified against pinned release.")
        else:
            print(f"[OK] Kernel present: {kernel_path} ({os.path.getsize(kernel_path)} bytes, sha256: {digest[:16]}...)")
        return kernel_path

    if skip_download:
        raise RuntimeError(f"Kernel missing at {kernel_path}; provide a pre-fetched kernel with matching checksum")

    k_url = cfg["kernel_url"]
    print(f"==> Downloading Linux LTS kernel ({norm_arch}) for QEMU from:\n    {k_url}")
    try:
        urllib.request.urlretrieve(k_url, kernel_path)
    except Exception as e:
        raise RuntimeError(f"Failed to download kernel automatically from {k_url}: {e}")

    digest = compute_file_sha256(kernel_path)
    print(f"[OK] Downloaded kernel: {kernel_path} ({os.path.getsize(kernel_path)} bytes, sha256: {digest[:16]}...)")
    if pinned_sha:
        if digest.lower() != pinned_sha.lower():
            try:
                os.remove(kernel_path)
            except OSError:
                pass
            raise RuntimeError(
                f"Downloaded kernel SHA-256 verification failed for {kernel_path}!\n"
                f"  Expected: {pinned_sha}\n"
                f"  Got:      {digest}\n"
                f"Corrupted download removed."
            )
        print("[OK] Kernel SHA-256 integrity verified.")
    return kernel_path



class CpioWriter:
    """Writes SVR4 portable cpio (070701) archives."""
    def __init__(self, f):
        self.f = f
        self.ino = 1

    def add_entry(self, name, mode, content=b"", rdevmajor=0, rdevminor=0):
        name_bytes = name.encode('utf-8') + b'\x00'
        namesize = len(name_bytes)
        filesize = len(content)

        header = (
            f"070701"
            f"{self.ino:08X}"
            f"{mode:08X}"
            f"{0:08X}"         # uid
            f"{0:08X}"         # gid
            f"{1:08X}"         # nlink
            f"{1700000000:08X}" # mtime
            f"{filesize:08X}"
            f"{0:08X}"         # devmajor
            f"{0:08X}"         # devminor
            f"{rdevmajor:08X}" # rdevmajor
            f"{rdevminor:08X}" # rdevminor
            f"{namesize:08X}"
            f"{0:08X}"         # check
        ).encode('ascii')

        self.ino += 1
        self.f.write(header)
        self.f.write(name_bytes)
        name_pad = (4 - ((110 + namesize) % 4)) % 4
        if name_pad > 0:
            self.f.write(b'\x00' * name_pad)

        if filesize > 0:
            self.f.write(content)
            data_pad = (4 - (filesize % 4)) % 4
            if data_pad > 0:
                self.f.write(b'\x00' * data_pad)

    def close(self):
        self.add_entry("TRAILER!!!", 0)
        curr_pos = self.f.tell()
        pad = (512 - (curr_pos % 512)) % 512
        if pad > 0:
            self.f.write(b'\x00' * pad)


def gzip_compress(data, compresslevel=6):
    """Deterministically gzip `data` (mtime pinned to 0, no embedded filename).

    ``gzip.compress`` defaults to stamping the current wall-clock time into the
    gzip header, which makes byte-for-byte reproducibility impossible. We write
    through a ``BytesIO`` (so no ``FNAME`` field is emitted) and force
    ``mtime=0``. Both are required for two runs on the same inputs to produce
    an identical archive.
    """
    buf = io.BytesIO()
    with gzip.GzipFile(fileobj=buf, mode="wb", compresslevel=compresslevel, mtime=0) as gz:
        gz.write(data)
    return buf.getvalue()


def build_cpio(root_dir):
    """Return the raw (uncompressed) SVR4 newc cpio archive for `root_dir`.

    All metadata is pinned (uid/gid 0, fixed mtime) and traversal order is
    sorted, so the output depends only on the file tree contents.
    """
    bio = io.BytesIO()
    writer = CpioWriter(bio)

    # Add initial essential device nodes
    writer.add_entry("dev", 0o040755, b"")
    writer.add_entry("dev/console", 0o020600, b"", rdevmajor=5, rdevminor=1)
    writer.add_entry("dev/null", 0o020666, b"", rdevmajor=1, rdevminor=3)
    writer.add_entry("dev/ttyS0", 0o020660, b"", rdevmajor=4, rdevminor=64)
    writer.add_entry("dev/tty", 0o020666, b"", rdevmajor=5, rdevminor=0)
    writer.add_entry("dev/tty0", 0o020660, b"", rdevmajor=4, rdevminor=0)
    writer.add_entry("dev/tty1", 0o020660, b"", rdevmajor=4, rdevminor=1)
    writer.add_entry("dev/kmsg", 0o020666, b"", rdevmajor=1, rdevminor=11)
    writer.add_entry("dev/fb0", 0o020660, b"", rdevmajor=29, rdevminor=0)

    # Collect files in deterministic order
    entries = []
    for root, dirs, files in os.walk(root_dir):
        dirs.sort()
        files.sort()
        rel_root = os.path.relpath(root, root_dir).replace("\\", "/")
        if rel_root != "." and rel_root != "dev":
            entries.append((rel_root, 0o040755, b""))
        for f in files:
            file_path = os.path.join(root, f)
            if os.path.islink(file_path):
                raise RuntimeError(f"Symlinks are not supported in initramfs rootfs: {file_path}")
            rel_file = (f if rel_root == "." else f"{rel_root}/{f}").replace("\\", "/")
            with open(file_path, "rb") as fp:
                data = fp.read()
            mode = 0o100755 if (rel_file == "init" or rel_file.startswith(("bin/", "sbin/", "usr/bin/"))) else 0o100644
            entries.append((rel_file, mode, data))

    for rel_path, mode, content in entries:
        writer.add_entry(rel_path, mode, content)

    writer.close()
    return bio.getvalue()


def serialize_initramfs(root_dir):
    """Return the complete gzip-compressed initramfs bytes for `root_dir`.

    Pure function: no I/O outside reading `root_dir`, so callers (including the
    reproducibility check and its unit tests) can build the image in memory.
    """
    return gzip_compress(build_cpio(root_dir), compresslevel=6)


def create_initramfs(root_dir, output_gz):
    print(f"==> Packaging rootfs ({root_dir}) into initramfs ({output_gz})...")
    raw_data = build_cpio(root_dir)
    gz_data = gzip_compress(raw_data, compresslevel=6)
    os.makedirs(os.path.dirname(os.path.abspath(output_gz)), exist_ok=True)
    with open(output_gz, "wb") as fp:
        fp.write(gz_data)
    print(f"[OK] Initramfs created: {output_gz} ({len(gz_data)} bytes, uncompressed {len(raw_data)} bytes)")


def check_reproducible(root_dir):
    """Build the initramfs twice from `root_dir` and compare SHA-256 digests.

    Returns ``(ok, first_hash, second_hash)``. Only in-memory work is done, so
    this needs neither QEMU nor the network.
    """
    first = gzip_compress(build_cpio(root_dir), compresslevel=6)
    second = gzip_compress(build_cpio(root_dir), compresslevel=6)
    first_hash = hashlib.sha256(first).hexdigest()
    second_hash = hashlib.sha256(second).hexdigest()
    return (first_hash == second_hash, first_hash, second_hash)


def clean_rootfs(target_rootfs):
    """Remove every entry under a managed rootfs before repopulating it.

    A reused rootfs keeps binaries that were removed from SHIPPED_BINS, so a
    local image would differ from a clean CI image and the reproducibility gate
    would be hashing stale content.
    """
    if not os.path.isdir(target_rootfs):
        return
    for entry in os.listdir(target_rootfs):
        path = os.path.join(target_rootfs, entry)
        if os.path.isdir(path) and not os.path.islink(path):
            shutil.rmtree(path)
        else:
            os.remove(path)


def prepare_rootfs(arch="x86_64", rootfs_dir=None, allow_host_fallback=False):
    """Populate a rootfs with the required and optional shipped binaries.

    Everything that can fail is checked *before* the previous rootfs is wiped:
    a missing required binary, a supervised binary that is not shipped, or a
    name that is both required and optional raises ``MissingRequiredBinaries`` /
    ``RuntimeError`` and leaves the old tree untouched. The returned mapping
    holds one record per required binary plus every optional binary that was
    built; optional binaries that were not built are recorded as not installed.
    """
    norm_arch = "aarch64" if arch in ("aarch64", "arm64") else ("x86_64" if arch in ("x86_64", "amd64") else None)
    if not norm_arch or norm_arch not in ARCH_CONFIGS:
        raise ValueError(f"Unknown or unsupported architecture: {arch}")

    target_rootfs = rootfs_dir or ROOTFS

    # The packaging contract is checked before any destructive step. A daemon
    # nilinit starts but the image does not carry is a silent boot failure.
    supervised = set(load_supervised_bins())
    unshipped = sorted(supervised - set(SHIPPED_BINS))
    if unshipped:
        raise RuntimeError(
            "etc/nilos/services.toml supervises binaries that SHIPPED_BINS does "
            f"not ship: {', '.join(unshipped)}. Add them to SHIPPED_BINS or "
            "remove the service entry."
        )
    overlap = sorted(set(SHIPPED_BINS) & set(OPTIONAL_BINS))
    if overlap:
        raise RuntimeError(
            f"binaries cannot be both required and optional: {', '.join(overlap)}"
        )

    release_dir, fallback_release, allow_fallback = release_dirs(norm_arch, allow_host_fallback)
    resolved_required = resolve_binaries(SHIPPED_BINS, release_dir, fallback_release, allow_fallback)
    missing_required = [name for name, src in resolved_required.items() if src is None]
    if missing_required:
        raise MissingRequiredBinaries(
            missing_required, release_dir, fallback_release, allow_fallback
        )

    resolved_optional = resolve_binaries(OPTIONAL_BINS, release_dir, fallback_release, allow_fallback)

    # Rebuild from a clean tree so removed binaries cannot linger.
    clean_rootfs(target_rootfs)
    os.makedirs(target_rootfs, exist_ok=True)
    dirs = [
        "bin", "sbin", "usr/bin", "usr/lib", "etc/nilos",
        "proc", "sys", "dev", "run/nilos", "run/onuron", "tmp", "mnt", "data",
        "lib/modules/storage"
    ]
    for d in dirs:
        os.makedirs(os.path.join(target_rootfs, d), exist_ok=True)

    provision_storage_modules(norm_arch, target_rootfs, ARCH_CONFIGS[norm_arch]["out_dir"])

    # Copy etc/nilos configs
    etc_src = os.path.join(TOP, "etc", "nilos")
    if os.path.exists(etc_src):
        shutil.copytree(etc_src, os.path.join(target_rootfs, "etc", "nilos"), dirs_exist_ok=True)

    # Compile and ship the SELinux policy and its generated file contexts. An
    # image without them refuses to load a policy (nilinit fails closed), which
    # is why a present-but-broken policy must fail the build rather than vanish.
    # Without secilc the build script prints [SKIP]; the enforcing-boot harness
    # requires it and installs policycoreutils.
    selinux_build = os.path.join(TOP, "security", "selinux", "build.sh")
    if os.path.isfile(selinux_build):
        result = subprocess.run(
            ["bash", selinux_build, target_rootfs],
            capture_output=True,
            text=True,
        )
        for line in (result.stdout or "").splitlines():
            print(f"[selinux] {line}")
        if result.returncode != 0:
            raise RuntimeError(
                "SELinux policy compilation failed; refusing to write an image "
                "that would boot without labels.\n" + (result.stderr or "")
            )

    records = {}
    for name in SHIPPED_BINS:
        source, label = resolved_required[name]
        records[name] = _install_binary(name, source, label, target_rootfs, norm_arch)
        src_label = f"musl ({norm_arch})" if label == "musl" else label
        print(f"[+] Installed {src_label} binary: {name}")

    for name in OPTIONAL_BINS:
        resolved = resolved_optional[name]
        if resolved is None:
            print(
                f"[WARN] optional binary not built, recorded as not installed: {name} "
                f"(expected {os.path.join(release_dir, name)})"
            )
            records[name] = {
                "path": f"usr/bin/{name}",
                "installed": False,
                "present": False,
                "status": "missing",
            }
            continue
        source, label = resolved
        try:
            records[name] = _install_binary(name, source, label, target_rootfs, norm_arch)
        except RuntimeError as exc:
            # An optional binary built for the wrong architecture is not fatal;
            # it must not be copied into the image, but it is recorded.
            print(f"[WARN] optional binary not installed: {name} ({exc})")
            records[name] = {
                "path": f"usr/bin/{name}",
                "installed": False,
                "present": True,
                "status": "wrong_architecture",
            }
            continue
        print(f"[+] Installed optional binary: {name}")

    # Link /init and /sbin/init to nilinit
    nilinit_bin = os.path.join(target_rootfs, "usr", "bin", "nilinit")
    if not os.path.isfile(nilinit_bin):
        raise RuntimeError(
            f"nilinit binary is missing for {norm_arch} in {release_dir}!\n"
            f"Run 'cargo build --release --target {ARCH_CONFIGS[norm_arch]['target_triple']}' "
            "before packaging initramfs."
        )
    shutil.copy2(nilinit_bin, os.path.join(target_rootfs, "init"))
    shutil.copy2(nilinit_bin, os.path.join(target_rootfs, "bin", "nilinit"))
    shutil.copy2(nilinit_bin, os.path.join(target_rootfs, "sbin", "init"))
    print("[+] /init and /sbin/init linked to nilinit")
    return records


def write_manifest_and_checksums(out_dir, arch, kernel_file, initrd_file, installed_bins, non_release=False, boot_content_digest_value=None):
    """Write reproducible manifest.json and checksums.txt into out directory.

    ``installed_bins`` maps a binary name to its on-disk record; an entry with
    ``installed: False`` (an optional binary that was not built) is recorded as
    not installed instead of being counted as present. ``verified`` is derived
    from the recorded facts: every ``SHIPPED_BINS`` entry must be in the image
    with a 64-hex SHA-256. It never claims a boot or a hardware validation.
    """
    k_hash = compute_file_sha256(kernel_file) if kernel_file and os.path.exists(kernel_file) else None
    i_hash = compute_file_sha256(initrd_file) if initrd_file and os.path.exists(initrd_file) else None

    checksums_path = os.path.join(out_dir, "checksums.txt")
    with open(checksums_path, "w", encoding="utf-8") as f:
        if k_hash:
            f.write(f"{k_hash}  {os.path.basename(kernel_file)}\n")
        if i_hash:
            f.write(f"{i_hash}  {os.path.basename(initrd_file)}\n")

    git_rev = "unknown"
    try:
        git_rev = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=TOP, text=True).strip()
    except Exception:
        pass

    triple = ARCH_CONFIGS.get(arch, {}).get("target_triple", f"{arch}-unknown-linux-musl")

    records = installed_bins if isinstance(installed_bins, dict) else {}
    installed = {
        name: meta
        for name, meta in records.items()
        if not isinstance(meta, dict) or meta.get("installed", True)
    }
    required_installed = [name for name in SHIPPED_BINS if name in installed]
    required_missing = [name for name in SHIPPED_BINS if name not in installed]
    optional_installed = [name for name in OPTIONAL_BINS if name in installed]
    optional_not_installed = [name for name in OPTIONAL_BINS if name not in installed]
    sha256_recorded = all(
        isinstance(installed[name].get("sha256"), str)
        and len(installed[name]["sha256"]) == 64
        for name in installed
        if isinstance(installed[name], dict)
    )
    verified = not required_missing and sha256_recorded

    manifest = {
        "target": f"qemu-{arch}",
        "architecture": arch,
        "userspace_triple": triple,
        "kernel_arch": arch,
        "build_revision": git_rev,
        "non_release": non_release,
        "kernel": {
            "file": os.path.basename(kernel_file) if kernel_file else None,
            "sha256": k_hash,
            "size_bytes": os.path.getsize(kernel_file) if kernel_file and os.path.exists(kernel_file) else 0,
        },
        "initramfs": {
            "file": os.path.basename(initrd_file) if initrd_file else None,
            "sha256": i_hash,
            "size_bytes": os.path.getsize(initrd_file) if initrd_file and os.path.exists(initrd_file) else 0,
        },
        "installed_daemons": sorted(installed),
        "binaries": installed,
        "binary_manifest": {
            "required": list(SHIPPED_BINS),
            "optional": list(OPTIONAL_BINS),
            "required_installed": required_installed,
            "required_missing": required_missing,
            "optional_installed": optional_installed,
            "optional_not_installed": optional_not_installed,
            "sha256_recorded": sha256_recorded,
        },
        "verified": verified,
        "verified_scope": (
            "every SHIPPED_BINS entry is in the image with a recorded SHA-256; "
            "the image was not booted and no hardware was validated by this step"
        ),
    }
    # ADR-0046 slice 2: record the signed boot manifest's content
    # digest in the release manifest when one was embedded, so the
    # release artifacts bind to the exact tree nilinit verifies.
    if boot_content_digest_value:
        manifest["boot_content_digest"] = boot_content_digest_value
    manifest_path = os.path.join(out_dir, "manifest.json")
    with open(manifest_path, "w", encoding="utf-8") as f:
        json.dump(manifest, f, indent=2)
    print(f"[OK] Generated manifest: {manifest_path}")
    print(f"[OK] Generated checksums: {checksums_path}")


def main(argv=None):
    parser = argparse.ArgumentParser(description="Onuron OS Initramfs & Image Builder")
    parser.add_argument("--target", default=None,
                        help="Target profile name or alias (e.g. qemu-x86_64, qemu-aarch64)")
    parser.add_argument("--arch", choices=["x86_64", "aarch64", "arm64"], default="x86_64",
                        help="Target CPU architecture (x86_64 or aarch64, default: x86_64)")
    parser.add_argument("--skip-kernel-download", action="store_true",
                        help="fail instead of downloading a missing kernel")
    parser.add_argument("--check-reproducible", action="store_true",
                        help="build the initramfs twice and verify identical SHA-256")
    parser.add_argument("--allow-host-binaries-for-tests", action="store_true",
                        help="allow host binaries fallback for cross-targets (marks manifest non_release=true)")
    parser.add_argument("--rootfs", default=None,
                        help="rootfs directory to package (default: the generated one); "
                             "with --check-reproducible this can be any pre-populated tree")
    args = parser.parse_args(argv)

    target_name = args.target or args.arch
    canonical = target_registry.resolve_target(target_name)
    norm_arch = "aarch64" if canonical == "qemu-aarch64" else "x86_64"
    cfg = ARCH_CONFIGS[norm_arch]
    out_dir = target_registry.get_target_output_dir(canonical)
    target_rootfs = args.rootfs or os.path.join(out_dir, "rootfs")
    initrd_path = os.path.join(out_dir, cfg["initrd_name"])

    print("=========================================================")
    print(f"      Onuron OS Initramfs & Image Builder ({norm_arch})      ")
    print("=========================================================")

    if args.check_reproducible:
        if args.rootfs is None:
            kernel_path = ensure_kernel(skip_download=args.skip_kernel_download, arch=norm_arch, out_dir=out_dir)
            prepare_rootfs(arch=norm_arch, rootfs_dir=target_rootfs, allow_host_fallback=args.allow_host_binaries_for_tests)
            maybe_write_boot_manifest(target_rootfs, kernel_path)
        if not os.path.isdir(target_rootfs):
            raise RuntimeError(f"rootfs directory not found: {target_rootfs}")
        ok, first_hash, second_hash = check_reproducible(target_rootfs)
        print(f"    build #1 sha256: {first_hash}")
        print(f"    build #2 sha256: {second_hash}")
        if not ok:
            raise RuntimeError("initramfs is NOT reproducible (digests differ)")
        print("[OK] Initramfs is byte-for-byte reproducible.")
        return 0

    kernel_path = ensure_kernel(skip_download=args.skip_kernel_download, arch=norm_arch, out_dir=out_dir)

    # A failed packaging run must not leave the previous image looking like the
    # output of this one. Drop the stale release artifacts before the binaries
    # are checked; on success create_initramfs()/write_manifest() rewrite them.
    stale = [initrd_path, os.path.join(out_dir, "manifest.json"), os.path.join(out_dir, "checksums.txt")]
    removed = [path for path in stale if os.path.exists(path)]
    for path in removed:
        os.remove(path)
    if removed:
        print(
            "[WARN] Removed artifacts from a previous run (they will be rebuilt): "
            + ", ".join(os.path.basename(path) for path in removed)
        )

    try:
        records = prepare_rootfs(arch=norm_arch, rootfs_dir=target_rootfs, allow_host_fallback=args.allow_host_binaries_for_tests)
    except MissingRequiredBinaries as exc:
        for line in str(exc).splitlines():
            print(f"[FAIL] {line}", file=sys.stderr)
        print(
            f"[FAIL] No initramfs was written ({initrd_path} is absent); the image "
            "would be missing a binary nilinit or a shipped app needs.",
            file=sys.stderr,
        )
        return 1

    installed_bins = {
        name: record for name, record in records.items() if record.get("installed")
    }
    boot_manifest = maybe_write_boot_manifest(target_rootfs, kernel_path)
    create_initramfs(target_rootfs, initrd_path)
    write_manifest_and_checksums(
        out_dir,
        norm_arch,
        kernel_path,
        initrd_path,
        installed_bins,
        non_release=args.allow_host_binaries_for_tests,
        boot_content_digest_value=(boot_manifest or {}).get("content_sha256"),
    )
    return 0



if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print(f"[ERROR] Initramfs build failed: {exc}", file=sys.stderr)
        sys.exit(1)
