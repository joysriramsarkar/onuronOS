#!/usr/bin/env python3
"""Tests for build/check-release.py (release artifact verification)."""
import hashlib
import importlib.util
import io
import json
import os
import tempfile
import unittest
from contextlib import redirect_stdout

HERE = os.path.dirname(os.path.abspath(__file__))


def _load(name, filename):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


check_release = _load("check_release", "check-release.py")

KERNEL_NAME = "vmlinuz-virt"
INITRD_NAME = "nilos-initramfs.cpio.gz"


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def write_release(
    root,
    kernel=b"kernel payload",
    initramfs=b"initramfs payload",
    manifest_sha_override=None,
    manifest_size_override=None,
    non_release=False,
    extra_checksum=None,
    boot_content_digest=None,
):
    os.makedirs(root, exist_ok=True)
    with open(os.path.join(root, KERNEL_NAME), "wb") as handle:
        handle.write(kernel)
    with open(os.path.join(root, INITRD_NAME), "wb") as handle:
        handle.write(initramfs)

    kernel_sha = manifest_sha_override or sha256(kernel)
    initrd_sha = sha256(initramfs)
    kernel_size = (
        manifest_size_override
        if manifest_size_override is not None
        else len(kernel)
    )
    manifest = {
        "target": "qemu-x86_64",
        "architecture": "x86_64",
        "non_release": non_release,
        "kernel": {
            "file": KERNEL_NAME,
            "sha256": kernel_sha,
            "size_bytes": kernel_size,
        },
        "initramfs": {
            "file": INITRD_NAME,
            "sha256": initrd_sha,
            "size_bytes": len(initramfs),
        },
        "verified": True,
    }
    if boot_content_digest is not None:
        manifest["boot_content_digest"] = boot_content_digest
    with open(os.path.join(root, "manifest.json"), "w", encoding="utf-8") as handle:
        json.dump(manifest, handle, indent=2)

    lines = [
        f"{sha256(kernel)}  {KERNEL_NAME}",
        f"{sha256(initramfs)}  {INITRD_NAME}",
    ]
    if extra_checksum:
        lines.append(extra_checksum)
    with open(os.path.join(root, "checksums.txt"), "w", encoding="utf-8") as handle:
        handle.write("\n".join(lines) + "\n")
    return root


def run_main(argv):
    stdout = io.StringIO()
    with redirect_stdout(stdout):
        code = check_release.main(argv)
    return code, stdout.getvalue()


def cpio_with_boot_manifest(content_sha256):
    mk = _load("mkinitramfs_for_boot_binding", "mkinitramfs.py")
    with tempfile.TemporaryDirectory() as td:
        etc = os.path.join(td, "etc", "nilos")
        os.makedirs(etc)
        seed = hashlib.sha256(b"check-release-boot-test-seed").digest()
        manifest = {
            "format": 1,
            "signer": "check-release-test",
            "arch": "x86_64",
            "pubkey_hex": mk._ed25519_publickey(seed)[0].hex(),
            "kernel_sha256": "",
            "cmdline_sha256": "",
            "content_sha256": content_sha256,
        }
        manifest_bytes = json.dumps(
            manifest, sort_keys=True, separators=(",", ":")
        ).encode()
        _pub, sig = mk.ed25519_sign(seed, manifest_bytes)
        with open(os.path.join(etc, "boot-manifest.json"), "wb") as fh:
            fh.write(manifest_bytes)
        with open(os.path.join(etc, "boot-manifest.sig"), "w", encoding="utf-8") as fh:
            fh.write(sig.hex() + "\n")
        return mk.serialize_initramfs(td)


def write_stub_nilup(root, exit_code=0):
    path = os.path.join(root, "nilup-stub")
    with open(path, "w", encoding="utf-8") as fh:
        fh.write("#!/bin/sh\nexit %d\n" % exit_code)
    os.chmod(path, 0o755)
    return path


def cpio_without_boot_manifest():
    mk = _load("mkinitramfs_for_boot_binding", "mkinitramfs.py")
    with tempfile.TemporaryDirectory() as td:
        os.makedirs(os.path.join(td, "usr", "bin"))
        with open(os.path.join(td, "usr", "bin", "hello"), "wb") as fh:
            fh.write(b"hello\n")
        return mk.serialize_initramfs(td)


class ReleaseVerificationTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = os.path.join(self._tmp.name, "release")

    def tearDown(self):
        self._tmp.cleanup()

    def verify(self, *extra):
        return run_main([self.root, *extra])

    def test_good_release_passes(self):
        write_release(self.root)
        code, stdout = self.verify()
        self.assertEqual(code, 0, stdout)
        self.assertIn("RESULT: PASS", stdout)

    def test_boot_digest_binding_match_passes(self):
        digest = "a" * 64
        write_release(
            self.root,
            initramfs=cpio_with_boot_manifest(digest),
            boot_content_digest=digest,
        )
        code, stdout = self.verify()
        self.assertEqual(code, 0, stdout)
        self.assertIn("boot digest binding", stdout)

    def test_boot_digest_binding_mismatch_fails(self):
        write_release(
            self.root,
            initramfs=cpio_with_boot_manifest("b" * 64),
            boot_content_digest="a" * 64,
        )
        code, stdout = self.verify()
        self.assertNotEqual(code, 0, stdout)
        self.assertIn("boot digest binding", stdout)

    def test_boot_digest_binding_unreadable_initramfs_fails(self):
        # Recorded digest but the initramfs is not a cpio archive at all.
        write_release(self.root, boot_content_digest="a" * 64)
        code, stdout = self.verify()
        self.assertNotEqual(code, 0, stdout)
        self.assertIn("boot digest binding", stdout)

    def test_boot_digest_binding_missing_embedded_manifest_fails(self):
        write_release(
            self.root,
            initramfs=cpio_without_boot_manifest(),
            boot_content_digest="a" * 64,
        )
        code, stdout = self.verify()
        self.assertNotEqual(code, 0, stdout)
        self.assertIn("boot digest binding", stdout)

    def test_boot_digest_binding_absent_is_skipped_not_failed(self):
        write_release(self.root)
        code, stdout = self.verify()
        self.assertEqual(code, 0, stdout)
        self.assertIn("boot digest binding", stdout)

    def test_boot_signature_verifies_with_stub_verifier(self):
        digest = "a" * 64
        write_release(
            self.root,
            initramfs=cpio_with_boot_manifest(digest),
            boot_content_digest=digest,
        )
        stub = write_stub_nilup(self._tmp.name, 0)
        code, stdout = self.verify("--nilup", stub)
        self.assertEqual(code, 0, stdout)
        self.assertIn("boot manifest signature", stdout)

    def test_boot_signature_rejection_fails(self):
        digest = "a" * 64
        write_release(
            self.root,
            initramfs=cpio_with_boot_manifest(digest),
            boot_content_digest=digest,
        )
        stub = write_stub_nilup(self._tmp.name, 1)
        code, stdout = self.verify("--nilup", stub)
        self.assertNotEqual(code, 0, stdout)
        self.assertIn("boot manifest signature", stdout)

    def test_boot_signature_skips_without_verifier(self):
        digest = "a" * 64
        write_release(
            self.root,
            initramfs=cpio_with_boot_manifest(digest),
            boot_content_digest=digest,
        )
        code, stdout = self.verify(
            "--nilup", os.path.join(self._tmp.name, "no-such-nilup")
        )
        self.assertEqual(code, 0, stdout)
        self.assertIn("boot manifest signature", stdout)

    def test_tampered_file_fails(self):
        write_release(self.root)
        with open(os.path.join(self.root, KERNEL_NAME), "ab") as handle:
            handle.write(b"tampered")
        code, stdout = self.verify()
        self.assertEqual(code, 1)
        self.assertIn("checksum mismatch", stdout)
        self.assertIn("RESULT: FAIL", stdout)

    def test_missing_file_fails(self):
        write_release(self.root)
        os.unlink(os.path.join(self.root, INITRD_NAME))
        code, stdout = self.verify()
        self.assertEqual(code, 1)
        self.assertIn("checksum entry has no file", stdout)

    def test_extra_checksum_entry_fails(self):
        write_release(
            self.root,
            extra_checksum=f"{'0' * 64}  ghost.bin",
        )
        code, stdout = self.verify()
        self.assertEqual(code, 1)
        self.assertIn("ghost.bin", stdout)

    def test_manifest_digest_mismatch_fails(self):
        write_release(self.root, manifest_sha_override="0" * 64)
        code, stdout = self.verify()
        self.assertEqual(code, 1)
        self.assertIn("manifest kernel digest mismatch", stdout)

    def test_manifest_size_mismatch_fails(self):
        write_release(self.root, manifest_size_override=1)
        code, stdout = self.verify()
        self.assertEqual(code, 1)
        self.assertIn("manifest kernel size mismatch", stdout)

    def test_non_release_manifest_fails(self):
        write_release(self.root, non_release=True)
        code, stdout = self.verify()
        self.assertEqual(code, 1)
        self.assertIn("non_release", stdout)

    def test_malformed_checksums_fails(self):
        write_release(self.root)
        with open(os.path.join(self.root, "checksums.txt"), "a", encoding="utf-8") as handle:
            handle.write("not-a-checksum-line\n")
        code, stdout = self.verify()
        self.assertEqual(code, 1)
        self.assertIn("checksums.txt is unreadable", stdout)

    def test_unsafe_checksum_path_is_rejected(self):
        write_release(self.root)
        with open(os.path.join(self.root, "checksums.txt"), "a", encoding="utf-8") as handle:
            handle.write(f"{'0' * 64}  ../escape\n")
        code, stdout = self.verify()
        self.assertEqual(code, 1)
        self.assertIn("unsafe path", stdout)

    def test_required_artifact_missing_fails(self):
        write_release(self.root)
        code, stdout = self.verify("--require", "nilos.img")
        self.assertEqual(code, 1)
        self.assertIn("required artifact missing: nilos.img", stdout)

    def test_missing_release_directory_fails(self):
        code, stdout = run_main([os.path.join(self._tmp.name, "nope")])
        self.assertEqual(code, 1)
        self.assertIn("release directory", stdout)


class SignatureStepTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = os.path.join(self._tmp.name, "release")
        write_release(self.root)
        self.update_dir = os.path.join(self._tmp.name, "update")
        os.makedirs(self.update_dir)
        self.key_dir = os.path.join(self._tmp.name, "keys")
        os.makedirs(self.key_dir)

    def tearDown(self):
        self._tmp.cleanup()

    def _script(self, name, body):
        path = os.path.join(self._tmp.name, name)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write("#!/bin/sh\n" + body + "\n")
        os.chmod(path, 0o755)
        return path

    def verify(self, *extra):
        return run_main([self.root, *extra])

    def test_nilupd_with_key_dir_is_skipped_with_reason(self):
        fake = self._script("nilupd", "exit 0")
        code, stdout = self.verify(
            "--update-dir", self.update_dir,
            "--key-dir", self.key_dir,
            "--nilup", os.path.join(self._tmp.name, "missing-nilup"),
            "--nilupd", fake,
        )
        self.assertEqual(code, 0, stdout)
        self.assertIn("[SKIP] signed update verification", stdout)
        self.assertIn("cannot take --key-dir", stdout)

    def test_signature_is_skipped_when_no_update_dir(self):
        code, stdout = self.verify()
        self.assertEqual(code, 0, stdout)
        self.assertIn("[SKIP] signed update verification", stdout)
        self.assertIn("RESULT: PASS", stdout)

    def test_required_signature_turns_skip_into_failure(self):
        code, stdout = self.verify("--require-signature")
        self.assertEqual(code, 1)
        self.assertIn("[FAIL] signed update verification (required)", stdout)
        self.assertIn("RESULT: FAIL", stdout)

    def test_skip_is_reported_when_binary_is_absent(self):
        code, stdout = self.verify(
            "--update-dir", self.update_dir,
            "--key-dir", self.key_dir,
            "--nilup", os.path.join(self._tmp.name, "missing-nilup"),
            "--nilupd", os.path.join(self._tmp.name, "missing-nilupd"),
        )
        self.assertEqual(code, 0, stdout)
        self.assertIn("[SKIP] signed update verification", stdout)
        self.assertIn("not an executable file", stdout)

    def test_nilup_without_key_dir_is_skipped(self):
        fake = self._script("nilup", "exit 0")
        code, stdout = self.verify(
            "--update-dir", self.update_dir,
            "--nilup", fake,
            "--nilupd", os.path.join(self._tmp.name, "missing-nilupd"),
        )
        self.assertEqual(code, 0, stdout)
        self.assertIn("[SKIP] signed update verification", stdout)
        self.assertIn("requires --key-dir", stdout)

    def test_required_signature_fails_when_binary_is_absent(self):
        code, stdout = self.verify(
            "--update-dir", self.update_dir,
            "--key-dir", self.key_dir,
            "--nilup", os.path.join(self._tmp.name, "missing-nilup"),
            "--nilupd", os.path.join(self._tmp.name, "missing-nilupd"),
            "--require-signature",
        )
        self.assertEqual(code, 1)
        self.assertIn("[FAIL] signed update verification (required)", stdout)

    def test_signature_verification_runs_the_cli(self):
        marker = os.path.join(self._tmp.name, "called.txt")
        fake = self._script(
            "nilup", f'echo "$@" > "{marker}"; echo "[nilup] Verification SUCCESSFUL"'
        )
        code, stdout = self.verify(
            "--update-dir", self.update_dir,
            "--key-dir", self.key_dir,
            "--nilup", fake,
        )
        self.assertEqual(code, 0, stdout)
        self.assertIn("[ OK ] signed update verification", stdout)
        with open(marker, "r", encoding="utf-8") as handle:
            arguments = handle.read()
        self.assertIn("verify", arguments)
        self.assertIn(self.update_dir, arguments)
        self.assertIn("--key-dir", arguments)

    def test_signature_failure_fails_the_release(self):
        fake = self._script("nilup", "echo '[ERROR] tampered'; exit 7")
        code, stdout = self.verify(
            "--update-dir", self.update_dir,
            "--key-dir", self.key_dir,
            "--nilup", fake,
        )
        self.assertEqual(code, 1)
        self.assertIn("[FAIL] signed update verification", stdout)
        self.assertIn("exit 7", stdout)


if __name__ == "__main__":
    unittest.main()
