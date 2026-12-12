"""Regression tests for initramfs archive layout and the shipped-binary gate.

The gate is the point: `build/mkinitramfs.py` is what CI runs, so a missing
required binary must fail that path loudly instead of printing `[OK]` over an
image that lacks a daemon nilinit starts. Optional demos may be absent, but only
if the manifest says so.
"""
import contextlib
import gzip
import hashlib
import importlib.util
import io
import json
import os
import tempfile
import unittest
from unittest import mock

SCRIPT = os.path.join(os.path.dirname(__file__), "mkinitramfs.py")
SPEC = importlib.util.spec_from_file_location("mkinitramfs", SCRIPT)
mkinitramfs = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(mkinitramfs)


def cpio_entries(raw):
    """Parse enough newc to assert entry names, modes and payloads."""
    entries = {}
    pos = 0
    while pos + 110 <= len(raw):
        header = raw[pos:pos + 110]
        if header[:6] != b"070701":
            raise AssertionError(f"invalid newc magic at {pos}")
        fields = [int(header[i:i + 8], 16) for i in range(6, 110, 8)]
        mode, filesize, namesize = fields[1], fields[6], fields[11]
        pos += 110
        name = raw[pos:pos + namesize - 1].decode()
        pos += namesize
        pos = (pos + 3) & ~3
        payload = raw[pos:pos + filesize]
        pos += filesize
        pos = (pos + 3) & ~3
        if name == "TRAILER!!!":
            break
        entries[name] = (mode, payload)
    return entries


