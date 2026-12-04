"""Unit tests for build/android/container-boot-test.py and cpio_newc (no QEMU)."""
import importlib.util
import os
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "android"))

import cpio_newc  # noqa: E402

SPEC = importlib.util.spec_from_file_location(
    "container_boot", os.path.join(HERE, "android", "container-boot-test.py")
)
container_boot = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(container_boot)

GOOD_SERIAL = """
[nilinit] Early virtual filesystems mounted
[nilinit] Onuron OS boot completed in 1200.00 ms (7 services active, core services verified healthy)
LAUNCH: started=357
CONTAINER: pid=1
CONTAINER: rootfs_marker=stub-android-rootfs
CONTAINER: system_marker=stub-system-image
CONTAINER: data=ok
CONTAINER: done
LAUNCH: state=STOPPED detail=container not started
"""

DEGRADED_SERIAL = GOOD_SERIAL.replace(
    "LAUNCH: started=357",
    "[nilandroidd] WARNING: user namespaces unavailable (EPERM); container runs with HOST ROOT — bring-up mode only\n"
    "LAUNCH: started=357",
)

UNENFORCED_SERIAL = GOOD_SERIAL.replace(
    "LAUNCH: started=357",
    "[nilinit] [ WARN ] SELinux policy missing at /etc/selinux/targeted/policy/policy.33 and onuron.selinux=off was requested: booting WITHOUT SELinux (bring-up only)\n"
    "LAUNCH: started=357",
)

BAD_SERIAL = """
[nilinit] Onuron OS boot completed in 900.00 ms
LAUNCH: started=9
CONTAINER: pid=42
CONTAINER: rootfs_marker=FAIL:x
CONTAINER: data=FAIL
LAUNCH: state=STOPPED
"""


class CpioTests(unittest.TestCase):
    def test_roundtrip_preserves_name_mode_and_body(self):
        entries = [
            cpio_newc.dir_entry("/etc"),
            cpio_newc.file_entry("/etc/hello", b"world\n"),
            cpio_newc.file_entry("/init", b"\x7fELF", 0o100755),
        ]
        parsed = cpio_newc.read_newc(cpio_newc.write_newc(entries))
        by_name = {name: (mode, body) for name, mode, body in parsed}
        self.assertEqual(by_name["etc/hello"][1], b"world\n")
        self.assertEqual(by_name["init"][0], 0o100755)
        self.assertEqual(by_name["init"][1], b"\x7fELF")

    def test_merge_replaces_same_named_paths(self):
        base = [
            cpio_newc.file_entry("/etc/nilos/services.toml", b"old"),
            cpio_newc.file_entry("/usr/bin/nilinit", b"init"),
        ]
        override = [cpio_newc.file_entry("/etc/nilos/services.toml", b"new")]
        merged = cpio_newc.merge(base, override)
        names = [name for name, _, _ in merged]
        self.assertEqual(names.count("etc/nilos/services.toml"), 1)
        self.assertIn("usr/bin/nilinit", names)
        self.assertEqual(
            dict((n, b) for n, _, b in merged)["etc/nilos/services.toml"], b"new"
        )

    def test_archive_ends_with_trailer(self):
        data = cpio_newc.write_newc([cpio_newc.dir_entry("/a")])
        self.assertTrue(data.startswith(b"070701"))
        self.assertIn(b"TRAILER!!!", data[-120:])


