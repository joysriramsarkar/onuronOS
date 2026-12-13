#!/usr/bin/env python3
"""F2 — Verify a packaged OnuronOS release directory.

A release directory (as written by ``build/mkinitramfs.py``) contains the
payload files, a ``checksums.txt`` and a ``manifest.json``. This tool re-derives
the facts instead of trusting the labels:

  * every ``checksums.txt`` entry names an existing file inside the directory
    and its SHA-256 matches;
  * the required artifacts (``checksums.txt``, ``manifest.json`` plus anything
    passed with ``--require``) exist;
  * ``manifest.json`` parses, is not marked ``non_release``, and its
    ``kernel``/``initramfs`` file, digest and size agree with the bytes on disk
    and with ``checksums.txt``;
  * a signed update directory, when supplied, is verified by the real
    ``nilup``/``nilupd`` CLI against a trusted key store.

The signature step is the only step that can be ``[SKIP]``: it needs an update
directory, a trust store and a locally built verification binary. A skip is
never reported as a pass — pass ``--require-signature`` to turn it into a
failure for release gates. A verifier that runs and rejects the update is a
failure even without the flag; only "could not check" is a skip. The failure
detail distinguishes ``unsigned``, ``bad signature``, ``untrusted publisher``,
``no trust store`` and ``no verifier tooling``. The tool never fabricates a
signature verdict from the manifest alone.

Exit codes: 0 = PASS, 1 = FAIL, 2 = usage error (argparse).

Limitations: this checks *packaging integrity*, not a running image, not
reproducibility, and not measured boot/TPM.

Usage:
    python3 build/check-release.py out/qemu-x86_64
        [--update-dir DIR] [--key-dir DIR]
        [--nilup PATH] [--nilupd PATH]
        [--require FILE ...] [--require-signature]
"""
import argparse
import hashlib
import gzip
import json
import os
import shutil
import subprocess
import sys
import tempfile

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CHECKSUMS_NAME = "checksums.txt"
MANIFEST_NAME = "manifest.json"
DEFAULT_REQUIRED = (CHECKSUMS_NAME, MANIFEST_NAME)
STATUS_LABELS = {"OK": "[ OK ]", "FAIL": "[FAIL]", "SKIP": "[SKIP]", "WARN": "[WARN]"}

# Explicit process exit codes. ``argparse`` already exits 2 on bad usage.
EXIT_PASS = 0
EXIT_FAIL = 1
EXIT_USAGE = 2


class Check:
    """One verification observation."""

    def __init__(self, status, title, detail=""):
        assert status in STATUS_LABELS, f"unknown status {status}"
        self.status = status
        self.title = title
        self.detail = detail

    def render(self):
        text = f"{STATUS_LABELS[self.status]} {self.title}"
        if self.detail:
            text += f": {self.detail}"
        return text


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def safe_relative_path(name):
    """Reject absolute paths, traversal and backslashes before joining."""
    if not name or os.path.isabs(name):
        return None
    if "\\" in name or "\x00" in name:
        return None
    parts = name.split("/")
    if any(part in ("", ".", "..") for part in parts):
        return None
    return os.path.join(*parts)


def parse_checksums(text, source=CHECKSUMS_NAME):
    """Parse sha256sum output into ``[(digest, name)]``; raise ValueError."""
    entries = []
    seen = set()
    for lineno, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            raise ValueError(f"{source}:{lineno}: malformed checksum line {raw!r}")
        digest, name = parts[0], parts[1].strip()
        if len(digest) != 64 or any(c not in "0123456789abcdefABCDEF" for c in digest):
            raise ValueError(f"{source}:{lineno}: invalid SHA-256 digest {digest!r}")
        if name.startswith("*"):
            name = name[1:]
        relative = safe_relative_path(name)
        if relative is None:
            raise ValueError(f"{source}:{lineno}: unsafe path {name!r}")
        if name in seen:
            raise ValueError(f"{source}:{lineno}: duplicate entry {name!r}")
        seen.add(name)
        entries.append((digest.lower(), name))
    if not entries:
        raise ValueError(f"{source}: no checksum entries")
    return entries


def _manifest_artifacts(manifest):
    """Yield ``(label, meta)`` for on-disk artifacts described by the manifest."""
    for label in ("kernel", "initramfs"):
        meta = manifest.get(label)
        if meta is not None:
            yield label, meta


