#!/usr/bin/env python3
"""End-to-end tests for build/fajita/build_fajita.py and flash-fajita.sh.

These run without a cross toolchain, a kernel build, a phone or network access.
They use prebuilt fake kernel/dtb/rootfs/firmware inputs so the packaging path
is exercised for real; the failure cases prove it refuses to emit boot.img.
"""

import hashlib
import importlib.util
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
FLASH_SH = os.path.join(TOP, "build", "fajita", "flash-fajita.sh")
SPEC = os.path.join(TOP, "targets", "oneplus-fajita", "target.toml")
TARGET_DIR = os.path.dirname(SPEC)
PACKER = os.path.join(TOP, "build", "fajita", "mkbootimg.py")

_PACKER_SPEC = importlib.util.spec_from_file_location("fajita_mkbootimg_test", PACKER)
mkbootimg = importlib.util.module_from_spec(_PACKER_SPEC)
_PACKER_SPEC.loader.exec_module(mkbootimg)


def sha256(path):
    with open(path, "rb") as handle:
        return hashlib.sha256(handle.read()).hexdigest()


def write(path, data=b"x"):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as handle:
        handle.write(data)


def make_inputs(root):
    """Create a fake kernel tree, prebuilt kernel/dtb, rootfs and firmware."""
    kernel_src = os.path.join(root, "kernel-src")
    write(os.path.join(kernel_src, "Makefile"), b"# fake kernel tree for tests\n")
    write(
        os.path.join(kernel_src, "arch/arm64/boot/dts/qcom/sdm845-oneplus-fajita.dts"),
        b"// fake fajita DTS\n",
    )
    kernel_image = os.path.join(root, "Image.gz")
    write(kernel_image, b"\x1f\x8b\x08\x00" + b"fake-kernel" * 64)
    dtb = os.path.join(root, "sdm845-oneplus-fajita.dtb")
    write(dtb, b"\xd0\x0d\xfe\xed" + b"fake-dtb" * 32)

    rootfs = os.path.join(root, "rootfs")
    write(os.path.join(rootfs, "usr/bin/nilinit"), b"# fake nilinit\n")

    firmware = os.path.join(root, "firmware")
    with open(os.path.join(TARGET_DIR, "firmware", "manifest.toml"), "rb") as handle:
        manifest = tomllib.load(handle)
    for entry in manifest["files"]:
        write(os.path.join(firmware, entry["path"]), b"fake firmware for " + entry["path"].encode())

    # The real manifest now pins sha256 for the reviewed upstream
    # files; synthetic contents cannot match. Point the pipeline at
    # a temp copy of the target dir with hash lines stripped (the
    # presence/missing-file paths stay exercised; hash-mismatch is
    # covered by the record-firmware tests).
    spec_copy = os.path.join(root, "targets", "oneplus-fajita")
    shutil.copytree(TARGET_DIR, spec_copy)
    man_path = os.path.join(spec_copy, "firmware", "manifest.toml")
    with open(man_path) as fh:
        kept = [ln for ln in fh if not ln.strip().startswith("sha256")]
    with open(man_path, "w") as fh:
        fh.writelines(kept)

    return {
        "kernel_src": kernel_src,
        "kernel_image": kernel_image,
        "dtb": dtb,
        "rootfs": rootfs,
        "firmware": firmware,
        "spec": os.path.join(spec_copy, "target.toml"),
    }


def run_build(args, env=None):
    merged = os.environ.copy()
    merged.pop("LLVM", None)
    merged.pop("CROSS_COMPILE", None)
    merged.pop("FAJITA_KERNEL_SRC", None)
    if env:
        merged.update(env)
    return subprocess.run(
        [sys.executable, BUILD_PY] + args,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=merged,
    )


def success_args(inputs, out):
    return [
        "--spec", inputs.get("spec", SPEC),
        "--kernel-src", inputs["kernel_src"],
        "--kernel-image", inputs["kernel_image"],
        "--dtb", inputs["dtb"],
        "--rootfs", inputs["rootfs"],
        "--firmware-dir", inputs["firmware"],
        "--out", out,
    ]


