#!/usr/bin/env python3
"""F1 regression tests: deterministic initramfs and disk image builds.

These exercise the determinism helpers on small temporary trees only; they need
neither QEMU nor the network.
"""
import gzip
import hashlib
import importlib.util
import io
import os
import shutil
import stat
import struct
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))


def _load(name, filename):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


mkinitramfs = _load("mkinitramfs", "mkinitramfs.py")
mkdisk = _load("mkdisk", "mkdisk.py")


def make_root(root):
    """Create a tiny representative rootfs tree."""
    os.makedirs(os.path.join(root, "usr", "bin"))
    os.makedirs(os.path.join(root, "etc", "nilos"))
    with open(os.path.join(root, "init"), "wb") as f:
        f.write(b"#!/bin/sh\necho booting\n")
    with open(os.path.join(root, "usr", "bin", "nilinit"), "wb") as f:
        f.write(b"\x7fELF fake binary")
    with open(os.path.join(root, "etc", "nilos", "services.toml"), "wb") as f:
        f.write(b"[[services]]\nname = 'x'\n")
    return root


class InitramfsReproducibilityTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = make_root(os.path.join(self._tmp.name, "root"))

    def tearDown(self):
        self._tmp.cleanup()

    def test_serialize_is_byte_identical_across_calls(self):
        first = mkinitramfs.serialize_initramfs(self.root)
        second = mkinitramfs.serialize_initramfs(self.root)
        self.assertEqual(first, second)
        self.assertEqual(
            hashlib.sha256(first).hexdigest(),
            hashlib.sha256(second).hexdigest(),
        )

    def test_check_reproducible_reports_ok(self):
        ok, first, second = mkinitramfs.check_reproducible(self.root)
        self.assertTrue(ok)
        self.assertEqual(first, second)

    def test_different_content_changes_digest(self):
        first = mkinitramfs.serialize_initramfs(self.root)
        with open(os.path.join(self.root, "usr", "bin", "nilinit"), "wb") as f:
            f.write(b"\x7fELF different")
        second = mkinitramfs.serialize_initramfs(self.root)
        self.assertNotEqual(
            hashlib.sha256(first).hexdigest(),
            hashlib.sha256(second).hexdigest(),
        )

    def test_gzip_header_has_zero_mtime_and_no_filename(self):
        blob = mkinitramfs.gzip_compress(b"payload")
        self.assertEqual(blob[0:2], b"\x1f\x8b")
        self.assertEqual(blob[2], 8, "deflate compression method expected")
        flags = blob[3]
        self.assertEqual(flags & 0x08, 0, "FNAME flag must not be set")
        mtime = struct.unpack("<I", blob[4:8])[0]
        self.assertEqual(mtime, 0, "gzip MTIME must be pinned to zero")
        # Round-trips.
        self.assertEqual(gzip.decompress(blob), b"payload")

    def test_create_initramfs_writes_identical_files_twice(self):
        out_a = os.path.join(self._tmp.name, "a", "initrd.gz")
        out_b = os.path.join(self._tmp.name, "b", "initrd.gz")
        mkinitramfs.create_initramfs(self.root, out_a)
        mkinitramfs.create_initramfs(self.root, out_b)
        with open(out_a, "rb") as f:
            a = f.read()
        with open(out_b, "rb") as f:
            b = f.read()
        self.assertEqual(a, b)


class DiskImageReproducibilityTests(unittest.TestCase):
    def test_synthetic_disk_image_is_deterministic(self):
        with tempfile.TemporaryDirectory() as tmp:
            first = os.path.join(tmp, "first.img")
            second = os.path.join(tmp, "second.img")
            # Small size keeps the test fast; determinism is size-independent.
            mkdisk.build_synthetic_image(first, size_mb=4)
            mkdisk.build_synthetic_image(second, size_mb=4)
            with open(first, "rb") as f:
                h1 = hashlib.sha256(f.read()).hexdigest()
            with open(second, "rb") as f:
                h2 = hashlib.sha256(f.read()).hexdigest()
            self.assertEqual(h1, h2)
            self.assertEqual(os.path.getsize(first), 4 * 1024 * 1024)

    def test_synthetic_superblock_magic_and_label(self):
        with tempfile.TemporaryDirectory() as tmp:
            image = os.path.join(tmp, "img")
            mkdisk.build_synthetic_image(image, size_mb=4)
            with open(image, "rb") as f:
                f.seek(1024)
                sb = f.read(2048)
            self.assertEqual(struct.unpack("<H", sb[56:58])[0], mkdisk.EXT2_MAGIC)
            self.assertEqual(sb[120:136].rstrip(b"\x00"), b"nilos-data")


