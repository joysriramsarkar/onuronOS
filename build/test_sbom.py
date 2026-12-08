#!/usr/bin/env python3
"""Tests for build/gen-sbom.py (deterministic CycloneDX SBOM)."""
import importlib.util
import io
import json
import os
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout

HERE = os.path.dirname(os.path.abspath(__file__))


def _load(name, filename):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


gen_sbom = _load("gen_sbom", "gen-sbom.py")

ALPHA_SUM = "a" * 64
BETA_SUM = "b" * 64

LOCK_V4 = f"""\
version = 4

[[package]]
name = "workspace-app"
version = "0.1.0"

[[package]]
name = "beta"
version = "2.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{BETA_SUM}"

[[package]]
name = "alpha"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{ALPHA_SUM}"
"""


def run_main(argv):
    stdout, stderr = io.StringIO(), io.StringIO()
    with redirect_stdout(stdout), redirect_stderr(stderr):
        code = gen_sbom.main(argv)
    return code, stdout.getvalue(), stderr.getvalue()


class LockfileParsingTests(unittest.TestCase):
    def test_purl_format_and_checksum_inclusion(self):
        components = gen_sbom.parse_lockfile(LOCK_V4)
        by_name = {component["name"]: component for component in components}
        self.assertEqual(
            by_name["alpha"]["purl"], "pkg:cargo/alpha@0.1.0"
        )
        self.assertEqual(
            by_name["beta"]["hashes"],
            [{"alg": "SHA-256", "content": BETA_SUM}],
        )
        self.assertNotIn("hashes", by_name["workspace-app"])
        self.assertEqual(by_name["workspace-app"]["purl"],
                         "pkg:cargo/workspace-app@0.1.0")

    def test_components_are_sorted_by_name_then_version(self):
        lock = f"""\
version = 4

[[package]]
name = "zeta"
version = "1.0.0"

[[package]]
name = "alpha"
version = "9.0.0"

[[package]]
name = "alpha"
version = "1.0.0"
"""
        components = gen_sbom.parse_lockfile(lock)
        self.assertEqual(
            [(c["name"], c["version"]) for c in components],
            [("alpha", "1.0.0"), ("alpha", "9.0.0"), ("zeta", "1.0.0")],
        )

    def test_lockfile_v3_is_accepted(self):
        components = gen_sbom.parse_lockfile(
            'version = 3\n\n[[package]]\nname = "only"\nversion = "0.1.0"\n'
        )
        self.assertEqual(len(components), 1)

    def test_unsupported_lock_version_is_rejected(self):
        with self.assertRaises(gen_sbom.SbomError) as ctx:
            gen_sbom.parse_lockfile('version = 2\n\n[[package]]\nname = "a"\nversion = "1"\n')
        self.assertIn("version", str(ctx.exception))

    def test_malformed_toml_is_rejected(self):
        with self.assertRaises(gen_sbom.SbomError) as ctx:
            gen_sbom.parse_lockfile("this is not = [valid toml")
        self.assertIn("malformed", str(ctx.exception))

    def test_invalid_checksum_is_rejected(self):
        lock = """\
version = 4

[[package]]
name = "bad"
version = "1.0.0"
checksum = "not-a-sha256"
"""
        with self.assertRaises(gen_sbom.SbomError) as ctx:
            gen_sbom.parse_lockfile(lock)
        self.assertIn("checksum", str(ctx.exception))

    def test_package_without_version_is_rejected(self):
        with self.assertRaises(gen_sbom.SbomError) as ctx:
            gen_sbom.parse_lockfile('version = 4\n\n[[package]]\nname = "x"\n')
        self.assertIn("version", str(ctx.exception))

    def test_duplicate_package_is_rejected(self):
        lock = """\
version = 4

[[package]]
name = "dup"
version = "1.0.0"

[[package]]
name = "dup"
version = "1.0.0"
"""
        with self.assertRaises(gen_sbom.SbomError) as ctx:
            gen_sbom.parse_lockfile(lock)
        self.assertIn("duplicate", str(ctx.exception))


