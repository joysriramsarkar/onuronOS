#!/usr/bin/env python3
"""build/qemu-selinux-test.py — the enforcing-boot gate.

Boots the real QEMU initramfs on a SELinux-enabled kernel and checks what the
boot actually did:

  * `nilselinux` applied the policy's file contexts before the policy existed;
  * nilinit loaded `policy.33` and read `enforce=1` back;
  * the supervised services were started;
  * every confined service reported the domain it is actually running in
    (`--require-domains`), so a silent fallback to `init_t` fails;
  * every AVC denial is listed by (source, target, class, permissions).

It never treats "the code exists" as proof. A boot that labels nothing, fails
to load the policy, or stays permissive is a failure. A boot with denials is a
failure under `--require-zero-avc` (the default in the SELinux workflow) and a
reported, categorised result otherwise.

Exit codes:
  0  enforcing boot proven (and zero denials when required)
  1  boot ran but the contract failed
  77 skipped: no SELinux kernel or no packaged image on this host

Usage:
  bash build/selinux/build-selinux-kernel.sh
  python3 build/build.py && python3 build/mkinitramfs.py
  python3 build/qemu-selinux-test.py --require-zero-avc
"""
import argparse
import os
import re
import select
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
TOP = os.path.dirname(HERE)
DEFAULT_IMAGE = os.path.join(TOP, "out", "qemu-x86_64", "nilos-initramfs.cpio.gz")
DEFAULT_KERNEL = os.path.join(os.path.expanduser("~"), "kbuild", "selinux", "bzImage")

EXIT_OK = 0
EXIT_FAIL = 1
EXIT_SKIP = 77


def find_qemu():
    found = shutil.which("qemu-system-x86_64")
    if found:
        return found
    default = os.path.join(
        os.environ.get("ProgramFiles", r"C:\Program Files"),
        "qemu",
        "qemu-system-x86_64.exe",
    )
    return default if os.path.exists(default) else None


