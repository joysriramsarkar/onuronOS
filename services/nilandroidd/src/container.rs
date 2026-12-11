// services/nilandroidd/src/container.rs — Real Android container lifecycle
//
// This is the piece that turns the Android bridge from a socket that answers
// "OK" into something that actually runs Android.
//
// What "real" means here, precisely:
//   * A container rootfs must exist on disk (`/data/android/rootfs`) with an
//     Android init binary. If it does not, the manager says exactly that and
//     refuses to start; it never reports a container that is not there.
//   * Starting the container performs the same privileged sequence a Waydroid
//     or LXC launch does: unshare PID/mount/IPC/UTS/NET namespaces, make the
//     mount tree private, bind the rootfs, pivot_root into it, mount a fresh
//     /proc, /sys, /dev and the Android data/system/vendor bind points, apply
//     cgroup v2 limits, then exec the container's init as PID 1.
//   * Lifecycle state is derived from the real child process, not a flag.
//
// Security boundaries are unchanged and non-negotiable (see isolation.rs):
// the container never gets /dev/input, /dev/kmsg, /dev/mem or DRM master.
// Android init owns /dev (it mounts its own tmpfs there in first
// stage); nilandroidd deliberately does not pre-mount or pre-populate
// it — a pre-mounted tmpfs /dev kills init before its first log line
// (measured; see the NOTE at the old node-creation site).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::isolation::ContainerProfile;

/// Where the container's filesystem and state live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerLayout {
    pub rootfs: PathBuf,
    pub data_dir: PathBuf,
    pub system_dir: PathBuf,
    pub vendor_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub state_file: PathBuf,
}

impl Default for ContainerLayout {
    fn default() -> Self {
        let base = PathBuf::from("/data/android");
        Self {
            rootfs: base.join("rootfs"),
            data_dir: base.join("data"),
            system_dir: base.join("system"),
            vendor_dir: base.join("vendor"),
            runtime_dir: PathBuf::from("/run/onuron/android"),
            state_file: base.join("container_state.json"),
        }
    }
}

/// Lifecycle state. `Running` is only ever set after a real child process was
/// spawned and is still alive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerState {
    /// No rootfs present, so a container cannot exist.
    Unavailable {
        reason: String,
    },
    Stopped,
    Running {
        pid: u32,
    },
    /// The last start attempt failed; the reason is preserved for the UI.
    Failed {
        reason: String,
    },
}

impl ContainerState {
    pub fn is_running(&self) -> bool {
        matches!(self, ContainerState::Running { .. })
    }

    pub fn label(&self) -> &'static str {
        match self {
            ContainerState::Unavailable { .. } => "UNAVAILABLE",
            ContainerState::Stopped => "STOPPED",
            ContainerState::Running { .. } => "RUNNING",
            ContainerState::Failed { .. } => "FAILED",
        }
    }

    /// Human-readable detail line for the shell's Android screen.
    pub fn detail(&self) -> String {
        match self {
            ContainerState::Unavailable { reason } => format!("no container rootfs: {reason}"),
            ContainerState::Stopped => "container not started".to_string(),
            ContainerState::Running { pid } => format!("container init running as PID {pid}"),
            ContainerState::Failed { reason } => format!("last start failed: {reason}"),
        }
    }
}

/// Candidate paths for the container's PID 1, in preference order. A rootfs is
/// only usable when one of these exists and is executable.
pub const INIT_CANDIDATES: &[&str] = &["/system/bin/init", "/init", "/sbin/init"];

/// Candidate Android userspace mount sources inside the rootfs.
pub const SYSTEM_MOUNT: &str = "/system";
pub const VENDOR_MOUNT: &str = "/vendor";

/// A planned mount inside the container, kept OS-independent so the plan is
/// unit-testable on the dev host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerMount {
    pub source: String,
    pub target: String,
    pub fstype: Option<String>,
    pub read_only: bool,
    pub no_dev: bool,
    pub no_suid: bool,
    /// Failure aborts the launch when true.
    pub fatal: bool,
}