class ServiceTests(unittest.TestCase):
    def test_service_entry_is_appended_to_the_real_topology(self):
        text = container_boot.services_with_smoke(
            'version = 1\n\n[[services]]\nname = "nild"\nexec = "/usr/bin/nild"\n'
        )
        self.assertIn('name = "nild"', text)
        self.assertIn('name = "android-smoke"', text)
        self.assertIn("/usr/bin/container-bootstrap", text)
        self.assertIn('restart = "never"', text)

    def test_stub_entries_bake_the_layout_and_markers(self):
        entries = container_boot.stub_entries(b"\x7fELF", b"BOOTSTRAP", "version = 1\n")
        by_name = {name: (mode, body) for name, mode, body in entries}
        self.assertEqual(by_name["android-src/rootfs/init"][0], 0o100755)
        self.assertIn(b"stub-android-rootfs", by_name["android-src/rootfs/rootfs-marker"][1])
        self.assertIn(b"stub-system-image", by_name["android-src/system/marker"][1])
        self.assertIn("etc/nilos/services.toml", by_name)
        self.assertEqual(by_name["usr/bin/container-bootstrap"][0], 0o100755)

    def test_degraded_mode_is_opt_in_on_the_service_line(self):
        base = 'version = 1\n'
        self.assertNotIn("--allow-no-userns", container_boot.services_with_smoke(base))
        self.assertIn(
            "--allow-no-userns",
            container_boot.services_with_smoke(base, allow_no_userns=True),
        )


class EvaluateTests(unittest.TestCase):
    def test_good_boot_passes_every_check(self):
        text = GOOD_SERIAL
        checks = container_boot.evaluate(text, container_boot.parse_output(text))
        failed = [c["name"] for c in checks if not c["ok"]]
        self.assertEqual(failed, [])

    def test_degraded_userns_must_be_declared(self):
        # The warning appearing without the opt-in is a failure...
        text = DEGRADED_SERIAL
        checks = container_boot.evaluate(text, container_boot.parse_output(text))
        failed = {c["name"] for c in checks if not c["ok"]}
        self.assertIn("user namespaces active", failed)
        # ...and the opt-in run requires it to be present.
        checks = container_boot.evaluate(
            text, container_boot.parse_output(text), allow_no_userns=True
        )
        failed = {c["name"] for c in checks if not c["ok"]}
        self.assertNotIn("user namespaces active", failed)

    def test_selinux_optout_must_be_declared(self):
        text = UNENFORCED_SERIAL
        checks = container_boot.evaluate(text, container_boot.parse_output(text))
        failed = {c["name"] for c in checks if not c["ok"]}
        self.assertIn("SELinux state reported", failed)
        checks = container_boot.evaluate(
            text, container_boot.parse_output(text), allow_unenforced=True
        )
        failed = {c["name"] for c in checks if not c["ok"]}
        self.assertNotIn("SELinux state reported", failed)

    def test_wrong_pid_and_missing_boot_line_fail(self):
        text = BAD_SERIAL
        checks = container_boot.evaluate(text, container_boot.parse_output(text))
        failed = {c["name"] for c in checks if not c["ok"]}
        self.assertIn("container init is PID 1", failed)
        self.assertIn("pivot_root (rootfs marker)", failed)
        self.assertIn("data read/write", failed)

    def test_no_output_is_a_failure(self):
        checks = container_boot.evaluate("", {})
        failed = {c["name"] for c in checks if not c["ok"]}
        self.assertIn("nilinit booted (PID 1)", failed)
        self.assertIn("service ran the container", failed)
        self.assertIn("container init is PID 1", failed)
        self.assertIn("pivot_root (rootfs marker)", failed)

    def test_qemu_command_has_kernel_initrd_and_serial(self):
        cmd = container_boot.build_qemu_cmd("qemu-system-x86_64", "/k/vmlinuz", "/k/initrd.gz")
        self.assertIn("-kernel", cmd)
        self.assertIn("/k/vmlinuz", cmd)
        self.assertIn("-initrd", cmd)
        self.assertIn("console=ttyS0 panic=-1 onuron.readiness_ms=45000", cmd)
        self.assertNotIn("onuron.selinux=off", cmd)

    def test_qemu_command_can_opt_out_of_selinux(self):
        cmd = container_boot.build_qemu_cmd(
            "qemu-system-x86_64", "/k/vmlinuz", "/k/initrd.gz", allow_unenforced=True
        )
        self.assertIn("onuron.selinux=off", " ".join(cmd))


if __name__ == "__main__":
    unittest.main()

