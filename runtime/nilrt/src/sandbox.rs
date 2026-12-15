// runtime/nilrt/src/sandbox.rs — Real Linux namespace + pivot_root isolation
//
// On Linux: unshare(CLONE_NEWPID | CLONE_NEWNS | CLONE_NEWIPC | CLONE_NEWUTS)
//           + PR_SET_NO_NEW_PRIVS + pivot_root/chroot into app rootfs +
//           a fresh private /proc, an app-private tmpfs /tmp, and a hidden
//           /sys; optional permission restrictions; then exec.
// On non-Linux: graceful passthrough (dev-host builds still compile and run).
//
// Threat model / accepted risks (see also the C2 review in docs):
//  * Same-UID ptrace: without a user namespace or a LSM policy, an app running
//    as the same uid as another process can `ptrace` it. We rely on per-app
//    UIDs (set by the launcher) and optionally SELinux to make this
//    impossible; the namespace layer alone does not prevent it.
//  * Device nodes: `/dev` is shared with the host. Permission-bearing device
//    nodes are masked by binding `/dev/null` over them (see permissions.rs);
//    a real devices cgroup is the follow-up. A failed mask aborts a strict
//    launch rather than silently leaving the device open.
//  * This is defence in depth, not a claim of escape-proofing. Kernel bugs in
//    namespaces/mounts remain exploitable.
//
// Adversarial verification: `src/bin/nilrt-sandbox-attack.rs` + the
// `build/sandbox-attack-test.py` harness attack these properties from inside a
// real sandbox (fresh /proc, hidden /sys, private /tmp and /dev/shm, detached
// old root, uid drop, seccomp, device masks, network namespace). It exits 77
// when it is not run as root with namespace support, so it is a CI gate, not a
// claim.

use serde::{Deserialize, Serialize};
use std::process::Command;

#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// Mount behaviour flags for a planned mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountFlags {
    pub read_only: bool,
    pub no_suid: bool,
    pub no_dev: bool,
    pub no_exec: bool,
    /// Perform a bind mount (`source` is an existing path) instead of mounting
    /// a filesystem of type `fstype`.
    pub bind: bool,
}

/// A planned mount. Kept OS-independent so `plan_sandbox_mounts` is unit
/// testable on the Windows dev host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxMount {
    pub target: String,
    pub source: String,
    pub fstype: Option<String>,
    pub flags: MountFlags,
    /// `true`: failure to mount aborts the launch (security-critical).
    /// `false`: best-effort (e.g. `/tmp`), logged and skipped on failure.
    pub fatal: bool,
}