/// Build the mount plan for a container launch.
///
/// Rationale for each entry:
///  * `/proc` must be a *fresh* procfs mounted after `CLONE_NEWPID`, otherwise
///    the container reads host process information and can escape via
///    `/proc/<pid>/root`.
///  * `/sys` is a read-only sysfs so Android's own hardware discovery works
///    against its own namespace view, but nothing is writable.
///  * `/dev` is a fresh tmpfs mounted WITHOUT MS_NODEV (with NODEV,
///    Android init dies before its first log line — measured; see
///    the evidence doc). Init reuses it and creates the nodes it
///    owns (kmsg/random/urandom); the nodes below are the ones it
///    expects pre-created. The host `/dev` is never bind-mounted in.
///  * `/data`, `/system`, `/vendor` are bind mounts from the container's own
///    storage, so the container can never see the OnuronOS `/system`.
///  * `/dev/input`, `/dev/kmsg`, `/dev/mem`, `/dev/port` are explicitly absent
///    from the plan; `isolation.rs` also rejects them at policy level.
pub fn plan_container_mounts(layout: &ContainerLayout) -> Vec<ContainerMount> {
    let ro = |source: &str, target: &str, fstype: Option<&str>| ContainerMount {
        source: source.to_string(),
        target: target.to_string(),
        fstype: fstype.map(str::to_string),
        read_only: true,
        no_dev: true,
        no_suid: true,
        fatal: false,
    };

    vec![
        ContainerMount {
            source: "proc".into(),
            target: "/proc".into(),
            fstype: Some("proc".into()),
            read_only: false,
            no_dev: true,
            no_suid: true,
            fatal: true,
        },
        ro("sysfs", "/sys", Some("sysfs")),
        // /dev is a tmpfs WITHOUT MS_NODEV. The flag is load-bearing:
        // with NODEV, Android init dies before its first log line
        // (bisected: banner + second stage without NODEV, instant
        // SIGHUP death with it — device opens under /dev fail). Init
        // reuses a pre-mounted tmpfs /dev and creates the nodes it
        // owns there (kmsg/random/urandom — pre-creating those makes
        // its mknod fail EEXIST and aborts first stage, also
        // measured); see create_container_dev_nodes.
        ContainerMount {
            source: "tmpfs".into(),
            target: "/dev".into(),
            fstype: Some("tmpfs".into()),
            read_only: false,
            no_dev: false,
            no_suid: true,
            fatal: true,
        },
        ro("tmpfs", "/tmp", Some("tmpfs")),
        ContainerMount {
            source: layout.system_dir.display().to_string(),
            target: SYSTEM_MOUNT.into(),
            fstype: None,
            read_only: true,
            no_dev: true,
            no_suid: true,
            fatal: false,
        },
        ContainerMount {
            source: layout.vendor_dir.display().to_string(),
            target: VENDOR_MOUNT.into(),
            fstype: None,
            read_only: true,
            no_dev: true,
            no_suid: true,
            fatal: false,
        },
        ContainerMount {
            source: layout.data_dir.display().to_string(),
            target: "/data".into(),
            fstype: None,
            read_only: false,
            no_dev: true,
            no_suid: true,
            fatal: true,
        },
    ]
}

/// Result of inspecting a rootfs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootfsProbe {
    /// A usable Android rootfs: this path is its init.
    Ready { init: PathBuf },
    /// The directory is missing entirely.
    Missing,
    /// The directory exists but has no Android init, so it is not a rootfs.
    NotAnAndroidRootfs,
}

/// Check whether `rootfs` really is a bootable Android container rootfs.
///
/// This deliberately checks for the init binary rather than just the directory:
/// an empty `/data/android/rootfs` created by a setup script is not evidence
/// that Android can run.
pub fn probe_rootfs(rootfs: &Path) -> RootfsProbe {
    if !rootfs.is_dir() {
        return RootfsProbe::Missing;
    }
    for candidate in INIT_CANDIDATES {
        let init = rootfs.join(candidate.trim_start_matches('/'));
        if is_executable(&init) {
            return RootfsProbe::Ready { init };
        }
    }
    RootfsProbe::NotAnAndroidRootfs
}

fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(p) {
            Ok(md) => md.is_file() && md.permissions().mode() & 0o111 != 0,
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

/// The container manager. Holds the real child handle while running.
pub struct ContainerManager {
    pub layout: ContainerLayout,
    pub profile: ContainerProfile,
    state: ContainerState,
    #[cfg(target_os = "linux")]
    child: Option<std::process::Child>,
}

impl ContainerManager {
    pub fn new(layout: ContainerLayout, profile: ContainerProfile) -> Self {
        let probe = probe_rootfs(&layout.rootfs);
        let state = match probe {
            RootfsProbe::Ready { .. } => ContainerState::Stopped,
            RootfsProbe::Missing => ContainerState::Unavailable {
                reason: format!("{} does not exist", layout.rootfs.display()),
            },
            RootfsProbe::NotAnAndroidRootfs => ContainerState::Unavailable {
                reason: format!(
                    "{} has no Android init ({}); install a Waydroid/LineageOS image",
                    layout.rootfs.display(),
                    INIT_CANDIDATES.join(", ")
                ),
            },
        };
        Self {
            layout,
            profile,
            state,
            #[cfg(target_os = "linux")]
            child: None,
        }
    }

    pub fn state(&self) -> &ContainerState {
        &self.state
    }

    /// Refresh `Running` against the real child so a container that died is not
    /// reported as alive.
    pub fn refresh(&mut self) {
        #[cfg(target_os = "linux")]
        {
            if let Some(child) = self.child.as_mut() {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        self.state = ContainerState::Stopped;
                        println!("[nilandroidd] container init exited: {status}");
                        self.child = None;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        self.state = ContainerState::Failed {
                            reason: format!("cannot poll container init: {e}"),
                        };
                        self.child = None;
                    }
                }
            }
        }
    }

    /// Start the container. Performs real namespace isolation and returns an
    /// error describing exactly what is missing when it cannot start.
    pub fn start(&mut self) -> Result<u32, String> {
        self.profile
            .validate_isolation()
            .map_err(|e| format!("isolation profile invalid: {e}"))?;

        let init = match probe_rootfs(&self.layout.rootfs) {
            RootfsProbe::Ready { init } => init,
            RootfsProbe::Missing => {
                let reason = format!("rootfs {} is missing", self.layout.rootfs.display());
                self.state = ContainerState::Unavailable {
                    reason: reason.clone(),
                };
                return Err(reason);
            }
            RootfsProbe::NotAnAndroidRootfs => {
                let reason = format!(
                    "rootfs {} has no Android init binary",
                    self.layout.rootfs.display()
                );
                self.state = ContainerState::Unavailable {
                    reason: reason.clone(),
                };
                return Err(reason);
            }
        };

        if self.state.is_running() {
            return Err("container already running".to_string());
        }

        #[cfg(target_os = "linux")]
        {
            let child = spawn_container(&self.layout, &self.profile, &init)?;
            let pid = child.id();
            self.child = Some(child);
            self.state = ContainerState::Running { pid };
            Ok(pid)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = init;
            Err(
                "Android containers require Linux namespaces; not available on this host"
                    .to_string(),
            )
        }
    }

    /// Stop the container by signalling its init process group.
    pub fn stop(&mut self) -> Result<(), String> {
        #[cfg(target_os = "linux")]
        {
            if let Some(mut child) = self.child.take() {
                let pid = child.id() as i32;
                // Signal the whole process group: the container init forks the
                // Android userspace, and killing only PID 1 orphans the rest.
                // SAFETY: killpg is a plain syscall on a pid we spawned.
                unsafe {
                    libc::kill(-pid, libc::SIGTERM);
                }
                // Give the container a moment to shut down cleanly, then force.
                for _ in 0..50 {
                    match child.try_wait() {
                        Ok(Some(_)) => {
                            self.state = ContainerState::Stopped;
                            return Ok(());
                        }
                        Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
                        Err(_) => break,
                    }
                }
                let _ = child.kill();
                let _ = child.wait();
                self.state = ContainerState::Stopped;
                return Ok(());
            }
            self.state = ContainerState::Stopped;
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.state = ContainerState::Stopped;
            Ok(())
        }
    }

    /// Status line used by the shell's Android screen and the IPC status reply.
    pub fn status_line(&self) -> String {
        format!(
            "{} — {} (isolation: {}, SELinux: {})",
            self.state.label(),
            self.state.detail(),
            if self.profile.namespaces.mount_namespace {
                "namespaces on"
            } else {
                "namespaces OFF"
            },
            self.profile.selinux_context
        )
    }
}

