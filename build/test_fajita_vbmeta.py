#!/usr/bin/env python3
"""Tests for the --vbmeta pipeline path (ladder rung 15, software half).

Requires Google's avbtool + openssl; skips cleanly without them
(CI runners do not ship avbtool). Keys are generated in the test's
temp dir and never committed. Synthetic inputs only: the point is
that the pipeline refuses honestly without them and produces a
verifiable chained vbmeta when they exist.
"""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(HERE, "fajita"))


def find_avbtool():
    cands = [
        os.environ.get("AVBTOOL"),
        shutil.which("avbtool"),
        os.path.expanduser("~/toolchain/avb/avbtool.py"),
    ]
    for c in cands:
        if c and os.path.isfile(c):
            return [sys.executable, c] if c.endswith(".py") else [c]
    return None


@unittest.skipUnless(find_avbtool() and shutil.which("openssl"), "avbtool/openssl not available")
class VbmetaPipelineTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="fajita-vbmeta-test-")
        self.key = os.path.join(self.tmp, "testkey.pem")
        subprocess.run(["openssl", "genrsa", "-out", self.key, "2048"],
                       capture_output=True, check=True)
        # Minimal spec copy with hash-stripped firmware manifest, like
        # test_fajita_pipeline.make_inputs (synthetic firmware cannot
        # match the pinned real hashes).
        src = os.path.join(TOP, "targets", "oneplus-fajita")
        dst = os.path.join(self.tmp, "targets", "oneplus-fajita")
        shutil.copytree(src, dst)
        man = os.path.join(dst, "firmware", "manifest.toml")
        with open(man) as fh:
            kept = [ln for ln in fh if not ln.strip().startswith("sha256")]
        with open(man, "w") as fh:
            fh.writelines(kept)
        self.spec = os.path.join(dst, "target.toml")
        self.inputs = self._make_inputs()

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _write(self, path, data=b"x"):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "wb") as fh:
            fh.write(data)

    def _make_inputs(self):
        import tomllib
        root = self.tmp
        self._write(os.path.join(root, "Image.gz"), b"\x1f\x8b\x08\x00" + b"fake-kernel" * 64)
        self._write(os.path.join(root, "fajita.dtb"), b"\xd0\x0d\xfe\xed" + b"fake-dtb" * 32)
        rootfs = os.path.join(root, "rootfs")
        self._write(os.path.join(rootfs, "usr", "bin", "nilinit"), b"# fake\n")
        fw = os.path.join(self.tmp, "fw")
        with open(os.path.join(self.spec.rsplit("/", 1)[0], "firmware", "manifest.toml"), "rb") as fh:
            manifest = tomllib.load(fh)
        for entry in manifest["files"]:
            self._write(os.path.join(fw, entry["path"]), b"fake fw " + entry["path"].encode())
        return {"kernel_image": os.path.join(root, "Image.gz"),
                "dtb": os.path.join(root, "fajita.dtb"),
                "rootfs": rootfs, "firmware": fw}

    def _run(self, extra):
        out = os.path.join(self.tmp, "out")
        args = [
            sys.executable, os.path.join(HERE, "fajita", "build_fajita.py"),
            "--spec", self.spec,
            "--kernel-image", self.inputs["kernel_image"],
            "--dtb", self.inputs["dtb"],
            "--rootfs", self.inputs["rootfs"],
            "--firmware-dir", self.inputs["firmware"],
            "--out", out,
        ] + extra
        result = subprocess.run(args, capture_output=True, text=True)
        return result, out

    def test_vbmeta_requires_key(self):
        result, _ = self._run(["--vbmeta"])
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--vbmeta-key", result.stdout + result.stderr)

    def test_vbmeta_builds_and_verifies(self):
        result, out = self._run(["--vbmeta", "--vbmeta-key", self.key])
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        vbmeta = os.path.join(out, "vbmeta.img")
        self.assertTrue(os.path.isfile(vbmeta))
        with open(os.path.join(out, "build_manifest.json")) as fh:
            manifest = json.load(fh)
        self.assertEqual(manifest["status"]["vbmeta.img"],
                         "built_and_avb_verified_not_flashed")
        rec = manifest["artifacts"]["vbmeta.img"]
        self.assertEqual(rec["algorithm"], "SHA256_RSA2048")
        self.assertEqual(rec["partition_name"], "boot")
        self.assertEqual(len(rec["public_key_sha1"]), 40)
        # External verify with avbtool in a scratch dir.
        vdir = os.path.join(self.tmp, "verify")
        os.makedirs(vdir)
        shutil.copy(vbmeta, os.path.join(vdir, "vbmeta.img"))
        shutil.copy(os.path.join(out, "boot_avb.img"), os.path.join(vdir, "boot.img"))
        verify = subprocess.run(
            find_avbtool() + ["verify_image", "--image", os.path.join(vdir, "vbmeta.img"),
                              "--follow_chain_partitions"],
            capture_output=True, text=True,
        )
        self.assertEqual(verify.returncode, 0, verify.stdout + verify.stderr)
        self.assertIn("Successfully verified", verify.stdout + verify.stderr)


if __name__ == "__main__":
    unittest.main()
