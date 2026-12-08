"""The mdBook sources must be generated from docs/*.md, never hand-edited."""
import os
import shutil
import subprocess
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPT = os.path.join(ROOT, "tools", "mkdocs.sh")


@unittest.skipUnless(shutil.which("bash"), "bash unavailable")
class DocsSyncTests(unittest.TestCase):
    def test_book_sources_match_canonical_docs(self):
        proc = subprocess.run(
            ["bash", SCRIPT, "--check"],
            cwd=ROOT,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        self.assertEqual(
            proc.returncode,
            0,
            "docs/src is stale; run tools/mkdocs.sh\n" + proc.stderr,
        )


if __name__ == "__main__":
    unittest.main()
