"""Unit tests for the SELinux probe/harness parsers (no QEMU needed)."""
import importlib.util
import os
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, filename))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


probe = load("selinux_probe", "selinux-probe.py")
harness = load("qemu_selinux_test", "qemu-selinux-test.py")


class ProbeParsingTests(unittest.TestCase):
    def test_ready_is_success(self):
        text = (
            "PROBE: selinuxfs_mount=OK\n"
            "PROBE: policyvers=OK:policyvers=33\n"
            "PROBE: xattr_tmpfs=OK:u:object_r:nilos_etc_t:s0\n"
            "PROBE: xattr_rootfs=OK:u:object_r:nilos_etc_t:s0\n"
            "PROBE: policy_load=OK\n"
            "PROBE: enforce=OK:enforce=1\n"
            "PROBE: VERDICT=READY\n"
        )
        parsed = probe.parse_probe_output(text)
        self.assertEqual(probe.classify(parsed)[0], probe.EXIT_READY)

    def test_enodev_is_skip_unless_required(self):
        text = "PROBE: selinuxfs_mount=FAIL:errno=19:No such device\nPROBE: VERDICT=NO_SELINUX\n"
        parsed = probe.parse_probe_output(text)
        self.assertEqual(probe.classify(parsed)[0], probe.EXIT_SKIP)
        self.assertEqual(probe.classify(parsed, require_ready=True)[0], probe.EXIT_NOT_READY)

    def test_load_failure_is_a_failure_not_a_skip(self):
        text = (
            "PROBE: selinuxfs_mount=OK\n"
            "PROBE: policy_load=FAIL:write errno=22:Invalid argument\n"
            "PROBE: VERDICT=LOAD_FAILED\n"
        )
        parsed = probe.parse_probe_output(text)
        self.assertEqual(probe.classify(parsed)[0], probe.EXIT_NOT_READY)