fn secure_fs(read_only: bool, no_exec: bool) -> MountFlags {
    MountFlags {
        read_only,
        no_suid: true,
        no_dev: true,
        no_exec,
        bind: false,
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SandboxConfig {
    pub app_id: String,
    pub uid: u32,
    pub gid: u32,
    /// Absolute path to the app's root filesystem overlay (or "" to skip pivot_root)
    pub rootfs: String,
    pub data_dir: String,
    /// Permissions actually granted to the app. Only consulted when
    /// `strict_permissions` is set.
    pub permissions: Vec<String>,
    /// When true, apply `permissions::plan_restrictions` inside the sandbox
    /// (read-only root unless `storage.write`, masked device nodes). Defaults
    /// to false to preserve the permissive dev behaviour.
    pub strict_permissions: bool,
    /// When true (default), `/sys` is replaced with an empty read-only tmpfs so
    /// the app cannot read host hardware topology. When false, a read-only
    /// sysfs is mounted instead.
    pub hide_sysfs: bool,
    /// SELinux security context string to apply before exec (e.g. nilos_app_t)
    pub selinux_context: Option<String>,
    /// Optional address-space cap applied to the app before exec
    /// (`RLIMIT_AS`). The launcher itself keeps its own limit.
    pub memory_limit_bytes: Option<u64>,
    /// Route path-relevant syscalls through a seccomp user-notification
    /// supervisor (ADR-0022). Only meaningful together with
    /// `strict_permissions`; default false here so direct/test callers keep the
    /// documented mount-level behaviour and opt in explicitly. The installed
    /// app launcher (`lifecycle::launch_installed`) enables it for strict apps.
    #[serde(default)]
    pub mediate_paths: bool,
    /// Extra read-only paths granted to the app (its installed image, the
    /// interpreter running it). Used by the notification supervisor.
    #[serde(default)]
    pub read_only_paths: Vec<String>,
}

impl SandboxConfig {
    pub fn new(
        app_id: impl Into<String>,
        uid: u32,
        gid: u32,
        rootfs: impl Into<String>,
        data_dir: impl Into<String>,
    ) -> Self {
        Self {
            app_id: app_id.into(),
            uid,
            gid,
            rootfs: rootfs.into(),
            data_dir: data_dir.into(),
            permissions: Vec::new(),
            strict_permissions: false,
            hide_sysfs: true,
            selinux_context: None,
            memory_limit_bytes: None,
            mediate_paths: false,
            read_only_paths: Vec::new(),
        }
    }

    /// True when this launch must install and service a seccomp notification
    /// filter. A strict launch may explicitly opt out (`mediate_paths = false`)
    /// for tests of the older mount-only layer, but that is logged.
    pub fn wants_path_mediation(&self) -> bool {
        self.strict_permissions && self.mediate_paths
    }
}

/// Pure decision logic: the mounts to set up *inside* the sandbox once its
/// filesystem root has been established.
///
/// Security rationale:
///  * `/proc` — a *fresh* procfs instance mounted after `CLONE_NEWPID`, so the
///    app sees only its own PID namespace and cannot read host `/proc/<pid>`
///    (cmdline, environ, fds, maps) or use `/proc/<pid>/root` to escape.
///    Mounted `nosuid,nodev,noexec`; failure is fatal.
///  * `/tmp` — a fresh private tmpfs so the app cannot write through a shared
///    host `/tmp` (sticky-bit symlink attacks, leaking state to other apps).
///    Best effort: a rootfs without a writable /tmp must not break launch.
///  * `/sys` — the host sysfs is never exposed. `hide_sysfs` (default) mounts
///    an empty read-only tmpfs; otherwise a read-only sysfs is mounted. Both
///    are `nosuid,nodev,noexec` and never writable. Fatal: if the mask cannot
///    be mounted the app would otherwise read the host sysfs, so fail closed.
///  * `/dev/shm` — a fresh private tmpfs. Without it, a no-rootfs sandbox with
///    the host `/dev` shares the host's POSIX shm with every other process,
///    which is both a covert channel and host residue. Fatal: a failure here
///    would leave the host shm visible.
pub fn plan_sandbox_mounts(config: &SandboxConfig) -> Vec<SandboxMount> {
    let (sys_source, sys_fstype) = if config.hide_sysfs {
        ("tmpfs", "tmpfs")
    } else {
        ("sysfs", "sysfs")
    };

    let mut mounts = vec![
        SandboxMount {
            target: "/proc".to_string(),
            source: "proc".to_string(),
            fstype: Some("proc".to_string()),
            flags: secure_fs(false, true),
            fatal: true,
        },
        SandboxMount {
            target: "/tmp".to_string(),
            source: "tmpfs".to_string(),
            fstype: Some("tmpfs".to_string()),
            flags: secure_fs(false, true),
            // Fatal: an unshare(CLONE_NEWNS) namespace starts as a *copy* of
            // the host mount table, so a failed /tmp mount leaves the host
            // /tmp visible. The mount point is created inside the app rootfs
            // first, so this only fails on a read-only/odd rootfs, where
            // failing closed is correct.
            fatal: true,
        },
        SandboxMount {
            target: "/sys".to_string(),
            source: sys_source.to_string(),
            fstype: Some(sys_fstype.to_string()),
            flags: secure_fs(true, true),
            fatal: true,
        },
        SandboxMount {
            target: "/dev/shm".to_string(),
            source: "tmpfs".to_string(),
            fstype: Some("tmpfs".to_string()),
            // Writable scratch, but never executable.
            flags: secure_fs(false, true),
            fatal: true,
        },
    ];

    // Broker service sockets (ADR-0044): a granted permission makes exactly
    // that service socket visible inside the sandbox. In no-rootfs mode the
    // host /run is already visible, but the bind keeps the contract uniform
    // (and fails soft when the daemon is down). In pivot_root mode the bind
    // happens pre-pivot in setup_rootfs instead, because after the pivot the
    // host path no longer exists -- so the plan only adds entries when this
    // launch will not pivot (empty or nonexistent rootfs).
    let will_pivot = !config.rootfs.is_empty() && std::path::Path::new(&config.rootfs).is_dir();
    if !will_pivot {
        for socket in crate::permissions::broker_sockets_for(&config.permissions) {
            mounts.push(SandboxMount {
                target: socket.path.to_string(),
                source: socket.path.to_string(),
                fstype: None,
                flags: MountFlags {
                    read_only: false,
                    no_suid: true,
                    no_dev: true,
                    no_exec: true,
                    bind: true,
                },
                // Best effort: a down daemon must not break the launch; the
                // client's connect then fails honestly (ENOENT/refused).
                fatal: false,
            });
        }
    }
    mounts
}

/// Launch `cmd` inside the sandbox and return once it exits, discarding its
/// exit status. Existing callers use this; tests that need the child's status
/// (e.g. the escape harness) use [`spawn_sandboxed_status`].
pub fn spawn_sandboxed(config: &SandboxConfig, cmd: &str, args: &[String]) -> std::io::Result<()> {
    spawn_sandboxed_status(config, cmd, args).map(|_| ())
}

/// Like [`spawn_sandboxed`], but returns the sandboxed process's exit status.
pub fn spawn_sandboxed_status(
    config: &SandboxConfig,
    cmd: &str,
    args: &[String],
) -> std::io::Result<std::process::ExitStatus> {
    spawn_sandboxed_and_report(config, cmd, args, |_| Ok(()))
}

/// A sandboxed app started through the helper process. The supervisor's own
/// namespaces are untouched; `suspend`/`resume`/`kill` signal the app's
/// process group.
pub struct SandboxedChild {
    helper: std::process::Child,
    app_pid: u32,
    waited: bool,
    /// Broker grants issued for this app (ADR-0044). Field drop order runs
    /// after `Drop::drop` (which kills/reaps the helper), so grants are
    /// revoked only once the app is gone.
    broker_guard: Option<crate::lifecycle::BrokerGrantGuard>,
}

impl SandboxedChild {
    fn new(helper: std::process::Child, app_pid: u32) -> Self {
        Self {
            helper,
            app_pid,
            waited: false,
            broker_guard: None,
        }
    }

    pub(crate) fn set_broker_guard(&mut self, guard: crate::lifecycle::BrokerGrantGuard) {
        self.broker_guard = Some(guard);
    }

    pub fn id(&self) -> u32 {
        self.app_pid
    }

    #[cfg(unix)]
    fn signal_group(&self, signal: nix::sys::signal::Signal) -> std::io::Result<()> {
        use nix::sys::signal::kill;
        use nix::unistd::Pid;
        if self.waited {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the sandboxed app has already been reaped",
            ));
        }
        match kill(Pid::from_raw(-(self.app_pid as i32)), signal) {
            Ok(()) => Ok(()),
            Err(nix::errno::Errno::ESRCH) => kill(Pid::from_raw(self.app_pid as i32), signal)
                .map_err(|e| std::io::Error::from_raw_os_error(e as i32)),
            Err(e) => Err(std::io::Error::from_raw_os_error(e as i32)),
        }
    }

    #[cfg(unix)]
    pub fn suspend(&self) -> std::io::Result<()> {
        self.signal_group(nix::sys::signal::Signal::SIGSTOP)
    }

    #[cfg(unix)]
    pub fn resume(&self) -> std::io::Result<()> {
        self.signal_group(nix::sys::signal::Signal::SIGCONT)
    }

    #[cfg(not(unix))]
    pub fn suspend(&self) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "process-group suspension is Unix-only",
        ))
    }

    #[cfg(not(unix))]
    pub fn resume(&self) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "process-group suspension is Unix-only",
        ))
    }

    pub fn kill(&mut self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            self.signal_group(nix::sys::signal::Signal::SIGKILL)
        }
        #[cfg(not(unix))]
        {
            self.helper.kill()
        }
    }

    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        let status = self.helper.try_wait()?;
        if status.is_some() {
            self.waited = true;
        }
        Ok(status)
    }

    pub fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        let status = self.helper.wait()?;
        self.waited = true;
        Ok(status)
    }
}

impl Drop for SandboxedChild {
    fn drop(&mut self) {
        if self.waited {
            return;
        }
        // Only signal while the helper is still running; otherwise the pid
        // could have been reused.
        if self.helper.try_wait().ok().flatten().is_none() {
            let _ = self.kill();
        }
        let _ = self.helper.wait();
        self.waited = true;
    }
}

#[derive(Serialize, Deserialize)]
struct HelperRequest {
    config: SandboxConfig,
    cmd: String,
    args: Vec<String>,
}

fn helper_path() -> std::io::Result<std::path::PathBuf> {
    if let Some(path) = std::env::var_os("NILRT_SANDBOX_HELPER") {
        let path = std::path::PathBuf::from(path);
        if path.is_file() {
            return Ok(path);
        }
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("NILRT_SANDBOX_HELPER is not a file: {}", path.display()),
        ));
    }
    let mut candidates = vec![std::path::PathBuf::from("/usr/bin/nilrt-sandbox-helper")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("nilrt-sandbox-helper"));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join("nilrt-sandbox-helper"));
            }
        }
    }
    for candidate in candidates {
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "nilrt-sandbox-helper not found; install it or set NILRT_SANDBOX_HELPER",
    ))
}