def _resolve_binary(explicit, name):
    """Return (path or None, human-readable search description)."""
    if explicit:
        if os.path.isfile(explicit) and os.access(explicit, os.X_OK):
            return explicit, explicit
        return None, f"{explicit} is not an executable file"
    candidates = [
        os.path.join(TOP, "target", "debug", name),
        os.path.join(TOP, "target", "release", name),
    ]
    on_path = shutil.which(name)
    if on_path:
        candidates.append(on_path)
    for candidate in candidates:
        if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate, candidate
    return None, f"no executable {name} in target/debug, target/release or PATH"


def classify_verifier_failure(output):
    """Name the kind of signature failure from the CLI's own error text.

    This only labels the CLI's verdict; it never decides trust itself.
    """
    text = output.lower()
    if "no trusted publishers" in text:
        return "no trust store"
    if "unsigned" in text or "missing signature" in text:
        return "unsigned"
    if (
        "signature verification failed" in text
        or "invalid ed25519 signature" in text
        or "invalid signature" in text
    ):
        return "bad signature"
    if "not trusted" in text or "revoked" in text:
        return "untrusted publisher"
    return "verification failed"


def _run_verifier(command):
    """Run the release verifier; return (ok, detail)."""
    try:
        proc = subprocess.run(
            command,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=300,
        )
    except OSError as exc:
        return False, f"could not execute {command[0]}: {exc}"
    except subprocess.TimeoutExpired:
        return False, f"{command[0]} timed out after 300s"
    lines = [line for line in proc.stdout.splitlines() if line.strip()]
    last = lines[-1].strip() if lines else "no output"
    if proc.returncode == 0:
        return True, last
    category = classify_verifier_failure(proc.stdout)
    return False, f"{category}: exit {proc.returncode}: {last}"


def check_signature(
    update_dir=None,
    key_dir=None,
    nilup_path=None,
    nilupd_path=None,
    require_signature=False,
):
    """Verify a signed update directory through the real CLI, or report SKIP.

    With ``require_signature`` a skip becomes a failure, so a release gate can
    never be satisfied by an absent binary or an absent update directory.
    """

    def skipped(detail):
        return Check(
            "FAIL" if require_signature else "SKIP",
            "signed update verification"
            + (" (required)" if require_signature else ""),
            detail,
        )

    if update_dir is None:
        # With --require-signature this is a failure, never a pass: no signed
        # artifact was supplied, so the release is unsigned as far as the gate
        # can tell.
        return skipped(
            "unsigned: no --update-dir supplied; no signed update was verified"
        )
    if not os.path.isdir(update_dir):
        return Check("FAIL", "signed update directory", f"not found: {update_dir}")
    if key_dir is not None and not os.path.isdir(key_dir):
        return skipped(f"no trust store: --key-dir {key_dir} is not a directory")

    nilup, nilup_note = _resolve_binary(nilup_path, "nilup")
    nilupd, nilupd_note = _resolve_binary(nilupd_path, "nilupd")

    command = None
    if nilup and key_dir:
        command = [nilup, "verify", update_dir, "--key-dir", key_dir]
    elif nilupd and not key_dir:
        # nilupd verifies against the system trust store (/etc/onuron/keys).
        command = [nilupd, "verify", update_dir]
    elif nilup and not key_dir:
        return skipped(
            f"no trust store: {nilup} requires --key-dir; "
            f"nilupd not available ({nilupd_note})"
        )
    elif nilupd and key_dir:
        return skipped(
            f"no verifier tooling: {nilupd} verifies against the system trust "
            f"store and cannot take --key-dir; build nilup ({nilup_note})"
        )
    else:
        return skipped(f"no verifier tooling: {nilup_note}; {nilupd_note}")

    ok, detail = _run_verifier(command)
    if ok:
        return Check("OK", "signed update verification", detail)
    # A verifier that ran and rejected the update is always a failure, even
    # without --require-signature: SKIP is only for "could not check".
    return Check("FAIL", "signed update verification", detail)


