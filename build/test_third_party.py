#!/usr/bin/env python3
"""Tests for build/gen-third-party.py (deterministic license inventory)."""
import importlib.util
import io
import json
import os
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)


def _load(name, filename):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


gen = _load("gen_third_party", "gen-third-party.py")


def package_id(name, version):
    return f"path+file:///repo#{name}@{version}"


def metadata(packages, members=()):
    """Build a minimal cargo metadata document for the given packages."""
    docs = []
    for name, version, license_expr in packages:
        docs.append(
            {
                "id": package_id(name, version),
                "name": name,
                "version": version,
                "license": license_expr,
                "license_file": None,
                "repository": f"https://example.invalid/{name}",
                "source": None,
                "manifest_path": f"/repo/{name}/Cargo.toml",
            }
        )
    if members is None:
        members = []
    return {"packages": docs, "workspace_members": list(members)}


SIMPLE = metadata(
    [
        ("onshell", "0.1.0", None),
        ("serde", "1.0.0", "MIT OR Apache-2.0"),
    ],
    members=[package_id("onshell", "0.1.0")],
)


def run_main(argv):
    stdout, stderr = io.StringIO(), io.StringIO()
    with redirect_stdout(stdout), redirect_stderr(stderr):
        code = gen.main(argv)
    return code, stdout.getvalue(), stderr.getvalue()


class InventoryTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = self._tmp.name
        self.notices = os.path.join(self.root, "THIRD_PARTY_NOTICES.md")
        self.json_path = os.path.join(self.root, "third-party.json")
        self.metadata_path = os.path.join(self.root, "metadata.json")
        self.write_metadata(SIMPLE)

    def tearDown(self):
        self._tmp.cleanup()

    def write_metadata(self, document):
        with open(self.metadata_path, "w", encoding="utf-8") as handle:
            json.dump(document, handle)

    def generate(self, *extra):
        return run_main(
            [
                "--repo-root",
                ROOT,
                "--metadata",
                self.metadata_path,
                "--notices",
                self.notices,
                "--json",
                self.json_path,
                *extra,
            ]
        )

    def read_json(self):
        with open(self.json_path, "r", encoding="utf-8") as handle:
            return json.load(handle)

    def read_notices(self):
        with open(self.notices, "r", encoding="utf-8") as handle:
            return handle.read()


class GenerationTests(InventoryTests):
    def test_generation_is_byte_identical_across_runs(self):
        code, stdout, _ = self.generate()
        self.assertEqual(code, 0, stdout)
        with open(self.notices, "rb") as handle:
            first_notices = handle.read()
        with open(self.json_path, "rb") as handle:
            first_json = handle.read()

        os.unlink(self.notices)
        os.unlink(self.json_path)
        code, stdout, _ = self.generate()
        self.assertEqual(code, 0, stdout)
        with open(self.notices, "rb") as handle:
            second_notices = handle.read()
        with open(self.json_path, "rb") as handle:
            second_json = handle.read()

        self.assertEqual(first_notices, second_notices)
        self.assertEqual(first_json, second_json)

    def test_no_timestamps_in_the_output(self):
        self.generate()
        notices = self.read_notices()
        document = self.read_json()
        self.assertNotIn("timestamp", json.dumps(document).lower())
        self.assertNotIn("generated at", notices.lower())

    def test_every_workspace_crate_appears_exactly_once(self):
        code, stdout, _ = self.generate()
        self.assertEqual(code, 0, stdout)
        document = self.read_json()
        names = [package["name"] for package in document["rust_packages"]]
        self.assertEqual(names.count("onshell"), 1)
        self.assertTrue(
            next(p for p in document["rust_packages"] if p["name"] == "onshell")[
                "workspace"
            ]
        )
        notices = self.read_notices()
        self.assertEqual(notices.count("| onshell | 0.1.0 |"), 1)

    def test_workspace_crate_without_cargo_license_inherits_repository_license(self):
        self.generate()
        onshell = next(
            package
            for package in self.read_json()["rust_packages"]
            if package["name"] == "onshell"
        )
        self.assertEqual(onshell["license"], "AGPL-3.0-only")
        self.assertIn("repository LICENSE", onshell["license_source"])

    def test_declared_license_is_used_instead_of_repository_license(self):
        document = metadata(
            [("onshell", "0.1.0", "MIT")],
            members=[package_id("onshell", "0.1.0")],
        )
        self.write_metadata(document)
        code, stdout, _ = self.generate()
        self.assertEqual(code, 0, stdout)
        onshell = self.read_json()["rust_packages"][0]
        self.assertEqual(onshell["license"], "MIT")
        self.assertEqual(onshell["license_source"], "cargo metadata")

    def test_non_rust_sections_name_kernel_firmware_and_musl(self):
        self.generate()
        notices = self.read_notices()
        self.assertIn("### Linux kernel", notices)
        self.assertIn("### firmware-oneplus-sdm845", notices)
        self.assertIn("### musl libc", notices)
        self.assertIn("### Alpine vmlinuz-virt (qemu-x86_64)", notices)
        self.assertIn("NOT redistributed by this repository", notices)
        self.assertIn("does not link", notices)

    def test_firmware_keeps_its_proprietary_term_and_is_not_relabelled(self):
        self.generate()
        notices = self.read_notices()
        start = notices.index("### firmware-oneplus-sdm845")
        end = notices.index("### ", start + 1)
        section = notices[start:end]
        self.assertIn("proprietary", section)
        self.assertIn("Verified:** no", section)
        self.assertNotIn("GPL", section)
        self.assertNotIn("Apache", section)

    def test_no_unknown_assets_remain(self):
        self.generate()
        document = self.read_json()
        unknown = [a["path"] for a in document["assets"] if a["license"] == "UNKNOWN"]
        self.assertEqual(unknown, [], f"assets with unknown terms: {unknown}")
        self.assertNotIn("Flaticon", self.read_notices())