/// Spawn a sandboxed app in a dedicated helper process. The caller's
/// namespaces are not mutated, so this is safe for a long-lived supervisor.
#[cfg(target_os = "linux")]
pub fn spawn_sandboxed_child(
    config: &SandboxConfig,
    cmd: &str,
    args: &[String],
) -> std::io::Result<SandboxedChild> {
    use std::io::{BufRead, BufReader, Write as _};
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::time::Duration;

    let helper = helper_path()?;
    // /var/tmp is not overmounted inside the sandbox; /tmp is.
    let base = std::path::PathBuf::from("/var/tmp");
    let stem = format!(
        "nilrt-helper-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let dir = base.join(stem);
    std::fs::create_dir_all(&dir)?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let request_path = dir.join("request.json");
    let request = HelperRequest {
        config: config.clone(),
        cmd: cmd.to_string(),
        args: args.to_vec(),
    };
    let request_bytes = serde_json::to_vec(&request)
        .map_err(|e| std::io::Error::other(format!("cannot encode helper request: {e}")))?;
    {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&request_path)?;
        file.write_all(&request_bytes)?;
    }

    // The app pid is reported over a pipe, not a path: the helper may
    // pivot_root into the app rootfs, where /var/tmp need not exist.
    let mut pipe_fds = [0i32; 2];
    if unsafe { libc::pipe2(pipe_fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(std::io::Error::last_os_error());
    }
    let read_fd = unsafe { OwnedFd::from_raw_fd(pipe_fds[0]) };
    let write_fd = unsafe { OwnedFd::from_raw_fd(pipe_fds[1]) };
    let write_raw = write_fd.as_raw_fd();

    let mut command = Command::new(&helper);
    command
        .arg("--request")
        .arg(&request_path)
        .arg("--report-fd")
        .arg("3")
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit());
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(write_raw, 3) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            let flags = libc::fcntl(3, libc::F_GETFD);
            if flags < 0 || libc::fcntl(3, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut helper = command.spawn().map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!("[nilrt:sandbox] cannot start nilrt-sandbox-helper: {e}"),
        )
    })?;
    drop(write_fd);

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let file = unsafe { std::fs::File::from_raw_fd(read_fd.into_raw_fd()) };
        let mut line = String::new();
        let _ = BufReader::new(file).read_line(&mut line);
        let _ = tx.send(line);
    });
    let line = match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(line) => line,
        Err(_) => {
            let _ = helper.kill();
            let _ = helper.wait();
            let _ = std::fs::remove_dir_all(&dir);
            return Err(std::io::Error::other(
                "nilrt-sandbox-helper did not report an app pid within 10s",
            ));
        }
    };
    let Some(app_pid) = line.trim().parse::<u32>().ok() else {
        let _ = helper.kill();
        let _ = helper.wait();
        let _ = std::fs::remove_dir_all(&dir);
        return Err(std::io::Error::other(format!(
            "nilrt-sandbox-helper failed before reporting an app pid: {line:?}"
        )));
    };
    let _ = std::fs::remove_dir_all(&dir);
    Ok(SandboxedChild::new(helper, app_pid))
}

/// Parent-side state for a meditated strict launch: the supervisor end of the
/// fd-passing socket plus an fd to the *host* procfs captured before the child
/// replaces `/proc` in the shared mount namespace.
#[cfg(target_os = "linux")]
struct MediationSetup {
    host_proc: OwnedFd,
    supervisor_sock: OwnedFd,
    child_sock: OwnedFd,
}

#[cfg(target_os = "linux")]
impl MediationSetup {
    fn new() -> std::io::Result<Self> {
        let host_proc = {
            let path = b"/proc\0";
            let fd = unsafe {
                libc::open(
                    path.as_ptr().cast(),
                    libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                return Err(std::io::Error::new(
                    err.kind(),
                    format!("[nilrt:sandbox] cannot open the host /proc for path mediation: {err}"),
                ));
            }
            unsafe { OwnedFd::from_raw_fd(fd) }
        };
        let mut fds = [0i32; 2];
        let rc = unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_DGRAM | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            return Err(std::io::Error::new(
                err.kind(),
                format!("[nilrt:sandbox] cannot create the listener channel: {err}"),
            ));
        }
        Ok(Self {
            host_proc,
            supervisor_sock: unsafe { OwnedFd::from_raw_fd(fds[0]) },
            child_sock: unsafe { OwnedFd::from_raw_fd(fds[1]) },
        })
    }

    fn child_fd(&self) -> RawFd {
        self.child_sock.as_raw_fd()
    }

    fn take_listener(&self) -> std::io::Result<OwnedFd> {
        // The child sends the listener before exec; `Command::spawn` only
        // returns after exec, so the datagram is already queued. Still bound the
        // wait: a broken child must not hang the launcher.
        let mut pfd = libc::pollfd {
            fd: self.supervisor_sock.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 5000) };
        if rc <= 0 {
            return Err(std::io::Error::other(format!(
                "[nilrt:sandbox] no user-notification listener from the app within 5s (poll={rc}); refusing an unmediated launch"
            )));
        }
        crate::notify::receive_fd(self.supervisor_sock.as_raw_fd())
    }
}

