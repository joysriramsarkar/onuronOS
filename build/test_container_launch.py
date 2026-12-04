"""Unit tests for build/android/container-launch-test.py (no root, no QEMU)."""
import importlib.util
import os
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SPEC = importlib.util.spec_from_file_location(
    "container_launch", os.path.join(HERE, "android", "container-launch-test.py")
)
container_launch = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(container_launch)

GOOD_OUTPUT = """
[nilandroidd] warning: optional mount sysfs on /sys failed: ...
LAUNCH: started=4242
CONTAINER: pid=1
CONTAINER: rootfs_marker=stub-android-rootfs
CONTAINER: system_marker=stub-system-image
CONTAINER: data=ok
CONTAINER: system_readonly=OK
CONTAINER: done
LAUNCH: state=STOPPED detail=container not started
LAUNCH: status_line=STOPPED — container not started
"""

BAD_OUTPUT = """
LAUNCH: started=4242
CONTAINER: pid=77
CONTAINER: rootfs_marker=FAIL:No such file or directory
CONTAINER: system_marker=stub-system-image
CONTAINER: data=FAIL
CONTAINER: done
LAUNCH: state=STOPPED detail=container not started
"""


class ParseTests(unittest.TestCase):
    def test_splits_container_and_launcher_lines(self):
        parsed = container_launch.parse_output(GOOD_OUTPUT)
        self.assertEqual(parsed["CONTAINER"]["pid"], "1")
        self.assertEqual(parsed["CONTAINER"]["rootfs_marker"], "stub-android-rootfs")
        self.assertTrue(parsed["LAUNCH"]["state"].startswith("STOPPED"))

    def test_values_may_contain_equals(self):
        parsed = container_launch.parse_output("CONTAINER: note=a=b\n")
        self.assertEqual(parsed["CONTAINER"]["note"], "a=b")

    def test_ignores_noise(self):
        parsed = container_launch.parse_output("random\n[nilandroidd] ok\n")
        self.assertEqual(parsed, {})


class EvaluateTests(unittest.TestCase):
    def test_all_checks_pass_for_a_good_launch(self):
        checks = container_launch.evaluate(
            container_launch.parse_output(GOOD_OUTPUT), data_written=True
        )
        failed = [c["name"] for c in checks if not c["ok"]]
        self.assertEqual(failed, [])
        self.assertEqual(len(checks), 7)

    def test_pid_not_one_fails(self):
        checks = container_launch.evaluate(
            container_launch.parse_output(BAD_OUTPUT), data_written=False
        )
        failed = {c["name"] for c in checks if not c["ok"]}
        self.assertIn("init is PID 1", failed)
        self.assertIn("pivot_root (rootfs marker)", failed)
        self.assertIn("data read/write", failed)

    def test_host_data_write_is_required(self):
        checks = container_launch.evaluate(
            container_launch.parse_output(GOOD_OUTPUT), data_written=False
        )
        failed = {c["name"] for c in checks if not c["ok"]}
        self.assertEqual(failed, {"data reached the host"})

    def test_missing_output_is_a_failure_not_a_pass(self):
        checks = container_launch.evaluate({}, data_written=False)
        self.assertTrue(all(not c["ok"] for c in checks))


class LayoutTests(unittest.TestCase):
    def test_stub_init_source_is_present(self):
        self.assertTrue(os.path.isfile(container_launch.INIT_SOURCE))

    def test_prepare_layout_writes_markers_and_executable_init(self):
        with tempfile.TemporaryDirectory() as base:
            layout = container_launch.prepare_layout(base, b"\x7fELF-stub")
            init = os.path.join(layout["rootfs"], "init")
            self.assertTrue(os.path.isfile(init))
            self.assertTrue(os.access(init, os.X_OK))
            with open(os.path.join(layout["rootfs"], "rootfs-marker")) as handle:
                self.assertEqual(handle.read().strip(), container_launch.ROOTFS_MARKER)
            with open(os.path.join(layout["system"], "marker")) as handle:
                self.assertEqual(handle.read().strip(), container_launch.SYSTEM_MARKER)
            with open(os.path.join(layout["data"], "host-marker")) as handle:
                self.assertEqual(handle.read().strip(), container_launch.HOST_DATA_MARKER)


if __name__ == "__main__":
    unittest.main()