def _read_cpio_newc(data):
    """Parse an SVR4 newc (070701) archive into [(name, mode, content)].

    The mkinitramfs writer emits no hardlinks and pads name/data to
    4-byte boundaries. Raises ValueError on malformed input instead
    of guessing offsets.
    """
    entries = []
    offset = 0
    while offset + 110 <= len(data):
        header = data[offset:offset + 110]
        if header[:6] != b"070701":
            raise ValueError("bad newc magic")
        fields = [int(header[i:i + 8], 16) for i in range(6, 110, 8)]
        _ino, mode, _uid, _gid, _nlink, _mtime, filesize = fields[:7]
        namesize = fields[11]
        name_start = offset + 110
        name_end = name_start + namesize
        if namesize == 0 or name_end > len(data):
            raise ValueError("truncated newc name")
        name = data[name_start:name_end].split(b"\x00")[0].decode(
            "utf-8", "surrogateescape"
        )
        data_start = name_end + ((4 - ((110 + namesize) % 4)) % 4)
        content_end = data_start + filesize
        if content_end > len(data):
            raise ValueError("truncated newc data")
        if name == "TRAILER!!!":
            return entries
        entries.append((name, mode, data[data_start:content_end]))
        offset = content_end + ((4 - (filesize % 4)) % 4)
        if len(entries) > 1_000_000:
            raise ValueError("implausible newc entry count")
    raise ValueError("unterminated newc archive")


def _initramfs_entries(release_dir, manifest):
    """({name: content}, None) from the initramfs artifact, or
    (None, detail) when it cannot be read as a newc archive."""
    initrd_meta = manifest.get("initramfs")
    name = initrd_meta.get("file") if isinstance(initrd_meta, dict) else None
    relative = safe_relative_path(name) if name else None
    path = os.path.join(release_dir, relative) if relative else None
    if not path or not os.path.isfile(path):
        return None, "initramfs artifact missing; cannot verify embedded boot manifest"
    try:
        with gzip.open(path, "rb") as handle:
            entries = _read_cpio_newc(handle.read())
    except (OSError, ValueError) as exc:
        return None, f"initramfs is not a readable newc archive: {exc}"
    return {n: c for n, _m, c in entries}, None


def _check_boot_digest_binding(release_dir, manifest, recorded):
    """ADR-0046 slice 2: the release manifest's recorded boot digest
    must equal the content digest inside the boot manifest embedded
    in the initramfs artifact. Catches mismatched/stale artifact
    assembly; the embedded manifest's signature is verified at boot
    by nilinit (anchor = bootloader-passed digest)."""
    title = "boot digest binding"
    if not isinstance(recorded, str) or not recorded:
        return Check("FAIL", title, "recorded boot_content_digest is not a digest string")
    entries, detail = _initramfs_entries(release_dir, manifest)
    if entries is None:
        return Check("FAIL", title, detail)
    embedded_raw = entries.get("etc/nilos/boot-manifest.json")
    if embedded_raw is None:
        return Check("FAIL", title, "no embedded boot manifest in initramfs")
    try:
        embedded = json.loads(embedded_raw.decode("utf-8"))
    except (ValueError, UnicodeDecodeError) as exc:
        return Check("FAIL", title, f"embedded boot manifest is unreadable: {exc}")
    actual = embedded.get("content_sha256") if isinstance(embedded, dict) else None
    if actual != recorded:
        return Check(
            "FAIL",
            title,
            f"embedded content_sha256 {str(actual)[:16]}… != recorded {str(recorded)[:16]}…",
        )
    return Check("OK", title, "embedded boot manifest digest matches release manifest")


def _check_boot_signature(release_dir, manifest, nilup_path, require_signature):
    """Verify the embedded boot manifest's Ed25519 signature through
    `nilup verify-boot` (dalek verify_strict; pubkey from inside the
    signed manifest — self-consistency proof, anchored at boot by
    the bootloader-passed digest in nilinit). SKIP without verifier
    tooling, FAIL under --require-signature, mirroring
    check_signature's policy."""

    def skipped(detail):
        return Check(
            "FAIL" if require_signature else "SKIP",
            "boot manifest signature" + (" (required)" if require_signature else ""),
            detail,
        )

    entries, detail = _initramfs_entries(release_dir, manifest)
    if entries is None:
        return Check("FAIL", "boot manifest signature", detail)
    manifest_bytes = entries.get("etc/nilos/boot-manifest.json")
    sig_bytes = entries.get("etc/nilos/boot-manifest.sig")
    if manifest_bytes is None or sig_bytes is None:
        return Check(
            "FAIL",
            "boot manifest signature",
            "embedded boot manifest or its signature is missing",
        )
    nilup, note = _resolve_binary(nilup_path, "nilup")
    if not nilup:
        return skipped(f"no verifier tooling: {note}")
    with tempfile.TemporaryDirectory() as td:
        mpath = os.path.join(td, "boot-manifest.json")
        spath = os.path.join(td, "boot-manifest.sig")
        with open(mpath, "wb") as handle:
            handle.write(manifest_bytes)
        with open(spath, "wb") as handle:
            handle.write(sig_bytes)
        ok, detail = _run_verifier([nilup, "verify-boot", mpath, spath])
    if ok:
        return Check("OK", "boot manifest signature", detail)
    return Check("FAIL", "boot manifest signature", detail)


