"""Guards against the status/naming drift this repo has hit before.

These are cheap, deterministic checks of claims that must stay consistent:
licence, product name, generated docs, and the plan/packaging pages existing.
"""
import os
import re
import subprocess
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def read(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8") as f:
        return f.read()


def tracked_files(pattern):
    out = subprocess.run(
        ["git", "ls-files", pattern],
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        check=False,
    )
    return [line for line in out.stdout.splitlines() if line]


class StatusConsistencyTests(unittest.TestCase):
    def test_licence_is_agpl_everywhere_it_is_named(self):
        self.assertIn("GNU Affero General Public License", read("LICENSE"))
        self.assertIn("AGPLv3", read("README.md"))
        for doc in ("docs/roadmap.md", "docs/src/roadmap.md"):
            text = read(doc)
            self.assertIn("AGPLv3", text, doc)
            # A bare GPLv3 claim (without Affero) is the old contradiction.
            self.assertNotRegex(text, r"(?<!Affero )GNU GPLv3", doc)

    def test_product_name_is_onuron_outside_the_archive(self):
        offenders = []
        for path in tracked_files("*"):
            if path.startswith("docs/archive/"):
                continue
            try:
                text = read(path)
            except (UnicodeDecodeError, IsADirectoryError, FileNotFoundError):
                continue
            for line in text.splitlines():
                if "NilOS" not in line:
                    continue
                # Historical/explanatory references are allowed: the rename note
                # ("NilOS→Onuron OS") and the quoted old name in comments.
                if "NilOS→" in line or '"NilOS"' in line or "`NilOS`" in line:
                    continue
                offenders.append(f"{path}: {line.strip()[:120]}")
        self.assertEqual(offenders, [], "legacy product name in:\n" + "\n".join(offenders))

    def test_plan_and_packaging_pages_exist(self):
        for path in (
            "docs/development-plan.md",
            "docs/packaging.md",
            "docs/improvement-plan.md",
            "docs/maturity.toml",
        ):
            self.assertTrue(os.path.isfile(os.path.join(ROOT, path)), path)

    def test_plan_is_a_thin_index_not_a_status_copy(self):
        # P0-4.1: PLAN.md links to the single sources instead of
        # restating status. It must keep those links, and must not
        # regrow the dated session log or stale gap claims (the old
        # page called Android compat a "placeholder" and listed the
        # already-shipped remote payload fetch as a gap).
        plan = read("PLAN.md")
        for target in (
            "docs/improvement-plan.md",
            "docs/maturity.toml",
            "docs/development-plan.md",
        ):
            self.assertIn(target, plan, f"PLAN.md lost its link to {target}")
        self.assertNotIn("Android-compat placeholder", plan)
        self.assertNotIn("এই সেশনে", plan)

    def test_no_service_claims_not_shipped(self):
        # A shipped daemon must not still carry the old prototype marker.
        offenders = []
        for path in tracked_files("services/*/src/main.rs"):
            if "NOT SHIPPED" in read(path):
                offenders.append(path)
        self.assertEqual(offenders, [], f"stale NOT SHIPPED marker: {offenders}")

    def test_supervised_services_have_a_policy_or_no_socket(self):
        # Every service that calls authorize_stream must be in ipc-policy.toml;
        # nilsd's own test covers the list, this catches the file being edited.
        policy = read("etc/nilos/ipc-policy.toml")
        for name in re.findall(r"authorize_stream\([^,]+,\s*\"([^\"]+)\"", _all_rs()):
            self.assertIn(f"[services.{name}]", policy, f"missing policy for {name}")


def _all_rs():
    parts = []
    for path in tracked_files("*.rs"):
        try:
            parts.append(read(path))
        except (UnicodeDecodeError, FileNotFoundError):
            continue
    return "\n".join(parts)


if __name__ == "__main__":
    unittest.main()