AVC = re.compile(
    r"avc:\s+denied\s+\{([^}]*)\}\s+for\s+pid=(\d+)\s+comm=\"([^\"]*)\""
    r".*?scontext=(\S+)\s+tcontext=(\S+)\s+tclass=(\S+)"
)
LABEL_LINE = re.compile(r"labeled=(\d+)\s+unchanged=(\d+)\s+unmatched=(\d+)\s+failed=(\d+)")
# A service reporting the SELinux context it is running in:
#   [ SELINUX ] SELinux service domain: nild=system_u:system_r:nild_t:s0
DOMAIN_LINE = re.compile(r"SELinux service domain:\s*([A-Za-z0-9_.-]+)=(\S+)")
# `nilipcprobe` proves a client can actually use the service socket.
IPC_LINE = re.compile(r"IPC:\s*(\S+)\s+(PONG|FAIL\b.*)")
IPC_EXPECTED = [
    "/run/nilos/input.sock",
    "/run/nilos/camera.sock",
    "/run/nilos/telephony.sock",
    "/run/nilos/bt.sock",
    "/run/nilos/tts.sock",
    "/run/nilos/ime.sock",
    "/run/nilos/notify.sock",
    "/run/nilos/android.sock",
    "/run/onuron/update.sock",
]
# The shell is a confined client: `onuron.shell_ipc_probe=1` makes it call the
# client libraries it really uses, and these are the outcomes that prove the
# client-side peer rules.
SHELL_CLIENT_LINE = re.compile(r"SHELL IPC:\s*([a-z]+)=(\S+)")
SHELL_CLIENT_EXPECTED = ["power", "net", "bus", "notify"]
# The native app payload's own report (`apps/appcheck`, installed as a .nilax
# and launched by nilrt in `nilos_app_t`).
APP_CTX = re.compile(r"APP: ctx=(\S+)")
APP_UID = re.compile(r"APP: uid=(\d+) gid=(\d+)")
APP_PAYLOAD = re.compile(r"APP: payload=(\S+)")
APP_PROBE = re.compile(r"APP PROBE: ([a-z]+(?:-[a-z]+)?)=(\S+)")
APP_POWER_OK = re.compile(r"APP POWER: ok\b")
APP_POWER_DENIED = re.compile(r"APP POWER: denied\b")
APP_NET_OK = re.compile(r"APP NET: ok\b")
APP_NET_DENIED = re.compile(r"APP NET: denied\b")
APP_NOTIFY_OK = re.compile(r"APP NOTIFY: ok\b")
APP_NOTIFY_DENIED = re.compile(r"APP NOTIFY: denied\b")
APP_DNS_OK = re.compile(r"APP DNS: ok\b")
APP_DNS_DENIED = re.compile(r"APP DNS: denied\b")
APP_MEDIA_OK = re.compile(r"APP MEDIA: ok\b")
APP_MEDIA_DENIED = re.compile(r"APP MEDIA: denied\b")
APP_PERF_OK = re.compile(r"APP PERF: ok\b")
APP_PERF_DENIED = re.compile(r"APP PERF: denied\b")
# notifyd's own banner line for the probe post. The captured app is the
# daemon-attributed identity: the app claims "system", the grant file
# (ADR-0044 amendment 2) must win, so the ONLY legitimate value is the
# probe app's id, exactly once (the denied launch must not post).
NOTIFY_BANNER = re.compile(r"\[NOTIFY BANNER\] \[(\S+)\] Broker probe:")
# Services nilinit starts eagerly and that write a readiness marker. Each must
# report its own domain; a service that silently stayed in init_t would print
# `init_t` here and fail the gate.
EXPECTED_DOMAINS = {
    "nild": "nild_t",
    "nilkeyd": "nilkeyd_t",
    "nilbus": "nilbus_t",
    "netd": "netd_t",
    "audiod": "audiod_t",
    "powerd": "powerd_t",
    "nilshell": "nilshell_t",
    # Eagerly started second-wave domains: the boot itself exercises these.
    "thermald": "thermald_t",
    "nilwdt": "nilwdt_t",
    "authd": "authd_t",
    "alarmd": "alarmd_t",
    "clipd": "clipd_t",
    "crashd": "crashd_t",
    "logd": "logd_t",
    "userd": "userd_t",
    "vpnd": "vpnd_t",
    "ntpd": "ntpd_t",
    "nilperf": "nilperf_t",
    "backupd": "backupd_t",
    "dnsd": "dnsd_t",
    "mediad": "mediad_t",
    "nilsr": "nilsr_t",
    "nilstore": "nilstore_t",
    "niltrace": "niltrace_t",
    # Socket-activated: started by `onuron.activate=` in the test boot, because
    # a lazy service never runs during a boot and its domain would be a claim
    # rather than an observation.
    "inputd": "inputd_t",
    "camerad": "camerad_t",
    "telephonyd": "telephonyd_t",
    "btd": "btd_t",
    "nilupd": "nilupd_t",
    "notifyd": "notifyd_t",
    "nilimed": "nilimed_t",
    "nilttsd": "nilttsd_t",
    "nilandroidd": "nilandroidd_t",
}


def context_type(context):
    """`system_u:system_r:nild_t:s0` -> `nild_t` (non-MLS: 3 fields)."""
    parts = context.split(":")
    return parts[2] if len(parts) >= 3 else context



