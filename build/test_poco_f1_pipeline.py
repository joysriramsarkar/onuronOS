#!/usr/bin/env python3
"""Tests for the POCO F1 (beryllium) target on the generic SDM845 pipeline.

No toolchain, kernel, phone or network: prebuilt fake inputs exercise the
packaging path. The variant and appended-DTB rules are the point: the
builder must refuse to guess a panel, and must pack the DTB the way
beryllium's deviceinfo says (appended, dtb_size = 0).
"""

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest

TOP = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BUILD_PY = os.path.join(TOP, "build", "fajita", "build_fajita.py")
WRAPPER = os.path.join(TOP, "build", "fajita", "build-beryllium.sh")
SPEC = os.path.join(TOP, "targets", "poco-f1", "target.toml")
TARGET_DIR = os.path.dirname(SPEC)
PACKER = os.path.join(TOP, "build", "fajita", "mkbootimg.py")


def sha256(path):
    with open(path, "rb") as handle:
        return hashlib.sha256(handle.read()).hexdigest()


def write(path, data=b"x"):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(data)


def make_inputs(root):
    kernel_image = os.path.join(root, "Image.gz")
    write(kernel_image, b"\x1f\x8b\x08\x00" + b"fake-kernel" * 64)
    dtb = os.path.join(root, "sdm845-xiaomi-beryllium-tianma.dtb")
    write(dtb, b"\xd0\x0d\xfe\xed" + b"fake-dtb" * 32)
    rootfs = os.path.join(root, "rootfs")
    write(os.path.join(rootfs, "usr/bin/nilinit"), b"# fake nilinit\n")
    firmware = os.path.join(root, "firmware")
    with open(os.path.join(TARGET_DIR, "firmware", "manifest.toml"), "rb") as handle:
        manifest = tomllib.load(handle)
    for entry in manifest["files"]:
        write(os.path.join(firmware, entry["path"]), b"fake firmware for " + entry["path"].encode())
    # The real manifest pins sha256 for the reviewed upstream files;
    # synthetic contents cannot match. Point the pipeline at a temp
    # copy of the target dir with hash lines stripped.
    spec_copy = os.path.join(root, "targets", "poco-f1")
    shutil.copytree(TARGET_DIR, spec_copy)
    man_path = os.path.join(spec_copy, "firmware", "manifest.toml")
    with open(man_path) as fh:
        kept = [ln for ln in fh if not ln.strip().startswith("sha256")]
    with open(man_path, "w") as fh:
        fh.writelines(kept)
    return {"kernel_image": kernel_image, "dtb": dtb, "rootfs": rootfs,
            "firmware": firmware, "spec": os.path.join(spec_copy, "target.toml")}


def run_build(args):
    return subprocess.run(
        [sys.executable, BUILD_PY] + args,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )


def success_args(inputs, out, variant="tianma"):
    return [
        "--spec", inputs.get("spec", SPEC),
        "--kernel-image", inputs["kernel_image"],
        "--dtb", inputs["dtb"],
        "--dtb-variant", variant,
        "--rootfs", inputs["rootfs"],
        "--firmware-dir", inputs["firmware"],
        "--out", out,
    ]


class SourcedSpecTests(unittest.TestCase):
    def setUp(self):
        with open(SPEC, "rb") as handle:
            self.cfg = tomllib.load(handle)

    def test_bootimg_values_from_deviceinfo(self):
        def as_int(v):
            return int(v, 0) if isinstance(v, str) else int(v)

        boot = self.cfg["bootimg"]
        self.assertEqual(as_int(boot["header_version"]), 2)
        self.assertEqual(as_int(boot["page_size"]), 4096)
        self.assertEqual(as_int(boot["kernel_offset"]), 0x00008000)
        self.assertEqual(as_int(boot["ramdisk_offset"]), 0x01000000)
        self.assertEqual(as_int(boot["second_offset"]), 0x00F00000)
        self.assertEqual(as_int(boot["tags_offset"]), 0x00000100)
        self.assertEqual(boot["cmdline"], "console=ttyMSM0,115200")
        self.assertTrue(boot["append_dtb"], "beryllium deviceinfo_append_dtb=true")

    def test_two_panel_variants_declared(self):
        variants = {v["name"]: v for v in self.cfg["variants"]}
        self.assertEqual(set(variants), {"tianma", "ebbg"})
        self.assertEqual(variants["tianma"]["dtb"], "qcom/sdm845-xiaomi-beryllium-tianma.dtb")
        self.assertEqual(variants["ebbg"]["dtb"], "qcom/sdm845-xiaomi-beryllium-ebbg.dtb")
        self.assertEqual(self.cfg["device"]["fastboot_product"], "beryllium")
        self.assertEqual(self.cfg["device"]["boot_partitions"], ["boot_a", "boot_b"])

    def test_kernel_lock_pins_both_variants(self):
        with open(os.path.join(TARGET_DIR, "kernel", "source.lock"), "rb") as handle:
            lock = tomllib.load(handle)
        self.assertEqual(lock["kernel"]["commit"], "2fa43795f607c67020ac78662e12ecb89a9d737c")
        variants = {v["name"]: v for v in lock["variants"]}
        self.assertEqual(set(variants), {"tianma", "ebbg"})
        for entry in variants.values():
            self.assertEqual(len(entry["dts_content_sha256"]), 64)

    def test_firmware_manifest_15_files_unverified(self):
        with open(os.path.join(TARGET_DIR, "firmware", "manifest.toml"), "rb") as handle:
            manifest = tomllib.load(handle)
        self.assertFalse(manifest["package"]["verified"])
        self.assertEqual(len(manifest["files"]), 15)
        for entry in manifest["files"]:
            self.assertTrue(entry["path"].startswith("lib/firmware/"))
            self.assertFalse(entry["verified"])


