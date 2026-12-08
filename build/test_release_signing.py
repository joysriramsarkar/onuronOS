#!/usr/bin/env python3
"""End-to-end release-signature test using the TEST-ONLY key fixture.

The fixture key is committed to the repository and is therefore public. It is
not a release trust anchor and must never be provisioned on a device. The point
of this test is that the *real* Rust tools sign and verify a payload end to
end, and that the release gate rejects every case it should.

Covered through the real `nilup`/`nilupd` binaries:

* a payload packed and signed with the test key verifies against the test trust
  store;
* a one-byte payload change, a changed manifest, an unsigned manifest and a
  different signing key are rejected with distinct reasons;
* a truncated manifest, an unknown slot, a payload targeting the active slot
  and a stale base digest are rejected by the existing validation paths;
* `build/check-release.py --require-signature` fails for "unsigned", missing
  tooling and a missing trust store, and passes only with the test store.

The test builds `nilup` and `nilupd` itself. CI has cargo, so it runs; a host
without cargo and without already-built binaries skips with a clear reason
instead of pretending to pass.
"""
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(HERE)
FIXTURES = os.path.join(HERE, "tests", "fixtures", "release")
TRUST_STORE = os.path.join(FIXTURES, "trust-store")
PUB_FILE = os.path.join(FIXTURES, "TEST-ONLY-NOT-A-RELEASE-KEY.pub")
CHECK_RELEASE = os.path.join(HERE, "check-release.py")
KERNEL_NAME = "vmlinuz-virt"
INITRD_NAME = "nilos-initramfs.cpio.gz"

# The test key is *derived*, never stored. A committed private key (even a
# throwaway one) trips secret scanners and sets a bad example; the derivation is
# public and reproducible, which is all a test fixture needs.
TEST_KEY_LABEL = b"OnuronOS TEST-ONLY-NOT-A-RELEASE-KEY v1"
TEST_KEY_SEED = hashlib.sha256(TEST_KEY_LABEL).hexdigest()


def _hex_from_fixture(path):
    """Read pure hex from a fixture, ignoring ``#`` comment/header lines."""
    lines = []
    with open(path, "r", encoding="utf-8") as handle:
        for line in handle:
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            lines.append(line)
    return "".join(lines)


def _sha256_bytes(data):
    return hashlib.sha256(data).hexdigest()


def _find_tool(name):
    exe = name + ".exe" if os.name == "nt" else name
    candidates = [
        os.environ.get("NILUP_BIN" if name == "nilup" else "NILUPD_BIN"),
        os.path.join(TOP, "target", "debug", exe),
        os.path.join(TOP, "target", "release", exe),
        shutil.which(exe),
    ]
    for candidate in candidates:
        if candidate and os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
    return None


def _ensure_tools():
    """Return (nilup, nilupd), building them when cargo is available."""
    cargo = shutil.which("cargo")
    if cargo:
        proc = subprocess.run(
            [cargo, "build", "-p", "nilup", "-p", "nilupd"],
            cwd=TOP,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=1800,
        )
        if proc.returncode != 0:
            lines = [line for line in proc.stdout.splitlines() if line.strip()]
            tail = "\n".join(lines[-20:]) or "no output"
            raise RuntimeError(f"cargo build -p nilup -p nilupd failed:\n{tail}")
    nilup = _find_tool("nilup")
    nilupd = _find_tool("nilupd")
    if not nilup or not nilupd:
        raise unittest.SkipTest(
            "cargo is not available and nilup/nilupd are not built; "
            "CI builds them before this suite"
        )
    return nilup, nilupd