def parse_serial(text):
    result = {
        "labels": None,
        "enforcing": False,
        "policy_loaded": False,
        "selinuxfs_absent": False,
        "boot_complete": False,
        "avcs": [],
        "domains": {},
        "ipc": {},
        "clients": {},
        "app": {},
    }
    for line in text.splitlines():
        match = LABEL_LINE.search(line)
        if match:
            result["labels"] = {
                "labeled": int(match.group(1)),
                "unchanged": int(match.group(2)),
                "unmatched": int(match.group(3)),
                "failed": int(match.group(4)),
            }
        if "enforcing mode (enforce=1)" in line:
            result["enforcing"] = True
        if "policy successfully committed" in line:
            result["policy_loaded"] = True
        if "SELinux filesystem not present" in line:
            result["selinuxfs_absent"] = True
        if "boot completed" in line.lower():
            result["boot_complete"] = True
        domain = DOMAIN_LINE.search(line)
        if domain:
            result["domains"][domain.group(1)] = domain.group(2)
        ipc = IPC_LINE.search(line)
        if ipc:
            result["ipc"][ipc.group(1)] = ipc.group(2)
        client = SHELL_CLIENT_LINE.search(line)
        if client:
            result["clients"][client.group(1)] = client.group(2)
        for key, pattern in (
            ("ctx", APP_CTX),
            ("uid", APP_UID),
            ("payload", APP_PAYLOAD),
        ):
            found = pattern.search(line)
            if found:
                result["app"][key] = found.group(1)
        probe_line = APP_PROBE.search(line)
        if probe_line:
            result["app"][probe_line.group(1)] = probe_line.group(2)
        if APP_POWER_OK.search(line):
            result["app"]["power_ok"] = "ok"
        if APP_POWER_DENIED.search(line):
            result["app"]["power_denied"] = "denied"
        if APP_NET_OK.search(line):
            result["app"]["net_ok"] = "ok"
        if APP_NET_DENIED.search(line):
            result["app"]["net_denied"] = "denied"
        if APP_NOTIFY_OK.search(line):
            result["app"]["notify_ok"] = "ok"
        if APP_NOTIFY_DENIED.search(line):
            result["app"]["notify_denied"] = "denied"
        if APP_DNS_OK.search(line):
            result["app"]["dns_ok"] = "ok"
        if APP_DNS_DENIED.search(line):
            result["app"]["dns_denied"] = "denied"
        if APP_MEDIA_OK.search(line):
            result["app"]["media_ok"] = "ok"
        if APP_MEDIA_DENIED.search(line):
            result["app"]["media_denied"] = "denied"
        if APP_PERF_OK.search(line):
            result["app"]["perf_ok"] = "ok"
        if APP_PERF_DENIED.search(line):
            result["app"]["perf_denied"] = "denied"
        banner = NOTIFY_BANNER.search(line)
        if banner:
            result["app"].setdefault("notify_banners", []).append(banner.group(1))
        avc = AVC.search(line)
        if avc:
            perms = avc.group(1).split()
            result["avcs"].append(
                {
                    "source": avc.group(4),
                    "target": avc.group(5),
                    "class": avc.group(6),
                    "perms": perms,
                    "comm": avc.group(3),
                    "pid": avc.group(2),
                }
            )
    return result


def summarise_avcs(avcs):
    table = {}
    for avc in avcs:
        key = (avc["source"], avc["target"], avc["class"], tuple(sorted(avc["perms"])))
        table[key] = table.get(key, 0) + 1
    return sorted(table.items(), key=lambda kv: -kv[1])


