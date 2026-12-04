"""Unit tests for build/binderfs-probe.py (no QEMU, no compiler needed)."""
import importlib.util
import io
import os
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SPEC = importlib.util.spec_from_file_location(
    "binderfs_probe", os.path.join(HERE, "binderfs-probe.py")
)
binderfs_probe = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(binderfs_probe)

READY_LOG = """
PROBE: kernel=6.6.110-probe x86_64
PROBE: binderfs_mount=OK
PROBE: binder_control_open=OK
PROBE: binder_device_create=OK
PROBE: binder_device_open=OK
PROBE: cgroup2=OK
PROBE: mount_namespace=OK:mounts before=3 during=4 after=3
PROBE: failures=0
PROBE: VERDICT=READY
"""

NO_BINDERFS_LOG = """
PROBE: kernel=6.6.110-0-virt x86_64
PROBE: binderfs_mount=FAIL:mount errno=19 (No such device)
PROBE: cgroup2=OK
PROBE: mount_namespace=OK:mounts before=3 during=4 after=3
PROBE: failures=1
PROBE: VERDICT=NOT_READY
"""

BROKEN_CGROUP_LOG = """
PROBE: binderfs_mount=OK
PROBE: binder_control_open=OK
PROBE: binder_device_create=OK
PROBE: binder_device_open=OK
PROBE: cgroup2=FAIL:mount errno=2 (No such file or directory)
PROBE: mount_namespace=OK
PROBE: failures=1
PROBE: VERDICT=NOT_READY
"""


class ParseTests(unittest.TestCase):
    def test_parses_key_status_and_detail(self):
        probe = binderfs_probe.parse_probe_output(READY_LOG)
        self.assertEqual(probe["binderfs_mount"]["status"], "OK")
        self.assertEqual(
            probe["mount_namespace"]["detail"], "mounts before=3 during=4 after=3"
        )
        self.assertEqual(probe["VERDICT"]["status"], "READY")

    def test_ignores_noise_and_non_probe_lines(self):
        probe = binderfs_probe.parse_probe_output(
            "random kernel noise\n[PROBE: not a marker]\nPROBE: cgroup2=OK\n"
        )
        self.assertIn("cgroup2", probe)
        self.assertNotIn("not a marker", probe)


class ClassifyTests(unittest.TestCase):
    def test_ready_is_success(self):
        code, message = binderfs_probe.classify(
            binderfs_probe.parse_probe_output(READY_LOG)
        )
        self.assertEqual(code, binderfs_probe.EXIT_READY)
        self.assertIn("satisfied", message)

    def test_missing_binderfs_is_a_skip_by_default(self):
        code, message = binderfs_probe.classify(
            binderfs_probe.parse_probe_output(NO_BINDERFS_LOG)
        )
        self.assertEqual(code, binderfs_probe.EXIT_SKIP)
        self.assertIn("CONFIG_ANDROID_BINDERFS", message)

    def test_missing_binderfs_fails_when_required(self):
        code, _ = binderfs_probe.classify(
            binderfs_probe.parse_probe_output(NO_BINDERFS_LOG), require_ready=True
        )
        self.assertEqual(code, binderfs_probe.EXIT_NOT_READY)

    def test_other_failure_names_the_checks(self):
        code, message = binderfs_probe.classify(
            binderfs_probe.parse_probe_output(BROKEN_CGROUP_LOG)
        )
        self.assertEqual(code, binderfs_probe.EXIT_NOT_READY)
        self.assertIn("cgroup2", message)

    def test_no_output_is_a_failure_not_a_pass(self):
        code, message = binderfs_probe.classify({})
        self.assertEqual(code, binderfs_probe.EXIT_NOT_READY)
        self.assertIn("no verdict", message)


class ArchiveTests(unittest.TestCase):
    def test_newc_archive_layout(self):
        data = b"#!/bin/sh\n"
        archive = binderfs_probe.newc_archive({"init": (0o100755, data)})

        self.assertTrue(archive.startswith(b"070701"))
        # inode, mode, size and namesize live at fixed offsets in the header.
        self.assertEqual(int(archive[6:14], 16), 1)  # inode
        self.assertEqual(int(archive[14:22], 16), 0o100755)  # mode
        self.assertEqual(int(archive[54:62], 16), len(data))  # filesize
        name_size = int(archive[94:102], 16)
        header_len = 110
        name = archive[header_len:header_len + name_size]
        self.assertEqual(name, b"init\0")
        # name padding keeps the data 4-byte aligned
        data_start = header_len + name_size
        data_start += (4 - data_start % 4) % 4
        self.assertEqual(archive[data_start:data_start + len(data)], data)
        # and the archive ends with a TRAILER entry
        self.assertIn(b"TRAILER!!!", archive[-120:])

    def test_newc_pads_to_four_byte_boundaries(self):
        archive = binderfs_probe.newc_archive({"a": (0o100644, b"x")})
        trailer_start = archive.index(b"TRAILER!!!") - 110
        self.assertGreaterEqual(trailer_start, 0)
        self.assertEqual(trailer_start % 4, 0)
        self.assertTrue(archive.startswith(b"070701", trailer_start))


class CommandTests(unittest.TestCase):
    def test_qemu_command_is_headless_and_serial(self):
        cmd = binderfs_probe.build_qemu_cmd(
            "qemu-system-x86_64", "/k/vmlinuz", "/k/initrd.gz"
        )
        self.assertEqual(cmd[0], "qemu-system-x86_64")
        self.assertIn("-kernel", cmd)
        self.assertIn("-initrd", cmd)
        self.assertIn("-nographic", cmd)
        self.assertIn("-no-reboot", cmd)
        self.assertIn("console=ttyS0 panic=-1", cmd)

    def test_kernel_pin_is_read_from_the_target_file(self):
        url, pin = binderfs_probe.parse_kernel_pin(
            os.path.join(HERE, "..", "targets", "qemu-x86_64", "target.toml")
        )
        self.assertTrue(url.endswith("vmlinuz-virt"))
        self.assertEqual(len(pin), 64)


if __name__ == "__main__":
    unittest.main()
