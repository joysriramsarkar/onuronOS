"""Regression tests for initramfs archive layout and unsafe input handling."""
import gzip
import importlib.util
import io
import os
import tempfile
import unittest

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
        import re

        services = os.path.join(
            os.path.dirname(SCRIPT), "..", "etc", "nilos", "services.toml"
        )
        with open(services, encoding="utf-8") as f:
            text = f.read()
        execs = re.findall(r'exec = "([^"]+)"', text)
        self.assertTrue(execs, "services.toml has no exec entries")
        missing = sorted({os.path.basename(e) for e in execs} - set(mkinitramfs.SHIPPED_BINS))
        self.assertEqual(
            missing,
            [],
            "supervised services missing from SHIPPED_BINS (nilinit only logs "
            f"'not available'): {missing}",
        )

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


if __name__ == "__main__":
    unittest.main()