def verify_release(
    release_dir,
    required=(),
    update_dir=None,
    key_dir=None,
    nilup_path=None,
    nilupd_path=None,
    require_signature=False,
):
    """Return the list of checks for a release directory (never raises on data)."""
    checks = []

    if not os.path.isdir(release_dir):
        checks.append(Check("FAIL", "release directory", f"not found: {release_dir}"))
        return checks

    required_files = list(DEFAULT_REQUIRED) + list(required)
    for name in required_files:
        path = os.path.join(release_dir, name)
        if os.path.isfile(path):
            checks.append(
                Check(
                    "OK",
                    f"required artifact present: {name}",
                    f"{os.path.getsize(path)} bytes",
                )
            )
        else:
            checks.append(Check("FAIL", f"required artifact missing: {name}"))

    checksum_entries = []
    checksums_path = os.path.join(release_dir, CHECKSUMS_NAME)
    if os.path.isfile(checksums_path):
        try:
            with open(checksums_path, "r", encoding="utf-8") as handle:
                checksum_entries = parse_checksums(handle.read(), CHECKSUMS_NAME)
            checks.append(
                Check(
                    "OK",
                    f"{CHECKSUMS_NAME} parses",
                    f"{len(checksum_entries)} entries",
                )
            )
        except (OSError, ValueError) as exc:
            checks.append(Check("FAIL", f"{CHECKSUMS_NAME} is unreadable", str(exc)))
    else:
        checks.append(Check("FAIL", f"{CHECKSUMS_NAME} missing", "cannot verify any digest"))

    checksum_names = {name for _digest, name in checksum_entries}
    for expected, name in checksum_entries:
        relative = safe_relative_path(name)
        path = os.path.join(release_dir, relative) if relative else None
        if not path or not os.path.isfile(path):
            checks.append(Check("FAIL", f"checksum entry has no file: {name}"))
            continue
        actual = sha256_file(path)
        if actual != expected:
            checks.append(
                Check(
                    "FAIL",
                    f"checksum mismatch: {name}",
                    f"expected {expected[:16]}…, got {actual[:16]}…",
                )
            )
        else:
            checks.append(Check("OK", f"checksum matches: {name}"))

    manifest = None
    manifest_path = os.path.join(release_dir, MANIFEST_NAME)
    if os.path.isfile(manifest_path):
        try:
            with open(manifest_path, "r", encoding="utf-8") as handle:
                manifest = json.load(handle)
            if not isinstance(manifest, dict):
                raise ValueError(f"{MANIFEST_NAME} is not a JSON object")
            checks.append(Check("OK", f"{MANIFEST_NAME} parses"))
        except (OSError, ValueError) as exc:
            checks.append(Check("FAIL", f"{MANIFEST_NAME} is unreadable", str(exc)))
            manifest = None
    else:
        checks.append(Check("FAIL", f"{MANIFEST_NAME} missing"))

    if manifest is not None:
        if manifest.get("non_release") is True:
            checks.append(
                Check(
                    "FAIL",
                    "manifest marks this build non_release",
                    "host-binary fallback is not a release artifact",
                )
            )
        artifacts = list(_manifest_artifacts(manifest))
        if not artifacts:
            checks.append(
                Check("FAIL", "manifest describes no kernel/initramfs artifact")
            )
        for label, meta in artifacts:
            if not isinstance(meta, dict) or not meta.get("file"):
                checks.append(Check("FAIL", f"manifest {label} has no file entry"))
                continue
            name = meta["file"]
            relative = safe_relative_path(name)
            path = os.path.join(release_dir, relative) if relative else None
            if not path or not os.path.isfile(path):
                checks.append(
                    Check("FAIL", f"manifest {label} file is missing: {name}")
                )
                continue
            expected = meta.get("sha256")
            if not isinstance(expected, str) or not expected:
                checks.append(Check("FAIL", f"manifest {label} has no digest"))
                continue
            actual = sha256_file(path)
            if actual != expected.lower():
                checks.append(
                    Check(
                        "FAIL",
                        f"manifest {label} digest mismatch: {name}",
                        f"expected {expected[:16]}…, got {actual[:16]}…",
                    )
                )
            else:
                checks.append(Check("OK", f"manifest digest matches: {name}"))
            size = meta.get("size_bytes")
            if isinstance(size, int):
                actual_size = os.path.getsize(path)
                if actual_size != size:
                    checks.append(
                        Check(
                            "FAIL",
                            f"manifest {label} size mismatch: {name}",
                            f"expected {size} bytes, got {actual_size}",
                        )
                    )
                else:
                    checks.append(Check("OK", f"manifest size matches: {name}"))
            if name not in checksum_names:
                checks.append(
                    Check(
                        "FAIL",
                        f"manifest {label} is not covered by {CHECKSUMS_NAME}: {name}",
                    )
                )

        recorded_boot_digest = manifest.get("boot_content_digest")
        if recorded_boot_digest is None:
            checks.append(
                Check(
                    "SKIP",
                    "boot digest binding",
                    "no boot_content_digest recorded (pre-slice build)",
                )
            )
        else:
            checks.append(
                _check_boot_digest_binding(release_dir, manifest, recorded_boot_digest)
            )
            checks.append(
                _check_boot_signature(
                    release_dir, manifest, nilup_path, require_signature
                )
            )

    tracked = set(DEFAULT_REQUIRED) | checksum_names
    if manifest is not None:
        tracked |= {
            meta.get("file")
            for _label, meta in _manifest_artifacts(manifest)
            if isinstance(meta, dict) and isinstance(meta.get("file"), str)
        }
    try:
        top_level = sorted(os.listdir(release_dir))
    except OSError:
        top_level = []
    extras = [
        name
        for name in top_level
        if name not in tracked and os.path.isfile(os.path.join(release_dir, name))
    ]
    if extras:
        checks.append(
            Check(
                "WARN",
                "files not covered by checksums/manifest",
                ", ".join(extras),
            )
        )

    checks.append(
        check_signature(
            update_dir=update_dir,
            key_dir=key_dir,
            nilup_path=nilup_path,
            nilupd_path=nilupd_path,
            require_signature=require_signature,
        )
    )

    return checks