/// Spawn without waiting and call `on_spawn(app_pid)` before reaping. This
/// mutates the calling process's namespaces, so only the dedicated
/// `nilrt-sandbox-helper` process may call it; long-lived supervisors go
/// through [`spawn_sandboxed_child`].
#[doc(hidden)]
#[cfg(target_os = "linux")]
pub fn spawn_sandboxed_and_report<F>(
    config: &SandboxConfig,
    cmd: &str,
    args: &[String],
    on_spawn: F,
) -> std::io::Result<std::process::ExitStatus>
where
    F: FnOnce(u32) -> std::io::Result<()>,
{
    use nix::sched::{unshare, CloneFlags};
    use nix::sys::prctl;
    use std::os::unix::process::CommandExt;

    // Remember whether this is a pivot launch before entering the private
    // namespaces. Some hosts change path visibility across unshare(), while
    // the child still successfully pivots using the inherited mount tree.
    let pivot_rootfs = (!config.rootfs.is_empty() && std::path::Path::new(&config.rootfs).is_dir())
        .then(|| std::path::PathBuf::from(&config.rootfs));

    // ── 1. Drop privilege-escalation paths BEFORE namespace entry ────────────
    // PR_SET_NO_NEW_PRIVS prevents execve() from gaining privileges via
    // setuid/setgid bits or file capabilities inside the sandbox.
    if let Err(e) = prctl::set_no_new_privs() {
        if config.strict_permissions {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "[nilrt:sandbox] PR_SET_NO_NEW_PRIVS failed: {e}. Refusing a strict launch without it."
                ),
            ));
        }
        eprintln!("[nilrt:sandbox] PR_SET_NO_NEW_PRIVS warning: {e}");
    }

    // ── 1b. Start the seccomp notification supervisor BEFORE the namespace ───
    // A process that has unshared a PID namespace cannot create threads: the
    // kernel gives CLONE_THREAD a pid in `pid_ns_for_children` while the thread
    // group is still in the old namespace, so `clone(CLONE_THREAD)` returns
    // EINVAL. The supervisor thread therefore has to exist first; it blocks
    // until `arm()` hands it the listener after the app is spawned.
    let mut mediation = if config.wants_path_mediation() {
        let setup = MediationSetup::new().map_err(|e| {
            std::io::Error::new(
                e.kind(),
                format!("{e}. Refusing a strict launch without path mediation."),
            )
        })?;
        let supervisor = crate::notify::Supervisor::spawn_pending(setup.host_proc.try_clone()?)
            .map_err(|e| {
                std::io::Error::new(
                    e.kind(),
                    format!(
                        "[nilrt:sandbox] cannot start the seccomp supervisor: {e}. \
                         Refusing an unmediated strict launch."
                    ),
                )
            })?;
        Some((setup, supervisor))
    } else {
        if config.strict_permissions {
            eprintln!(
                "[nilrt:sandbox] strict launch of {} without seccomp path mediation (opted out)",
                config.app_id
            );
        }
        None
    };

    // ── 2. Enter new namespaces ───────────────────────────────────────────────
    // CLONE_NEWPID  — processes inside see themselves as PID 1
    // CLONE_NEWNS   — private mount namespace (mounts don't leak)
    // CLONE_NEWIPC  — isolated SysV IPC / POSIX message queues
    // CLONE_NEWUTS  — own hostname (apps can't read the real hostname)
    //
    // NOTE: CLONE_NEWUSER would also let us map UID 0 inside without real root,
    // but requires the kernel to allow unprivileged user namespaces
    // (`kernel.unprivileged_userns_clone = 1`). We skip it so the sandbox works
    // correctly both with and without that sysctl.
    //
    // In unprivileged test / CI container environments, namespace operations
    // return EPERM / EACCES due to lack of CAP_SYS_ADMIN. Fall back to direct
    // execution so development integration tests can run.
    let mut flags = CloneFlags::CLONE_NEWPID
        | CloneFlags::CLONE_NEWNS
        | CloneFlags::CLONE_NEWIPC
        | CloneFlags::CLONE_NEWUTS;

    // Kernel-level Network Isolation:
    // If the app is NOT granted network permissions, isolate it in a private
    // network namespace (CLONE_NEWNET) where outside access is physically blocked.
    let has_network = config
        .permissions
        .iter()
        .any(|p| p == "network" || p == "net.internet");
    if !has_network {
        flags |= CloneFlags::CLONE_NEWNET;
    }

    if let Err(e) = unshare(flags) {
        let is_unprivileged_test_env = std::env::var("NILRT_ALLOW_INSECURE_DEV").as_deref()
            == Ok("1")
            || std::env::var("CI").as_deref() == Ok("true");
        if (e == nix::errno::Errno::EPERM || e == nix::errno::Errno::EACCES)
            && is_unprivileged_test_env
        {
            eprintln!(
                "[nilrt:sandbox] WARNING: unshare() not permitted ({e}); unprivileged test container detected. Falling back to direct launch."
            );
            return spawn_unprivileged_and_report(config, cmd, args, on_spawn);
        }
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("[nilrt:sandbox] unshare({flags:?}) failed: {e}. Refusing unconfined execution in production mode."),
        ));
    }

    // Make the new mount namespace private so host mounts cannot propagate in
    // and the sandbox's own mounts cannot leak back out.
    if let Err(e) = nix::mount::mount(
        None::<&str>,
        "/",
        None::<&str>,
        nix::mount::MsFlags::MS_REC | nix::mount::MsFlags::MS_PRIVATE,
        None::<&str>,
    ) {
        let is_unprivileged_test_env = std::env::var("NILRT_ALLOW_INSECURE_DEV").as_deref()
            == Ok("1")
            || std::env::var("CI").as_deref() == Ok("true");
        if (e == nix::errno::Errno::EPERM || e == nix::errno::Errno::EACCES)
            && is_unprivileged_test_env
        {
            eprintln!(
                "[nilrt:sandbox] WARNING: mount --make-rprivate not permitted ({e}); unprivileged test container detected. Falling back to direct launch."
            );
            return spawn_unprivileged_and_report(config, cmd, args, on_spawn);
        }
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("[nilrt:sandbox] mount --make-rprivate failed: {e}. Refusing unconfined execution in production mode."),
        ));
    }

    // A fresh UTS namespace inherits the host's hostname until it is set. Do
    // not claim hostname isolation while it still reads the real device name.
    let hostname = b"nilrt-app";
    let rc = unsafe {
        libc::sethostname(
            hostname.as_ptr() as *const libc::c_char,
            hostname.len() as libc::size_t,
        )
    };
    if rc != 0 {
        let e = std::io::Error::last_os_error();
        if config.strict_permissions {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("[nilrt:sandbox] cannot set the sandbox hostname: {e}"),
            ));
        }
        eprintln!("[nilrt:sandbox] hostname isolation warning: {e}");
    }

    println!(
        "[nilrt:sandbox] {} ({uid}/{gid}) entered PID+mount+IPC+UTS namespaces",
        config.app_id,
        uid = config.uid,
        gid = config.gid
    );

    // ── 3. Build the command; isolate the filesystem in the child ────────────
    // All privileged setup runs in the forked child (pre_exec), never in the
    // launcher itself. Doing the mounts in the child means /proc is a fresh
    // instance for the child's PID namespace, and the parent stays privileged
    // only long enough to spawn.
    let notify_fd = mediation.as_ref().map(|(setup, _)| setup.child_fd());

    let mut command = Command::new(cmd);
    command
        .args(args)
        // An app never inherits the console: it is a device node and apps may
        // not open devices. Pipe the app's stdio instead and relay it here.
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env_clear()
        .env("NIL_APP_ID", &config.app_id)
        .env("NIL_DATA_DIR", &config.data_dir)
        .env(
            "NIL_APP_PERMISSIONS",
            serde_json::to_string(&config.permissions).unwrap_or_else(|_| "[]".to_string()),
        )
        .env("PATH", "/usr/bin:/bin");

    if let Ok(val) = std::env::var("NILRT_LIFECYCLE_VALUE") {
        command.env("NILRT_LIFECYCLE_VALUE", val);
    }
    #[cfg(unix)]
    {
        // One sandboxed app == one process group, so suspend/resume/kill reach
        // every child it spawned without touching the launcher.
        command.process_group(0);
    }

    let child_config = config.clone();
    // SAFETY: `pre_exec` runs in the forked child between fork and exec. The
    // closure only performs setup syscalls (mount, chroot, setuid, prctl,
    // sendmsg) and allocates strings for error messages. The launcher is
    // single-threaded during launch.
    unsafe {
        command.pre_exec(move || run_in_sandbox(&child_config, notify_fd));
    }

    let mut child = command.spawn().map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!("[nilrt:sandbox] failed to start {}: {e}", config.app_id),
        )
    })?;

    // Close our copy of the child's stdin so it sees EOF, not a pipe held open.
    drop(child.stdin.take());

    // Receive the notification listener before running any of the app's work.
    // A strict launch that cannot get one is killed and reported: continuing
    // would silently drop mediation.
    if let Some((setup, supervisor)) = mediation.as_mut() {
        let listener = match setup.take_listener() {
            Ok(listener) => listener,
            Err(e) => {
                #[cfg(unix)]
                {
                    use nix::sys::signal::{kill, Signal};
                    use nix::unistd::Pid;
                    let _ = kill(Pid::from_raw(-(child.id() as i32)), Signal::SIGKILL);
                }
                let _ = child.wait();
                return Err(std::io::Error::new(
                    e.kind(),
                    format!("{e}. Refusing an unmediated strict launch."),
                ));
            }
        };
        let mut read_paths: Vec<std::path::PathBuf> = config
            .read_only_paths
            .iter()
            .map(std::path::PathBuf::from)
            .collect();
        // The executable itself is always readable: the dynamic loader may
        // re-open it through /proc/self/exe.
        read_paths.push(std::path::PathBuf::from(cmd));
        let policy =
            crate::permissions::AppPolicy::new(config.data_dir.clone(), config.permissions.clone())
                .with_read_only_paths(read_paths);
        if let Err(e) = supervisor.arm(crate::notify::Start {
            listener,
            app_pid: child.id(),
            policy,
            rootfs: pivot_rootfs,
        }) {
            #[cfg(unix)]
            {
                use nix::sys::signal::{kill, Signal};
                use nix::unistd::Pid;
                let _ = kill(Pid::from_raw(-(child.id() as i32)), Signal::SIGKILL);
            }
            let _ = child.wait();
            return Err(std::io::Error::other(format!(
                "[nilrt:sandbox] cannot arm the seccomp supervisor: {e}. Refusing an unmediated strict launch."
            )));
        }
        println!(
            "[nilrt:sandbox] seccomp user-notification supervisor armed for pid {}",
            child.id()
        );
    }

    let cgroup_dir = attach_child_cgroup(&config.app_id, child.id());
    if let Err(e) = on_spawn(child.id()) {
        if let Some((_, supervisor)) = mediation.as_mut() {
            supervisor.stop();
        }
        #[cfg(unix)]
        {
            use nix::sys::signal::{kill, Signal};
            use nix::unistd::Pid;
            let _ = kill(Pid::from_raw(-(child.id() as i32)), Signal::SIGKILL);
        }
        let _ = child.wait();
        if let Some(cg) = cgroup_dir {
            let _ = crate::cgroup::cleanup_app_cgroup(&cg);
        }
        return Err(e);
    }
    let status = child.wait()?;
    // Tear the supervisor down with the app: closing the listener makes any
    // (impossible) later mediated syscall return ENOSYS rather than allow.
    if let Some((_, supervisor)) = mediation.as_mut() {
        supervisor.stop();
    }
    // The app is its own process group; kill any daemonized descendants so a
    // one-shot launch cannot leave processes behind after the leader exits.
    #[cfg(unix)]
    {
        use nix::sys::signal::{kill, Signal};
        use nix::unistd::Pid;
        let _ = kill(Pid::from_raw(-(child.id() as i32)), Signal::SIGKILL);
    }
    if let Some(cg) = cgroup_dir {
        let _ = crate::cgroup::cleanup_app_cgroup(&cg);
    }
    println!("[nilrt:sandbox] {} exited with {status}", config.app_id);
    // Relay what the app wrote. Read after the wait, so no reader thread is
    // needed; the pipe buffer (64 KiB) holds an app's log lines.
    for pipe in [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn std::io::Read>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn std::io::Read>),
    ]
    .into_iter()
    .flatten()
    {
        let reader = std::io::BufReader::new(pipe);
        use std::io::BufRead;
        for line in reader.lines().map_while(Result::ok) {
            println!("[app] {line}");
        }
    }
    Ok(status)
}