class CheckModeTests(unittest.TestCase):
    def test_check_passes_without_kernel_or_device(self):
        result = run_build(["--spec", SPEC, "--check"])
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("[OK] spec:", result.stdout)
        self.assertIn("device_boot=not_run", result.stdout)


class SourcedSpecTests(unittest.TestCase):
    """Pin the values that came from cited upstream sources.

    If a source changes, this test fails and the spec/ADR must be updated with
    the new citation; it must not drift silently.
    """

    def setUp(self):
        with open(SPEC, "rb") as handle:
            self.cfg = tomllib.load(handle)
        self.partitions = {p["name"]: p for p in self.cfg["partitions"]}

    def test_boot_header_values(self):
        def as_int(value):
            return int(value, 0) if isinstance(value, str) else int(value)

        boot = self.cfg["bootimg"]
        self.assertEqual(as_int(boot["header_version"]), 2)
        self.assertEqual(as_int(boot["page_size"]), 4096)
        self.assertEqual(as_int(boot["base"]), 0)
        self.assertEqual(as_int(boot["kernel_offset"]), 0x00008000)
        self.assertEqual(as_int(boot["ramdisk_offset"]), 0x01000000)
        self.assertEqual(as_int(boot["second_offset"]), 0x00F00000)
        self.assertEqual(as_int(boot["tags_offset"]), 0x00000100)
        self.assertEqual(as_int(boot["dtb_offset"]), 0x01F00000)
        self.assertEqual(boot["cmdline"], "console=ttyMSM0,115200")

    def test_device_identity(self):
        device = self.cfg["device"]
        self.assertEqual(device["codename"], "fajita")
        self.assertEqual(device["fastboot_product"], "fajita")
        self.assertEqual(device["dtb"], "qcom/sdm845-oneplus-fajita.dtb")
        self.assertEqual(device["boot_partitions"], ["boot_a", "boot_b"])

    def test_partition_sizes_are_sourced_or_unknown(self):
        self.assertEqual(self.partitions["boot_a"]["size_bytes"], 67108864)
        self.assertEqual(self.partitions["boot_b"]["size_bytes"], 67108864)
        self.assertEqual(self.partitions["dtbo_a"]["size_bytes"], 8388608)
        for name in ("vbmeta_a", "vbmeta_b", "persist", "userdata", "misc"):
            self.assertEqual(
                self.partitions[name]["size_bytes"],
                "unknown",
                f"{name} must stay unknown until read from the device GPT",
            )
            self.assertTrue(self.partitions[name]["needs_verification"])

    def test_kernel_pin(self):
        lock_path = os.path.join(TARGET_DIR, self.cfg["kernel"]["source_lock"])
        with open(lock_path, "rb") as handle:
            lock = tomllib.load(handle)["kernel"]
        self.assertEqual(lock["tag"], "sdm845-6.11")
        self.assertEqual(lock["commit"], "2fa43795f607c67020ac78662e12ecb89a9d737c")
        self.assertEqual(
            lock["dts"], "arch/arm64/boot/dts/qcom/sdm845-oneplus-fajita.dts"
        )
        self.assertEqual(len(lock["dts_content_sha256"]), 64)

    def test_firmware_manifest_is_declared_unverified(self):
        manifest_path = os.path.join(TARGET_DIR, self.cfg["firmware"]["manifest"])
        with open(manifest_path, "rb") as handle:
            manifest = tomllib.load(handle)
        self.assertFalse(manifest["package"]["verified"])
        self.assertEqual(len(manifest["files"]), 19)
        for entry in manifest["files"]:
            self.assertTrue(entry["path"].startswith("lib/firmware/"))
            self.assertFalse(entry["verified"])