class UnknownLicenseTests(InventoryTests):
    def test_unknown_third_party_license_fails_without_allow_unknown(self):
        document = metadata(
            [
                ("onshell", "0.1.0", None),
                ("mystery", "2.0.0", None),
            ],
            members=[package_id("onshell", "0.1.0")],
        )
        self.write_metadata(document)
        code, _stdout, stderr = self.generate()
        self.assertEqual(code, 1)
        self.assertIn("mystery 2.0.0", stderr)
        self.assertIn("--allow-unknown", stderr)
        self.assertFalse(os.path.exists(self.notices))
        self.assertFalse(os.path.exists(self.json_path))

    def test_unknown_third_party_license_passes_with_allow_unknown(self):
        document = metadata(
            [
                ("onshell", "0.1.0", None),
                ("mystery", "2.0.0", None),
            ],
            members=[package_id("onshell", "0.1.0")],
        )
        self.write_metadata(document)
        code, stdout, _ = self.generate("--allow-unknown")
        self.assertEqual(code, 0, stdout)
        self.assertIn("[WARN] UNKNOWN license: mystery 2.0.0", stdout)
        mystery = next(
            package
            for package in self.read_json()["rust_packages"]
            if package["name"] == "mystery"
        )
        self.assertEqual(mystery["license"], "UNKNOWN")
        self.assertFalse(mystery["workspace"])
        self.assertIn("UNKNOWN", self.read_notices())

    def test_license_file_without_expression_is_unknown_not_spdx(self):
        document = metadata(
            [("onshell", "0.1.0", None), ("paper", "1.0.0", None)],
            members=[package_id("onshell", "0.1.0")],
        )
        document["packages"][1]["license_file"] = "LICENSE.txt"
        self.write_metadata(document)
        code, stdout, _ = self.generate()
        self.assertEqual(code, 1)
        code, stdout, _ = self.generate("--allow-unknown")
        self.assertEqual(code, 0, stdout)
        paper = next(
            package
            for package in self.read_json()["rust_packages"]
            if package["name"] == "paper"
        )
        self.assertEqual(paper["license"], "UNKNOWN")
        self.assertEqual(paper["license_file"], "LICENSE.txt")


class ValidationTests(InventoryTests):
    def test_duplicate_name_and_version_is_rejected(self):
        document = metadata(
            [("dup", "1.0.0", "MIT")],
            members=[package_id("dup", "1.0.0")],
        )
        document["packages"].append(dict(document["packages"][0], id="other-id"))
        self.write_metadata(document)
        code, _stdout, stderr = self.generate()
        self.assertEqual(code, 2)
        self.assertIn("duplicate", stderr)

    def test_workspace_member_without_package_is_rejected(self):
        document = metadata([("onshell", "0.1.0", "MIT")], members=["missing-id"])
        self.write_metadata(document)
        code, _stdout, stderr = self.generate()
        self.assertEqual(code, 2)
        self.assertIn("workspace member", stderr)

    def test_empty_metadata_is_rejected(self):
        self.write_metadata({"packages": [], "workspace_members": []})
        code, _stdout, stderr = self.generate()
        self.assertEqual(code, 2)
        self.assertIn("no packages", stderr)


class CheckTests(InventoryTests):
    def test_check_passes_after_generation(self):
        self.generate()
        code, stdout, _ = self.generate("--check")
        self.assertEqual(code, 0, stdout)
        self.assertIn("[OK] third-party notices is up to date", stdout)
        self.assertIn("[OK] third-party inventory is up to date", stdout)

    def test_check_detects_one_character_notices_drift(self):
        self.generate()
        with open(self.notices, "a", encoding="utf-8") as handle:
            handle.write("x")
        code, stdout, _ = self.generate("--check")
        self.assertEqual(code, 1)
        self.assertIn("drift", stdout)
        self.assertIn(self.notices, stdout)

    def test_check_detects_one_character_json_drift(self):
        self.generate()
        with open(self.json_path, "r+b") as handle:
            handle.seek(-2, os.SEEK_END)
            original = handle.read(1)
            handle.seek(-2, os.SEEK_END)
            handle.write(b"x" if original != b"x" else b"y")
        code, stdout, _ = self.generate("--check")
        self.assertEqual(code, 1)
        self.assertIn("drift", stdout)

    def test_check_fails_when_files_are_missing(self):
        code, stdout, _ = self.generate("--check")
        self.assertEqual(code, 1)
        self.assertIn("missing", stdout)


if __name__ == "__main__":
    unittest.main()
