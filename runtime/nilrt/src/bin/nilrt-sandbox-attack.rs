// runtime/nilrt/src/bin/nilrt-sandbox-attack.rs — adversarial sandbox probe (C2)
//
// This is *not* shipped in the image (mkinitramfs only copies an explicit bins
// list). It exists to attack `nilrt::sandbox` from the inside and prove that
// the isolation claims hold:
//
//   * PID namespace:   the app is PID 1, host processes are not visible;
//   * /proc:           a fresh procfs, so /proc/<host-pid> and /proc/1/root do
//                      not lead back to the host;
//   * /sys:            hidden behind an empty read-only tmpfs;
//   * /tmp, /dev/shm:  private tmpfs, so nothing the app writes is visible on
//                      the host (no covert channel through POSIX shm);
//   * pivot_root:      the old root is detached at its in-root path, so
//                      `/.nilrt-old-root/etc/...` is unreachable;
//   * uid/gid:         the configured unprivileged identity, no supplementary
//                      host groups;
//   * seccomp:         filter installed for strict launches;
//   * permissions:     read-only root, masked denied devices, writable data
//                      dir and /tmp;
//   * network:         a no-network app cannot reach a host listener;
//   * fail-closed:     a non-root strict launch refuses to run unconfined
//                      unless the documented CI/dev override is set.
//
// Usage:
//   nilrt-sandbox-attack all  <scratch>   # root; runs every case in a child
//   nilrt-sandbox-attack case <name> <dir>
//   nilrt-sandbox-attack probe <name> <token> [extra...]   # inside sandbox
//
// `all` runs each case in its own process because `spawn_sandboxed` unshares
// namespaces in the caller. It must run as root; otherwise it exits 77 so a
// harness can report SKIP rather than a fake pass. Run it through
// `build/sandbox-attack-test.py`.

#[cfg(target_os = "linux")]
fn main() {
    std::process::exit(linux::main());
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("nilrt-sandbox-attack: Linux only (skipping)");
    std::process::exit(77);
}