class SuccessPathTests(unittest.TestCase):
    def test_prebuilt_inputs_produce_a_verified_boot_img_and_manifest(self):
        with tempfile.TemporaryDirectory() as tmp:
            inputs = make_inputs(tmp)
            out = os.path.join(tmp, "out")
            result = run_build(success_args(inputs, out))
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

            boot = os.path.join(out, "boot.img")
            self.assertTrue(os.path.isfile(boot))
            verify = subprocess.run(
                [sys.executable, PACKER, "verify", boot],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            self.assertEqual(verify.returncode, 0, verify.stderr)

            manifest_path = os.path.join(out, "build_manifest.json")
            self.assertTrue(os.path.isfile(manifest_path))
            with open(manifest_path, encoding="utf-8") as handle:
                manifest = json.load(handle)
            self.assertEqual(manifest["target"], "oneplus-fajita")
            self.assertEqual(manifest["artifacts"]["boot.img"]["sha256"], sha256(boot))
            self.assertEqual(manifest["verification"]["device_boot"], "not_run")
            self.assertEqual(manifest["verification"]["fastboot_flash"], "not_run")
            self.assertEqual(
                manifest["status"]["boot.img"],
                "built_and_locally_verified_not_booted",
            )
            self.assertEqual(manifest["status"]["dtbo.img"], "not_produced")
            self.assertFalse(manifest["firmware"]["verified"])
            self.assertTrue(manifest["firmware"]["files"])

    def test_missing_firmware_fails_and_leaves_no_boot_img(self):
        with tempfile.TemporaryDirectory() as tmp:
            inputs = make_inputs(tmp)
            out = os.path.join(tmp, "out")
            empty_fw = os.path.join(tmp, "empty-firmware")
            os.makedirs(empty_fw)
            args = success_args(inputs, out)
            args[args.index("--firmware-dir") + 1] = empty_fw
            result = run_build(args)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("[FAIL]", result.stderr)
            self.assertIn("firmware files are missing", result.stderr)
            self.assertFalse(os.path.exists(os.path.join(out, "boot.img")))


class FailurePathTests(unittest.TestCase):
    def test_missing_toolchain_fails_and_writes_no_artifact(self):
        with tempfile.TemporaryDirectory() as tmp:
            inputs = make_inputs(tmp)
            out = os.path.join(tmp, "out")
            os.makedirs(out)
            # A stale boot.img must be removed by a failed build.
            write(os.path.join(out, "boot.img"), b"stale")

            result = run_build(
                [
                    "--spec", SPEC,
                    "--kernel-src", inputs["kernel_src"],
                    "--rootfs", inputs["rootfs"],
                    "--firmware-dir", inputs["firmware"],
                    "--out", out,
                    "--cross-compile", "/nonexistent/aarch64-onuron-",
                ]
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("[FAIL]", result.stderr)
            self.assertIn("cross toolchain", result.stderr)
            self.assertFalse(os.path.exists(os.path.join(out, "boot.img")))

    def test_unknown_boot_partition_size_blocks_packaging(self):
        with tempfile.TemporaryDirectory() as tmp:
            inputs = make_inputs(tmp)
            target_copy = os.path.join(tmp, "target")
            shutil.copytree(TARGET_DIR, target_copy)
            spec_copy = os.path.join(target_copy, "target.toml")

            with open(spec_copy, encoding="utf-8") as handle:
                text = handle.read()
            marker = text.index('name = "boot_a"')
            size_index = text.index("size_bytes =", marker)
            line_end = text.index("\n", size_index)
            text = text[:size_index] + 'size_bytes = "unknown"' + text[line_end:]
            with open(spec_copy, "w", encoding="utf-8") as handle:
                handle.write(text)

            out = os.path.join(tmp, "out")
            args = success_args(inputs, out)
            args[args.index("--spec") + 1] = spec_copy
            result = run_build(args)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("[FAIL]", result.stderr)
            self.assertIn("partition 'boot_a' has unknown size", result.stderr)
            self.assertFalse(os.path.exists(os.path.join(out, "boot.img")))

    def test_modified_device_tree_does_not_match_the_pin(self):
        # A toolchain exists (stub files) but the fake DTS is not the pinned one,
        # so the build must stop before running make.
        with tempfile.TemporaryDirectory() as tmp:
            inputs = make_inputs(tmp)
            bin_dir = os.path.join(tmp, "bin")
            os.makedirs(bin_dir)
            prefix = os.path.join(bin_dir, "aarch64-onuron-")
            for suffix in ("gcc", "ld"):
                write(prefix + suffix, b"#!/bin/sh\nexit 0\n")
            out = os.path.join(tmp, "out")
            result = run_build(
                [
                    "--spec", SPEC,
                    "--kernel-src", inputs["kernel_src"],
                    "--rootfs", inputs["rootfs"],
                    "--firmware-dir", inputs["firmware"],
                    "--out", out,
                    "--cross-compile", prefix,
                ]
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("[FAIL]", result.stderr)
            self.assertIn("does not match the pinned hash", result.stderr)
            self.assertFalse(os.path.exists(os.path.join(out, "boot.img")))


@unittest.skipUnless(shutil.which("bash"), "bash unavailable")
class FlashScriptTests(unittest.TestCase):
    def _fake_fastboot(self, tmp):
        bin_dir = os.path.join(tmp, "bin")
        log = os.path.join(tmp, "fastboot.log")
        os.makedirs(bin_dir, exist_ok=True)
        script = os.path.join(bin_dir, "fastboot")
        with open(script, "w", encoding="utf-8") as handle:
            handle.write(
                "#!/bin/sh\n"
                'printf "%s\\n" "$*" >> "$FASTBOOT_LOG"\n'
                'case "$1" in\n'
                '  devices) echo "abc123 fastboot" ;;\n'
                '  getvar)\n'
                '    case "$2" in\n'
                '      product) echo "product: fajita" ;;\n'
                '      current-slot) echo "current-slot: a" ;;\n'
                '      unlocked) echo "unlocked: yes" ;;\n'
                '      partition-size:boot_a) echo "partition-size:boot_a: 0x04000000" ;;\n'
                '      *) echo "$2: unknown" ;;\n'
                "    esac ;;\n"
                "esac\n"
            )
        os.chmod(script, 0o755)
        return bin_dir, log

    def test_refuses_without_slot_or_sha(self):
        result = subprocess.run(
            ["bash", FLASH_SH],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("--slot", result.stderr)

    def test_dry_run_prints_commands_and_never_flashes(self):
        with tempfile.TemporaryDirectory() as tmp:
            bin_dir, log = self._fake_fastboot(tmp)
            image = os.path.join(tmp, "boot.img")
            write(image, b"not-a-real-image" * 100)
            env = os.environ.copy()
            env["PATH"] = bin_dir + os.pathsep + env.get("PATH", "")
            env["FASTBOOT_LOG"] = log

            result = subprocess.run(
                [
                    "bash", FLASH_SH,
                    "--image", image,
                    "--slot", "a",
                    "--sha256", sha256(image),
                ],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                env=env,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("fastboot flash boot_a", result.stdout)
            self.assertIn("[DRY-RUN]", result.stdout)
            with open(log, encoding="utf-8") as handle:
                calls = [line.strip() for line in handle if line.strip()]
            self.assertTrue(calls, "the fake fastboot should have been queried")
            self.assertFalse(
                [call for call in calls if call.startswith("flash ")],
                "a dry run must never call 'fastboot flash'",
            )

    def test_sha_mismatch_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp:
            image = os.path.join(tmp, "boot.img")
            write(image, b"image")
            result = subprocess.run(
                [
                    "bash", FLASH_SH,
                    "--image", image,
                    "--slot", "a",
                    "--sha256", "0" * 64,
                ],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            self.assertEqual(result.returncode, 2)
            self.assertIn("sha256 mismatch", result.stderr)


if __name__ == "__main__":
    unittest.main()
