#!/usr/bin/env python3
"""Tests for build/build_manifest.py and the build.py required-binary gate.

The point of these tests is that a build cannot print success without the
binaries its image needs, and that the manifest records what happened instead of
hopeful placeholders (``planned_smoke``/``not_implemented``).
"""
import importlib.util
import gzip
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(HERE)
MANIFEST_SCRIPT = os.path.join(HERE, "build_manifest.py")
BUILD_SCRIPT = os.path.join(HERE, "build.py")
SHELL_SCRIPT = os.path.join(HERE, "build.sh")

sys.path.insert(0, HERE)

SPEC = importlib.util.spec_from_file_location("build_manifest", MANIFEST_SCRIPT)
build_manifest = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(build_manifest)

import mkinitramfs  # noqa: E402  (same directory, used as the shipped-set truth)


def write_elf(path, machine="x86_64"):
    e_machine = {"x86_64": b"\x3e\x00", "aarch64": b"\xb7\x00"}[machine]
    with open(path, "wb") as handle:
        handle.write(b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 10 + e_machine)


def cargo_binary_names():
    """Every executable name a `cargo build --workspace` can produce here."""
    names = set()
    skip = {"target", ".git", "out", "node_modules", ".venv", "docs"}
    for root, dirs, files in os.walk(TOP):
        dirs[:] = [d for d in dirs if d not in skip]
        if "Cargo.toml" not in files:
            continue
        with open(os.path.join(root, "Cargo.toml"), encoding="utf-8") as handle:
            text = handle.read()
        package = re.search(r'^name\s*=\s*"([^"]+)"', text, re.MULTILINE)
        if package and os.path.isfile(os.path.join(root, "src", "main.rs")):
            names.add(package.group(1))
        for match in re.finditer(r'\[\[bin\]\]\s*\n\s*name\s*=\s*"([^"]+)"', text):
            names.add(match.group(1))
        bin_dir = os.path.join(root, "src", "bin")
        if os.path.isdir(bin_dir):
            for entry in os.listdir(bin_dir):
                if entry.endswith(".rs"):
                    names.add(entry[:-3])
    return names


class RequiredBinaryGateTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = self._tmp.name
        self.cargo = os.path.join(self.root, "cargo")
        self.dest = os.path.join(self.root, "rootfs", "usr", "bin")
        os.makedirs(self.cargo)

    def tearDown(self):
        self._tmp.cleanup()

    def test_missing_required_binary_fails_loudly_before_copying(self):
        write_elf(os.path.join(self.cargo, "nilinit"))
        with self.assertRaises(build_manifest.MissingRequiredBinaries) as ctx:
            build_manifest.install_binaries(
                self.cargo, self.dest, ["nilinit", "nild"], ["bootsplash"], "x86_64"
            )
        message = str(ctx.exception)
        self.assertIn("nild", message)
        self.assertIn("missing", message)
        self.assertIn("refusing to build", message)
        self.assertFalse(os.path.exists(self.dest), "nothing may be copied before the gate passes")

    def test_empty_cargo_output_fails(self):
        with self.assertRaises(build_manifest.MissingRequiredBinaries) as ctx:
            build_manifest.verify_required(self.cargo, ["nilinit"], "x86_64")
        self.assertIn("nilinit", str(ctx.exception))

    def test_missing_cargo_output_directory_fails(self):
        with self.assertRaises(build_manifest.MissingRequiredBinaries):
            build_manifest.verify_required(os.path.join(self.root, "does-not-exist"), ["nilinit"], "x86_64")

    def test_wrong_architecture_required_binary_fails(self):
        write_elf(os.path.join(self.cargo, "nilinit"), machine="aarch64")
        with self.assertRaises(build_manifest.MissingRequiredBinaries) as ctx:
            build_manifest.install_binaries(self.cargo, self.dest, ["nilinit"], [], "x86_64")
        self.assertIn("wrong ELF architecture", str(ctx.exception))

    def test_all_required_present_is_installed_and_optional_absence_is_missing(self):
        for name in ("nilinit", "nild"):
            write_elf(os.path.join(self.cargo, name))
        write_elf(os.path.join(self.cargo, "present_demo"))

        records = build_manifest.install_binaries(
            self.cargo,
            self.dest,
            ["nilinit", "nild"],
            ["present_demo", "bootsplash"],
            "x86_64",
        )
        by_name = {record["name"]: record for record in records}

        for name in ("nilinit", "nild", "present_demo"):
            self.assertTrue(by_name[name]["present"], name)
            self.assertTrue(by_name[name]["installed"], name)
            self.assertEqual(by_name[name]["status"], "installed")
            self.assertTrue(os.path.isfile(os.path.join(self.dest, name)), name)
            self.assertEqual(len(by_name[name]["sha256"]), 64)
            self.assertEqual(by_name[name]["elf_machine"], "x86_64")

        absent = by_name["bootsplash"]
        self.assertFalse(absent["present"])
        self.assertFalse(absent["installed"])
        self.assertEqual(absent["status"], "missing")
        self.assertNotIn("sha256", absent)

        summary = build_manifest.summarize(records)
        self.assertEqual(summary["required_installed"], 2)
        self.assertEqual(summary["optional_installed"], 1)
        self.assertEqual(summary["optional_missing"], ["bootsplash"])
        self.assertEqual(summary["optional_not_installed"], [])
        self.assertEqual(summary["required_missing"], [])

    def test_optional_wrong_architecture_is_recorded_not_installed(self):
        write_elf(os.path.join(self.cargo, "nilinit"))
        write_elf(os.path.join(self.cargo, "present_demo"), machine="aarch64")
        records = build_manifest.install_binaries(
            self.cargo, self.dest, ["nilinit"], ["present_demo"], "x86_64"
        )
        optional = [record for record in records if record["kind"] == "optional"][0]
        self.assertTrue(optional["present"])
        self.assertFalse(optional["installed"])
        self.assertEqual(optional["status"], "wrong_architecture")
        self.assertFalse(os.path.exists(os.path.join(self.dest, "present_demo")))
        summary = build_manifest.summarize(records)
        self.assertEqual(summary["optional_missing"], [])
        self.assertEqual(summary["optional_not_installed"], ["present_demo"])


class BuildManifestTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = self._tmp.name
        self.out = os.path.join(self.root, "out")
        os.makedirs(self.out)
        with open(os.path.join(self.out, "nilos-initramfs.cpio.gz"), "wb") as handle:
            handle.write(b"initramfs-bytes")
        os.makedirs(os.path.join(self.out, "rootfs", "usr", "bin"))
        self.records = [
            {
                "name": "nilinit",
                "kind": "required",
                "present": True,
                "installed": True,
                "status": "installed",
                "installed_path": "rootfs/usr/bin/nilinit",
                "sha256": "a" * 64,
                "elf_machine": "x86_64",
            },
            {
                "name": "bootsplash",
                "kind": "optional",
                "present": False,
                "installed": False,
                "status": "missing",
            },
        ]

    def tearDown(self):
        self._tmp.cleanup()

    def _payload(self):
        return build_manifest.build_manifest_payload(
            target="qemu-x86_64",
            raw_target="qemu-x86_64",
            architecture="x86_64",
            target_triple="x86_64-unknown-linux-musl",
            image_format="initramfs",
            git_revision="deadbeef",
            cargo_output="target/x86_64-unknown-linux-musl/release",
            binary_records=self.records,
            out_dir=self.out,
            built_at="2026-01-01T00:00:00+00:00",
        )

    def test_complete_manifest_records_real_binaries_and_artifacts(self):
        payload = self._payload()
        self.assertEqual(payload["build_target"], "qemu-x86_64")
        self.assertEqual(payload["binaries"]["required_installed"], 1)
        self.assertEqual(payload["binaries"]["required_missing"], [])
        self.assertEqual(payload["binaries"]["optional_missing"], ["bootsplash"])

        paths = {artifact["path"]: artifact for artifact in payload["artifacts"]}
        self.assertEqual(paths["nilos-initramfs.cpio.gz"]["kind"], "file")
        self.assertEqual(paths["nilos-initramfs.cpio.gz"]["size_bytes"], len(b"initramfs-bytes"))
        self.assertEqual(len(paths["nilos-initramfs.cpio.gz"]["sha256"]), 64)
        self.assertEqual(paths["rootfs"]["kind"], "directory")

        path = os.path.join(self.out, "build_manifest.json")
        build_manifest.write_build_manifest(path, payload)
        with open(path, encoding="utf-8") as handle:
            text = handle.read()
        json.loads(text)
        self.assertNotIn("planned_smoke", text)
        self.assertNotIn("not_implemented", text)
        self.assertEqual(json.loads(text)["verification"]["qemu_boot"]["status"], "not_run")
        self.assertEqual(json.loads(text)["verification"]["avb"]["status"], "not_run")
        self.assertEqual(
            json.loads(text)["verification"]["hardware_validation"]["status"], "not_run"
        )

    def test_builders_and_shell_wrapper_do_not_fabricate_status(self):
        for path in (BUILD_SCRIPT, SHELL_SCRIPT):
            with open(path, encoding="utf-8") as handle:
                text = handle.read()
            self.assertNotIn("planned_smoke", text, path)
            self.assertNotIn('"not_implemented"', text, path)
        with open(SHELL_SCRIPT, encoding="utf-8") as handle:
            self.assertIn("build.py", handle.read())