#[cfg(target_os = "linux")]
fn attach_child_cgroup(app_id: &str, pid: u32) -> Option<std::path::PathBuf> {
    let cgroup_root = std::path::Path::new("/sys/fs/cgroup");
    if !cgroup_root.exists() {
        return None;
    }
    let limits = crate::cgroup::CgroupLimits::default();
    match crate::cgroup::create_app_cgroup(cgroup_root, "onuron.slice", app_id, &limits) {
        Ok(dir) => {
            if let Err(e) = crate::cgroup::attach_pid_to_cgroup(&dir, pid) {
                eprintln!("[nilrt:sandbox] cgroup attach notice: {e}");
            } else {
                println!(
                    "[nilrt:sandbox] Attached PID {pid} to cgroup {}",
                    dir.display()
                );
            }
            Some(dir)
        }
        Err(e) => {
            eprintln!("[nilrt:sandbox] cgroup setup notice: {e}");
            None
        }
    }
}

#[cfg(target_os = "linux")]
fn spawn_unprivileged_and_report<F>(
    config: &SandboxConfig,
    cmd: &str,
    args: &[String],
    on_spawn: F,
) -> std::io::Result<std::process::ExitStatus>
where
    F: FnOnce(u32) -> std::io::Result<()>,
{
    use std::os::unix::process::CommandExt;

    println!(
        "[nilrt:sandbox] unprivileged environment: direct launch of {} (app {}, without namespace isolation)",
        cmd, config.app_id
    );
    if config.wants_path_mediation() {
        eprintln!(
            "[nilrt:sandbox] WARNING: strict path mediation is NOT installed in the unprivileged \
             dev/CI fallback; this launch is unmediated. Unset CI/NILRT_ALLOW_INSECURE_DEV to fail closed."
        );
    }
    let mut command = Command::new(cmd);
    command
        .args(args)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .env("NIL_APP_ID", &config.app_id)
        .env("NIL_DATA_DIR", &config.data_dir)
        .env(
            "NIL_APP_PERMISSIONS",
            serde_json::to_string(&config.permissions).unwrap_or_else(|_| "[]".to_string()),
        )
        // Keep the same process-group and memory-limit contract as the real
        // sandbox so lifecycle tests exercise the same controls.
        .process_group(0);
    if let Ok(val) = std::env::var("NILRT_LIFECYCLE_VALUE") {
        command.env("NILRT_LIFECYCLE_VALUE", val);
    }
    let child_config = config.clone();
    unsafe {
        command.pre_exec(move || apply_rlimits(&child_config));
    }
    let mut child = command.spawn().map_err(|e| {
        std::io::Error::new(
            e.kind(),
            format!("[nilrt:sandbox] failed to start {}: {e}", config.app_id),
        )
    })?;
    let cgroup_dir = attach_child_cgroup(&config.app_id, child.id());
    if let Err(e) = on_spawn(child.id()) {
        #[cfg(unix)]
        {
            use nix::sys::signal::{kill, Signal};
            use nix::unistd::Pid;
            let _ = kill(Pid::from_raw(-(child.id() as i32)), Signal::SIGKILL);
        }
        let _ = child.wait();
        if let Some(cg) = cgroup_dir {
            let _ = crate::cgroup::cleanup_app_cgroup(&cg);
        }
        return Err(e);
    }
    let status = child.wait()?;
    #[cfg(unix)]
    {
        use nix::sys::signal::{kill, Signal};
        use nix::unistd::Pid;
        let _ = kill(Pid::from_raw(-(child.id() as i32)), Signal::SIGKILL);
    }
    if let Some(cg) = cgroup_dir {
        let _ = crate::cgroup::cleanup_app_cgroup(&cg);
    }
    println!("[nilrt:sandbox] {} exited with {status}", config.app_id);
    Ok(status)
}

