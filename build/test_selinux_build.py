"""The SELinux build script must not claim success without a policy file."""
import os
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(ROOT, "security", "selinux", "build.sh")


class SelinuxBuildHonestyTests(unittest.TestCase):
    def test_no_success_without_a_compiled_policy(self):
        with tempfile.TemporaryDirectory() as tmp:
            proc = subprocess.run(
                ["bash", SCRIPT, tmp],
                cwd=ROOT,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                check=False,
            )
            policy = os.path.join(tmp, "etc/selinux/targeted/policy/policy.33")
            self.assertEqual(
                proc.returncode,
                0,
                "non-strict build should not fail the tree:\n" + proc.stdout,
            )
            if not os.path.isfile(policy):
                self.assertNotIn(
                    "[OK] Policy compiled",
                    proc.stdout,
                    "script claimed success without producing a policy:\n" + proc.stdout,
                )
                self.assertRegex(proc.stdout, r"\[(SKIP|FAIL)\]")


if __name__ == "__main__":
    unittest.main()