class HarnessParsingTests(unittest.TestCase):
    SERIAL = """\
[   OK   ] SELinux file contexts applied: label labeled=42 unchanged=0 unmatched=7 failed=0
[   OK   ] SELinux binary policy successfully committed to kernel (/sys/fs/selinux/load)
[   OK   ] SELinux policy active and verified in enforcing mode (enforce=1)
audit: type=1400 audit(1.2:3): avc:  denied  { read open } for pid=12 comm="nild" name="services.toml" scontext=u:r:nild_t:s0 tcontext=u:object_r:nilos_etc_t:s0 tclass=file
[   OK   ] Onuron OS boot completed in 812.00 ms (3 services active, core services verified healthy)
"""

    def test_extracts_labels_policy_enforce_and_boot(self):
        parsed = harness.parse_serial(self.SERIAL)
        self.assertEqual(parsed["labels"]["labeled"], 42)
        self.assertEqual(parsed["labels"]["unmatched"], 7)
        self.assertTrue(parsed["policy_loaded"])
        self.assertTrue(parsed["enforcing"])
        self.assertTrue(parsed["boot_complete"])

    def test_groups_avc_denials_by_source_target_class_and_perms(self):
        parsed = harness.parse_serial(self.SERIAL)
        self.assertEqual(len(parsed["avcs"]), 1)
        avc = parsed["avcs"][0]
        self.assertEqual(avc["source"], "u:r:nild_t:s0")
        self.assertEqual(avc["target"], "u:object_r:nilos_etc_t:s0")
        self.assertEqual(avc["class"], "file")
        self.assertEqual(set(avc["perms"]), {"read", "open"})
        summary = harness.summarise_avcs(parsed["avcs"] + parsed["avcs"])
        self.assertEqual(summary[0][1], 2)

    def test_missing_selinuxfs_is_recognised(self):
        parsed = harness.parse_serial(
            "[ INFO ] SELinux filesystem not present at /sys/fs/selinux/load (kernel disabled or not mounted)\n"
        )
        self.assertTrue(parsed["selinuxfs_absent"])
        self.assertFalse(parsed["policy_loaded"])

    def test_parses_service_self_reported_domains(self):
        serial = (
            "[  OK  ] SELinux service domain: nild=system_u:system_r:nild_t:s0\n"
            "[  OK  ] SELinux service domain: nilshell=system_u:system_r:nilshell_t\n"
            "some unrelated line\n"
        )
        parsed = harness.parse_serial(serial)
        self.assertEqual(parsed["domains"]["nild"], "system_u:system_r:nild_t:s0")
        self.assertEqual(
            harness.context_type(parsed["domains"]["nild"]), "nild_t"
        )
        self.assertEqual(
            harness.context_type(parsed["domains"]["nilshell"]), "nilshell_t"
        )

    def test_expected_domains_are_the_confined_core_services(self):
        # A service stuck in init_t must never satisfy its expectation.
        self.assertNotIn("init_t", harness.EXPECTED_DOMAINS.values())
        for service, domain in harness.EXPECTED_DOMAINS.items():
            self.assertEqual(domain, f"{service}_t")

    def test_parses_ipc_probe_results(self):
        serial = (
            "IPC: /run/nilos/input.sock PONG\n"
            "IPC: /run/nilos/bt.sock FAIL connect: Permission denied\n"
        )
        parsed = harness.parse_serial(serial)
        self.assertEqual(parsed["ipc"]["/run/nilos/input.sock"], "PONG")
        self.assertTrue(parsed["ipc"]["/run/nilos/bt.sock"].startswith("FAIL"))
        self.assertIn("/run/nilos/input.sock", harness.IPC_EXPECTED)

    def test_parses_shell_client_probe_results(self):
        serial = (
            "SHELL IPC: power=ok\n"
            "SHELL IPC: net=fail netd is not reachable on any known socket\n"
        )
        parsed = harness.parse_serial(serial)
        self.assertEqual(parsed["clients"]["power"], "ok")
        self.assertTrue(parsed["clients"]["net"].startswith("fail"))
        self.assertEqual(
            harness.SHELL_CLIENT_EXPECTED, ["power", "net", "bus", "notify"]
        )

    def test_parses_app_power_broker_results(self):
        serial = (
            "[app] APP POWER: ok simulated=true capacity=85 status=Discharging\n"
            "[app] APP POWER: denied powerd is not reachable on any known socket\n"
            "[app] APP NET: ok simulated=false connected=true iface=Some(\"eth0\") type=Ethernet\n"
            "[app] APP NET: denied netd is not reachable on any known socket\n"
            "[app] APP NOTIFY: ok\n"
            "[app] APP NOTIFY: denied notifyd is not reachable on /run/nilos/notify.sock: No such file or directory\n"
            "[app] APP DNS: ok found=true ip=Some(\"127.0.0.1\")\n"
            "[app] APP DNS: denied dnsd is not reachable on any known socket\n"
            "[app] APP MEDIA: ok items=3\n"
            "[app] APP MEDIA: denied mediad is not reachable on any known socket\n"
            "[app] APP PERF: ok launches=0 cpu_load=0.42\n"
            "[app] APP PERF: denied nilperf is not reachable on any known socket\n"
            "[NOTIFY BANNER] [org.onuron.appcheck] Broker probe: notify.post broker check\n"
            "APP PROBE: launch-granted=ok\n"
            "APP PROBE: launch-denied=ok\n"
        )
        parsed = harness.parse_serial(serial)
        self.assertEqual(parsed["app"]["power_ok"], "ok")
        self.assertEqual(parsed["app"]["power_denied"], "denied")
        self.assertEqual(parsed["app"]["net_ok"], "ok")
        self.assertEqual(parsed["app"]["net_denied"], "denied")
        self.assertEqual(parsed["app"]["notify_ok"], "ok")
        self.assertEqual(parsed["app"]["notify_denied"], "denied")
        self.assertEqual(parsed["app"]["dns_ok"], "ok")
        self.assertEqual(parsed["app"]["dns_denied"], "denied")
        self.assertEqual(parsed["app"]["media_ok"], "ok")
        self.assertEqual(parsed["app"]["media_denied"], "denied")
        self.assertEqual(parsed["app"]["perf_ok"], "ok")
        self.assertEqual(parsed["app"]["perf_denied"], "denied")
        self.assertEqual(
            parsed["app"]["notify_banners"], ["org.onuron.appcheck"]
        )
        self.assertEqual(parsed["app"]["launch-granted"], "ok")
        self.assertEqual(parsed["app"]["launch-denied"], "ok")

    def test_release_boot_paths_never_emit_selinux_off(self):
        # P1-2.4: onuron.selinux=off is a logged bring-up opt-out only. The
        # release image path (build.py, qemu boot scripts, mkinitramfs) must
        # never put the token on a product cmdline; only the Android
        # container bring-up harness may opt in explicitly.
        import pathlib
        top = pathlib.Path(HERE).parent
        offenders = []
        for rel in ("build/build.py", "build/build.sh", "build/mkinitramfs.py",
                    "build/qemu-boot.sh", "build/qemu-boot.ps1"):
            path = top / rel
            if path.is_file() and "onuron.selinux=off" in path.read_text(encoding="utf-8", errors="ignore"):
                offenders.append(rel)
        self.assertEqual(offenders, [])

    def test_parses_the_app_payload_report(self):
        serial = (
            "[app] APP: ctx=system_u:system_r:nilos_app_t\n"
            "[app] APP: uid=18441 gid=18441\n"
            "[app] APP: payload=/data/app/org.onuron.appcheck/bin/org.onuron.appcheck\n"
            "[app] APP: done\n"
            "APP PROBE: launch=ok\n"
        )
        parsed = harness.parse_serial(serial)
        app = parsed["app"]
        self.assertEqual(harness.context_type(app["ctx"]), "nilos_app_t")
        self.assertEqual(app["uid"], "18441")
        self.assertTrue(app["payload"].startswith("/data/app/"))
        self.assertEqual(app["launch"], "ok")



if __name__ == "__main__":
    unittest.main()