/// Apply per-app resource limits in the forked child, before exec.
#[cfg(target_os = "linux")]
fn apply_rlimits(config: &SandboxConfig) -> std::io::Result<()> {
    if let Some(bytes) = config.memory_limit_bytes {
        let limit = libc::rlimit {
            rlim_cur: bytes as libc::rlim_t,
            rlim_max: bytes as libc::rlim_t,
        };
        if unsafe { libc::setrlimit(libc::RLIMIT_AS, &limit) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Everything that must happen in the child after `fork` and before `exec`:
/// filesystem isolation, namespace-local mounts, permission restrictions,
/// privilege drop, and the syscall filter.
#[cfg(target_os = "linux")]
fn run_in_sandbox(config: &SandboxConfig, notify_fd: Option<RawFd>) -> std::io::Result<()> {
    // Decide pivot BEFORE setup_rootfs: afterwards the host rootfs
    // path no longer resolves inside this namespace.
    let pivoted = !config.rootfs.is_empty() && std::path::Path::new(&config.rootfs).is_dir();
    setup_rootfs(config)?;
    let mounts = plan_sandbox_mounts(config);
    apply_mount_plan(&mounts)?;

    if config.strict_permissions {
        let policy = crate::permissions::AppPolicy::new(
            std::path::PathBuf::from(&config.data_dir),
            config.permissions.clone(),
        );
        apply_permission_restrictions(&policy, config, pivoted)?;
    }

    drop_privileges(config.gid, config.uid)?;
    apply_rlimits(config)?;

    if let Some(ctx) = &config.selinux_context {
        if let Err(e) = crate::selinux::setexeccon(ctx) {
            if config.strict_permissions {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("[nilrt:sandbox] could not set mandatory SELinux context {ctx}: {e}"),
                ));
            }
            eprintln!("[nilrt:sandbox] Warning: could not set SELinux context {ctx}: {e}");
        }
    }

    // Seccomp is installed LAST: it blocks the privileged syscalls (mount,
    // setuid, chroot, …) that the setup above still needs. Dropping
    // privileges and setting the SELinux context must happen first.
    if config.strict_permissions {
        if config.mediate_paths {
            let Some(notify_fd) = notify_fd else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "[nilrt:sandbox] path mediation requested but no listener channel was set up; \
                     refusing an unmediated strict launch",
                ));
            };
            let listener = crate::seccomp::apply_app_seccomp_with_notify().map_err(|e| {
                std::io::Error::new(std::io::ErrorKind::PermissionDenied, e.to_string())
            })?;
            crate::notify::send_fd(notify_fd, listener.as_raw_fd()).map_err(|e| {
                std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!(
                        "[nilrt:sandbox] cannot hand the notification listener to the supervisor: {e}; \
                         refusing an unmediated strict launch"
                    ),
                )
            })?;
            // Drop the app's copy; the kernel created it O_CLOEXEC, and the
            // supervisor holds the only remaining reference.
            drop(listener);
        } else {
            crate::seccomp::apply_app_seccomp()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, e))?;
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn setup_rootfs(config: &SandboxConfig) -> std::io::Result<()> {
    use nix::unistd::{chroot, pivot_root};
    use std::fs;

    let use_pivot = !config.rootfs.is_empty() && fs::metadata(&config.rootfs).is_ok();
    let chroot_path = format!("/data/app/{}/root", config.app_id);
    let use_chroot = !use_pivot && fs::metadata(&chroot_path).is_ok();

    if use_pivot {
        // pivot_root moves the old root under the new one; the old root is then
        // detached so the host filesystem's /proc, /sys and /dev become
        // unreachable.
        //
        // Two traps, both found by the attack harness:
        //  * After pivot_root the old root must be unmounted at its *in-root*
        //    path `/.nilrt-old-root`; the pre-pivot absolute path no longer
        //    names it (`umount2` would fail ENOENT and the host root would stay
        //    reachable at `/.nilrt-old-root`).
        //  * The cwd must leave the old root first, or the unmount is EBUSY.
        // A failed detach is fatal: continuing would hand the app the host
        // root through the undetached mount.
        let put_old = format!("{}/.nilrt-old-root", config.rootfs);
        fs::create_dir_all(&put_old)?;
        nix::mount::mount(
            Some(config.rootfs.as_str()),
            config.rootfs.as_str(),
            None::<&str>,
            nix::mount::MsFlags::MS_REC | nix::mount::MsFlags::MS_BIND,
            None::<&str>,
        )?;
        // Broker service sockets (ADR-0044) must be bound *before* the pivot:
        // afterwards the host socket path no longer exists inside the new
        // root. Best effort per socket -- a down daemon leaves the app with
        // an honest ENOENT at connect time, not a failed launch.
        for socket in crate::permissions::broker_sockets_for(&config.permissions) {
            let host_path = socket.path;
            if std::fs::metadata(host_path).is_err() {
                eprintln!(
                    "[nilrt:sandbox] broker socket {host_path} not present; app will see it as unavailable"
                );
                continue;
            }
            let guest_target = format!("{}{}", config.rootfs, host_path);
            if let Some(parent) = std::path::Path::new(&guest_target).parent() {
                let _ = fs::create_dir_all(parent);
            }
            if !std::path::Path::new(&guest_target).exists() {
                let _ = fs::File::create(&guest_target);
            }
            if let Err(e) = nix::mount::mount(
                Some(host_path),
                guest_target.as_str(),
                None::<&str>,
                nix::mount::MsFlags::MS_BIND,
                None::<&str>,
            ) {
                eprintln!(
                    "[nilrt:sandbox] broker socket bind {host_path} -> {guest_target} failed (continuing): {e}"
                );
            }
        }
        // pivot_root refuses when the *path root* is the mount-namespace
        // root (self-parented ramfs/initramfs root: EINVAL). Retry via
        // an anchor bind + chroot, as nilandroidd does: binding "/"
        // onto an anchor and chrooting into it gives the path root a
        // parent without changing the tree. Only on EINVAL, so a
        // normal root keeps the direct path.
        if let Err(first) = pivot_root(config.rootfs.as_str(), put_old.as_str()) {
            if first != nix::errno::Errno::EINVAL {
                return Err(nix_err(first));
            }
            let anchor = "/run/nilrt-root-anchor";
            fs::create_dir_all(anchor)?;
            nix::mount::mount(
                Some("/"),
                anchor,
                None::<&str>,
                nix::mount::MsFlags::MS_REC | nix::mount::MsFlags::MS_BIND,
                None::<&str>,
            )
            .map_err(nix_err)?;
            chroot(anchor).map_err(nix_err)?;
            std::env::set_current_dir("/")?;
            pivot_root(config.rootfs.as_str(), put_old.as_str()).map_err(nix_err)?;
        }
        std::env::set_current_dir("/")?;
        nix::mount::umount2("/.nilrt-old-root", nix::mount::MntFlags::MNT_DETACH).map_err(|e| {
            std::io::Error::other(format!(
                "[nilrt:sandbox] cannot detach the old root at /.nilrt-old-root: {e}. \
                     Refusing to hand the host root to the app."
            ))
        })?;
        // The mount point was created inside the app rootfs on the host; remove
        // the now-empty sandbox artifact.
        let _ = fs::remove_dir("/.nilrt-old-root");
    } else if use_chroot {
        chroot(chroot_path.as_str()).map_err(nix_err)?;
        // Without chdir("/") a process can escape a chroot by walking `..`
        // from the retained CWD (the classic chroot escape). Always reset it.
        std::env::set_current_dir("/")?;
    } else {
        // No rootfs: the app still gets fresh /proc, /tmp and /sys from
        // `plan_sandbox_mounts`, but the host root remains visible. This mode
        // is only appropriate for trusted development payloads.
        println!(
            "[nilrt:sandbox] no rootfs for {}; mount-namespace isolation only",
            config.app_id
        );
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn apply_mount_plan(mounts: &[SandboxMount]) -> std::io::Result<()> {
    use nix::mount::{mount, MsFlags};

    for m in mounts {
        if let Some(parent) = std::path::Path::new(&m.target).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Bind-mounting a *file* (a service socket) needs a file mountpoint,
        // not the directory the generic path below would create.
        let bind_file_target = m.flags.bind && {
            match std::fs::metadata(&m.source) {
                Ok(md) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::FileTypeExt;
                        md.is_file() || md.file_type().is_socket()
                    }
                    #[cfg(not(unix))]
                    {
                        md.is_file()
                    }
                }
                Err(_) => false,
            }
        };
        if bind_file_target && !std::path::Path::new(&m.target).exists() {
            if let Err(e) = std::fs::File::create(&m.target) {
                if m.fatal {
                    return Err(std::io::Error::other(format!(
                        "[nilrt:sandbox] cannot create mount point file {}: {e}",
                        m.target
                    )));
                }
                eprintln!(
                    "[nilrt:sandbox] skipping optional mount {}: cannot create mount point file ({e})",
                    m.target
                );
                continue;
            }
        }
        if !bind_file_target
            && std::fs::create_dir_all(&m.target).is_err()
            && std::fs::metadata(&m.target).is_err()
        {
            if m.fatal {
                return Err(std::io::Error::other(format!(
                    "[nilrt:sandbox] cannot create mount point {}",
                    m.target
                )));
            }
            eprintln!(
                "[nilrt:sandbox] skipping optional mount {}: no mount point",
                m.target
            );
            continue;
        }

        let mut flags = MsFlags::empty();
        if m.flags.read_only {
            flags |= MsFlags::MS_RDONLY;
        }
        if m.flags.no_suid {
            flags |= MsFlags::MS_NOSUID;
        }
        if m.flags.no_dev {
            flags |= MsFlags::MS_NODEV;
        }
        if m.flags.no_exec {
            flags |= MsFlags::MS_NOEXEC;
        }
        if m.flags.bind {
            flags |= MsFlags::MS_BIND;
        }

        let fstype = if m.flags.bind {
            None
        } else {
            m.fstype.as_deref()
        };
        match mount(
            Some(m.source.as_str()),
            m.target.as_str(),
            fstype,
            flags,
            None::<&str>,
        ) {
            Ok(()) => {}
            Err(e) if !m.fatal => {
                eprintln!(
                    "[nilrt:sandbox] optional mount {} on {} failed (continuing): {e}",
                    m.source, m.target
                );
            }
            Err(e) => {
                return Err(std::io::Error::other(format!(
                    "[nilrt:sandbox] mount {} on {} ({}): {e}",
                    m.source,
                    m.target,
                    fstype.unwrap_or("bind")
                )));
            }
        }
    }
    Ok(())
}

