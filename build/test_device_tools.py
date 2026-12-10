#!/usr/bin/env python3
"""Tests for build/collect-device-info.py and build/record-firmware.py.

Both run against fake fastboot/firmware fixtures: no device, no network.
The invariants under test are the honesty ones: collector output is never
verified, and the recorder never flips a verified flag or writes hashes
for missing files.
"""

import hashlib
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import tomllib
import unittest

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def load_tool(name, rel):
    path = os.path.join(TOP, rel)
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


collector = load_tool("collect_device_info", "build/collect-device-info.py")
recorder = load_tool("record_firmware", "build/record-firmware.py")


def write(path, data=b"x"):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(data)


def fake_fastboot(tmp, product="beryllium"):
    bin_dir = os.path.join(tmp, "bin")
    os.makedirs(bin_dir, exist_ok=True)
    script = os.path.join(bin_dir, "fastboot")
    with open(script, "w", encoding="utf-8") as handle:
        handle.write(
            "#!/bin/sh\n"
            'case "$1" in\n'
            '  devices) echo "abc123 fastboot" ;;\n'
            '  getvar)\n'
            '    case "$2" in\n'
            f'      product) echo "product: {product}" ;;\n'
            '      current-slot) echo "current-slot: b" ;;\n'
            '      unlocked) echo "unlocked: yes" ;;\n'
            '      partition-size:boot_a) echo "partition-size:boot_a: 67092480" ;;\n'
            '      partition-size:boot_b) echo "partition-size:boot_b: 0x3ffc000" ;;\n'
            '      *) echo "$2: unknown" ;;\n'
            "    esac ;;\n"
            "esac\n"
        )
    os.chmod(script, 0o755)
    return script


SPEC = os.path.join(TOP, "targets", "poco-f1", "target.toml")


class CollectorTests(unittest.TestCase):
    def test_parse_getvar_and_size(self):
        self.assertEqual(collector.parse_getvar("product: beryllium\n", "product"), "beryllium")
        self.assertEqual(collector.parse_size("0x3ffc000"), 67092480)
        self.assertEqual(collector.parse_size("67092480"), 67092480)
        self.assertIsNone(collector.parse_size("unknown"))
        self.assertIsNone(collector.parse_size(None))

    def test_collect_records_unverified_sizes(self):
        with tempfile.TemporaryDirectory() as tmp:
            record = collector.collect(SPEC, fake_fastboot(tmp))
            self.assertEqual(record["target"], "poco-f1")
            self.assertTrue(record["product_match"])
            self.assertFalse(record["verified_on_device"])
            sizes = {p["name"]: p["size_bytes"] for p in record["partitions"]}
            self.assertEqual(sizes["boot_a"], 67092480)
            self.assertEqual(sizes["boot_b"], 67092480)
            self.assertIsNone(sizes["vbmeta_a"])
            for entry in record["partitions"]:
                self.assertFalse(entry["verified_on_device"])
            snippet = collector.render_sizes_toml(record)
            self.assertIn("UNREVIEWED", snippet)
            self.assertIn("verified_on_device = false", snippet)

    def test_product_mismatch_is_reported_not_verified(self):
        with tempfile.TemporaryDirectory() as tmp:
            record = collector.collect(SPEC, fake_fastboot(tmp, product="fajita"))
            self.assertFalse(record["product_match"])
            self.assertFalse(record["verified_on_device"])

    def test_cli_exit_codes(self):
        with tempfile.TemporaryDirectory() as tmp:
            out = os.path.join(tmp, "info.json")
            ok = subprocess.run(
                [sys.executable, os.path.join(TOP, "build/collect-device-info.py"),
                 "--spec", SPEC, "--out", out, "--fastboot", fake_fastboot(tmp)],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            )
            self.assertEqual(ok.returncode, 0, ok.stderr)
            with open(out, encoding="utf-8") as handle:
                self.assertTrue(json.load(handle)["product_match"])

            bad_out = os.path.join(tmp, "bad.json")
            bad = subprocess.run(
                [sys.executable, os.path.join(TOP, "build/collect-device-info.py"),
                 "--spec", SPEC, "--out", bad_out,
                 "--fastboot", fake_fastboot(tmp, product="fajita")],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            )
            self.assertEqual(bad.returncode, 1)
            self.assertTrue(os.path.isfile(bad_out), "evidence is still written on mismatch")


MANIFEST = """# test manifest
[package]
name = "firmware-test"
verified = false

[[files]]
path = "lib/firmware/a.mbn"
purpose = "A"
required = true
verified = false

[[files]]
path = "lib/firmware/b.mbn"
purpose = "B"
required = true
verified = false
"""


class RecorderTests(unittest.TestCase):
    def _setup(self, tmp):
        manifest = os.path.join(tmp, "manifest.toml")
        with open(manifest, "w", encoding="utf-8") as handle:
            handle.write(MANIFEST)
        fw = os.path.join(tmp, "fw")
        write(os.path.join(fw, "lib/firmware/a.mbn"), b"alpha")
        write(os.path.join(fw, "lib/firmware/b.mbn"), b"bravo")
        return manifest, fw

    def _run(self, manifest, fw, *extra):
        return subprocess.run(
            [sys.executable, os.path.join(TOP, "build/record-firmware.py"),
             "--manifest", manifest, "--firmware-dir", fw, *extra],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )

    def test_record_then_check_roundtrip_keeps_verified_false(self):
        with tempfile.TemporaryDirectory() as tmp:
            manifest, fw = self._setup(tmp)
            result = self._run(manifest, fw)
            self.assertEqual(result.returncode, 0, result.stderr)
            with open(manifest, "rb") as handle:
                data = tomllib.load(handle)
            self.assertFalse(data["package"]["verified"])
            for entry in data["files"]:
                self.assertFalse(entry["verified"])
                expected = recorder.sha256_file(os.path.join(fw, entry["path"]))
                self.assertEqual(entry["sha256"], expected)
            check = self._run(manifest, fw, "--check")
            self.assertEqual(check.returncode, 0, check.stderr)

    def test_check_detects_tamper_and_missing_hashes(self):
        with tempfile.TemporaryDirectory() as tmp:
            manifest, fw = self._setup(tmp)
            self.assertNotEqual(self._run(manifest, fw, "--check").returncode, 0,
                                "no hashes recorded yet must fail --check")
            self.assertEqual(self._run(manifest, fw).returncode, 0)
            write(os.path.join(fw, "lib/firmware/a.mbn"), b"tampered")
            result = self._run(manifest, fw, "--check")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("mismatch", result.stderr)

    def test_missing_file_fails_without_rewriting(self):
        with tempfile.TemporaryDirectory() as tmp:
            manifest, fw = self._setup(tmp)
            os.remove(os.path.join(fw, "lib/firmware/b.mbn"))
            with open(manifest, encoding="utf-8") as handle:
                before = handle.read()
            result = self._run(manifest, fw)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("missing", result.stderr)
            with open(manifest, encoding="utf-8") as handle:
                self.assertEqual(handle.read(), before)


if __name__ == "__main__":
    unittest.main()