class InitramfsTests(unittest.TestCase):
    def test_archive_has_valid_newc_entries_and_executable_mode(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = os.path.join(tmp, "root")
            os.makedirs(os.path.join(root, "usr", "bin"))
            with open(os.path.join(root, "usr", "bin", "demo"), "wb") as f:
                f.write(b"#!/bin/sh\necho ok\n")
            output = os.path.join(tmp, "images", "initramfs.cpio.gz")
            mkinitramfs.create_initramfs(root, output)
            with gzip.open(output, "rb") as f:
                entries = cpio_entries(f.read())
            self.assertEqual(entries["usr/bin/demo"][1], b"#!/bin/sh\necho ok\n")
            self.assertEqual(entries["usr/bin/demo"][0] & 0o777, 0o755)
            self.assertEqual(entries["dev/console"][0] & 0o170000, 0o020000)

    @unittest.skipUnless(hasattr(os, "symlink"), "symlinks unavailable")
    def test_symlink_in_rootfs_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = os.path.join(tmp, "root")
            os.mkdir(root)
            with open(os.path.join(tmp, "payload"), "wb") as f:
                f.write(b"data")
            try:
                os.symlink(os.path.join(tmp, "payload"), os.path.join(root, "escape"))
            except OSError as exc:
                if getattr(exc, "winerror", None) == 1314:
                    self.skipTest("Windows symlink privilege unavailable")
                raise
            with self.assertRaisesRegex(RuntimeError, "Symlinks are not supported"):
                mkinitramfs.create_initramfs(root, os.path.join(tmp, "initrd.gz"))

    def test_only_executable_directories_get_executable_bit(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = os.path.join(tmp, "root")
            os.makedirs(os.path.join(root, "mybin"))
            os.makedirs(os.path.join(root, "usr", "bin"))
            for name in ("mybinary", "usr/bin/app"):
                path = os.path.join(root, name)
                os.makedirs(os.path.dirname(path), exist_ok=True)
                with open(path, "wb") as f:
                    f.write(b"x")
            out = io.BytesIO()
            mkinitramfs.CpioWriter(out)
            archive = os.path.join(tmp, "initrd.gz")
            mkinitramfs.create_initramfs(root, archive)
            with gzip.open(archive, "rb") as f:
                entries = cpio_entries(f.read())
            self.assertEqual(entries["mybinary"][0] & 0o777, 0o644)
            self.assertEqual(entries["usr/bin/app"][0] & 0o777, 0o755)

    def test_ensure_kernel_rejects_corrupted_digest(self):
        with tempfile.TemporaryDirectory() as tmp:
            bad_kernel = os.path.join(tmp, mkinitramfs.ARCH_CONFIGS["x86_64"]["kernel_name"])
            with open(bad_kernel, "wb") as f:
                f.write(b"CORRUPTED_KERNEL_DATA" * 50000)
            with self.assertRaisesRegex(RuntimeError, "integrity verification failed"):
                mkinitramfs.ensure_kernel(skip_download=True, arch="x86_64", out_dir=tmp)

    def test_unknown_arch_rejected(self):
        with self.assertRaises(ValueError):
            mkinitramfs.ensure_kernel(arch="mips64")
        with self.assertRaises(ValueError):
            mkinitramfs.prepare_rootfs(arch="mips64")

    def test_elf_machine_detection_and_validation(self):
        with tempfile.TemporaryDirectory() as tmp:
            x86_elf = os.path.join(tmp, "x86_bin")
            with open(x86_elf, "wb") as f:
                f.write(b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 10 + b"\x3e\x00")
            arm_elf = os.path.join(tmp, "arm_bin")
            with open(arm_elf, "wb") as f:
                f.write(b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 10 + b"\xb7\x00")

            self.assertEqual(mkinitramfs.get_elf_machine(x86_elf), "x86_64")
            self.assertEqual(mkinitramfs.get_elf_machine(arm_elf), "aarch64")

            self.assertEqual(mkinitramfs.validate_elf_architecture(x86_elf, "x86_64"), "x86_64")
            self.assertEqual(mkinitramfs.validate_elf_architecture(arm_elf, "aarch64"), "aarch64")

            with self.assertRaisesRegex(RuntimeError, "ELF architecture mismatch"):
                mkinitramfs.validate_elf_architecture(x86_elf, "aarch64")

            with self.assertRaisesRegex(RuntimeError, "ELF architecture mismatch"):
                mkinitramfs.validate_elf_architecture(arm_elf, "x86_64")


class PackagingConsistencyTests(unittest.TestCase):
    """A supervised daemon that is not shipped is a silent boot failure."""

    def test_every_supervised_service_binary_is_shipped(self):
        execs = mkinitramfs.load_supervised_bins()
        self.assertTrue(execs, "services.toml has no exec entries")
        missing = sorted(set(execs) - set(mkinitramfs.SHIPPED_BINS))
        self.assertEqual(
            missing,
            [],
            "supervised services missing from SHIPPED_BINS (nilinit only logs "
            f"'not available'): {missing}",
        )

    def test_exec_with_arguments_resolves_to_the_binary(self):
        # "/usr/bin/nilupd daemon" supervises `nilupd`, not a binary called
        # "nilupd daemon"; the packager must look at the first token.
        import tempfile

        with tempfile.NamedTemporaryFile("w", suffix=".toml", delete=False) as handle:
            handle.write(
                '[[services]]\nname = "x"\nexec = "/usr/bin/nilupd daemon"\n'
                'restart = "always"\n'
            )
            path = handle.name
        try:
            self.assertEqual(mkinitramfs.load_supervised_bins(path), ["nilupd"])
        finally:
            import os

            os.unlink(path)

    def test_shipped_set_is_supervised_services_plus_required_tools(self):
        supervised = set(mkinitramfs.load_supervised_bins())
        tools = set(mkinitramfs.REQUIRED_NON_SERVICE_BINS)
        self.assertEqual(
            set(mkinitramfs.SHIPPED_BINS),
            supervised | tools,
            "SHIPPED_BINS must equal the services.toml set plus the shipped "
            "non-service binaries (tools, recovery, launcher/UI apps)",
        )
        self.assertEqual(
            supervised & tools,
            set(),
            "a supervised service must not be listed as a non-service binary",
        )
        self.assertEqual(
            len(mkinitramfs.SHIPPED_BINS),
            len(set(mkinitramfs.SHIPPED_BINS)),
            "SHIPPED_BINS has duplicate entries",
        )

    def test_required_and_optional_sets_are_disjoint_and_services_are_never_optional(self):
        self.assertEqual(
            set(mkinitramfs.SHIPPED_BINS) & set(mkinitramfs.OPTIONAL_BINS),
            set(),
            "SHIPPED_BINS ∩ OPTIONAL_BINS must be empty",
        )
        self.assertFalse(
            set(mkinitramfs.OPTIONAL_BINS) & set(mkinitramfs.load_supervised_bins()),
            "a supervised service binary must never be optional",
        )
        self.assertTrue(mkinitramfs.OPTIONAL_BINS, "optional list should be explicit")

    def test_clean_rootfs_drops_binaries_removed_from_shipped_bins(self):
        # A reused rootfs must not keep a binary that is no longer shipped.
        with tempfile.TemporaryDirectory() as tmp:
            root = os.path.join(tmp, "rootfs")
            stale = os.path.join(root, "usr", "bin", "stale-daemon")
            os.makedirs(os.path.dirname(stale))
            with open(stale, "wb") as f:
                f.write(b"old")
            mkinitramfs.clean_rootfs(root)
            self.assertFalse(os.path.exists(stale))
            self.assertTrue(os.path.isdir(root))


class ShippedBinaryGateTests(unittest.TestCase):
    """End-to-end gate: main() must fail, not package an incomplete image."""

    def _run_main(self, tmp, present_names):
        release = os.path.join(tmp, "release")
        os.makedirs(release, exist_ok=True)
        for name in present_names:
            with open(os.path.join(release, name), "wb") as handle:
                handle.write(b"#!/bin/sh\nexit 0\n")
        out = os.path.join(tmp, "out")
        os.makedirs(out, exist_ok=True)
        kernel_name = mkinitramfs.ARCH_CONFIGS["x86_64"]["kernel_name"]
        kernel = os.path.join(out, kernel_name)
        with open(kernel, "wb") as handle:
            handle.write(b"kernel")

        stdout, stderr = io.StringIO(), io.StringIO()
        with contextlib.ExitStack() as stack:
            stack.enter_context(
                mock.patch.object(
                    mkinitramfs,
                    "release_dirs",
                    return_value=(release, os.path.join(tmp, "host-release"), False),
                )
            )
            stack.enter_context(
                mock.patch.object(
                    mkinitramfs.target_registry,
                    "get_target_output_dir",
                    return_value=out,
                )
            )
            stack.enter_context(
                mock.patch.object(mkinitramfs, "ensure_kernel", return_value=kernel)
            )
            stack.enter_context(
                mock.patch.object(mkinitramfs, "provision_storage_modules", lambda *a, **k: None)
            )
            stack.enter_context(contextlib.redirect_stdout(stdout))
            stack.enter_context(contextlib.redirect_stderr(stderr))
            code = mkinitramfs.main(["--target", "qemu-x86_64"])
        return code, stdout.getvalue(), stderr.getvalue(), out

    def test_missing_required_binary_fails_and_writes_no_image(self):
        with tempfile.TemporaryDirectory() as tmp:
            present = [name for name in mkinitramfs.SHIPPED_BINS if name != "nild"]
            code, stdout, stderr, out = self._run_main(tmp, present)

            self.assertEqual(code, 1, stdout + stderr)
            self.assertIn("[FAIL]", stderr)
            self.assertIn("nild", stderr, "the failure must name the missing binary")
            self.assertIn(
                os.path.join(tmp, "release", "nild"),
                stderr,
                "the failure must name the expected path",
            )
            self.assertFalse(
                os.path.exists(os.path.join(out, "nilos-initramfs.cpio.gz")),
                "a failed gate must not write a fresh initramfs",
            )
            self.assertFalse(os.path.exists(os.path.join(out, "manifest.json")))
            self.assertFalse(
                os.path.exists(os.path.join(out, "rootfs")),
                "the gate must fail before the previous rootfs is wiped",
            )
            self.assertNotIn("[OK] Initramfs created", stdout)

    def test_failed_packaging_discards_the_previous_image(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = os.path.join(tmp, "out")
            stale = os.path.join(out, "nilos-initramfs.cpio.gz")
            os.makedirs(out)
            with open(stale, "wb") as handle:
                handle.write(b"stale image from an earlier build")
            with open(os.path.join(out, "manifest.json"), "w", encoding="utf-8") as handle:
                handle.write("{}")

            present = [name for name in mkinitramfs.SHIPPED_BINS if name != "nilinit"]
            code, _, stderr, out = self._run_main(tmp, present)

            self.assertEqual(code, 1, stderr)
            self.assertFalse(
                os.path.exists(stale),
                "a stale image must not survive a failed rebuild as if it were new",
            )
            self.assertFalse(os.path.exists(os.path.join(out, "manifest.json")))

    def test_missing_optional_binary_succeeds_and_is_recorded(self):
        with tempfile.TemporaryDirectory() as tmp:
            present = list(mkinitramfs.SHIPPED_BINS) + ["bootsplash"]
            code, stdout, stderr, out = self._run_main(tmp, present)

            self.assertEqual(code, 0, stdout + stderr)
            self.assertIn("[WARN] optional binary not built", stdout)
            self.assertIn("animdemo", stdout)

            with open(os.path.join(out, "manifest.json"), encoding="utf-8") as handle:
                manifest = json.load(handle)
            self.assertTrue(manifest["verified"])
            self.assertIn("bootsplash", manifest["binaries"])
            self.assertEqual(
                manifest["binary_manifest"]["required"],
                list(mkinitramfs.SHIPPED_BINS),
            )
            self.assertEqual(manifest["binary_manifest"]["required_missing"], [])
            self.assertEqual(
                set(manifest["binary_manifest"]["optional_not_installed"]),
                set(mkinitramfs.OPTIONAL_BINS) - {"bootsplash"},
            )
            for name in mkinitramfs.SHIPPED_BINS:
                self.assertEqual(
                    len(manifest["binaries"][name]["sha256"]),
                    64,
                    f"{name} should carry a real sha256",
                )
            self.assertFalse(manifest["non_release"])
            self.assertIn("not booted", manifest["verified_scope"])

    def test_manifest_marks_verified_false_when_a_required_binary_is_absent(self):
        with tempfile.TemporaryDirectory() as tmp:
            kernel = os.path.join(tmp, "vmlinuz-virt")
            initrd = os.path.join(tmp, "nilos-initramfs.cpio.gz")
            for path in (kernel, initrd):
                with open(path, "wb") as handle:
                    handle.write(b"bytes")
            installed = {
                "nilinit": {
                    "path": "usr/bin/nilinit",
                    "sha256": "a" * 64,
                    "elf_machine": "x86_64",
                    "source": "musl",
                }
            }
            with contextlib.redirect_stdout(io.StringIO()):
                mkinitramfs.write_manifest_and_checksums(
                    tmp, "x86_64", kernel, initrd, installed
                )
            with open(os.path.join(tmp, "manifest.json"), encoding="utf-8") as handle:
                manifest = json.load(handle)

            self.assertFalse(manifest["verified"])
            self.assertIn("nild", manifest["binary_manifest"]["required_missing"])
            self.assertIn("nilinit", manifest["binary_manifest"]["required_installed"])


class BootManifestTests(unittest.TestCase):
    """P1-1.1 boot manifest: RFC 8032 signing + shared content digest."""

    # RFC 8032 section 7.1 TEST 1 (empty message) and TEST 2 ("r").
    VECTORS = [
        (
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            "",
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
            "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        ),
        (
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            "r",
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69d"
            "a085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        ),
    ]

    def test_ed25519_signing_matches_rfc8032_vectors(self):
        for seed_hex, pub_hex, msg, sig_hex in self.VECTORS:
            pub, sig = mkinitramfs.ed25519_sign(bytes.fromhex(seed_hex), msg.encode())
            self.assertEqual(pub.hex(), pub_hex)
            self.assertEqual(sig.hex(), sig_hex)

    def test_content_digest_is_deterministic_and_excludes_runtime_dirs(self):
        with tempfile.TemporaryDirectory() as tmp:
            os.makedirs(os.path.join(tmp, "etc", "nilos"))
            os.makedirs(os.path.join(tmp, "usr", "bin"))
            os.makedirs(os.path.join(tmp, "proc"))
            with open(os.path.join(tmp, "usr", "bin", "x"), "w") as fh:
                fh.write("payload")
            os.write(os.open(os.path.join(tmp, "proc", "cmdline"), os.O_CREAT | os.O_WRONLY), b"noise")
            os.symlink("x", os.path.join(tmp, "usr", "bin", "link"))
            first = mkinitramfs.boot_content_digest(tmp)
            self.assertEqual(first, mkinitramfs.boot_content_digest(tmp))
            # Runtime-dir noise must not change the digest.
            os.write(os.open(os.path.join(tmp, "proc", "cmdline"), os.O_WRONLY | os.O_APPEND), b"more")
            self.assertEqual(first, mkinitramfs.boot_content_digest(tmp))
            # Content change must change it.
            with open(os.path.join(tmp, "usr", "bin", "x"), "a") as fh:
                fh.write("!")
            self.assertNotEqual(first, mkinitramfs.boot_content_digest(tmp))

    def test_content_digest_excludes_manifest_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            os.makedirs(os.path.join(tmp, "etc", "nilos"))
            with open(os.path.join(tmp, "etc", "nilos", "boot-manifest.json"), "w") as fh:
                fh.write("{}")
            before = mkinitramfs.boot_content_digest(tmp)
            with open(os.path.join(tmp, "etc", "nilos", "boot-manifest.json"), "w") as fh:
                fh.write('{"tampered": true}')
            self.assertEqual(before, mkinitramfs.boot_content_digest(tmp))

    def test_cmdline_canonical_hash_strips_digest_token(self):
        with_digest = "console=ttyS0 onuron.initramfs_sha256=abc123 init=/init  panic=-1"
        without = "console=ttyS0 init=/init panic=-1"
        self.assertEqual(
            mkinitramfs.boot_cmdline_sha256(with_digest),
            mkinitramfs.boot_cmdline_sha256(without),
        )

    def test_manifest_written_only_with_seed_env(self):
        with tempfile.TemporaryDirectory() as tmp:
            os.makedirs(os.path.join(tmp, "etc", "nilos"))
            with open(os.path.join(tmp, "file.txt"), "w") as fh:
                fh.write("x")
            with unittest.mock.patch.dict(os.environ, {}, clear=True):
                self.assertIsNone(mkinitramfs.maybe_write_boot_manifest(tmp, None))
            self.assertFalse(
                os.path.exists(os.path.join(tmp, "etc", "nilos", "boot-manifest.json"))
            )
            seed = hashlib.sha256(b"test").hexdigest()
            env = {
                "ONURON_BOOT_SIGN_SEED_HEX": seed,
                "ONURON_BOOT_SIGNER_ID": "TEST-ONLY-NOT-A-RELEASE-KEY",
                "ONURON_BOOT_CMDLINE": "console=ttyS0 init=/init panic=-1 onuron.initramfs_sha256=PLACEHOLDER",
            }
            with unittest.mock.patch.dict(os.environ, env, clear=True):
                manifest = mkinitramfs.maybe_write_boot_manifest(tmp, None)
            self.assertIsNotNone(manifest)
            self.assertEqual(manifest["signer"], "TEST-ONLY-NOT-A-RELEASE-KEY")
            self.assertEqual(len(manifest["pubkey_hex"]), 64)
            sig = open(os.path.join(tmp, "etc", "nilos", "boot-manifest.sig")).read().strip()
            self.assertEqual(len(sig), 128)
            raw = open(os.path.join(tmp, "etc", "nilos", "boot-manifest.json"), "rb").read()
            pub, expected_sig = mkinitramfs.ed25519_sign(bytes.fromhex(seed), raw)
            self.assertEqual(sig, expected_sig.hex())
            self.assertEqual(pub.hex(), manifest["pubkey_hex"])


if __name__ == "__main__":
    unittest.main()