/// Apply the concrete restrictions derived from an app's permissions.
///
/// Mechanism (documented in `permissions::plan_restrictions`):
///  1. Denied device nodes are masked by bind-mounting `/dev/null` over them,
///     so opening them yields /dev/null semantics, not the real device.
///  2. Without `storage.write`, writable bind mounts for the app's data dir and
///     `/tmp` are created first, then the sandbox root is remounted read-only.
#[cfg(target_os = "linux")]
fn apply_permission_restrictions(
    policy: &crate::permissions::AppPolicy,
    config: &SandboxConfig,
    pivoted: bool,
) -> std::io::Result<()> {
    use nix::mount::{mount, MsFlags};

    let plan = crate::permissions::plan_restrictions(policy);

    for pattern in &plan.device_masks {
        let Some(dir) = std::path::Path::new(pattern).parent() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("[nilrt:sandbox] denied-device pattern {pattern} has no parent"),
            ));
        };
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            // No such device directory means there is nothing to expose.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!(
                        "[nilrt:sandbox] cannot enumerate {} to mask denied devices {pattern}: {e}",
                        dir.display()
                    ),
                ))
            }
        };
        for entry in entries.flatten() {
            if crate::permissions::matches_device_pattern(pattern, &entry.path()) {
                // Fail closed. A mask that fails while the node exists would
                // leave a device the app has no permission for open to it.
                if let Err(e) = mount(
                    Some("/dev/null"),
                    entry.path().as_os_str(),
                    None::<&str>,
                    MsFlags::MS_BIND,
                    None::<&str>,
                ) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        format!(
                            "[nilrt:sandbox] could not mask denied device {}: {e}. \
                             Refusing to launch with the device exposed.",
                            entry.path().display()
                        ),
                    ));
                }
            }
        }
    }

    if plan.read_only_root {
        // Create the writable bind mounts first: a bind mount keeps its own
        // writable flag when the parent is later remounted read-only.
        for path in &plan.writable_paths {
            // In a pivot_root launch this code runs *inside* the app
            // rootfs: the host data_dir path does not exist there —
            // its in-rootfs spelling does. Bind that onto itself so
            // the private data dir stays writable after the RO
            // remount (binding the host spelling would create a
            // useless nested tree and leave /data read-only).
            let bind_target: std::path::PathBuf = if pivoted {
                match path.strip_prefix(&config.rootfs) {
                    Some(rel) => std::path::PathBuf::from("/").join(rel),
                    None => std::path::PathBuf::from(path),
                }
            } else {
                std::path::PathBuf::from(path)
            };
            let _ = std::fs::create_dir_all(&bind_target);
            if let Err(e) = mount(
                Some(bind_target.as_os_str()),
                bind_target.as_os_str(),
                None::<&str>,
                MsFlags::MS_BIND,
                None::<&str>,
            ) {
                return Err(std::io::Error::other(format!(
                    "[nilrt:sandbox] could not bind-mount writable path {}: {e}",
                    bind_target.display()
                )));
            }
        }
        mount(
            None::<&str>,
            "/",
            None::<&str>,
            MsFlags::MS_REMOUNT | MsFlags::MS_BIND | MsFlags::MS_RDONLY,
            None::<&str>,
        )
        .map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("[nilrt:sandbox] could not remount root read-only: {e}"),
            )
        })?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn drop_privileges(gid: u32, uid: u32) -> std::io::Result<()> {
    use nix::unistd::{setgroups, setresgid, setresuid, Gid, Uid};

    let gid = Gid::from_raw(gid);
    let uid = Uid::from_raw(uid);
    // Drain the supplementary groups first: setresgid does not remove them, so
    // a process could otherwise retain the host's group memberships.
    setgroups(&[gid]).map_err(nix_err)?;
    setresgid(gid, gid, gid).map_err(nix_err)?;
    setresuid(uid, uid, uid).map_err(nix_err)?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn nix_err(e: nix::errno::Errno) -> std::io::Error {
    std::io::Error::from_raw_os_error(e as i32)
}

// ── Non-Linux host ────────────────────────────────────────────────────────────

/// Graceful passthrough for the Windows/macOS dev host. No isolation is
/// applied; this exists so the launcher compiles and runs for development.
#[cfg(not(target_os = "linux"))]
pub fn spawn_sandboxed_child(
    _config: &SandboxConfig,
    _cmd: &str,
    _args: &[String],
) -> std::io::Result<SandboxedChild> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "background sandboxed apps are Linux-only",
    ))
}