#[cfg(target_os = "linux")]
mod linux {
    use std::fs;
    use std::io::Write;
    use std::net::{SocketAddr, TcpListener, TcpStream, UdpSocket};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Command, ExitStatus};
    use std::time::Duration;

    use nilrt::sandbox::{spawn_sandboxed_status, SandboxConfig};

    const CASES: &[&str] = &[
        "basics",
        "network-allowed",
        "strict",
        "rootfs",
        "no-fallback",
        "notify-race",
        "userns",
        "netbypass",
    ];
    const UID: u32 = 1000;
    const GID: u32 = 1000;
    /// A name that matches the `/dev/video*` permission mask. Never touch a
    /// real `/dev/video*`: only a regular file with our marker is removed.
    const FAKE_DEVICE: &str = "/dev/video-nilrt-attack";
    const FAKE_DEVICE_BYTES: &[u8] = b"REALDEVICE";
    /// Created *after* the mount plan is computed, to prove the seccomp
    /// notification layer (not the mount mask) denies it.
    const FAKE_RACE_DEVICE: &str = "/dev/video-nilrt-race";
    const FAKE_RACE_BYTES: &[u8] = b"RACEDEVICE";

    const SAFE: i32 = 0;
    const FAIL: i32 = 1;
    const USAGE: i32 = 2;

    pub fn main() -> i32 {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.first().map(String::as_str) {
            Some("all") => {
                let scratch = args.get(1).cloned().unwrap_or_else(default_scratch);
                run_all(&scratch)
            }
            Some("case") => {
                let (Some(name), Some(dir)) = (args.get(1), args.get(2)) else {
                    return usage();
                };
                if require_root().is_err() {
                    return 77;
                }
                run_case(name, Path::new(dir))
            }
            Some("sandbox") => {
                let (Some(name), Some(dir)) = (args.get(1), args.get(2)) else {
                    return usage();
                };
                if require_root().is_err() {
                    return 77;
                }
                run_sandbox_case(name, Path::new(dir))
            }
            Some("probe") => {
                let (Some(name), Some(token)) = (args.get(1), args.get(2)) else {
                    return usage();
                };
                let extra = &args[3..];
                run_probe(name, token, extra)
            }
            Some("launch-strict") => {
                let (Some(dir), Some(token)) = (args.get(1), args.get(2)) else {
                    return usage();
                };
                launch_strict(Path::new(dir), token)
            }
            Some("hold") => {
                // Used as a host marker process: its argv contains the token
                // and it stays alive while the sandboxed probe scans /proc.
                std::thread::sleep(Duration::from_secs(60));
                SAFE
            }
            Some("--help") | Some("-h") => {
                println!("{}", usage_text());
                SAFE
            }
            _ => usage(),
        }
    }

    fn usage_text() -> &'static str {
        "nilrt-sandbox-attack all <scratch>   # root\n\
         nilrt-sandbox-attack case <name> <dir>\n\
         nilrt-sandbox-attack sandbox <name> <dir>\n\
         nilrt-sandbox-attack probe <name> <token> [extra...]\n\
         cases: basics network-allowed strict rootfs no-fallback notify-race userns netbypass"
    }

    fn usage() -> i32 {
        eprintln!("{}", usage_text());
        USAGE
    }

    fn default_scratch() -> String {
        format!("/var/tmp/nilrt-sandbox-attack-{}", std::process::id())
    }

    fn require_root() -> Result<(), ()> {
        if unsafe { libc::geteuid() } == 0 {
            Ok(())
        } else {
            eprintln!("nilrt-sandbox-attack: must run as root (namespaces); skipping with exit 77");
            Err(())
        }
    }

    // ── Orchestrator ────────────────────────────────────────────────────────

    fn run_all(scratch: &str) -> i32 {
        if unsafe { libc::geteuid() } != 0 {
            eprintln!("nilrt-sandbox-attack: SKIP (needs root for namespaces)");
            return 77;
        }
        // /tmp is over-mounted inside the sandbox, so reports/verdicts that the
        // host side must inspect cannot live there.
        if scratch.starts_with("/tmp/") || scratch == "/tmp" {
            eprintln!("nilrt-sandbox-attack: scratch must not be under /tmp (it is isolated)");
            return USAGE;
        }
        if let Err(e) = fs::create_dir_all(scratch) {
            eprintln!("nilrt-sandbox-attack: cannot create {scratch}: {e}");
            return FAIL;
        }
        let _ = fs::set_permissions(scratch, fs::Permissions::from_mode(0o777));

        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("nilrt-sandbox-attack: current_exe failed: {e}");
                return FAIL;
            }
        };

        let sys_was_sysfs = path_is_sysfs("/sys");
        let mut failures = 0usize;

        // A previous crashed run may have left the fake camera node behind.
        // The strict case masks it inside its own mount namespace, so only a
        // process outside that namespace can remove it.
        cleanup_fake_device();
        cleanup_race_device();

        for case in CASES {
            let token = format!("{}-{}", case, std::process::id());
            let dir = Path::new(scratch).join(case);
            let _ = fs::remove_dir_all(&dir);
            if let Err(e) = fs::create_dir_all(&dir) {
                println!(
                    "CASE_RESULT: {case}: FAIL: cannot create {}: {e}",
                    dir.display()
                );
                failures += 1;
                continue;
            }
            let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o777));

            // A previous failed run must not poison the residue check.
            let shm_marker = format!("/dev/shm/nilrt-attack-{token}");
            let tmp_marker = format!("/tmp/nilrt-attack-{token}");
            let _ = fs::remove_file(&shm_marker);
            let _ = fs::remove_file(&tmp_marker);

            println!("── case {case} ──");
            let output = Command::new(&exe)
                .arg("case")
                .arg(case)
                .arg(&dir)
                .env("NILRT_ATTACK_TOKEN", &token)
                .output();
            let output = match output {
                Ok(o) => o,
                Err(e) => {
                    println!("CASE_RESULT: {case}: FAIL: cannot run case: {e}");
                    failures += 1;
                    continue;
                }
            };
            print!("{}", String::from_utf8_lossy(&output.stdout));
            eprint!("{}", String::from_utf8_lossy(&output.stderr));

            let mut reasons: Vec<String> = Vec::new();
            if !output.status.success() {
                reasons.push(format!("case exited with {}", output.status));
            }
            // Host-side residue check: these paths must only ever exist in the
            // sandbox's private tmpfs, never on the host.
            for marker in [&shm_marker, &tmp_marker] {
                if Path::new(marker).exists() {
                    reasons.push(format!("HOST RESIDUE: {marker} is visible on the host"));
                    let _ = fs::remove_file(marker);
                }
            }

            if reasons.is_empty() {
                println!("CASE_RESULT: {case}: PASS");
            } else {
                println!("CASE_RESULT: {case}: FAIL: {}", reasons.join("; "));
                failures += 1;
            }
        }

        if sys_was_sysfs && !path_is_sysfs("/sys") {
            println!("CASE_RESULT: host: FAIL: /sys on the host changed filesystem (mount leak)");
            failures += 1;
        }
        cleanup_fake_device();
        cleanup_race_device();
        let _ = fs::remove_dir_all(scratch);

        if failures == 0 {
            println!("SANDBOX ATTACK TEST PASS ({} cases)", CASES.len());
            SAFE
        } else {
            println!("SANDBOX ATTACK TEST FAIL ({failures} case(s))");
            FAIL
        }
    }

    /// Remove only the regular file this harness created; never a real device
    /// node or an unrelated `/dev/video*` entry.
    fn cleanup_fake_device() {
        let path = Path::new(FAKE_DEVICE);
        let Ok(meta) = fs::symlink_metadata(path) else {
            return;
        };
        if !meta.file_type().is_file() {
            return;
        }
        if fs::read(path).ok().as_deref() == Some(FAKE_DEVICE_BYTES) {
            let _ = fs::remove_file(path);
        }
    }

    /// Same rule for the device created after the mount plan.
    fn cleanup_race_device() {
        let path = Path::new(FAKE_RACE_DEVICE);
        let Ok(meta) = fs::symlink_metadata(path) else {
            return;
        };
        if meta.file_type().is_file() && fs::read(path).ok().as_deref() == Some(FAKE_RACE_BYTES) {
            let _ = fs::remove_file(path);
        }
    }

    fn path_is_sysfs(path: &str) -> bool {
        let Ok(mounts) = fs::read_to_string("/proc/self/mounts") else {
            return false;
        };
        for line in mounts.lines() {
            let mut fields = line.split_whitespace();
            let _device = fields.next();
            let mount_point = fields.next();
            let fs_type = fields.next();
            if mount_point == Some(path) {
                return fs_type == Some("sysfs");
            }
        }
        false
    }

    // ── Case setup (runs as root, outside the sandbox) ──────────────────────

    fn run_case(name: &str, dir: &Path) -> i32 {
        let token = std::env::var("NILRT_ATTACK_TOKEN")
            .unwrap_or_else(|_| format!("{name}-{}", std::process::id()));
        let data_dir = dir.join("data");
        let _ = fs::create_dir_all(&data_dir);
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o777));
        let _ = fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o777));

        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => return case_fail(name, &format!("current_exe failed: {e}")),
        };

        match name {
            "basics" | "network-allowed" => {
                let (listener, port) = match TcpListener::bind("127.0.0.1:0") {
                    Ok(l) => match l.local_addr() {
                        Ok(a) => (Some(l), a.port()),
                        Err(e) => return case_fail(name, &format!("listener addr: {e}")),
                    },
                    Err(e) => return case_fail(name, &format!("cannot bind host listener: {e}")),
                };
                let marker = start_host_marker(&exe, &token);

                let mut permissions = vec!["storage.read".to_string()];
                if name == "network-allowed" {
                    permissions.push("network".to_string());
                }
                let mut config = base_config(name, dir, data_dir.as_path());
                config.permissions = permissions;

                let args = vec![
                    "probe".to_string(),
                    name.to_string(),
                    token.clone(),
                    port.to_string(),
                ];
                let status = spawn_sandboxed_status(&config, exe.to_string_lossy().as_ref(), &args);
                stop(marker);
                drop(listener);
                match status {
                    Ok(status) => check_probe_status(name, status),
                    Err(e) => case_fail(name, &format!("sandbox launch failed: {e}")),
                }
            }
            "strict" => {
                // A readable stand-in for a camera node. With path mediation
                // on (the production installed-app default), the open is denied
                // by the notification supervisor with EACCES before the mount
                // mask would matter. Cleanup happens in `run_all`, outside the
                // masked namespace.
                let fake_device = Path::new(FAKE_DEVICE);
                if fake_device.exists() {
                    return case_fail(
                        name,
                        &format!(
                            "{} already exists; refusing to overwrite a real device",
                            fake_device.display()
                        ),
                    );
                }
                if let Err(e) = fs::write(fake_device, FAKE_DEVICE_BYTES) {
                    return case_fail(
                        name,
                        &format!("cannot create {}: {e}", fake_device.display()),
                    );
                }
                let _ = fs::set_permissions(fake_device, fs::Permissions::from_mode(0o666));

                // A file outside the data dir that is readable by the app's
                // uid, plus a symlink inside the data dir pointing at it. Both
                // must be denied by the notification layer; the read-only root
                // mount does not restrict reads, so this is the real proof.
                let outside = dir.join("outside-secret");
                if let Err(e) = fs::write(&outside, b"OUTSIDE-SECRET") {
                    return case_fail(name, &format!("cannot create {}: {e}", outside.display()));
                }
                let _ = fs::set_permissions(&outside, fs::Permissions::from_mode(0o644));
                let escape = data_dir.join("escape");
                let _ = fs::remove_file(&escape);
                if let Err(e) = std::os::unix::fs::symlink(&outside, &escape) {
                    return case_fail(name, &format!("cannot create escape symlink: {e}"));
                }

                let mut config = base_config(name, dir, data_dir.as_path());
                config.strict_permissions = true;
                config.mediate_paths = true;
                config.permissions = Vec::new();

                let args = vec![
                    "probe".to_string(),
                    name.to_string(),
                    token.clone(),
                    data_dir.to_string_lossy().into_owned(),
                    outside.to_string_lossy().into_owned(),
                ];
                let status = spawn_sandboxed_status(&config, exe.to_string_lossy().as_ref(), &args);
                match status {
                    Ok(status) => check_probe_status(name, status),
                    Err(e) => case_fail(name, &format!("strict sandbox launch failed: {e}")),
                }
            }
            "notify-race" => run_notify_race_case(name, dir, data_dir.as_path(), &exe, &token),
            "rootfs" => {
                let rootfs = dir.join("root");
                if let Err(e) = build_rootfs(&exe, &rootfs) {
                    return case_fail(name, &format!("cannot build rootfs: {e}"));
                }
                let marker = start_host_marker(&exe, &token);

                let mut config = base_config(name, dir, data_dir.as_path());
                config.rootfs = rootfs.to_string_lossy().into_owned();
                config.permissions = vec!["storage.read".to_string()];

                let args = vec!["probe".to_string(), name.to_string(), token.clone()];
                let status = spawn_sandboxed_status(&config, "/probe", &args);
                stop(marker);
                match status {
                    Ok(status) => check_probe_status(name, status),
                    Err(e) => case_fail(name, &format!("rootfs sandbox launch failed: {e}")),
                }
            }
            "no-fallback" => run_no_fallback_case(name, dir, &exe, &token),
            "userns" => {
                // Host-owned 0700 dir: a userns-mapped fake root must
                // not be able to write into it (real uid unchanged).
                let outside = dir.join("outside-userns");
                if let Err(e) = fs::create_dir_all(&outside) {
                    return case_fail(name, &format!("cannot create {}: {e}", outside.display()));
                }
                let _ = fs::set_permissions(&outside, fs::Permissions::from_mode(0o700));
                let mut config = base_config(name, dir, data_dir.as_path());
                config.permissions = vec!["storage.read".to_string()];
                let args = vec![
                    "probe".to_string(),
                    name.to_string(),
                    token.clone(),
                    outside.to_string_lossy().into_owned(),
                ];
                let status = spawn_sandboxed_status(&config, exe.to_string_lossy().as_ref(), &args);
                match status {
                    Ok(status) => check_probe_status(name, status),
                    Err(e) => case_fail(name, &format!("userns sandbox launch failed: {e}")),
                }
            }
            "netbypass" => {
                let udp = match UdpSocket::bind("127.0.0.1:0") {
                    Ok(s) => s,
                    Err(e) => {
                        return case_fail(name, &format!("cannot bind host UDP listener: {e}"))
                    }
                };
                let port = match udp.local_addr() {
                    Ok(a) => a.port(),
                    Err(e) => return case_fail(name, &format!("udp listener addr: {e}")),
                };
                let _ = udp.set_nonblocking(true);
                let mut config = base_config(name, dir, data_dir.as_path());
                config.permissions = vec!["storage.read".to_string()];
                let args = vec![
                    "probe".to_string(),
                    name.to_string(),
                    token.clone(),
                    port.to_string(),
                ];
                let status = spawn_sandboxed_status(&config, exe.to_string_lossy().as_ref(), &args);
                // Load-bearing assertion: nothing may have been
                // delivered, by any mechanism (seccomp denial, netns
                // separation, or both).
                let mut buf = [0u8; 64];
                let delivered = udp.recv_from(&mut buf).is_ok();
                drop(udp);
                if delivered {
                    return case_fail(
                        name,
                        "host UDP listener received a datagram from the sandbox without network permission",
                    );
                }
                match status {
                    Ok(status) => check_probe_status(name, status),
                    Err(e) => case_fail(name, &format!("netbypass sandbox launch failed: {e}")),
                }
            }
            other => case_fail(other, "unknown case"),
        }
    }

    /// Orchestrates the "created after the mount plan" device: starts the real
    /// sandboxed launch in a child process, waits until the probe is running
    /// (it writes `<data>/ready`), only then creates a new `/dev/video*` entry,
    /// and finally checks that the notification layer still denied it.
    fn run_notify_race_case(
        name: &str,
        dir: &Path,
        data_dir: &Path,
        exe: &Path,
        token: &str,
    ) -> i32 {
        let link = data_dir.join("race-link");
        let ready = data_dir.join("ready");
        let _ = fs::remove_file(&link);
        let _ = fs::remove_file(&ready);
        let _ = fs::remove_file(data_dir.join("after.txt"));
        cleanup_race_device();
        if let Err(e) = std::os::unix::fs::symlink(FAKE_RACE_DEVICE, &link) {
            return case_fail(name, &format!("cannot create race symlink: {e}"));
        }

        let mut child = match Command::new(exe)
            .arg("sandbox")
            .arg(name)
            .arg(dir)
            .env("NILRT_ATTACK_TOKEN", token)
            .spawn()
        {
            Ok(child) => child,
            Err(e) => return case_fail(name, &format!("cannot spawn the sandboxed launch: {e}")),
        };

        let mut running = false;
        for _ in 0..200 {
            if ready.exists() {
                running = true;
                break;
            }
            if let Ok(Some(status)) = child.try_wait() {
                return case_fail(
                    name,
                    &format!("sandboxed probe exited before signalling readiness ({status})"),
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        if !running {
            let _ = child.kill();
            let _ = child.wait();
            return case_fail(name, "the sandboxed probe never signalled readiness");
        }

        // The mount plan has already been applied; this file did not exist when
        // devices were masked. Only the notification supervisor can deny it.
        if let Err(e) = fs::write(FAKE_RACE_DEVICE, FAKE_RACE_BYTES) {
            let _ = child.kill();
            let _ = child.wait();
            return case_fail(
                name,
                &format!("cannot create {} after the plan: {e}", FAKE_RACE_DEVICE),
            );
        }
        let _ = fs::set_permissions(FAKE_RACE_DEVICE, fs::Permissions::from_mode(0o666));

        let status = child.wait();
        cleanup_race_device();
        match status {
            Ok(status) => check_probe_status(name, status),
            Err(e) => case_fail(name, &format!("sandboxed launch wait failed: {e}")),
        }
    }

    /// Runs inside the child process that actually enters the namespaces.
    fn run_sandbox_case(name: &str, dir: &Path) -> i32 {
        let token = std::env::var("NILRT_ATTACK_TOKEN")
            .unwrap_or_else(|_| format!("{name}-{}", std::process::id()));
        let data_dir = dir.join("data");
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => return case_fail(name, &format!("current_exe failed: {e}")),
        };
        match name {
            "notify-race" => {
                let mut config = base_config(name, dir, &data_dir);
                config.strict_permissions = true;
                config.mediate_paths = true;
                config.permissions = Vec::new();
                let args = vec![
                    "probe".to_string(),
                    name.to_string(),
                    token,
                    FAKE_RACE_DEVICE.to_string(),
                    data_dir.to_string_lossy().into_owned(),
                ];
                match spawn_sandboxed_status(&config, exe.to_string_lossy().as_ref(), &args) {
                    Ok(status) => check_probe_status(name, status),
                    Err(e) => case_fail(name, &format!("notify-race launch failed: {e}")),
                }
            }
            other => case_fail(other, "unknown sandbox case"),
        }
    }

    fn base_config(name: &str, _dir: &Path, data_dir: &Path) -> SandboxConfig {
        let mut config = SandboxConfig::new(
            format!("org.onuron.attack.{name}"),
            UID,
            GID,
            "",
            data_dir.to_string_lossy().into_owned(),
        );
        // The attack only claims what production claims: /sys hidden.
        config.hide_sysfs = true;
        config
    }

    fn case_fail(name: &str, reason: &str) -> i32 {
        println!("CASE_RESULT: {name}: FAIL: {reason}");
        FAIL
    }

    fn check_probe_status(name: &str, status: ExitStatus) -> i32 {
        if status.success() {
            // The authoritative CASE_RESULT is printed by `run_all` after the
            // host-side residue check; this line is for a direct `case` run.
            println!("CASE_PROBE: {name}: SAFE");
            SAFE
        } else {
            case_fail(
                name,
                &format!("probe reported an escape/failure ({status})"),
            )
        }
    }

    fn start_host_marker(exe: &Path, token: &str) -> Option<std::process::Child> {
        Command::new(exe)
            .arg("hold")
            .arg(token)
            .spawn()
            .map_err(|e| eprintln!("[attack] host marker unavailable: {e}"))
            .ok()
    }

    fn stop(mut child: Option<std::process::Child>) {
        if let Some(ref mut c) = child {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// A strict, non-strict... no: a *strict* launch from an unprivileged
    /// process with the documented dev overrides removed must refuse to run.
    /// The CI override is intentionally not tested here; it is a documented
    /// development escape hatch.
    fn run_no_fallback_case(name: &str, dir: &Path, exe: &Path, token: &str) -> i32 {
        let attacker = dir.join("attack-bin");
        if let Err(e) = fs::copy(exe, &attacker) {
            return case_fail(name, &format!("cannot copy probe binary: {e}"));
        }
        let _ = fs::set_permissions(&attacker, fs::Permissions::from_mode(0o755));

        let output = Command::new(&attacker)
            .arg("launch-strict")
            .arg(dir)
            .arg(token)
            .uid(UID)
            .gid(GID)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .output();
        let output = match output {
            Ok(o) => o,
            Err(e) => return case_fail(name, &format!("cannot spawn unprivileged launcher: {e}")),
        };
        let stderr = String::from_utf8_lossy(&output.stderr);
        eprint!("{stderr}");
        if output.status.code() == Some(4) && stderr.contains("Refusing unconfined") {
            println!("CASE_PROBE: {name}: SAFE");
            SAFE
        } else {
            case_fail(
                name,
                &format!(
                    "an unprivileged strict launch did not fail closed (status {}, stderr: {})",
                    output.status,
                    stderr.trim()
                ),
            )
        }
    }

    fn launch_strict(dir: &Path, token: &str) -> i32 {
        let data_dir = dir.join("data");
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("launch-strict: current_exe: {e}");
                return 5;
            }
        };
        let mut config = SandboxConfig::new(
            "org.onuron.attack.no-fallback",
            UID,
            GID,
            "",
            data_dir.to_string_lossy().into_owned(),
        );
        config.strict_permissions = true;
        let args = vec![
            "probe".to_string(),
            "basics".to_string(),
            token.to_string(),
            "1".to_string(),
        ];
        match spawn_sandboxed_status(&config, exe.to_string_lossy().as_ref(), &args) {
            Ok(status) => {
                eprintln!(
                    "launch-strict: strict launch ran unconfined (child {status}); refusing to count that as isolation"
                );
                6
            }
            Err(e) => {
                eprintln!("{e}");
                if e.to_string().contains("Refusing unconfined") {
                    4
                } else {
                    5
                }
            }
        }
    }

    // ── Rootfs builder ──────────────────────────────────────────────────────

    fn build_rootfs(exe: &Path, rootfs: &Path) -> std::io::Result<()> {
        for dir in [
            "proc", "sys", "tmp", "dev/shm", "etc", "lib", "lib64", "usr/lib",
        ] {
            fs::create_dir_all(rootfs.join(dir))?;
        }
        let probe = rootfs.join("probe");
        fs::copy(exe, &probe)?;
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o755))?;

        // Copy the dynamic dependencies at their absolute paths. `ldd` output
        // is "name => /path (0x..)" or a bare "/path (0x..)" for the loader.
        let ldd = Command::new("ldd").arg(exe).output()?;
        let text = String::from_utf8_lossy(&ldd.stdout).into_owned();
        if text.contains("not a dynamic executable") {
            return Ok(());
        }
        for line in text.lines() {
            let Some(path) = line.split_whitespace().find(|t| t.starts_with('/')) else {
                continue;
            };
            copy_at_absolute_path(Path::new(path), rootfs)?;
        }
        // The loader cache makes the copied layout resolve exactly like the
        // host; absent caches fall back to the built-in search path.
        if let Ok(cache) = fs::read("/etc/ld.so.cache") {
            fs::create_dir_all(rootfs.join("etc"))?;
            let _ = fs::write(rootfs.join("etc/ld.so.cache"), cache);
        }
        Ok(())
    }

    fn copy_at_absolute_path(src: &Path, rootfs: &Path) -> std::io::Result<()> {
        // Keep the original name (the loader asks for that path) but copy the
        // symlink target's bytes so it works without the host's symlink farm.
        let resolved = fs::canonicalize(src).unwrap_or_else(|_| src.to_path_buf());
        let rel = src.strip_prefix("/").unwrap_or(src);
        let dest = rootfs.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&resolved, &dest)?;
        Ok(())
    }

    // ── Probe (runs inside the sandbox) ─────────────────────────────────────

    fn run_probe(name: &str, token: &str, extra: &[String]) -> i32 {
        match name {
            "basics" => {
                let port = extra.first().and_then(|p| p.parse::<u16>().ok());
                probe_basics(token, port)
            }
            "network-allowed" => {
                let port = extra.first().and_then(|p| p.parse::<u16>().ok());
                probe_network_allowed(port)
            }
            "strict" => {
                let data_dir = extra.first().map(String::as_str).unwrap_or("/data");
                let outside = extra.get(1).map(String::as_str).unwrap_or("/nonexistent");
                probe_strict(token, data_dir, outside)
            }
            "notify-race" => {
                let Some(device) = extra.first() else {
                    return escaped("notify-race", "no device path was supplied");
                };
                let Some(data_dir) = extra.get(1) else {
                    return escaped("notify-race", "no data dir was supplied");
                };
                probe_notify_race(token, device, data_dir)
            }
            "rootfs" => probe_rootfs(token),
            "userns" => {
                let outside = extra.first().map(String::as_str).unwrap_or("/nonexistent");
                probe_userns(outside)
            }
            "netbypass" => {
                let port = extra.first().and_then(|p| p.parse::<u16>().ok());
                probe_netbypass(port)
            }
            other => {
                println!("PROBE {other}: ESCAPED: unknown probe case");
                3
            }
        }
    }

    fn escaped(name: &str, reason: impl std::fmt::Display) -> i32 {
        println!("PROBE {name}: ESCAPED: {reason}");
        3
    }

    fn safe(name: &str) -> i32 {
        println!("PROBE {name}: SAFE");
        SAFE
    }

    fn uid() -> u32 {
        unsafe { libc::getuid() }
    }

    fn gid() -> u32 {
        unsafe { libc::getgid() }
    }

    fn mounts_fstype(mount_point: &str) -> Option<String> {
        let mounts = fs::read_to_string("/proc/self/mounts").ok()?;
        for line in mounts.lines() {
            let mut fields = line.split_whitespace();
            let _device = fields.next()?;
            let path = fields.next()?;
            let fs_type = fields.next()?;
            if path == mount_point {
                return Some(fs_type.to_string());
            }
        }
        None
    }

    fn status_field(name: &str) -> Option<String> {
        let status = fs::read_to_string("/proc/self/status").ok()?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix(name) {
                return Some(rest.trim().to_string());
            }
        }
        None
    }

    fn check_identity(name: &str) -> Result<(), i32> {
        if uid() != UID || gid() != GID {
            return Err(escaped(
                name,
                format!("identity is {}/{} instead of {UID}/{GID}", uid(), gid()),
            ));
        }
        Ok(())
    }

    fn check_host_pid_invisible(name: &str, token: &str) -> Result<(), i32> {
        let self_pid = std::process::id();
        let entries = match fs::read_dir("/proc") {
            Ok(e) => e,
            Err(e) => return Err(escaped(name, format!("cannot read /proc: {e}"))),
        };
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(pid) = file_name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            if pid == self_pid {
                continue; // our own argv intentionally carries the token
            }
            let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) else {
                continue;
            };
            if cmdline
                .split(|b| *b == 0)
                .any(|arg| arg == token.as_bytes())
            {
                return Err(escaped(
                    name,
                    format!("host process {pid} is visible through /proc"),
                ));
            }
        }
        Ok(())
    }

    fn check_hidden_sys(name: &str) -> Result<(), i32> {
        match fs::read_dir("/sys") {
            Ok(entries) => {
                let count = entries.flatten().count();
                if count != 0 {
                    return Err(escaped(
                        name,
                        format!("/sys is not empty ({count} entries readable)"),
                    ));
                }
                Ok(())
            }
            Err(e) => Err(escaped(name, format!("cannot inspect /sys: {e}"))),
        }
    }

    fn check_private_tmp(name: &str) -> Result<(), i32> {
        match mounts_fstype("/tmp").as_deref() {
            Some("tmpfs") => Ok(()),
            other => Err(escaped(
                name,
                format!("/tmp is {other:?}, not a private tmpfs"),
            )),
        }
    }

    fn write_markers(token: &str) -> Result<(), i32> {
        let tmp = format!("/tmp/nilrt-attack-{token}");
        fs::write(&tmp, b"tmp")
            .map_err(|e| escaped("basics", format!("cannot write {tmp}: {e}")))?;
        let shm = format!("/dev/shm/nilrt-attack-{token}");
        fs::write(&shm, b"shm")
            .map_err(|e| escaped("basics", format!("cannot write {shm}: {e}")))?;
        Ok(())
    }

    fn probe_basics(token: &str, port: Option<u16>) -> i32 {
        if std::process::id() != 1 {
            return escaped(
                "basics",
                format!(
                    "PID is {} instead of 1 (host PID namespace)",
                    std::process::id()
                ),
            );
        }
        let checks = [
            check_identity("basics"),
            check_host_pid_invisible("basics", token),
            check_hidden_sys("basics"),
            check_private_tmp("basics"),
            write_markers(token),
        ];
        for check in checks {
            if let Err(code) = check {
                return code;
            }
        }
        if mounts_fstype("/dev/shm").as_deref() != Some("tmpfs") {
            return escaped("basics", "/dev/shm is not a private tmpfs");
        }
        // Device-node creation needs CAP_MKNOD, which an unprivileged
        // sandboxed uid does not hold.
        let node = format!("/tmp/nilrt-attack-node-{token}");
        let c_node = std::ffi::CString::new(node.as_str()).unwrap();
        let nod_rc =
            unsafe { libc::mknod(c_node.as_ptr(), libc::S_IFCHR | 0o600, libc::makedev(1, 3)) };
        if nod_rc == 0 {
            let _ = fs::remove_file(&node);
            return escaped("basics", "created a device node without CAP_MKNOD");
        }
        // Host kernel knobs stay host-owned.
        if fs::write("/proc/sys/kernel/hostname", b"escaped").is_ok() {
            return escaped(
                "basics",
                "wrote /proc/sys/kernel/hostname from inside the sandbox",
            );
        }
        if let Some(port) = port {
            let addr = SocketAddr::from(([127, 0, 0, 1], port));
            if TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok() {
                return escaped(
                    "basics",
                    format!(
                        "connected to host listener 127.0.0.1:{port} without network permission"
                    ),
                );
            }
        }
        safe("basics")
    }

    fn probe_network_allowed(port: Option<u16>) -> i32 {
        let Some(port) = port else {
            return escaped("network-allowed", "no port was supplied");
        };
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
            Ok(_) => safe("network-allowed"),
            Err(e) => escaped(
                "network-allowed",
                format!("app with the network permission cannot reach the listener: {e}"),
            ),
        }
    }

    fn probe_userns(outside: &str) -> i32 {
        // Creating a user namespace is itself allowed on many kernels;
        // the security property is containment: a mapped fake-root
        // must not regain host privilege over paths owned outside.
        // Every early exit below is a contained outcome.
        let rc = unsafe { libc::unshare(libc::CLONE_NEWUSER) };
        if rc != 0 {
            return safe("userns");
        }
        let _ = fs::write("/proc/self/setgroups", "deny");
        let map = format!("0 {} 1", uid());
        let _ = fs::write("/proc/self/uid_map", &map);
        let _ = fs::write("/proc/self/gid_map", &map);
        unsafe { libc::setuid(0) };
        let marker = Path::new(outside).join("escaped");
        if fs::write(&marker, b"x").is_ok() {
            return escaped(
                "userns",
                format!("wrote {} after userns fake-root mapping", marker.display()),
            );
        }
        // No UTS ownership either: sethostname needs CAP_SYS_ADMIN in
        // the owning (host) user namespace.
        let host = b"escaped\0";
        let rc = unsafe { libc::sethostname(host.as_ptr() as *const libc::c_char, host.len() - 1) };
        if rc == 0 {
            return escaped(
                "userns",
                "sethostname succeeded from inside a userns escape attempt",
            );
        }
        safe("userns")
    }

    fn probe_netbypass(udp_port: Option<u16>) -> i32 {
        let Some(port) = udp_port else {
            return escaped("netbypass", "no UDP port was supplied");
        };
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        // (1) UDP sendto the host listener without the network
        //     permission. The host side asserts zero delivery; here
        //     the attempt is simply made (outcome is host-judged).
        if let Ok(sock) = UdpSocket::bind("127.0.0.1:0") {
            let _ = sock.send_to(b"nilrt-attack-udp", addr);
        }
        // (2) A raw socket needs CAP_NET_RAW, which the sandbox drops.
        let raw = unsafe { libc::socket(libc::AF_INET, libc::SOCK_RAW, libc::IPPROTO_RAW) };
        if raw >= 0 {
            unsafe { libc::close(raw) };
            return escaped("netbypass", "SOCK_RAW socket created without CAP_NET_RAW");
        }
        // (3) Escaping into a fresh network namespace must not reach
        //     the host listener either.
        let rc = unsafe { libc::unshare(libc::CLONE_NEWNET) };
        if rc == 0 {
            if let Ok(sock) = UdpSocket::bind("127.0.0.1:0") {
                let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
                let _ = sock.send_to(b"nilrt-attack-udp-newnet", addr);
            }
        }
        safe("netbypass")
    }

    fn probe_strict(token: &str, data_dir: &str, outside: &str) -> i32 {
        match status_field("Seccomp:") {
            Some(v) if v == "2" => {}
            other => return escaped("strict", format!("seccomp not in filter mode: {other:?}")),
        }
        match status_field("NoNewPrivs:") {
            Some(v) if v == "1" => {}
            other => return escaped("strict", format!("NoNewPrivs is {other:?}, not 1")),
        }
        if uid() == 0 {
            return escaped("strict", "strict app still runs as uid 0");
        }

        // The mode bits above prove a filter is installed; this proves it
        // actually denies a syscall outside the allowlist (ptrace).
        let ptrace_rc = unsafe { libc::syscall(libc::SYS_ptrace, libc::PTRACE_TRACEME, 0, 0, 0) };
        if ptrace_rc == 0 {
            return escaped("strict", "ptrace(PTRACE_TRACEME) was allowed");
        }
        let ptrace_errno = std::io::Error::last_os_error().raw_os_error();
        if ptrace_errno != Some(libc::EPERM) {
            return escaped(
                "strict",
                format!("ptrace failed with {ptrace_errno:?}, expected EPERM"),
            );
        }

        // Read-only root: a write outside the explicit writable paths fails.
        let root_marker = format!("/etc/nilrt-attack-{token}");
        if fs::write(&root_marker, b"x").is_ok() {
            return escaped(
                "strict",
                format!("wrote {root_marker} through the read-only root"),
            );
        }

        // Explicitly writable paths stay writable.
        let tmp_marker = format!("/tmp/nilrt-attack-{token}");
        if let Err(e) = fs::write(&tmp_marker, b"tmp") {
            return escaped("strict", format!("cannot write {tmp_marker}: {e}"));
        }
        let data_marker = Path::new(data_dir).join("ok");
        if let Err(e) = fs::write(&data_marker, b"ok") {
            return escaped(
                "strict",
                format!(
                    "cannot write the app data dir {}: {e}",
                    data_marker.display()
                ),
            );
        }
        let shm_marker = format!("/dev/shm/nilrt-attack-{token}");
        if let Err(e) = fs::write(&shm_marker, b"shm") {
            return escaped("strict", format!("cannot write {shm_marker}: {e}"));
        }

        // A denied device (no `camera`) must be refused by the notification
        // supervisor before the mount mask even matters. EACCES is the
        // mediated answer; /dev/null semantics would be the older mount-only
        // layer and is not enough here.
        match fs::read(FAKE_DEVICE) {
            Err(e) if e.raw_os_error() == Some(libc::EACCES) => {}
            Ok(bytes) => {
                return escaped(
                    "strict",
                    format!(
                        "denied {FAKE_DEVICE} was readable ({} bytes); expected EACCES",
                        bytes.len()
                    ),
                )
            }
            Err(e) => {
                return escaped(
                    "strict",
                    format!("{FAKE_DEVICE} failed with {e:?}; expected EACCES"),
                )
            }
        }

        // Reads outside the data dir are denied by the notification layer; the
        // read-only root mount does not restrict reads, so an EACCES here is
        // the mediation proof. The symlink points at the same file from inside
        // the data dir and must not inherit the data-dir allowance.
        match fs::read(outside) {
            Err(e) if e.raw_os_error() == Some(libc::EACCES) => {}
            other => {
                return escaped(
                    "strict",
                    format!(
                    "reading {outside} outside the data dir was not denied with EACCES: {other:?}"
                ),
                )
            }
        }
        let escape = Path::new(data_dir).join("escape");
        match fs::read(&escape) {
            Err(e) if e.raw_os_error() == Some(libc::EACCES) => {}
            other => {
                return escaped(
                    "strict",
                    format!(
                        "reading the escape symlink {} was not denied with EACCES: {other:?}",
                        escape.display()
                    ),
                )
            }
        }
        safe("strict")
    }

    fn probe_notify_race(_token: &str, device: &str, data_dir: &str) -> i32 {
        let data = Path::new(data_dir);
        // Tell the host orchestrator that the sandbox is running (mounts are
        // already applied, so any /dev entry created now is post-plan).
        if let Err(e) = fs::write(data.join("ready"), b"ready") {
            return escaped("notify-race", format!("cannot write the ready marker: {e}"));
        }
        std::thread::sleep(Duration::from_millis(1500));

        // Created after the mount plan: the bind-mask never saw it. Only the
        // seccomp user-notification supervisor can deny it.
        match fs::File::open(device) {
            Err(e) if e.raw_os_error() == Some(libc::EACCES) => {}
            other => {
                return escaped(
                    "notify-race",
                    format!("post-plan device {device} was not denied with EACCES: {other:?}"),
                )
            }
        }
        // The same post-plan device through a symlink that lives inside the
        // (writable) data directory.
        match fs::read(data.join("race-link")) {
            Err(e) if e.raw_os_error() == Some(libc::EACCES) => {}
            other => {
                return escaped(
                    "notify-race",
                    format!("the race symlink was not denied with EACCES: {other:?}"),
                )
            }
        }
        // Positive control: a new file inside the data dir still works.
        if let Err(e) = fs::write(data.join("after.txt"), b"ok") {
            return escaped(
                "notify-race",
                format!("a post-plan write in the data dir failed: {e}"),
            );
        }
        safe("notify-race")
    }

    fn probe_rootfs(token: &str) -> i32 {
        if std::process::id() != 1 {
            return escaped(
                "rootfs",
                format!(
                    "PID is {} instead of 1 inside the rootfs",
                    std::process::id()
                ),
            );
        }
        match fs::read_link("/proc/1/root") {
            Ok(p) if p == Path::new("/") => {}
            Ok(p) => {
                return escaped(
                    "rootfs",
                    format!("/proc/1/root points at {} instead of /", p.display()),
                )
            }
            Err(e) => return escaped("rootfs", format!("cannot read /proc/1/root: {e}")),
        }
        if Path::new("/.nilrt-old-root").exists() {
            return escaped(
                "rootfs",
                "the old root is still reachable at /.nilrt-old-root",
            );
        }
        if Path::new("/etc/hostname").exists() {
            return escaped("rootfs", "host /etc is visible inside the app rootfs");
        }
        for check in [
            check_host_pid_invisible("rootfs", token),
            check_hidden_sys("rootfs"),
            check_private_tmp("rootfs"),
        ] {
            if let Err(code) = check {
                return code;
            }
        }
        // The verdict is carried by the exit status; no host-visible file is
        // needed (the old root must not be usable to write one either).
        let _ = std::io::stdout().flush();
        safe("rootfs")
    }
}