class CheckModeTests(unittest.TestCase):
    def test_check_passes_and_reports_append_dtb(self):
        result = run_build(["--spec", SPEC, "--check"])
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("append_dtb=True", result.stdout)
        self.assertIn("tianma", result.stdout)
        self.assertIn("ebbg", result.stdout)
        self.assertIn("device_boot=not_run", result.stdout)

    def test_wrapper_check_passes(self):
        result = subprocess.run(
            ["bash", WRAPPER, "--check"],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)


class VariantRuleTests(unittest.TestCase):
    def test_missing_variant_is_refused_and_leaves_no_boot_img(self):
        with tempfile.TemporaryDirectory() as tmp:
            inputs = make_inputs(tmp)
            out = os.path.join(tmp, "out")
            args = success_args(inputs, out)
            del args[args.index("--dtb-variant"):args.index("--dtb-variant") + 2]
            result = run_build(args)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("--dtb-variant", result.stderr)
            self.assertFalse(os.path.exists(os.path.join(out, "boot.img")))

    def test_unknown_variant_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            inputs = make_inputs(tmp)
            result = run_build(success_args(inputs, os.path.join(tmp, "out"), variant="bogus"))
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("unknown DTB variant", result.stderr)


class SuccessPathTests(unittest.TestCase):
    def test_prebuilt_inputs_pack_appended_dtb_boot_img(self):
        with tempfile.TemporaryDirectory() as tmp:
            inputs = make_inputs(tmp)
            out = os.path.join(tmp, "out")
            result = run_build(success_args(inputs, out, variant="ebbg"))
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

            boot = os.path.join(out, "boot.img")
            verify = subprocess.run(
                [sys.executable, PACKER, "verify", boot],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            )
            self.assertEqual(verify.returncode, 0, verify.stderr)

            with open(os.path.join(out, "build_manifest.json"), encoding="utf-8") as handle:
                manifest = json.load(handle)
            self.assertEqual(manifest["target"], "poco-f1")
            self.assertEqual(manifest["device"]["variant"]["name"], "ebbg")
            self.assertTrue(manifest["artifacts"]["boot.img"]["append_dtb"])
            self.assertEqual(
                manifest["artifacts"]["boot.img"]["sha256"], sha256(boot)
            )
            self.assertEqual(manifest["verification"]["device_boot"], "not_run")
            self.assertFalse(manifest["firmware"]["verified"])

    def test_firmware_sha_mismatch_blocks_build(self):
        with tempfile.TemporaryDirectory() as tmp:
            inputs = make_inputs(tmp)
            target_copy = os.path.join(tmp, "poco-f1")
            shutil.copytree(TARGET_DIR, target_copy)
            manifest_path = os.path.join(target_copy, "firmware", "manifest.toml")
            with open(manifest_path, encoding="utf-8") as handle:
                text = handle.read()
            import re
            text = re.sub(r'sha256 = "[0-9a-f]{64}"', 'sha256 = "' + "0" * 64 + '"', text, count=1)
            with open(manifest_path, "w", encoding="utf-8") as handle:
                handle.write(text)
            out = os.path.join(tmp, "out")
            args = success_args(inputs, out)
            args[args.index("--spec") + 1] = os.path.join(target_copy, "target.toml")
            result = run_build(args)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("sha256 mismatch", result.stderr)
            self.assertFalse(os.path.exists(os.path.join(out, "boot.img")))


if __name__ == "__main__":
    unittest.main()