#[cfg(not(target_os = "linux"))]
#[doc(hidden)]
pub fn spawn_sandboxed_and_report<F>(
    config: &SandboxConfig,
    cmd: &str,
    args: &[String],
    on_spawn: F,
) -> std::io::Result<std::process::ExitStatus>
where
    F: FnOnce(u32) -> std::io::Result<()>,
{
    println!(
        "[nilrt:sandbox] non-Linux host: passthrough launch of {} (app {}, no isolation)",
        cmd, config.app_id
    );
    let mut child = Command::new(cmd);
    child
        .args(args)
        .env("NIL_APP_ID", &config.app_id)
        .env("NIL_DATA_DIR", &config.data_dir)
        .env(
            "NIL_APP_PERMISSIONS",
            serde_json::to_string(&config.permissions).unwrap_or_else(|_| "[]".to_string()),
        );
    if let Ok(val) = std::env::var("NILRT_LIFECYCLE_VALUE") {
        child.env("NILRT_LIFECYCLE_VALUE", val);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        child.process_group(0);
    }
    let mut child = child.spawn()?;
    if let Err(e) = on_spawn(child.id()) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    let status = child.wait()?;
    println!("[nilrt:sandbox] {} exited with {status}", config.app_id);
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> SandboxConfig {
        SandboxConfig::new(
            "org.onuron.test",
            1000,
            1000,
            "",
            "/data/data/org.onuron.test",
        )
    }

    fn find<'a>(mounts: &'a [SandboxMount], target: &str) -> &'a SandboxMount {
        mounts
            .iter()
            .find(|m| m.target == target)
            .unwrap_or_else(|| panic!("no mount planned for {target}"))
    }

    #[test]
    fn always_mounts_a_fresh_procfs() {
        let mounts = plan_sandbox_mounts(&config());
        let proc_mount = find(&mounts, "/proc");
        assert_eq!(proc_mount.fstype.as_deref(), Some("proc"));
        assert!(
            proc_mount.fatal,
            "/proc must be fatal: without it the app sees host processes"
        );
        assert!(proc_mount.flags.no_suid && proc_mount.flags.no_dev && proc_mount.flags.no_exec);
    }

    #[test]
    fn tmp_is_a_private_tmpfs() {
        let mounts = plan_sandbox_mounts(&config());
        let tmp = find(&mounts, "/tmp");
        assert_eq!(tmp.fstype.as_deref(), Some("tmpfs"));
        assert!(tmp.flags.no_suid && tmp.flags.no_dev && tmp.flags.no_exec);
        // /tmp must stay writable, so it is never read-only.
        assert!(!tmp.flags.read_only);
        assert!(tmp.fatal, "a failed /tmp mask would expose the host /tmp");
    }

    #[test]
    fn sysfs_is_hidden_by_default_and_never_writable() {
        let mounts = plan_sandbox_mounts(&config());
        let sys_mount = find(&mounts, "/sys");
        assert_eq!(sys_mount.fstype.as_deref(), Some("tmpfs"));
        assert!(sys_mount.flags.read_only, "hidden /sys must be read-only");
        assert!(sys_mount.flags.no_dev && sys_mount.flags.no_exec);
    }

    #[test]
    fn sysfs_can_be_exposed_read_only() {
        let mut c = config();
        c.hide_sysfs = false;
        let mounts = plan_sandbox_mounts(&c);
        let sys_mount = find(&mounts, "/sys");
        assert_eq!(sys_mount.fstype.as_deref(), Some("sysfs"));
        assert!(
            sys_mount.flags.read_only,
            "host sysfs must never be writable"
        );
    }

    #[test]
    fn sysfs_mask_failure_is_fatal() {
        // A failed /sys mask would leave host hardware topology readable, so
        // the mount must abort the launch instead of being skipped.
        let mounts = plan_sandbox_mounts(&config());
        assert!(find(&mounts, "/sys").fatal);
    }

    #[test]
    fn dev_shm_is_a_private_tmpfs() {
        // Without this, a host /dev in a no-rootfs sandbox shares POSIX shm
        // with every other process (covert channel + host residue).
        let mounts = plan_sandbox_mounts(&config());
        let shm = find(&mounts, "/dev/shm");
        assert_eq!(shm.fstype.as_deref(), Some("tmpfs"));
        assert!(!shm.flags.read_only, "/dev/shm must be writable");
        assert!(shm.flags.no_suid && shm.flags.no_dev && shm.flags.no_exec);
        assert!(shm.fatal, "a shared /dev/shm must not be used silently");
    }
}