def make_populate_tree(root):
    """Representative populate_dir: nesting, modes, empty file, symlink."""
    layout = {
        "config/oobe_done": b"true\n",
        "config/device.toml": b'name = "Onuron Test Device"\n',
        "deep/a/b/c.txt": b"nested\n",
        "empty": b"",
        "run/script.sh": b"#!/bin/sh\necho hi\n",
    }
    os.makedirs(root, exist_ok=True)
    for rel, content in layout.items():
        path = os.path.join(root, rel.replace("/", os.sep))
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "wb") as f:
            f.write(content)
    os.chmod(os.path.join(root, "run", "script.sh"), 0o755)
    os.symlink("config/oobe_done", os.path.join(root, "link"))
    return root


def tree_snapshot(root):
    """Return {relpath: (kind, mode, mtime, content/target)} sorted by path."""
    snapshot = {}
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        for name in sorted(dirnames + filenames):
            path = os.path.join(dirpath, name)
            rel = os.path.relpath(path, root)
            st = os.lstat(path)
            kind = "link" if os.path.islink(path) else ("dir" if os.path.isdir(path) else "file")
            if kind == "link":
                payload = os.readlink(path)
            elif kind == "file":
                with open(path, "rb") as f:
                    payload = f.read()
            else:
                payload = None
            snapshot[rel] = (kind, stat.S_IMODE(st.st_mode), int(st.st_mtime), payload)
    return snapshot


class RealImageDeterminismTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = make_populate_tree(os.path.join(self._tmp.name, "populate"))

    def tearDown(self):
        self._tmp.cleanup()

    def test_reproducible_env_sets_both_timestamp_vars(self):
        base = {"PATH": "/usr/bin", "SOURCE_DATE_EPOCH": "1"}
        env = mkdisk.reproducible_env(base)
        self.assertEqual(env["SOURCE_DATE_EPOCH"], str(mkdisk.FIXED_MTIME))
        self.assertEqual(env["E2FSPROGS_FAKE_TIME"], str(mkdisk.FIXED_MTIME))
        self.assertEqual(env["PATH"], "/usr/bin", "existing env must be preserved")
        self.assertEqual(base["SOURCE_DATE_EPOCH"], "1", "caller env must not be mutated")
        self.assertNotIn("E2FSPROGS_FAKE_TIME", base)

    def test_normalize_metadata_pins_mtime(self):
        path = os.path.join(self.root, "config", "oobe_done")
        os.utime(path, (42, 42))
        mkdisk.normalize_metadata(path, mtime=mkdisk.FIXED_MTIME, uid=0, gid=0)
        self.assertEqual(int(os.stat(path).st_mtime), mkdisk.FIXED_MTIME)

    def test_stage_tree_is_byte_and_metadata_identical(self):
        first = os.path.join(self._tmp.name, "staged-a")
        second = os.path.join(self._tmp.name, "staged-b")
        mkdisk.stage_tree(self.root, first)
        mkdisk.stage_tree(self.root, second)
        self.assertEqual(tree_snapshot(first), tree_snapshot(second))
        # Content, modes and symlinks survive staging.
        with open(os.path.join(first, "deep", "a", "b", "c.txt"), "rb") as f:
            self.assertEqual(f.read(), b"nested\n")
        self.assertEqual(
            os.stat(os.path.join(first, "run", "script.sh")).st_mode & 0o111, 0o111)
        self.assertTrue(os.path.islink(os.path.join(first, "link")))
        self.assertEqual(os.readlink(os.path.join(first, "link")), "config/oobe_done")

    def test_stage_tree_creates_entries_in_sorted_order(self):
        # Create the source in reverse order; staging must create the entries in
        # sorted order so mke2fs -d readdir() sees a content-derived order (the
        # host filesystem's own readdir order must not leak into the image).
        reverse = os.path.join(self._tmp.name, "reverse")
        os.makedirs(reverse)
        for name in ("zeta.txt", "mike.txt", "alpha.txt"):
            with open(os.path.join(reverse, name), "wb") as f:
                f.write(name.encode())
        staged = os.path.join(self._tmp.name, "staged-reverse")
        created = []
        real_copyfile = shutil.copyfile

        def recording_copyfile(src, dst):
            created.append(os.path.basename(dst))
            return real_copyfile(src, dst)

        with mock.patch.object(mkdisk.shutil, "copyfile", recording_copyfile):
            mkdisk.stage_tree(reverse, staged)
        self.assertEqual(created, ["alpha.txt", "mike.txt", "zeta.txt"])
        self.assertEqual(sorted(os.listdir(staged)),
                         ["alpha.txt", "mike.txt", "zeta.txt"])

    def test_stage_tree_does_not_modify_the_source(self):
        before = tree_snapshot(self.root)
        mkdisk.stage_tree(self.root, os.path.join(self._tmp.name, "staged"))
        self.assertEqual(tree_snapshot(self.root), before)

    def test_hash_seed_support_is_boolean_and_cached(self):
        mkfs = mkdisk.mke2fs_path()
        if not mkfs:
            self.skipTest("mke2fs not installed")
        first = mkdisk.hash_seed_supported(mkfs)
        self.assertIsInstance(first, bool)
        self.assertEqual(mkdisk.hash_seed_supported(mkfs), first)

    def test_real_image_is_byte_identical_when_e2fsprogs_supports_it(self):
        mkfs = mkdisk.mke2fs_path()
        if not mkfs or not mkdisk.debugfs_path():
            self.skipTest("e2fsprogs (mke2fs + debugfs) not installed")
        if not mkdisk.hash_seed_supported(mkfs):
            self.skipTest("mke2fs predates -E hash_seed; not deterministic on this host")
        ok, first, second = mkdisk.check_real_image_reproducible(self.root, size_mb=16)
        self.assertTrue(ok, f"real ext4 images differ: {first} != {second}")
        self.assertEqual(first, second)

    def test_real_image_has_the_fixed_uuid_and_label(self):
        mkfs = mkdisk.mke2fs_path()
        if not mkfs or not mkdisk.debugfs_path():
            self.skipTest("e2fsprogs (mke2fs + debugfs) not installed")
        image = os.path.join(self._tmp.name, "uuid.img")
        mkdisk.build_real_image(image, size_mb=16, populate_dir=self.root)
        with open(image, "rb") as f:
            f.seek(1024)
            sb = f.read(1024)
        self.assertEqual(struct.unpack("<H", sb[56:58])[0], mkdisk.EXT2_MAGIC)
        self.assertEqual(sb[104:120].hex(),
                         "11" * 4 + "22" * 2 + "33" * 2 + "44" * 2 + "55" * 6)
        self.assertEqual(sb[120:136].rstrip(b"\x00"), b"nilos-data")

    def test_build_real_image_still_works_without_hash_seed_support(self):
        # An e2fsprogs too old for -E hash_seed must produce a mountable image
        # with a loud warning, not fail and not claim determinism.
        mkfs = mkdisk.mke2fs_path()
        if not mkfs:
            self.skipTest("mke2fs not installed")
        image = os.path.join(self._tmp.name, "legacy.img")
        out = io.StringIO()
        with mock.patch.object(mkdisk, "hash_seed_supported", return_value=False), \
                redirect_stdout(out):
            mkdisk.build_real_image(image, size_mb=16, populate_dir=self.root)
        self.assertIn("NOT", out.getvalue())
        with open(image, "rb") as f:
            f.seek(1024)
            sb = f.read(1024)
        self.assertEqual(struct.unpack("<H", sb[56:58])[0], mkdisk.EXT2_MAGIC)



if __name__ == "__main__":
    unittest.main()