@unittest.skipIf(
    sys.platform == "win32",
    "nilupd targets Linux; the Windows simulator build does not include it",
)
class ReleaseSigningTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.nilup, cls.nilupd = _ensure_tools()
        cls.tmp = tempfile.mkdtemp(prefix="onuron-relsign-")
        cls.addClassCleanup(shutil.rmtree, cls.tmp, True)
        cls.key_file = os.path.join(cls.tmp, "test-only.key")
        with open(cls.key_file, "w", encoding="utf-8") as handle:
            handle.write(TEST_KEY_SEED + "\n")

    def setUp(self):
        self.work = tempfile.mkdtemp(dir=self.tmp)
        self.addCleanup(shutil.rmtree, self.work, True)

    # ── helpers ──────────────────────────────────────────────────────────

    def _run(self, command):
        proc = subprocess.run(
            command,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=300,
        )
        return proc.returncode, proc.stdout

    def _write_tree(self, root):
        os.makedirs(os.path.join(root, "etc"))
        os.makedirs(os.path.join(root, "usr", "bin"))
        with open(os.path.join(root, "etc", "os-release"), "wb") as handle:
            handle.write(b"NAME=OnuronOS\nID=onuron\n")
        tool = os.path.join(root, "usr", "bin", "tool")
        with open(tool, "wb") as handle:
            handle.write(b"#!/bin/sh\necho hi\n")
        os.chmod(tool, 0o755)

    def _pack(self, out_dir=None, key=None, extra=()):
        out_dir = out_dir or os.path.join(self.work, "payload")
        source = out_dir + "-source"
        self._write_tree(source)
        command = [
            self.nilup,
            "payload-pack",
            source,
            out_dir,
            "--key",
            key or self.key_file,
            "--version",
            "1.2.3",
            *extra,
        ]
        code, output = self._run(command)
        self.assertEqual(code, 0, output)
        return out_dir

    def _verify(self, update_dir, key_dir=TRUST_STORE):
        return self._run(
            [self.nilup, "verify", update_dir, "--key-dir", key_dir]
        )

    def _read_manifest(self, update_dir):
        with open(os.path.join(update_dir, "payload.json"), "r", encoding="utf-8") as handle:
            return json.load(handle)

    def _write_manifest(self, update_dir, manifest):
        with open(os.path.join(update_dir, "payload.json"), "w", encoding="utf-8") as handle:
            json.dump(manifest, handle, indent=2)

    def _init_root(self):
        root = os.path.join(self.work, "install")
        image = os.path.join(self.work, "initial.img")
        with open(image, "wb") as handle:
            handle.write(b"initial-system-image")
        code, output = self._run([self.nilupd, "init-root", root, image])
        self.assertEqual(code, 0, output)
        return root

    def _write_release_dir(self):
        root = os.path.join(self.work, "release")
        os.makedirs(root)
        kernel = b"kernel payload\n"
        initramfs = b"initramfs payload\n"
        with open(os.path.join(root, KERNEL_NAME), "wb") as handle:
            handle.write(kernel)
        with open(os.path.join(root, INITRD_NAME), "wb") as handle:
            handle.write(initramfs)
        manifest = {
            "target": "qemu-x86_64",
            "architecture": "x86_64",
            "non_release": False,
            "kernel": {
                "file": KERNEL_NAME,
                "sha256": _sha256_bytes(kernel),
                "size_bytes": len(kernel),
            },
            "initramfs": {
                "file": INITRD_NAME,
                "sha256": _sha256_bytes(initramfs),
                "size_bytes": len(initramfs),
            },
        }
        with open(os.path.join(root, "manifest.json"), "w", encoding="utf-8") as handle:
            json.dump(manifest, handle, indent=2)
        with open(os.path.join(root, "checksums.txt"), "w", encoding="utf-8") as handle:
            handle.write(f"{_sha256_bytes(kernel)}  {KERNEL_NAME}\n")
            handle.write(f"{_sha256_bytes(initramfs)}  {INITRD_NAME}\n")
        return root

    def _check_release(self, release_dir, *extra):
        return self._run([sys.executable, CHECK_RELEASE, release_dir, *extra])

    # ── signed payload ───────────────────────────────────────────────────

    def test_fixture_public_key_matches_trust_store(self):
        declared = _hex_from_fixture(PUB_FILE)
        trusted = _hex_from_fixture(
            os.path.join(TRUST_STORE, "trusted", "TEST-ONLY-NOT-A-RELEASE-KEY.pub")
        )
        self.assertEqual(declared, trusted)
        self.assertEqual(len(bytes.fromhex(declared)), 32)

    def test_signed_payload_verifies_with_test_trust_store(self):
        payload = self._pack()
        code, output = self._verify(payload)
        self.assertEqual(code, 0, output)
        self.assertIn("Verification SUCCESSFUL", output)
        self.assertIn("Format:    payload", output)

    def test_tampered_payload_file_is_rejected(self):
        payload = self._pack()
        victim = os.path.join(payload, "files", "etc", "os-release")
        with open(victim, "rb") as handle:
            data = bytearray(handle.read())
        data[len(data) // 2] ^= 0xFF
        with open(victim, "wb") as handle:
            handle.write(data)
        code, output = self._verify(payload)
        self.assertNotEqual(code, 0, output)
        self.assertIn("SHA-256 mismatch", output)

    def test_tampered_manifest_is_rejected_as_bad_signature(self):
        payload = self._pack()
        manifest = self._read_manifest(payload)
        manifest["name"] = manifest["name"] + " (tampered)"
        self._write_manifest(payload, manifest)
        code, output = self._verify(payload)
        self.assertNotEqual(code, 0, output)
        self.assertIn("signature verification failed", output)

    def test_unsigned_manifest_is_rejected(self):
        payload = self._pack()
        manifest = self._read_manifest(payload)
        manifest["signature_hex"] = None
        self._write_manifest(payload, manifest)
        code, output = self._verify(payload)
        self.assertNotEqual(code, 0, output)
        self.assertIn("unsigned", output)

    def test_payload_signed_by_untrusted_key_is_rejected(self):
        other_key = os.path.join(self.work, "untrusted.key")
        code, output = self._run([self.nilup, "keygen", other_key])
        self.assertEqual(code, 0, output)
        payload = self._pack(key=other_key)
        code, output = self._verify(payload)
        self.assertNotEqual(code, 0, output)
        self.assertIn("not trusted", output)

    # ── validation paths reused end to end ───────────────────────────────

    def test_truncated_manifest_is_rejected(self):
        payload = self._pack()
        manifest_path = os.path.join(payload, "payload.json")
        with open(manifest_path, "rb") as handle:
            data = handle.read()
        with open(manifest_path, "wb") as handle:
            handle.write(data[: len(data) // 2])
        code, output = self._verify(payload)
        self.assertNotEqual(code, 0, output)
        self.assertIn("Invalid payload manifest", output)

    def test_unknown_slot_is_rejected(self):
        payload = self._pack()
        manifest = self._read_manifest(payload)
        manifest["target_slot"] = "Z"
        self._write_manifest(payload, manifest)
        code, output = self._verify(payload)
        self.assertNotEqual(code, 0, output)
        self.assertIn("unknown slot", output)

    def test_payload_for_the_active_slot_is_rejected_at_apply(self):
        root = self._init_root()
        payload = self._pack(extra=("--target-slot", "A"))
        code, output = self._run(
            [
                self.nilupd,
                "apply-payload",
                payload,
                "--install-root",
                root,
                "--key-dir",
                TRUST_STORE,
            ]
        )
        self.assertNotEqual(code, 0, output)
        self.assertIn("inactive slot is B", output)
        with open(os.path.join(root, "active"), "r", encoding="utf-8") as handle:
            self.assertEqual(handle.read().strip(), "A")

    def test_stale_base_digest_is_rejected_at_apply(self):
        root = self._init_root()
        payload = self._pack(extra=("--current-hash", "0" * 64))
        code, output = self._run(
            [
                self.nilupd,
                "apply-payload",
                payload,
                "--install-root",
                root,
                "--key-dir",
                TRUST_STORE,
            ]
        )
        self.assertNotEqual(code, 0, output)
        self.assertIn("Running image hash does not match", output)
        with open(os.path.join(root, "active"), "r", encoding="utf-8") as handle:
            self.assertEqual(handle.read().strip(), "A")

    # ── check-release --require-signature gate ───────────────────────────

    def test_check_release_fails_when_signature_is_required_but_absent(self):
        release = self._write_release_dir()
        code, output = self._check_release(
            release,
            "--require-signature",
            "--nilup",
            self.nilup,
            "--nilupd",
            self.nilupd,
        )
        self.assertEqual(code, 1, output)
        self.assertIn("[FAIL] signed update verification (required)", output)
        self.assertIn("unsigned", output)
        self.assertIn("RESULT: FAIL", output)

    def test_check_release_passes_with_the_test_trust_store(self):
        release = self._write_release_dir()
        payload = self._pack()
        code, output = self._check_release(
            release,
            "--update-dir",
            payload,
            "--key-dir",
            TRUST_STORE,
            "--require-signature",
            "--nilup",
            self.nilup,
            "--nilupd",
            self.nilupd,
        )
        self.assertEqual(code, 0, output)
        self.assertIn("[ OK ] signed update verification", output)
        self.assertIn("RESULT: PASS", output)

    def test_check_release_does_not_treat_a_skip_as_a_pass(self):
        release = self._write_release_dir()
        missing = os.path.join(self.work, "does-not-exist")
        code, output = self._check_release(
            release,
            "--update-dir",
            missing,
            "--key-dir",
            TRUST_STORE,
            "--require-signature",
            "--nilup",
            self.nilup,
            "--nilupd",
            self.nilupd,
        )
        self.assertEqual(code, 1, output)
        self.assertIn("RESULT: FAIL", output)

    def test_check_release_fails_when_the_trust_store_is_missing(self):
        release = self._write_release_dir()
        payload = self._pack()
        code, output = self._check_release(
            release,
            "--update-dir",
            payload,
            "--key-dir",
            os.path.join(self.work, "no-such-trust-store"),
            "--require-signature",
            "--nilup",
            self.nilup,
            "--nilupd",
            self.nilupd,
        )
        self.assertEqual(code, 1, output)
        self.assertIn("no trust store", output)
        self.assertIn("RESULT: FAIL", output)

    def test_check_release_fails_with_an_empty_trust_store(self):
        release = self._write_release_dir()
        payload = self._pack()
        empty_store = os.path.join(self.work, "empty-store")
        os.makedirs(os.path.join(empty_store, "trusted"))
        code, output = self._check_release(
            release,
            "--update-dir",
            payload,
            "--key-dir",
            empty_store,
            "--require-signature",
            "--nilup",
            self.nilup,
            "--nilupd",
            self.nilupd,
        )
        self.assertEqual(code, 1, output)
        # The store exists but contains no key that signed this payload; that
        # is an untrusted publisher, not a missing trust store.
        self.assertIn("untrusted publisher", output)
        self.assertIn("RESULT: FAIL", output)

    def test_check_release_fails_when_verifier_tooling_is_missing(self):
        release = self._write_release_dir()
        payload = self._pack()
        code, output = self._check_release(
            release,
            "--update-dir",
            payload,
            "--key-dir",
            TRUST_STORE,
            "--require-signature",
            "--nilup",
            os.path.join(self.work, "missing-nilup"),
            "--nilupd",
            os.path.join(self.work, "missing-nilupd"),
        )
        self.assertEqual(code, 1, output)
        self.assertIn("no verifier tooling", output)
        self.assertIn("RESULT: FAIL", output)

    def test_check_release_reports_a_bad_signature(self):
        release = self._write_release_dir()
        payload = self._pack()
        manifest = self._read_manifest(payload)
        manifest["name"] = manifest["name"] + " (tampered)"
        self._write_manifest(payload, manifest)
        code, output = self._check_release(
            release,
            "--update-dir",
            payload,
            "--key-dir",
            TRUST_STORE,
            "--require-signature",
            "--nilup",
            self.nilup,
            "--nilupd",
            self.nilupd,
        )
        self.assertEqual(code, 1, output)
        self.assertIn("bad signature", output)
        self.assertIn("RESULT: FAIL", output)


if __name__ == "__main__":
    unittest.main()