def run_qemu(qemu, kernel, image, timeout, post_boot=3.0, app_ipc=False, readiness_ms=None):
    cmdline = (
        "console=ttyS0 panic=1 selinux=1 audit=1 root=/dev/ram0 rootfstype=tmpfs"
        " onuron.selinux_report=1 onuron.shell_ipc_probe=1 onuron.app_probe=1"
        + (" onuron.app_ipc_probe=1" if app_ipc else "")
        # Slow dev hosts (loaded TCG) can miss nilinit's 10 s device
        # readiness budget; the override only widens that wait, it does
        # not weaken any AVC/domain/app assertion. Unset in CI.
        + (f" onuron.readiness_ms={readiness_ms}" if readiness_ms else "")
        + " onuron.activate=inputd,camerad,telephonyd,btd,nilttsd,nilupd,notifyd,nilimed,nilandroidd"
    )
    cmd = [
        qemu, "-m", "1024", "-kernel", kernel, "-initrd", image,
        "-append", cmdline,
        "-nographic", "-no-reboot", "-cpu", "max",
    ]
    print("==> booting:", " ".join(cmd[:8]), "...")
    started = time.time()
    proc = subprocess.Popen(
        cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True
    )
    lines = []
    timed_out = True
    boot_done_at = None
    assert proc.stdout is not None
    while time.time() - started < timeout:
        ready, _, _ = select.select([proc.stdout], [], [], 0.5)
        if ready:
            line = proc.stdout.readline()
            if not line:
                break
            lines.append(line)
            low = line.lower()
            # nilinit keeps supervising after a successful boot, so waiting for
            # QEMU to exit would always time out. Stop at the verdict, but keep
            # draining briefly: a client probe that runs in parallel with the
            # boot logs its result just after the completion line.
            if boot_done_at is None and ("boot completed" in low or "boot failed" in low):
                timed_out = False
                boot_done_at = time.time()
                if "boot failed" in low:
                    break
        elif proc.poll() is not None:
            timed_out = False
            break
        if boot_done_at is not None and time.time() - boot_done_at >= post_boot:
            break
    try:
        proc.terminate()
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait()
    print(f"==> boot finished in {time.time() - started:.1f}s" + (" (timeout)" if timed_out else ""))
    return "".join(lines), timed_out


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--kernel", default=DEFAULT_KERNEL, help="SELinux-enabled bzImage")
    parser.add_argument("--image", default=DEFAULT_IMAGE, help="packaged initramfs")
    parser.add_argument("--qemu", help="qemu-system-x86_64 binary")
    parser.add_argument("--timeout", type=int, default=180)
    parser.add_argument("--readiness-ms", type=int, default=None,
                        help="onuron.readiness_ms override for slow dev hosts (CI default: unset)")
    parser.add_argument("--require-zero-avc", action="store_true",
                        help="fail on any AVC denial (the enforcing gate)")
    parser.add_argument("--require-domains", action="store_true",
                        help="fail unless every core service self-reports its own domain")
    parser.add_argument("--require-ipc", action="store_true",
                        help="fail unless nilipcprobe gets a Pong from every confined service socket")
    parser.add_argument("--require-app", action="store_true",
                        help="fail unless a .nilax app installs and runs in the app SELinux domain")
    parser.add_argument("--require-app-ipc", action="store_true",
                        help="fail unless a confined app completes a granted broker request to powerd "
                             "and is denied the same request without the grant (ADR-0044)")
    parser.add_argument("--log", help="write the serial log here")
    options = parser.parse_args(argv)

    if not os.path.isfile(options.kernel):
        print(f"[SKIP] no SELinux kernel at {options.kernel}", file=sys.stderr)
        print("       build it: bash build/selinux/build-selinux-kernel.sh", file=sys.stderr)
        return EXIT_SKIP
    if not os.path.isfile(options.image):
        print(f"[SKIP] no packaged image at {options.image}", file=sys.stderr)
        print("       build it: python3 build/build.py && python3 build/mkinitramfs.py", file=sys.stderr)
        return EXIT_SKIP
    qemu = options.qemu or find_qemu()
    if not qemu:
        print("[SKIP] qemu-system-x86_64 not found", file=sys.stderr)
        return EXIT_SKIP

    serial, timed_out = run_qemu(
        qemu, options.kernel, options.image, options.timeout,
        # The broker probe launches the app twice; give the serial drain room.
        post_boot=15.0 if options.require_app_ipc else 3.0,
        app_ipc=options.require_app_ipc,
        readiness_ms=options.readiness_ms,
    )
    if options.log:
        with open(options.log, "w", encoding="utf-8") as handle:
            handle.write(serial)
        print(f"==> serial log: {options.log}")

    parsed = parse_serial(serial)

    if parsed["selinuxfs_absent"] and not parsed["policy_loaded"]:
        print("[SKIP] the booted kernel has no selinuxfs; use the SELinux kernel", file=sys.stderr)
        return EXIT_SKIP

    failures = []
    if parsed["labels"] is None:
        failures.append("nilselinux did not report applying file contexts")
    elif parsed["labels"]["failed"]:
        failures.append(f"{parsed['labels']['failed']} label(s) failed")
    elif parsed["labels"]["labeled"] == 0 and parsed["labels"]["unchanged"] == 0:
        failures.append("labeling matched nothing (misconfigured contexts?)")
    if not parsed["policy_loaded"]:
        failures.append("policy.33 was not loaded (nilinit did not log a commit)")
    if not parsed["enforcing"]:
        failures.append("enforce=1 was not verified")
    if timed_out and not parsed["boot_complete"]:
        failures.append("boot did not reach userspace before the timeout")

    avcs = parsed["avcs"]
    if options.require_zero_avc and avcs:
        failures.append(f"{len(avcs)} AVC denial(s)")

    domains = parsed["domains"]
    if options.require_domains:
        if not domains:
            failures.append("no service self-reported a SELinux domain")
        for service, expected in sorted(EXPECTED_DOMAINS.items()):
            reported = domains.get(service)
            if reported is None:
                failures.append(f"{service} reported no SELinux domain")
            elif context_type(reported) != expected:
                failures.append(
                    f"{service} runs as {context_type(reported)}, expected {expected}"
                )

    print()
    print("SELinux enforcing boot")
    if parsed["labels"]:
        labels = parsed["labels"]
        print(f"  labels      labeled={labels['labeled']} unchanged={labels['unchanged']} "
              f"unmatched={labels['unmatched']} failed={labels['failed']}")
    else:
        print("  labels      NOT REPORTED")
    print(f"  policy      {'loaded' if parsed['policy_loaded'] else 'NOT LOADED'}")
    print(f"  enforce     {'1' if parsed['enforcing'] else 'NOT VERIFIED'}")
    print(f"  userspace   {'reached' if parsed['boot_complete'] else 'not seen'}")
    print(f"  AVC denials {len(avcs)}")
    for (source, target, cls, perms), count in summarise_avcs(avcs):
        print(f"    {count:4d}x {source} -> {target} : {cls} {{ {' '.join(perms)} }}")
    ipc = parsed["ipc"]
    if ipc:
        print(f"  ipc         {len(ipc)} probe(s)")
        for path, verdict in sorted(ipc.items()):
            print(f"    {verdict:<24} {path}")
    else:
        print("  ipc         NOT PROBED")
    clients = parsed["clients"]
    if clients:
        print(f"  clients     {len(clients)} shell client call(s)")
        for name, verdict in sorted(clients.items()):
            print(f"    {name:<8} {verdict}")
    else:
        print("  clients     NOT PROBED")
    app = parsed["app"]
    if app:
        print("  app         " + " ".join(f"{k}={v}" for k, v in sorted(app.items())))
    else:
        print("  app         NOT PROBED")
    if options.require_ipc:
        for path in IPC_EXPECTED:
            verdict = ipc.get(path)
            if verdict is None:
                failures.append(f"no IPC probe result for {path}")
            elif verdict != "PONG":
                failures.append(f"IPC probe failed for {path}: {verdict}")
        for name in SHELL_CLIENT_EXPECTED:
            verdict = clients.get(name)
            if verdict is None:
                failures.append(f"the shell did not report its {name} client call")
            elif verdict != "ok":
                failures.append(f"shell {name} client failed: {verdict}")

    app = parsed["app"]
    if options.require_app:
        context = app.get("ctx")
        if context is None:
            failures.append("the app payload did not report its SELinux context")
        elif context_type(context) != "nilos_app_t":
            failures.append(f"the app ran as {context_type(context)}, expected nilos_app_t")
        uid = app.get("uid")
        if uid is None:
            failures.append("the app payload did not report its uid")
        elif not (10_000 <= int(uid) < 30_000):
            failures.append(f"the app uid {uid} is outside the isolated range")
        payload = app.get("payload") or ""
        if not payload.startswith("/data/app/"):
            failures.append(f"the app did not execute the installed payload: {payload}")
        if app.get("launch") != "ok":
            failures.append(f"the app launch did not succeed: {app.get('launch')}")
    if options.require_app_ipc:
        if app.get("power_ok") != "ok":
            failures.append(
                "the granted app did not complete a broker request to powerd "
                "(no 'APP POWER: ok' line)"
            )
        if app.get("power_denied") != "denied":
            failures.append(
                "the ungranted app was not denied by the broker "
                "(no 'APP POWER: denied' line)"
            )
        if app.get("net_ok") != "ok":
            failures.append(
                "the granted app did not complete a broker request to netd "
                "(no 'APP NET: ok' line)"
            )
        if app.get("net_denied") != "denied":
            failures.append(
                "the ungranted app was not denied by the broker "
                "(no 'APP NET: denied' line)"
            )
        if app.get("notify_ok") != "ok":
            failures.append(
                "the granted app did not post via the broker "
                "(no 'APP NOTIFY: ok' line)"
            )
        if app.get("notify_denied") != "denied":
            failures.append(
                "the ungranted app was not denied by the broker "
                "(no 'APP NOTIFY: denied' line)"
            )
        if app.get("dns_ok") != "ok":
            failures.append(
                "the granted app did not complete a broker request to dnsd "
                "(no 'APP DNS: ok' line)"
            )
        if app.get("dns_denied") != "denied":
            failures.append(
                "the ungranted app was not denied by the broker "
                "(no 'APP DNS: denied' line)"
            )
        if app.get("media_ok") != "ok":
            failures.append(
                "the granted app did not complete a broker request to mediad "
                "(no 'APP MEDIA: ok' line)"
            )
        if app.get("media_denied") != "denied":
            failures.append(
                "the ungranted app was not denied by the broker "
                "(no 'APP MEDIA: denied' line)"
            )
        if app.get("perf_ok") != "ok":
            failures.append(
                "the granted app did not complete a broker request to nilperf "
                "(no 'APP PERF: ok' line)"
            )
        if app.get("perf_denied") != "denied":
            failures.append(
                "the ungranted app was not denied by the broker "
                "(no 'APP PERF: denied' line)"
            )
        banners = app.get("notify_banners", [])
        if banners != ["org.onuron.appcheck"]:
            failures.append(
                "the probe notification was not posted exactly once under "
                f"the grant-attributed identity (banners: {banners!r}); "
                "the app claims 'system', so anything else means the "
                "daemon trusted the client's claimed identity or the "
                "denied launch posted too"
            )
        if app.get("launch-granted") != "ok" or app.get("launch-denied") != "ok":
            failures.append("the app IPC probe launches did not both succeed as processes")
    if domains:
        print(f"  domains     {len(domains)} service(s) self-reported")
        for service, reported in sorted(domains.items()):
            mark = ""
            expected = EXPECTED_DOMAINS.get(service)
            if expected and context_type(reported) != expected:
                mark = f"  <-- expected {expected}"
            print(f"    {service:<12} {reported}{mark}")
    else:
        print("  domains     NOT REPORTED")

    if failures:
        print()
        for failure in failures:
            print(f"[FAIL] {failure}")
        return EXIT_FAIL
    print()
    print("[OK] enforcing boot proven with zero unexpected AVC denials"
          if options.require_zero_avc else "[OK] enforcing boot proven")
    if options.require_domains:
        print("[OK] every expected service reported its own SELinux domain")
    if options.require_ipc:
        print("[OK] every confined service socket answered a Ping with a Pong")
        print("[OK] the shell reached powerd, netd, nilbus and notifyd through its own clients")
    if options.require_app:
        print("[OK] a .nilax app installed and ran in nilos_app_t with an isolated uid")
    if options.require_app_ipc:
        print("[OK] a confined app completed granted powerd/netd requests and an attributed notifyd post via the broker and was denied without the grants")
    return EXIT_OK


if __name__ == "__main__":
    sys.exit(main())