/// Launch the container's init under real namespace + cgroup isolation.
#[cfg(target_os = "linux")]
fn spawn_container(
    layout: &ContainerLayout,
    profile: &ContainerProfile,
    init: &Path,
) -> Result<std::process::Child, String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    for dir in [
        &layout.data_dir,
        &layout.system_dir,
        &layout.vendor_dir,
        &layout.runtime_dir,
    ] {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }

    // Cross-check the mount plan against the device policy before doing any
    // privileged work: a plan that would expose a forbidden node is a bug, and
    // it must be caught before namespaces are created, not after.
    for m in plan_container_mounts(layout) {
        if !profile.is_device_permitted(Path::new(&m.source)) && m.source.starts_with("/dev") {
            return Err(format!(
                "refusing to mount forbidden device source {} into the container",
                m.source
            ));
        }
    }

    // Namespace isolation happens in the forked child (pre_exec), NOT in this
    // daemon: unsharing here would move the daemon itself into the container's
    // namespaces, making container root == host root. The child unshares
    // PID/mount/IPC/UTS/NET/USER namespaces and writes its own uid/gid map so
    // the container's root is scoped to that user namespace.
    let rootfs = layout.rootfs.clone();
    let plan = plan_container_mounts(layout);
    let old_root = rootfs.join(".onuron-old-root");
    let hostname = format!("onuron-android-{}", std::process::id() % 1000);

    // Exec the init by its path *inside* the container: after pivot_root the
    // host-absolute path does not resolve any more.
    let init_in_container = container_path(&rootfs, init);

    let mut cmd = Command::new(&init_in_container);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .env("ANDROID_ROOT", SYSTEM_MOUNT)
        .env("ANDROID_DATA", "/data")
        .env("PATH", "/system/bin:/system/xbin:/vendor/bin")
        // put the container init in its own process group so stop() can signal
        // the whole group at once
        .process_group(0);

    let rootfs_for_child = rootfs.clone();
    let old_root_for_child = old_root.clone();
    let plan_for_child = plan.clone();
    let hostname_for_child = hostname.clone();
    let system_dir_for_child = layout.system_dir.clone();

    unsafe {
        cmd.pre_exec(move || {
            use nix::sched::{unshare, CloneFlags};
            use nix::sys::wait::{waitpid, WaitStatus};
            use nix::unistd::{fork, ForkResult};

            // Report the failing stage from inside the child: std turns any
            // pre_exec error into a generic message in the parent, which hides
            // exactly what the container setup could not do.
            let fail = |stage: &str, err: String| {
                eprintln!("[nilandroidd] container setup failed at {stage}: {err}");
                std::io::Error::other(format!("{stage}: {err}"))
            };

            // ── Phase 1: root switch while still privileged ────────────────
            //
            // Order matters on mainline kernels: when a mount namespace is
            // created *inside* a new user namespace, copy_mnt_ns() marks every
            // inherited mount MNT_LOCKED, a bind of those mounts inherits the
            // flag, and pivot_root() refuses a locked new root with EINVAL.
            // The root switch therefore happens first, as root; the user
            // namespace is entered only afterwards, once no further mounting of
            // inherited paths is needed.
            let mount_ns = CloneFlags::CLONE_NEWNS
                | CloneFlags::CLONE_NEWIPC
                | CloneFlags::CLONE_NEWUTS
                | CloneFlags::CLONE_NEWNET;
            unshare(mount_ns).map_err(|e| fail("unshare(mount/ipc/uts/net)", e.to_string()))?;
            nix::mount::mount(
                None::<&str>,
                "/",
                None::<&str>,
                nix::mount::MsFlags::MS_REC | nix::mount::MsFlags::MS_PRIVATE,
                None::<&str>,
            )
            .map_err(|e| fail("make-rprivate", e.to_string()))?;

            // Bind mounts resolve against the host root, so they precede pivot.
            apply_bind_mounts(&plan_for_child, &rootfs_for_child)
                .map_err(|e| fail("bind mounts", e.clone()))?;
            // Flattened-APEX pre-binds: on a real device first-stage
            // init mounts the runtime APEX before second-stage
            // early-init runs linkerconfig through the
            // /apex/com.android.runtime path. Mirror that here:
            // bind each flattened APEX dir from <system_dir>/apex
            // onto <rootfs>/apex/<name> before pivot, in the
            // namespace container init starts in; apexd-bootstrap
            // re-binds the same targets later. (The run-7 failure
            // of update_linker_config itself turned out to be the
            // missing devpts/ptmx below, but the pre-bind is still
            // what device parity does and the host probe verifies
            // the binds are visible to container PID 1 after
            // pivot.) The source is layout.system_dir, NOT
            // rootfs.parent()/system: in the bring-up harness the
            // rootfs tree's own apex/ dir is an empty mount-point
            // dir and the payloads live under system_dir/apex
            // (the first attempt silently bound nothing).
            let apex_src_root = system_dir_for_child.join("apex");
            match std::fs::read_dir(&apex_src_root) {
                Ok(entries) => {
                    let mut bound = 0usize;
                    for entry in entries.flatten() {
                        let src = entry.path();
                        if !src.is_dir() {
                            continue;
                        }
                        let dst = rootfs_for_child
                            .join("apex")
                            .join(entry.file_name());
                        let _ = std::fs::create_dir_all(&dst);
                        match nix::mount::mount(
                            Some(src.as_os_str()),
                            dst.as_os_str(),
                            None::<&str>,
                            nix::mount::MsFlags::MS_BIND,
                            None::<&str>,
                        ) {
                            Ok(()) => bound += 1,
                            Err(e) => eprintln!(
                                "[nilandroidd] warning: apex pre-bind {} -> {} failed: {e}",
                                src.display(),
                                dst.display()
                            ),
                        }
                    }
                    eprintln!(
                        "[nilandroidd] apex pre-bind: {bound} flattened APEX dirs bound from {}",
                        apex_src_root.display()
                    );
                }
                Err(e) => eprintln!(
                    "[nilandroidd] warning: cannot list flattened APEX source {}: {e} \
                     (container will lack /apex payloads)",
                    apex_src_root.display()
                ),
            }
            enter_container_root(&rootfs_for_child, &old_root_for_child)
                .map_err(|e| fail("pivot_root/root setup", e))?;
            // procfs is the exception: it must be mounted in the new PID
            // namespace (phase 2), or the container would see host processes.
            apply_virtual_mounts(&plan_for_child, false)
                .map_err(|e| fail("virtual mounts", e))?;
            nix::unistd::sethostname(&hostname_for_child)
                .map_err(|e| fail("sethostname", e.to_string()))?;

            // ── Phase 2: scope the container, then give it PID 1 ───────────
            //
            // Fail closed by default: without a user namespace the container's
            // root would be host root. Bring-up images that cannot provide
            // user namespaces may opt into the degraded mode explicitly, and
            // the container manager says so out loud.
            match unshare(CloneFlags::CLONE_NEWUSER) {
                Ok(()) => {
                    // Identity mapping keeps uid 0 usable inside but scoped.
                    let _ = std::fs::write("/proc/self/setgroups", "deny");
                    let _ = std::fs::write("/proc/self/uid_map", "0 0 1\n");
                    let _ = std::fs::write("/proc/self/gid_map", "0 0 1\n");
                }
                Err(e) => {
                    if std::env::var_os("ONURON_ANDROID_ALLOW_NO_USERNS").is_some() {
                        eprintln!(
                            "[nilandroidd] WARNING: user namespaces unavailable ({e}); \
                             container runs with HOST ROOT — bring-up mode only"
                        );
                    } else {
                        let max_ns = std::fs::read_to_string("/proc/sys/user/max_user_namespaces")
                            .map(|value| value.trim().to_string())
                            .unwrap_or_else(|_| "unreadable".to_string());
                        let release = std::fs::read_to_string("/proc/sys/kernel/osrelease")
                            .map(|value| value.trim().to_string())
                            .unwrap_or_default();
                        return Err(fail(
                            "unshare(user)",
                            format!(
                                "{e} (kernel={release}, max_user_namespaces={max_ns}; the compatibility \
                                 kernel must enable user namespaces; set \
                                 ONURON_ANDROID_ALLOW_NO_USERNS=1 only for bring-up)"
                            ),
                        ));
                    }
                }
            }
            // A mount namespace owned by this user namespace; the inherited
            // tree is locked now, which is exactly what stops the container
            // from remounting its way out.
            unshare(CloneFlags::CLONE_NEWNS)
                .map_err(|e| fail("unshare(mount, owned)", e.to_string()))?;

            // A PID namespace applies to *children*, so unshare and fork: the
            // child is the container init (PID 1 in the new ns); the parent is
            // a shim that waits and mirrors the exit status, so the manager's
            // `Child` still tracks the container's real lifetime.
            unshare(CloneFlags::CLONE_NEWPID)
                .map_err(|e| fail("unshare(pid)", e.to_string()))?;
            match fork() {
                Ok(ForkResult::Parent { child }) => {
                    let code = loop {
                        match waitpid(child, None) {
                            Ok(WaitStatus::Exited(_, code)) => break code,
                            Ok(WaitStatus::Signaled(_, signal, _)) => break 128 + signal as i32,
                            Ok(_) => continue,
                            Err(nix::errno::Errno::EINTR) => continue,
                            Err(_) => break 1,
                        }
                    };
                    libc::_exit(code);
                }
                Ok(ForkResult::Child) => {}
                Err(e) => return Err(fail("fork", e.to_string())),
            }

            // Fresh procfs, now that this process is PID 1 in the new
            // namespace and the mount namespace belongs to its user namespace.
            mount_procfs().map_err(|e| fail("mount /proc", e))?;
            create_container_dev_nodes();
            Ok(())
        });
    }

    let child = cmd
        .spawn()
        .map_err(|e| format!("cannot start container init {}: {e}", init.display()))?;

    // Apply cgroup v2 resource limits to the real container PID.
    attach_container_cgroup(&child.id());
    Ok(child)
}