class RepackTests(unittest.TestCase):
    def test_repack_packages_the_installed_set_and_rewrites_metadata(self):
        with tempfile.TemporaryDirectory() as tmp:
            rootfs = os.path.join(tmp, "rootfs")
            os.makedirs(os.path.join(rootfs, "usr", "bin"))
            write_elf(os.path.join(rootfs, "usr", "bin", "nilinit"))
            kernel_name = mkinitramfs.ARCH_CONFIGS["x86_64"]["kernel_name"]
            with open(os.path.join(tmp, kernel_name), "wb") as handle:
                handle.write(b"kernel")

            records = [
                {
                    "name": "nilinit",
                    "kind": "required",
                    "present": True,
                    "installed": True,
                    "status": "installed",
                    "sha256": "b" * 64,
                    "elf_machine": "x86_64",
                }
            ]
            initrd = build_manifest.repack_initramfs(tmp, rootfs, "x86_64", records)
            self.assertTrue(os.path.isfile(initrd))
            with gzip.open(initrd, "rb") as handle:
                raw = handle.read()
            self.assertIn(b"usr/bin/nilinit", raw)
            self.assertTrue(os.path.isfile(os.path.join(tmp, "manifest.json")))
            self.assertTrue(os.path.isfile(os.path.join(tmp, "checksums.txt")))


class TargetSpecTests(unittest.TestCase):
    def test_target_spec_imports_the_canonical_shipped_lists(self):
        # build.py must package exactly what the CI packager ships; the lists
        # live in mkinitramfs and are imported, not repeated per target.
        shipped = list(mkinitramfs.SHIPPED_BINS)
        optional_all = list(mkinitramfs.OPTIONAL_BINS)
        for target in ("qemu-x86_64", "qemu-aarch64"):
            required, optional = build_manifest.load_binary_spec(target)
            self.assertEqual(required, shipped, f"{target} required list drifted")
            self.assertEqual(optional, optional_all, f"{target} optional list drifted")
            self.assertEqual(len(required), len(set(required)), f"{target} has duplicates")
            self.assertFalse(set(required) & set(optional), f"{target} required/optional overlap")
            self.assertTrue(optional, f"{target} should name its optional extras explicitly")

    def test_target_toml_does_not_duplicate_the_binary_lists(self):
        for target in ("qemu-x86_64", "qemu-aarch64"):
            path = os.path.join(TOP, "targets", target, "target.toml")
            with open(path, encoding="utf-8") as handle:
                text = handle.read()
            self.assertIn(
                "[binaries]",
                text,
                f"{path} must declare [binaries] to mark itself an image target",
            )
            self.assertNotRegex(
                text,
                r"(?m)^\s*(required|optional)\s*=",
                f"{path} duplicates the binary lists; import them from mkinitramfs instead",
            )

    def test_required_binaries_are_real_cargo_outputs(self):
        available = cargo_binary_names()
        for target in ("qemu-x86_64", "qemu-aarch64"):
            required, optional = build_manifest.load_binary_spec(target)
            for name in required + optional:
                self.assertIn(
                    name,
                    available,
                    f"{target} lists '{name}', but no cargo target produces that binary "
                    "(a library crate or a typo would be silently skipped)",
                )

    def test_non_initramfs_targets_are_refused(self):
        with self.assertRaises(build_manifest.UnsupportedImageTarget) as ctx:
            build_manifest.require_initramfs_target("oneplus-fajita")
        self.assertIn("image_format", str(ctx.exception))
        with self.assertRaises(build_manifest.UnsupportedImageTarget):
            build_manifest.require_initramfs_target("android-host-arm64")

    def test_build_cli_refuses_unsupported_target_before_cargo(self):
        result = subprocess.run(
            [sys.executable, BUILD_SCRIPT, "oneplus-fajita"],
            cwd=TOP,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("initramfs", result.stderr)
        self.assertNotIn("Traceback", result.stderr)

    def test_unknown_target_is_rejected(self):
        result = subprocess.run(
            [sys.executable, BUILD_SCRIPT, "definitely-not-a-target"],
            cwd=TOP,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("Unknown target", result.stderr)


if __name__ == "__main__":
    unittest.main()