class DocumentTests(unittest.TestCase):
    def test_metadata_component_is_onuronos(self):
        rendered, _components = gen_sbom.generate(LOCK_V4, "1.0.0")
        document = json.loads(rendered)
        self.assertEqual(document["bomFormat"], "CycloneDX")
        self.assertEqual(document["specVersion"], "1.5")
        metadata = document["metadata"]["component"]
        self.assertEqual(metadata["name"], "OnuronOS")
        self.assertEqual(metadata["version"], "1.0.0")
        self.assertEqual(metadata["type"], "operating-system")

    def test_no_timestamp_or_serial_so_runs_are_stable(self):
        rendered, _components = gen_sbom.generate(LOCK_V4, "1.0.0")
        document = json.loads(rendered)
        self.assertNotIn("timestamp", document["metadata"])
        self.assertNotIn("serialNumber", document)

    def test_generation_is_byte_identical_across_calls(self):
        first, _ = gen_sbom.generate(LOCK_V4, "1.0.0")
        second, _ = gen_sbom.generate(LOCK_V4, "1.0.0")
        self.assertEqual(first, second)
        self.assertTrue(first.endswith(b"\n"))

    def test_checksums_are_lowercase_hex(self):
        lock = LOCK_V4.replace(ALPHA_SUM, ALPHA_SUM.upper())
        rendered, _ = gen_sbom.generate(lock, "1.0.0")
        document = json.loads(rendered)
        alpha = next(c for c in document["components"] if c["name"] == "alpha")
        self.assertEqual(alpha["hashes"][0]["content"], ALPHA_SUM)


class CliTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = self._tmp.name
        self.lockfile = os.path.join(self.root, "Cargo.lock")
        with open(self.lockfile, "w", encoding="utf-8") as handle:
            handle.write(LOCK_V4)
        self.output = os.path.join(self.root, "out", "sbom.cdx.json")

    def tearDown(self):
        self._tmp.cleanup()

    def generate(self, *extra):
        return run_main(
            ["--lockfile", self.lockfile, "--output", self.output, "--version",
             "1.0.0", *extra]
        )

    def test_write_then_check_passes(self):
        code, stdout, _ = self.generate()
        self.assertEqual(code, 0, stdout)
        self.assertIn("[OK] Wrote SBOM", stdout)
        self.assertTrue(os.path.isfile(self.output))

        code, stdout, _ = self.generate("--check")
        self.assertEqual(code, 0, stdout)
        self.assertIn("[OK] SBOM is up to date", stdout)

    def test_two_runs_are_byte_identical(self):
        self.generate()
        with open(self.output, "rb") as handle:
            first = handle.read()
        os.unlink(self.output)
        self.generate()
        with open(self.output, "rb") as handle:
            second = handle.read()
        self.assertEqual(first, second)

    def test_check_detects_drift(self):
        self.generate()
        with open(self.output, "a", encoding="utf-8") as handle:
            handle.write(" ")
        code, stdout, _ = self.generate("--check")
        self.assertEqual(code, 1)
        self.assertIn("drift", stdout)

    def test_check_fails_when_output_is_missing(self):
        code, stdout, _ = self.generate("--check")
        self.assertEqual(code, 1)
        self.assertIn("missing", stdout)

    def test_malformed_lockfile_exits_2(self):
        with open(self.lockfile, "w", encoding="utf-8") as handle:
            handle.write("version = 4\n\n[[package]\nname = broken\n")
        code, _stdout, stderr = self.generate()
        self.assertEqual(code, 2)
        self.assertIn("malformed", stderr)

    def test_version_defaults_to_unknown_without_source(self):
        code, stdout, _ = run_main(
            ["--lockfile", self.lockfile, "--output", self.output]
        )
        self.assertEqual(code, 0, stdout)
        with open(self.output, "r", encoding="utf-8") as handle:
            document = json.load(handle)
        # The repo's nilpkg constant may be found from build/; either the real
        # version or the explicit "unknown" fallback is acceptable, never a
        # fabricated number.
        self.assertIn(document["metadata"]["component"]["version"],
                      {gen_sbom.detect_os_version(), "unknown"})


if __name__ == "__main__":
    unittest.main()