/// Translate a host path under `rootfs` into the path the container sees after
/// `pivot_root`. Exec targets and `put_old` both need this: the host-absolute
/// form stops resolving the moment the root is pivoted.
fn container_path(rootfs: &Path, host_path: &Path) -> PathBuf {
    host_path
        .strip_prefix(rootfs)
        .map(|rest| Path::new("/").join(rest))
        .unwrap_or_else(|_| host_path.to_path_buf())
}

#[cfg(target_os = "linux")]
fn enter_container_root(rootfs: &Path, old_root: &Path) -> Result<(), String> {
    use nix::unistd::{chdir, chroot, pivot_root};

    std::fs::create_dir_all(old_root).map_err(|e| format!("mkdir {}: {e}", old_root.display()))?;

    // Bind the rootfs onto itself so it becomes a mount point that pivot_root
    // can move onto.
    nix::mount::mount(
        Some(rootfs),
        rootfs,
        None::<&str>,
        nix::mount::MsFlags::MS_REC | nix::mount::MsFlags::MS_BIND,
        None::<&str>,
    )
    .map_err(|e| format!("bind rootfs: {e}"))?;

    let first = pivot_root(rootfs, old_root);
    if first.is_err() {
        // pivot_root() refuses when the *path root* is the mount-namespace
        // root, because it must move the old root under put_old. An initramfs
        // boot has exactly that shape (the kernel's rootfs mount is
        // self-parented), so the syscall returns EINVAL. Bind the current root
        // onto an anchor and chroot into it: the path root gains a parent
        // without changing the tree. Only done when the direct call failed, so
        // a normal root keeps the simpler path (and can still create a user
        // namespace afterwards).
        let anchor = Path::new("/run/onuron-root-anchor");
        std::fs::create_dir_all(anchor).map_err(|e| format!("mkdir {}: {e}", anchor.display()))?;
        nix::mount::mount(
            Some("/"),
            anchor,
            None::<&str>,
            nix::mount::MsFlags::MS_REC | nix::mount::MsFlags::MS_BIND,
            None::<&str>,
        )
        .map_err(|e| format!("bind root anchor: {e}"))?;
        chroot(anchor).map_err(|e| format!("chroot anchor: {e}"))?;
        chdir("/").map_err(|e| format!("chdir / after anchor: {e}"))?;
        if let Err(e) = pivot_root(rootfs, old_root) {
            return Err(format!(
                "pivot_root: {e} (direct attempt: {})",
                first
                    .err()
                    .map(|value| value.to_string())
                    .unwrap_or_default()
            ));
        }
    }

    // After pivot_root the old root is reachable at put_old *inside* the new
    // root, not at its host path. Using the host path here silently skipped the
    // detach and left the host root mounted inside the container.
    let put_old = container_path(rootfs, old_root);
    if let Err(e) = nix::mount::umount2(&put_old, nix::mount::MntFlags::MNT_DETACH) {
        eprintln!(
            "[nilandroidd] warning: old-root detach failed at {}: {e}",
            put_old.display()
        );
    }

    // chdir("/") is mandatory: a retained CWD under the old root would let the
    // process walk back out of the container with relative `..`.
    chdir("/").map_err(|e| format!("chdir /: {e}"))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn apply_bind_mounts(plan: &[ContainerMount], rootfs: &Path) -> Result<(), String> {
    use nix::mount::{mount, MsFlags};

    // Bind mounts are resolved against the host root, so they must happen before
    // pivot_root. Mount them at `<rootfs>/<target>` so they appear at the
    // container path once the root is pivoted.
    for m in plan.iter().filter(|m| m.fstype.is_none()) {
        let target = rootfs.join(m.target.trim_start_matches('/'));
        if std::fs::create_dir_all(&target).is_err() {
            if m.fatal {
                return Err(format!("cannot create mount point {}", target.display()));
            }
            continue;
        }

        let mut flags = MsFlags::MS_BIND;
        if m.no_dev {
            flags |= MsFlags::MS_NODEV;
        }
        if m.no_suid {
            flags |= MsFlags::MS_NOSUID;
        }

        match mount(
            Some(m.source.as_str()),
            &target,
            None::<&str>,
            flags,
            None::<&str>,
        ) {
            Ok(()) => {
                // The kernel ignores MS_RDONLY on the initial bind mount, so a
                // second remount is required to actually make /system and
                // /vendor read-only.
                if m.read_only {
                    let remount_flags = MsFlags::MS_REMOUNT
                        | MsFlags::MS_BIND
                        | MsFlags::MS_RDONLY
                        | MsFlags::MS_NOSUID
                        | MsFlags::MS_NODEV;
                    if let Err(e) = mount(
                        Some(m.source.as_str()),
                        &target,
                        None::<&str>,
                        remount_flags,
                        None::<&str>,
                    ) {
                        eprintln!(
                            "[nilandroidd] warning: read-only remount of {} failed: {e}",
                            m.target
                        );
                    }
                }
            }
            Err(e) if !m.fatal => {
                eprintln!(
                    "[nilandroidd] optional bind {} on {} failed: {e}",
                    m.source,
                    target.display()
                );
            }
            Err(e) => {
                return Err(format!("bind {} on {}: {e}", m.source, target.display()));
            }
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn apply_virtual_mounts(plan: &[ContainerMount], include_proc: bool) -> Result<(), String> {
    use nix::mount::{mount, MsFlags};

    // Virtual filesystems have no host source path. Everything except procfs
    // can be mounted right after pivot_root; procfs is mounted later, inside
    // the new PID namespace, so the container only sees its own processes.
    for m in plan
        .iter()
        .filter(|m| m.fstype.is_some())
        .filter(|m| include_proc || m.fstype.as_deref() != Some("proc"))
    {
        if std::fs::create_dir_all(&m.target).is_err() && std::fs::metadata(&m.target).is_err() {
            if m.fatal {
                return Err(format!("cannot create mount point {}", m.target));
            }
            continue;
        }

        let mut flags = MsFlags::empty();
        if m.read_only {
            flags |= MsFlags::MS_RDONLY;
        }
        if m.no_dev {
            flags |= MsFlags::MS_NODEV;
        }
        if m.no_suid {
            flags |= MsFlags::MS_NOSUID;
        }

        match mount(
            Some(m.source.as_str()),
            m.target.as_str(),
            m.fstype.as_deref(),
            flags,
            None::<&str>,
        ) {
            Ok(()) => {}
            Err(e) if !m.fatal => {
                eprintln!(
                    "[nilandroidd] optional mount {} on {} failed: {e}",
                    m.source, m.target
                );
            }
            Err(e) => return Err(format!("mount {} on {}: {e}", m.source, m.target)),
        }
    }
    Ok(())
}

/// Fresh procfs at `/proc` (called in the container's PID namespace).
#[cfg(target_os = "linux")]
fn mount_procfs() -> Result<(), String> {
    use nix::mount::{mount, MsFlags};

    std::fs::create_dir_all("/proc").map_err(|e| format!("mkdir /proc: {e}"))?;
    mount(
        Some("proc"),
        "/proc",
        Some("proc"),
        MsFlags::MS_NODEV | MsFlags::MS_NOSUID,
        None::<&str>,
    )
    .map_err(|e| format!("mount proc: {e}"))
}

/// Create the `/dev` entries Android init expects to find on its
/// tmpfs (called in the PID-1 child, after `/proc` is mounted).
/// Non-fatal by design: a missing node is logged and the launch
/// continues — the mount plan stays the fatal path.
///
/// Deliberately NOT created: kmsg/random/urandom. First-stage init
/// creates those itself (measured: pre-creating them makes its
/// mknod fail with EEXIST, which it counts as first-stage errors
/// and aborts). null/zero/full and the binder devices are expected
/// pre-created (Waydroid's LXC config mounts the same set) and init
/// does not create them.
#[cfg(target_os = "linux")]
fn create_container_dev_nodes() {
    use nix::mount::{mount, MsFlags};
    use nix::sys::stat::{makedev, mknod, Mode, SFlag};

    let node = |path: &str, major: u64, minor: u64, mode: u32| {
        let _ = std::fs::remove_file(path);
        match mknod(
            path,
            SFlag::S_IFCHR,
            Mode::from_bits_truncate(mode),
            makedev(major, minor),
        ) {
            Ok(()) => {}
            Err(e) => eprintln!("[nilandroidd] warning: cannot create {path}: {e}"),
        }
    };
    node("/dev/null", 1, 3, 0o666);
    node("/dev/zero", 1, 5, 0o666);
    node("/dev/full", 1, 7, 0o666);

    // devpts + ptmx: init's update_linker_config / perform_apex_config
    // builtins run the linkerconfig binary through a logwrapper pty,
    // and openpty() needs /dev/ptmx. The container's first stage is a
    // no-op, so the devpts mount a real first stage (or devtmpfs)
    // provides never happens — measured in QEMU: "logwrapper: Cannot
    // create parent ptty" and both builtins fail with ENOENT before
    // exec, so no default ld.config.txt is generated and APEX libs
    // stay unlinkable. Waydroid's LXC config mounts devpts the same
    // way. ptmxmode=0666: the pty users are init children under
    // assorted uids. No gid= option: inside the container user
    // namespace gid 5 is unmapped and devpts rejects the mount
    // with EINVAL (measured on the host probe).
    let _ = std::fs::create_dir_all("/dev/pts");
    match nix::mount::mount(
        Some("devpts"),
        "/dev/pts",
        Some("devpts"),
        nix::mount::MsFlags::empty(),
        Some("mode=620,ptmxmode=0666"),
    ) {
        Ok(()) => {
            let _ = std::fs::remove_file("/dev/ptmx");
            if let Err(e) = std::os::unix::fs::symlink("/dev/pts/ptmx", "/dev/ptmx") {
                eprintln!("[nilandroidd] warning: cannot symlink /dev/ptmx: {e}");
            }
        }
        Err(e) => eprintln!("[nilandroidd] warning: cannot mount devpts on /dev/pts: {e}"),
    }

    // Loop + device-mapper control for apexd: APEX payloads mount via
    // loop + dm-verity (measured: without loop nodes and dm-verity in
    // the kernel, non-flattened APEXs never mount and their libs are
    // missing). Loop backing files resolve inside the container
    // rootfs; dm device names are apex-owned ("apex-..."). This is
    // the standard Android container device set (Waydroid passes the
    // same class of nodes) — loop exhaustion is bounded by the
    // kernel's fixed minor count.
    let _ = std::fs::create_dir_all("/dev/mapper");
    node("/dev/loop-control", 10, 237, 0o660);
    node("/dev/mapper/control", 10, 236, 0o660);
    for i in 0..8 {
        let path = format!("/dev/loop{i}");
        let _ = std::fs::remove_file(&path);
        if let Err(e) = mknod(
            path.as_str(),
            SFlag::S_IFBLK,
            Mode::from_bits_truncate(0o660),
            makedev(7, i),
        ) {
            eprintln!("[nilandroidd] warning: cannot create {path}: {e}");
        }
    }

    // Binder devices: mount binderfs, then bind-mount its device files
    // onto /dev where Android expects them. The /run/binderfs mount
    // itself stays reachable inside the container (harmless).
    let binderfs_dir = "/run/binderfs";
    let _ = std::fs::create_dir_all(binderfs_dir);
    // The binderfs filesystem type is registered as "binder" (the
    // compat probe mounts it the same way); "binderfs" returns ENODEV.
    match mount(
        Some("binder"),
        binderfs_dir,
        Some("binder"),
        MsFlags::empty(),
        None::<&str>,
    ) {
        Ok(()) => {
            for name in ["binder", "hwbinder", "vbinder"] {
                let src = format!("{binderfs_dir}/{name}");
                let dst = format!("/dev/{name}");
                if !Path::new(&src).exists() {
                    eprintln!("[nilandroidd] warning: binderfs has no {name} device");
                    continue;
                }
                let _ = std::fs::write(&dst, b"");
                if let Err(e) = mount(
                    Some(src.as_str()),
                    dst.as_str(),
                    None::<&str>,
                    MsFlags::MS_BIND,
                    None::<&str>,
                ) {
                    eprintln!("[nilandroidd] warning: cannot bind {src} to {dst}: {e}");
                    continue;
                }
                // binderfs device inodes are created 0600 (owner-only);
                // servicemanager runs as uid 1000 and gets EACCES
                // opening /dev/binder without this (measured). chmod
                // the bound file (same inode as the binderfs source).
                use std::os::unix::fs::PermissionsExt;
                if let Err(e) =
                    std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o666))
                {
                    eprintln!("[nilandroidd] warning: cannot chmod {dst}: {e}");
                }
            }
        }
        Err(e) => eprintln!(
            "[nilandroidd] warning: binderfs mount failed ({e}); container has no binder devices"
        ),
    }
}

#[cfg(target_os = "linux")]
fn attach_container_cgroup(pid: &u32) {
    use std::path::Path as P;
    let root = P::new("/sys/fs/cgroup");
    if !nilrt::cgroup::is_cgroup_v2_available(root) {
        eprintln!("[nilandroidd] cgroup v2 unavailable; container limits not applied");
        return;
    }
    let limits = nilrt::cgroup::CgroupLimits {
        // Android needs far more than a native app: a full framework plus apps.
        memory_max_bytes: Some(3 * 1024 * 1024 * 1024),
        memory_high_bytes: Some(2560 * 1024 * 1024),
        pids_max: Some(4096),
        cpu_weight: Some(200),
    };
    match nilrt::cgroup::create_app_cgroup(root, "onuron.slice", "android", &limits) {
        Ok(dir) => {
            if let Err(e) = nilrt::cgroup::attach_pid_to_cgroup(&dir, *pid) {
                eprintln!("[nilandroidd] cgroup attach failed: {e}");
            } else {
                println!(
                    "[nilandroidd] container PID {pid} attached to cgroup {}",
                    dir.display()
                );
            }
            // With the PID-namespace shim, the container init is the shim's
            // child; cgroup membership is not inherited retroactively, so move
            // that process too when it is already visible.
            let children = format!("/proc/{pid}/task/{pid}/children");
            if let Ok(list) = std::fs::read_to_string(&children) {
                if let Some(child_pid) = list
                    .split_whitespace()
                    .next()
                    .and_then(|value| value.parse::<u32>().ok())
                {
                    if let Err(e) = nilrt::cgroup::attach_pid_to_cgroup(&dir, child_pid) {
                        eprintln!("[nilandroidd] container init cgroup attach failed: {e}");
                    }
                }
            }
        }
        Err(e) => eprintln!("[nilandroidd] cgroup setup failed: {e}"),
    }
}

/// Shared manager handle used by the IPC server and the status endpoint.
pub type SharedManager = Arc<Mutex<ContainerManager>>;

pub fn shared_manager(layout: ContainerLayout, profile: ContainerProfile) -> SharedManager {
    Arc::new(Mutex::new(ContainerManager::new(layout, profile)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_reports_missing_for_absent_rootfs() {
        let p = Path::new("/definitely/not/a/rootfs/onuron-test");
        assert_eq!(probe_rootfs(p), RootfsProbe::Missing);
    }

    #[test]
    fn probe_rejects_a_directory_without_android_init() {
        let dir = std::env::temp_dir().join(format!("onuron_empty_rootfs_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        assert_eq!(probe_rootfs(&dir), RootfsProbe::NotAnAndroidRootfs);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn probe_accepts_a_rootfs_with_an_executable_init() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("onuron_real_rootfs_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("system/bin")).unwrap();
        let init = dir.join("system/bin/init");
        std::fs::write(&init, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&init, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(
            probe_rootfs(&dir),
            RootfsProbe::Ready { init: init.clone() }
        );

        // A non-executable init is not a usable rootfs.
        std::fs::set_permissions(&init, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(probe_rootfs(&dir), RootfsProbe::NotAnAndroidRootfs);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manager_reports_unavailable_when_no_rootfs_exists() {
        let layout = ContainerLayout {
            rootfs: PathBuf::from("/definitely/not/a/rootfs/onuron-test"),
            ..Default::default()
        };
        let mgr = ContainerManager::new(layout, ContainerProfile::default());
        match mgr.state() {
            ContainerState::Unavailable { reason } => {
                assert!(reason.contains("does not exist"));
            }
            other => panic!("expected Unavailable, got {other:?}"),
        }
        // And it must refuse to claim a start happened.
        let mut mgr = mgr;
        assert!(mgr.start().is_err());
        assert!(!mgr.state().is_running());
    }

    #[test]
    fn mount_plan_never_exposes_host_input_or_kernel_devices() {
        let layout = ContainerLayout::default();
        let plan = plan_container_mounts(&layout);
        let targets: Vec<&str> = plan.iter().map(|m| m.target.as_str()).collect();

        // The container gets its own /dev tmpfs, never the host's /dev.
        // It must NOT carry MS_NODEV (init dies before its first log
        // line with it — measured) and the host /dev is never a source.
        assert!(targets.contains(&"/dev"));
        let dev_entry = plan.iter().find(|m| m.target == "/dev").unwrap();
        assert!(!dev_entry.no_dev, "/dev tmpfs must allow device opens");
        assert!(!plan.iter().any(|m| m.source == "/dev"));

        // No plan entry may source or target a forbidden device.
        for m in &plan {
            for forbidden in ["/dev/input", "/dev/kmsg", "/dev/mem", "/dev/port"] {
                assert!(
                    !m.target.starts_with(forbidden),
                    "plan must not expose {forbidden}"
                );
                assert!(
                    !m.source.starts_with(forbidden),
                    "plan must not source {forbidden}"
                );
            }
        }
    }

    #[test]
    fn mount_plan_isolates_system_and_data_from_the_host() {
        let layout = ContainerLayout::default();
        let plan = plan_container_mounts(&layout);

        let system = plan.iter().find(|m| m.target == "/system").unwrap();
        assert_eq!(system.source, layout.system_dir.display().to_string());
        assert!(system.read_only, "/system must be read-only");
        // Critically, it must not be the host's /system.
        assert_ne!(system.source, "/system");

        let data = plan.iter().find(|m| m.target == "/data").unwrap();
        assert_eq!(data.source, layout.data_dir.display().to_string());
        assert_ne!(
            data.source, "/data",
            "container /data must not be the host /data"
        );

        // /proc must be fatal-if-unmounted: without a fresh procfs the container
        // can read host process state.
        let proc_mount = plan.iter().find(|m| m.target == "/proc").unwrap();
        assert!(proc_mount.fatal);
        assert_eq!(proc_mount.fstype.as_deref(), Some("proc"));
    }

    #[test]
    fn container_path_strips_the_rootfs_prefix() {
        let rootfs = Path::new("/data/android/rootfs");
        assert_eq!(
            container_path(rootfs, Path::new("/data/android/rootfs/system/bin/init")),
            Path::new("/system/bin/init")
        );
        assert_eq!(
            container_path(rootfs, Path::new("/data/android/rootfs/.onuron-old-root")),
            Path::new("/.onuron-old-root")
        );
        // A path outside the rootfs is left alone rather than mangled.
        assert_eq!(
            container_path(rootfs, Path::new("/elsewhere/init")),
            Path::new("/elsewhere/init")
        );
    }

    #[test]
    fn container_state_labels_are_stable() {
        assert_eq!(ContainerState::Stopped.label(), "STOPPED");
        assert_eq!(ContainerState::Running { pid: 7 }.label(), "RUNNING");
        assert!(ContainerState::Running { pid: 7 }.is_running());
        assert!(!ContainerState::Stopped.is_running());
        assert!(ContainerState::Failed { reason: "x".into() }
            .detail()
            .contains("x"));
    }
}
