#!/usr/bin/env python3
"""Tests for build/fajita/make_fajita_rootfs.py (ladder rung 14).

Synthetic inputs only: a tiny base rootfs and dummy firmware files
against the real fajita manifest (entries carry no recorded hashes
yet, so any content passes resolve_firmware's presence check — the
hash-recording path is covered by test_fajita_pipeline.py).
"""
import importlib.util
import json
import os
import shutil
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))


def _load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


make_rootfs = _load("make_fajita_rootfs", os.path.join(HERE, "fajita", "make_fajita_rootfs.py"))
BF = _load("build_fajita", os.path.join(HERE, "fajita", "build_fajita.py"))


class AssembleRootfsTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="fajita-rootfs-test-")
        self.base = os.path.join(self.tmp, "base")
        os.makedirs(os.path.join(self.base, "etc", "nilos"))
        with open(os.path.join(self.base, "init"), "w") as fh:
            fh.write("fake-init")
        with open(os.path.join(self.base, "etc", "nilos", "services.toml"), "w") as fh:
            fh.write("# services\n")

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_staging_without_firmware_is_honest_parts_only(self):
        out = os.path.join(self.tmp, "rootfs")
        manifest = make_rootfs.assemble_rootfs(self.base, out)
        self.assertTrue(os.path.isfile(os.path.join(out, "init")))
        self.assertTrue(os.path.isdir(os.path.join(out, "data")))
        self.assertTrue(os.path.isdir(os.path.join(out, "mnt", "vendor", "op2")))
        self.assertTrue(os.path.isdir(os.path.join(out, "persist")))
        self.assertEqual(manifest["firmware"]["status"], "absent")
        self.assertEqual(manifest["modules"]["status"], "absent")
        self.assertEqual(manifest["device"], "oneplus-fajita")

    def _spec_without_hashes(self):
        # The real manifest pins sha256 for reviewed upstream files;
        # synthetic contents cannot match. Load a temp copy of the
        # target dir with hash lines stripped.
        src_dir = os.path.join(HERE, "..", "targets", "oneplus-fajita")
        dst = os.path.join(self.tmp, "targets", "oneplus-fajita")
        shutil.copytree(src_dir, dst)
        man = os.path.join(dst, "firmware", "manifest.toml")
        with open(man) as fh:
            kept = [ln for ln in fh if not ln.strip().startswith("sha256")]
        with open(man, "w") as fh:
            fh.writelines(kept)
        return BF.load_spec(os.path.join(dst, "target.toml"))

    def test_firmware_partitions_mode_symlinks_without_copying(self):
        spec = self._spec_without_hashes()
        fw_dir = os.path.join(self.tmp, "fw")
        manifest_toml = BF._read_toml(os.path.join(spec["base_dir"], spec["firmware"]["manifest"]))
        for entry in manifest_toml["files"]:
            full = os.path.join(fw_dir, entry["path"])
            os.makedirs(os.path.dirname(full), exist_ok=True)
            with open(full, "wb") as fh:
                fh.write(b"synthetic-firmware")
        resolved = BF.resolve_firmware(spec, fw_dir)
        out = os.path.join(self.tmp, "rootfs")
        manifest = make_rootfs.assemble_rootfs(
            self.base, out, firmware_dir=fw_dir,
            firmware_records=resolved["files"], firmware_mode="partitions",
        )
        self.assertEqual(manifest["firmware"]["status"], "present")
        self.assertEqual(manifest["firmware"]["mode"], "partitions")
        # Placeholder dirs only (mkinitramfs rejects symlinks in an
        # initramfs rootfs; nilinit creates the links at boot). The
        # payload files themselves are NOT in the ramdisk.
        for top in ("qcom", "qca", "postmarketos"):
            d = os.path.join(out, "lib", "firmware", top)
            self.assertTrue(os.path.isdir(d) and not os.path.islink(d), top)
        self.assertIn("qcom", manifest["firmware"]["links"])
        self.assertFalse(os.path.isfile(os.path.join(out, "lib/firmware/qcom/sdm845/oneplus6/a630_zap.mbn")))

    def test_firmware_files_injected_at_manifest_paths(self):
        spec = self._spec_without_hashes()
        fw_dir = os.path.join(self.tmp, "fw")
        # Minimal manifest list: two real manifest paths with content.
        manifest_toml = BF._read_toml(os.path.join(spec["base_dir"], spec["firmware"]["manifest"]))
        wanted = [e["path"] for e in manifest_toml["files"][:2]]
        for rel in wanted:
            full = os.path.join(fw_dir, rel)
            os.makedirs(os.path.dirname(full), exist_ok=True)
            with open(full, "wb") as fh:
                fh.write(b"synthetic-firmware")
        # resolve_firmware insists on EVERY manifest entry; supply the rest too.
        for entry in manifest_toml["files"][2:]:
            full = os.path.join(fw_dir, entry["path"])
            os.makedirs(os.path.dirname(full), exist_ok=True)
            with open(full, "wb") as fh:
                fh.write(b"synthetic-firmware")
        resolved = BF.resolve_firmware(spec, fw_dir)
        out = os.path.join(self.tmp, "rootfs")
        manifest = make_rootfs.assemble_rootfs(
            self.base, out, firmware_dir=fw_dir, firmware_records=resolved["files"],
            firmware_mode="ramdisk",
        )
        self.assertEqual(manifest["firmware"]["status"], "present")
        self.assertEqual(len(manifest["firmware"]["files"]), len(manifest_toml["files"]))
        for rel in wanted:
            self.assertTrue(os.path.isfile(os.path.join(out, rel)), rel)

    def test_missing_firmware_file_fails_loudly(self):
        spec = self._spec_without_hashes()
        fw_dir = os.path.join(self.tmp, "fw-empty")
        os.makedirs(fw_dir)
        with self.assertRaises(BF.BuildError):
            BF.resolve_firmware(spec, fw_dir)

    def test_modules_copied_when_supplied(self):
        mods = os.path.join(self.tmp, "mods")
        os.makedirs(os.path.join(mods, "kernel", "drivers"))
        with open(os.path.join(mods, "kernel", "drivers", "ufs.ko"), "wb") as fh:
            fh.write(b"ko")
        out = os.path.join(self.tmp, "rootfs")
        manifest = make_rootfs.assemble_rootfs(self.base, out, modules_dir=mods)
        self.assertEqual(manifest["modules"]["status"], "present")
        self.assertTrue(os.path.isfile(os.path.join(out, "lib", "modules", "fajita-kernel", "kernel", "drivers", "ufs.ko")))

    def test_refuses_nonempty_output(self):
        out = os.path.join(self.tmp, "rootfs")
        os.makedirs(out)
        with open(os.path.join(out, "stale"), "w") as fh:
            fh.write("x")
        with self.assertRaises(FileExistsError):
            make_rootfs.assemble_rootfs(self.base, out)


if __name__ == "__main__":
    unittest.main()