def print_report(checks, release_dir):
    print(f"==> OnuronOS release verification: {release_dir}")
    for check in checks:
        print(check.render())
    counts = {"OK": 0, "WARN": 0, "SKIP": 0, "FAIL": 0}
    for check in checks:
        counts[check.status] += 1
    result = "FAIL" if counts["FAIL"] else "PASS"
    print(
        f"RESULT: {result} "
        f"({counts['OK']} ok, {counts['WARN']} warnings, "
        f"{counts['SKIP']} skipped, {counts['FAIL']} failed)"
    )
    return EXIT_PASS if result == "PASS" else EXIT_FAIL


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Verify a packaged OnuronOS release directory"
    )
    parser.add_argument("release_dir", help="directory containing checksums.txt")
    parser.add_argument(
        "--require",
        action="append",
        default=[],
        metavar="FILE",
        help="additional artifact that must exist (repeatable)",
    )
    parser.add_argument(
        "--update-dir",
        default=None,
        help="signed update directory to verify with nilup/nilupd",
    )
    parser.add_argument(
        "--key-dir",
        default=None,
        help="trusted publisher key directory passed to 'nilup verify'",
    )
    parser.add_argument(
        "--nilup",
        default=None,
        help="path to the nilup binary (default: target/debug, target/release, PATH)",
    )
    parser.add_argument(
        "--nilupd",
        default=None,
        help="path to the nilupd binary (default: target/debug, target/release, PATH)",
    )
    parser.add_argument(
        "--require-signature",
        action="store_true",
        help="turn a skipped signature step into a failure",
    )
    args = parser.parse_args(argv)

    checks = verify_release(
        args.release_dir,
        required=args.require,
        update_dir=args.update_dir,
        key_dir=args.key_dir,
        nilup_path=args.nilup,
        nilupd_path=args.nilupd,
        require_signature=args.require_signature,
    )
    return print_report(checks, args.release_dir)


if __name__ == "__main__":
    sys.exit(main())
