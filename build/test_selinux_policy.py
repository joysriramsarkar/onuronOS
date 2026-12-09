"""Tests for the minimal but real SELinux CIL policy (ADR-0031).

These cover more than the textual neverallow audit: the policy must actually
compile with secilc, a broken policy must fail and leave no binary behind, and
the structural invariants (classorder, roles, no blanket allows) must hold.

secilc is a build/test-time dependency only. Tests that need it skip with a
clear reason when it is not installed; the structural tests always run.
"""
import os
import re
import shutil
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(HERE)
SELINUX = os.path.join(TOP, "security", "selinux")
POLICY_DIR = os.path.join(SELINUX, "policy")
BUILD_SH = os.path.join(SELINUX, "build.sh")

SHA256_RE = re.compile(r"sha256=([0-9a-f]{64})")
SIZE_RE = re.compile(r"policy\.(\d+) (\d+) bytes")


def find_bash():
    for candidate in [
        r"C:\Program Files\Git\bin\bash.exe",
        r"C:\Program Files\Git\usr\bin\bash.exe",
        "bash",
    ]:
        try:
            res = subprocess.run([candidate, "--version"], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            if res.returncode == 0:
                return candidate
        except Exception:
            pass
    return None


def strip_cil_comments(text):
    """Drop CIL ';' comments so structural checks cannot match prose."""
    return "\n".join(line.split(";", 1)[0] for line in text.splitlines())


def load_policy_text():
    chunks = []
    for name in sorted(os.listdir(POLICY_DIR)):
        if name.endswith(".cil"):
            with open(os.path.join(POLICY_DIR, name), encoding="utf-8") as f:
                chunks.append(strip_cil_comments(f.read()))
    return "\n".join(chunks)


class SelinuxPolicyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bash = find_bash()
        cls.text = load_policy_text()

    def run_build(self, *args, env=None):
        full_env = os.environ.copy()
        if env:
            full_env.update(env)
        return subprocess.run(
            [self.bash, BUILD_SH, *args],
            cwd=TOP,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            env=full_env,
            timeout=180,
        )

    def require_secilc(self):
        if not self.bash:
            self.skipTest("bash not available")
        if not shutil.which("secilc"):
            self.skipTest("secilc is not installed (build-time only dependency)")

    # -- compilation ---------------------------------------------------------
    def test_policy_compiles_with_secilc(self):
        self.require_secilc()
        res = self.run_build("--check")
        self.assertEqual(res.returncode, 0, f"--check failed: {res.stderr}\n{res.stdout}")
        self.assertIn("policy: policy.33", res.stdout)
        size_match = SIZE_RE.search(res.stdout)
        self.assertIsNotNone(size_match, res.stdout)
        self.assertGreater(int(size_match.group(2)), 0)
        self.assertIsNotNone(SHA256_RE.search(res.stdout), res.stdout)
        self.assertIn("[OK] file_contexts matches", res.stdout)

    def test_broken_policy_fails_and_leaves_no_policy_file(self):
        self.require_secilc()
        with tempfile.TemporaryDirectory() as tmp:
            policy_dir = os.path.join(tmp, "policy")
            rootfs = os.path.join(tmp, "rootfs")
            shutil.copytree(POLICY_DIR, policy_dir)
            os.makedirs(rootfs)

            # A deliberately broken module: unbalanced declaration.
            with open(os.path.join(policy_dir, "99-broken.cil"), "w", encoding="utf-8") as f:
                f.write("(allow init_t self (process (fork))\n")

            res = self.run_build(rootfs, env={"SELINUX_POLICY_DIR": policy_dir})
            self.assertNotEqual(res.returncode, 0, "a broken policy must fail the build")
            self.assertIn("[FAIL]", res.stderr)
            out = os.path.join(rootfs, "etc", "selinux", "targeted", "policy", "policy.33")
            self.assertFalse(os.path.exists(out), "no policy.* may remain after a failed compile")

    def test_check_is_deterministic(self):
        self.require_secilc()
        env = {"SOURCE_DATE_EPOCH": "1700000000", "TZ": "UTC"}
        first = self.run_build("--check", env=env)
        second = self.run_build("--check", env=env)
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(second.returncode, 0, second.stderr)
        h1 = SHA256_RE.search(first.stdout)
        h2 = SHA256_RE.search(second.stdout)
        self.assertIsNotNone(h1, first.stdout)
        self.assertIsNotNone(h2, second.stdout)
        self.assertEqual(h1.group(1), h2.group(1), "secilc output is not deterministic")

    # -- structural invariants ----------------------------------------------
    def test_no_blanket_allow_or_unconfined(self):
        for line_no, line in enumerate(self.text.splitlines(), 1):
            if "(allow" not in line:
                continue
            self.assertNotIn("*", line, f"blanket allow at policy line {line_no}: {line}")
            self.assertNotIn("unconfined", line, f"unconfined allow at policy line {line_no}: {line}")
        self.assertNotIn("(type unconfined_t)", self.text)
        self.assertNotIn("(user unconfined_u)", self.text)

    def test_every_class_appears_in_classorder(self):
        declared = set(re.findall(r"\(class\s+([A-Za-z0-9_]+)\s", self.text))
        order_match = re.search(r"\(classorder\s*\(([^)]*)\)", self.text)
        self.assertIsNotNone(order_match, "policy has no classorder")
        ordered = set(order_match.group(1).split())
        self.assertEqual(declared, ordered, "class declarations and classorder differ")

    def test_every_domain_has_a_role(self):
        system_roles = set(re.findall(r"\(roletype\s+system_r\s+([A-Za-z0-9_]+)\)", self.text))
        domain_attrs = re.findall(r"\(typeattributeset\s+domain\s*\(([^)]*)\)", self.text)
        domains = set()
        for group in domain_attrs:
            domains.update(group.split())
        # Exec-transition targets are domains even if a future file forgets the
        # domain attribute.
        domains.update(re.findall(r"\(typetransition\s+\S+\s+\S+\s+process\s+([A-Za-z0-9_]+)\)", self.text))
        domains.add("init_t")
        self.assertIn("init_t", domains)
        for domain in sorted(domains):
            self.assertIn(domain, system_roles, f"domain {domain} has no system_r role assignment")

    def test_every_file_context_type_has_object_role(self):
        object_roles = set(re.findall(r"\(roletype\s+object_r\s+([A-Za-z0-9_]+)\)", self.text))
        filecon_types = re.findall(
            r"\(filecon\s+\"[^\"]+\"\s+[A-Za-z0-9_]+\s+\(\s*\S+\s+object_r\s+([A-Za-z0-9_]+)",
            self.text,
        )
        self.assertTrue(filecon_types, "no filecon declarations found")
        for type_name in sorted(set(filecon_types)):
            self.assertIn(type_name, object_roles, f"file type {type_name} has no object_r role assignment")

    def test_file_contexts_cover_required_paths(self):
        fc_path = os.path.join(SELINUX, "fc", "file_contexts")
        with open(fc_path, encoding="utf-8") as f:
            contexts = f.read()
        for required in [
            "/init",
            "/sbin/init",
            "/usr/bin/nilinit",
            "/usr/bin/nild",
            "/usr/bin/inputd",
            "/usr/bin/netd",
            "/usr/bin/powerd",
            "/usr/bin/nilkeyd",
            "/run/nilos(/.*)?",
            "/data/nilos(/.*)?",
            "/etc/nilos(/.*)?",
            "/dev/input(/.*)?",
        ]:
            self.assertIn(required, contexts, f"missing file context for {required}")

    def test_confined_activation_sockets_have_a_policy_type(self):
        """A socket-activated service with a domain needs a labelled listener.

        nilinit creates the listener; unlabelled, it carries `init_t` and the
        daemon's accept() is a cross-domain denial. A typo in `socket_label`
        would only show up as that denial at boot, so check the name here.
        """
        services_toml = os.path.join(TOP, "etc", "nilos", "services.toml")
        with open(services_toml, encoding="utf-8") as f:
            entries = re.split(r"^\[\[services\]\]", f.read(), flags=re.M)[1:]
        declared_types = set(re.findall(r"\(type\s+([A-Za-z0-9_]+)\)", self.text))
        confined = set(
            re.findall(
                r"\(typetransition\s+init_t\s+([A-Za-z0-9_]+)_exec_t\s+process\s+([A-Za-z0-9_]+)\)",
                self.text,
            )
        )
        confined_domains = {name for name, _ in confined}
        checked = 0
        for entry in entries:
            name = re.search(r'^name\s*=\s*"([^"]+)"', entry, flags=re.M)
            activated = re.search(r"^socket_activation\s*=", entry, flags=re.M)
            label = re.search(r'^socket_label\s*=\s*"([^"]+)"', entry, flags=re.M)
            if not (name and activated and name.group(1) in confined_domains):
                continue
            checked += 1
            self.assertIsNotNone(
                label,
                f"confined service {name.group(1)} is socket-activated but has no socket_label",
            )
            sock_type = label.group(1).rsplit(":", 1)[-1]
            self.assertIn(
                sock_type,
                declared_types,
                f"socket_label {label.group(1)} for {name.group(1)} is not a declared type",
            )
        self.assertGreater(checked, 0, "no confined socket-activated service found")

    def test_app_domain_is_not_a_service_domain(self):
        """The app must not inherit the service baseline: it is not a member of
        the `domain` attribute, so every capability it has is listed in
        25-app-domain.cil."""
        attr = re.search(r"\(typeattributeset\s+domain\s*\(([^)]*)\)", self.text, re.S)
        self.assertIsNotNone(attr)
        self.assertNotIn("nilos_app_t", attr.group(1).split())
        self.assertIn("(type nilos_app_t)", self.text)
        self.assertIn("(allow init_t nilos_app_t (process (transition", self.text)

    def test_every_supervised_service_has_a_domain_and_a_context(self):
        """A daemon without a domain inherits init_t; without a filecon the
        transition cannot fire. Both are silent, so assert both here."""
        services_toml = os.path.join(TOP, "etc", "nilos", "services.toml")
        with open(services_toml, encoding="utf-8") as f:
            entries = re.split(r"^\[\[services\]\]", f.read(), flags=re.M)[1:]
        fc_path = os.path.join(SELINUX, "fc", "file_contexts")
        with open(fc_path, encoding="utf-8") as f:
            contexts = f.read()
        missing = []
        for entry in entries:
            name = re.search(r'^name\s*=\s*"([^"]+)"', entry, flags=re.M)
            if not name:
                continue
            svc = name.group(1)
            exec_line = re.search(r'^exec\s*=\s*"([^"]+)"', entry, flags=re.M)
            binary = os.path.basename(exec_line.group(1).split()[0]) if exec_line else svc
            if f"(type {svc}_t)" not in self.text:
                missing.append(f"{svc}: no domain type {svc}_t")
            if f"(type {svc}_exec_t)" not in self.text:
                missing.append(f"{svc}: no exec type {svc}_exec_t")
            transition = f"(typetransition init_t {svc}_exec_t process {svc}_t)"
            if transition not in self.text:
                missing.append(f"{svc}: no exec transition")
            if f"/usr/bin/{binary}" not in contexts:
                missing.append(f"{svc}: no file context for /usr/bin/{binary}")
        self.assertEqual(missing, [], "services with an incomplete domain: " + "; ".join(missing))


if __name__ == "__main__":
    unittest.main()
