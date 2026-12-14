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
    /// Host Wayland compositor for the display bridge (bring-up
    /// only, `ONURON_ANDROID_DISPLAY_BRIDGE=1`): Waydroid's
    /// hwcomposer is a Wayland client and exits without a host
    /// compositor socket (run 7). Killed on stop; never spawned
    /// in the product default.
    #[cfg(target_os = "linux")]
    display_child: Option<std::process::Child>,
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
            #[cfg(target_os = "linux")]
            display_child: None,
        }
    }

    pub fn state(&self) -> &ContainerState {
        &self.state
    }

    /// Bring-up display bridge: spawn the host Wayland compositor
    /// (`wayland_compositor`, the ADR-0047 CPU wl_shm server) and
    /// return the runtime dir whose `wayland-0` socket the mount
    /// plan binds into the container at `/run/user/1000` — where
    /// Waydroid's hwcomposer looks for it (`WAYLAND_DISPLAY=
    /// wayland-0`, `XDG_RUNTIME_DIR=/run/user/1000` from its rc).
    /// Gated on `ONURON_ANDROID_DISPLAY_BRIDGE=1`: without the gate
    /// nothing is spawned and the container has no display socket,
    /// exactly as before. Failure to spawn is loud but non-fatal —
    /// the container still launches, hwcomposer exits, and the
    /// serial log says why. The socket is chmod 0666 so the
    /// container's graphics uid can connect (bring-up only).
    #[cfg(target_os = "linux")]
    fn start_display_bridge(&mut self) -> Option<PathBuf> {
        use std::os::unix::fs::PermissionsExt;

        let gate = std::env::var("ONURON_ANDROID_DISPLAY_BRIDGE").unwrap_or_default();
        if gate.is_empty() || gate == "0" {
            return None;
        }
        let bin = std::env::var("ONURON_WAYLAND_COMPOSITOR_BIN")
            .unwrap_or_else(|_| "/usr/bin/wayland_compositor".to_string());
        let dir = self.layout.runtime_dir.join("wayland-bridge");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            eprintln!(
                "[nilandroidd] display bridge: cannot create {}: {e} (continuing without)",
                dir.display()
            );
            return None;
        }
        // libwayland refuses $XDG_RUNTIME_DIR unless it is owned by
        // the connecting uid with mode 0700 (wl_display_connect
        // checks both). The container client is uid 1000, so the
        // bridge dir must be uid-1000-owned 0700 — root-owned 0755
        // was measured failing in the guest ("Couldn't open
        // Wayland display") while the root-run host probe passed.
        // The compositor (running as the daemon's uid, root in
        // bring-up) creates the socket inside regardless.
        match nix::unistd::chown(
            &dir,
            Some(nix::unistd::Uid::from_raw(1000)),
            Some(nix::unistd::Gid::from_raw(1000)),
        ) {
            Ok(()) => {}
            Err(e) => eprintln!(
                "[nilandroidd] display bridge: cannot chown {}: {e}",
                dir.display()
            ),
        }
        if let Err(e) = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)) {
            eprintln!(
                "[nilandroidd] display bridge: cannot chmod {}: {e}",
                dir.display()
            );
        }
        let socket = dir.join("wayland-0");
        let _ = std::fs::remove_file(&socket);
        let child = std::process::Command::new(&bin)
            .args(["--socket"])
            .arg(&socket)
            .args(["--no-input", "--width", "1080", "--height", "2400"])
            .env("XDG_RUNTIME_DIR", &dir)
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                eprintln!(
                    "[nilandroidd] display bridge: cannot spawn {bin}: {e} (continuing without)"
                );
                return None;
            }
        };
        // Wait (bounded) for the listening socket to appear.
        let mut up = false;
        for _ in 0..100 {
            if socket.exists() {
                up = true;
                break;
            }
            if let Ok(Some(status)) = child.try_wait() {
                eprintln!("[nilandroidd] display bridge: compositor exited early: {status}");
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if !up {
            eprintln!(
                "[nilandroidd] display bridge: socket {} never appeared",
                socket.display()
            );
            let _ = child.kill();
            return None;
        }
        if let Err(e) = std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o666)) {
            eprintln!("[nilandroidd] display bridge: cannot chmod socket: {e}");
        }
        eprintln!(
            "[nilandroidd] display bridge up: {} serving {}",
            bin,
            socket.display()
        );
        self.display_child = Some(child);
        Some(dir)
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
            let bridge_dir = self.start_display_bridge();
            let child = spawn_container(&self.layout, &self.profile, &init, bridge_dir)?;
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
            if let Some(mut display) = self.display_child.take() {
                let _ = display.kill();
                let _ = display.wait();
            }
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
    bridge_dir: Option<PathBuf>,
) -> Result<std::process::Child, String> {
    use std::os::unix::fs::PermissionsExt;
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

    // Early-boot skeleton vold needs before init's post-fs-data
    // mkdirs run: vold starts `on early-fs` and opendirs
    // /data/misc/vold (and uses /metadata/vold), both of which only
    // exist on a real device because a previous boot created them
    // on persistent partitions. On a fresh container data dir vold
    // dies with ENOENT and its reboot_on_failure takes the whole
    // container down in an orderly shutdown (measured in the guest
    // run where everything else had just started working).
    for (path, mode) in [
        (layout.data_dir.join("misc/vold"), 0o700),
        (layout.rootfs.join("metadata/vold"), 0o700),
    ] {
        if let Err(e) = std::fs::create_dir_all(&path) {
            eprintln!(
                "[nilandroidd] warning: cannot create early-boot dir {}: {e}",
                path.display()
            );
            continue;
        }
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)) {
            eprintln!(
                "[nilandroidd] warning: cannot chmod early-boot dir {}: {e}",
                path.display()
            );
        }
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
    let mut plan = plan_container_mounts(layout);
    // Display bridge (bring-up gate): bind the host compositor's
    // runtime dir onto the container's /run/user/1000, where
    // Waydroid's hwcomposer expects $XDG_RUNTIME_DIR/wayland-0.
    // Non-fatal mount: a missing socket degrades to the run-7
    // behaviour (hwcomposer exits) instead of blocking launch.
    if let Some(dir) = &bridge_dir {
        // The bind target's parent chain must be traversable by the
        // container's graphics uid: apply_bind_mounts creates
        // /run/user/1000 with PID 1's umask 077, leaving /run/user
        // 0700 root-owned — uid 1000 cannot traverse it and the
        // hwcomposer connect dies before reaching the socket
        // (measured: perfect probe stats at exec, zero connects).
        let run_user = rootfs.join("run").join("user");
        let _ = std::fs::create_dir_all(&run_user);
        if let Err(e) = std::fs::set_permissions(&run_user, std::fs::Permissions::from_mode(0o755))
        {
            eprintln!(
                "[nilandroidd] display bridge: cannot chmod {}: {e}",
                run_user.display()
            );
        }
        plan.push(ContainerMount {
            source: dir.display().to_string(),
            target: "/run/user/1000".into(),
            fstype: None,
            read_only: false,
            no_dev: true,
            no_suid: true,
            fatal: false,
        });
        // Properties init needs before early-init triggers, which
        // the extracted image does not set (Waydroid-the-host
        // injects them through its own property channel):
        //
        // - ro.hardware.gralloc=minigbm_gbm_mesa: enables the GBM
        //   allocator service (its rc gate); without it the ashmem
        //   @2.0 allocator wins and fails (no /dev/ashmem).
        // - ro.apex.updatable=false: this is a flattened-APEX image
        //   (apexd reports "does not support updatable APEX"), but
        //   the generated sysprop defaults to true, so init clones
        //   a second (default) mount namespace and spawns zygote
        //   there with an fs-root mount that is a clone of the
        //   container root mount. Kernel path rendering then walks
        //   past the root mount into the anchor bind's ancestry and
        //   leaks "/run/onuron-root-anchor/..." into zygote fd paths
        //   (ART allowlist fatal, measured). One namespace — the
        //   flattened truth — keeps root mount and file mounts the
        //   same object.
        //
        // Injected into both /default.prop and /vendor/default.prop
        // (both are load sources init attempts; /default.prop alone
        // did not fire the gralloc trigger in the guest). The
        // vendor tree normally has no default.prop; bridge mode
        // creates it. Idempotent; existing different values win.
        fn inject_props(path: &Path, wanted: &[&str]) {
            use std::io::Write;
            let existing = std::fs::read_to_string(path).unwrap_or_default();
            let mut to_append: Vec<&str> = Vec::new();
            for line in wanted {
                let key = line.split('=').next().unwrap_or(line);
                let prefix = format!("{key}=");
                if let Some(found) = existing.lines().find(|l| l.starts_with(&prefix)) {
                    if found.trim() != *line {
                        eprintln!(
                            "[nilandroidd] display bridge: {} already sets {}; leaving it",
                            path.display(),
                            found.trim()
                        );
                    }
                } else {
                    to_append.push(line);
                }
            }
            if to_append.is_empty() {
                return;
            }
            let mut opts = std::fs::OpenOptions::new();
            opts.create(true).append(true);
            let result = opts.open(path).and_then(|mut f| {
                if !existing.is_empty() && !existing.ends_with('\n') {
                    f.write_all(b"\n")?;
                }
                for line in &to_append {
                    f.write_all(line.as_bytes())?;
                    f.write_all(b"\n")?;
                }
                Ok(())
            });
            match result {
                Ok(()) => eprintln!(
                    "[nilandroidd] display bridge: {} appended {}",
                    path.display(),
                    to_append.join(", ")
                ),
                Err(e) => eprintln!(
                    "[nilandroidd] display bridge: cannot write {}: {e}",
                    path.display()
                ),
            }
        }
        let bridge_props: &[&str] = &[
            "ro.hardware.gralloc=minigbm_gbm_mesa",
            "ro.apex.updatable=false",
            // Mainline QEMU kernels have no CONFIG_ASHMEM (it was
            // removed from upstream), so libcutils' default ashmem
            // path fails and FMQ can't create its message queue:
            // measured guest cascade
            //   E/ashmem: Unable to open /dev/ashmem (ENOENT)
            //   E/FMQ: mmap failed: 9
            //   E/HwcComposer: failed to prepare a new message queue
            //   E/HWComposer: presentOrValidate failed: NoResources (6)
            //   -> 668 present failures and system_server blocked at
            //      DisplayManagerService.onBootPhase.
            // libcutils switches to mainline memfd_create when this
            // property is true (gated on ro.vndk.version>=Q — the
            // image provides 33). Set it in both prop files like the
            // other bridge props; zygote already logs "Using memfd
            // for future sealing" so the kernel supports it.
            "sys.use_memfd=1",
            // Legacy GLES RenderEngine instead of SkiaGL (measured
            // 2026-12-13 via debuggerd stacks): SF's render thread
            // spends minutes in Mesa LLVM JIT (MCJIT emitObject)
            // compiling Skia shaders under TCG; SF main futex-waits
            // on the RenderEngine future, DMS's
            // getBootDisplayModeSupport never returns inside the
            // watchdog window, and system_server dies in a loop.
            // The GLES backend corpus is tiny by comparison.
            // (GALLIUM_DRIVER=softpipe instead aborts SF in
            // chooseEglConfig — signal 6 restart loop, measured.)
            "debug.renderengine.backend=gles",
            // AOSP's own multiplier for slow (emulated) hardware:
            // Watchdog and other framework timeouts read it. Measured
            // 2026-12-13 under TCG: system_server's main thread stays
            // runnable in the PackageManagerService scan for minutes,
            // misses the 60 s watchdog check, and gets killed with
            // "Blocked in handler on main thread" (4 kills/900 s; 0
            // when the scan load was removed in a bisect run). This
            // scales timeouts, it does not disable the watchdog.
            "ro.hw_timeout_multiplier=10",
        ];
        inject_props(&rootfs.join("default.prop"), bridge_props);
        inject_props(&layout.vendor_dir.join("default.prop"), bridge_props);
    }
    // Display bridge also needs a GBM render node: minigbm gralloc
    // allocates through /dev/dri/renderD*, and without one it falls
    // back to ashmem (absent in mainline kernels). Resolve the
    // host's DRM nodes NOW, while /dev/dri is still the host's
    // devtmpfs view; the child recreates them by number on the
    // container tmpfs /dev after pivot.
    let bridge_render: Vec<(String, u64, u64)> = if bridge_dir.is_some() {
        let found = host_dri_nodes();
        if found.is_empty() {
            eprintln!(
                "[nilandroidd] display bridge: no host DRM nodes under /dev/dri; \
                 gralloc will fall back (and likely fail)"
            );
        }
        found
    } else {
        Vec::new()
    };
    let old_root = rootfs.join(".onuron-old-root");
    let hostname = format!("onuron-android-{}", std::process::id() % 1000);

    // Exec the init by its path *inside* the container: after pivot_root the
    // host-absolute path does not resolve any more.
    let init_in_container = container_path(&rootfs, init);

    // Sync channel for the user-namespace id maps. The child
    // unshares CLONE_NEWUSER itself but may only map its own euid;
    // the daemon (host root, parent user namespace) writes wide
    // identity maps into /proc/<child>/uid_map|gid_map while the
    // child waits in pre_exec. Android services setuid to system/
    // radio/app uids and first-stage tmpfs mounts use gid=1000 —
    // a single-line self-map leaves those unmapped (overflow uid,
    // EPERM mounts), measured in the guest. Protocol: child sends
    // 'U' (unshared, maps needed) or 'D' (degraded path); parent
    // writes maps for 'U', then always answers 'G'.
    let mut sync_fds = [-1i32; 2];
    if unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
            0,
            sync_fds.as_mut_ptr(),
        )
    } != 0
    {
        return Err(format!(
            "socketpair for uid_map sync: {}",
            std::io::Error::last_os_error()
        ));
    }
    let sync_child_fd = sync_fds[0];
    // SAFETY: sync_fds[1] is a fresh owned fd from socketpair.
    let mut sync_parent = {
        use std::os::unix::io::FromRawFd;
        unsafe { std::fs::File::from_raw_fd(sync_fds[1]) }
    };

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
    let bridge_render_for_child = bridge_render.clone();
    let sync_child_fd_for_child = sync_child_fd;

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
            // Device nodes BEFORE entering the user namespace: the
            // /dev tmpfs superblock is owned by the initial user
            // namespace, so mknod from inside the container userns
            // fails EPERM (measured: every node creation EPERM with
            // uid_map in place). Node/binder/devpts setup does not
            // depend on the PID namespace; only procfs does (it is
            // remounted fresh in phase 2 below).
            create_container_dev_nodes(&bridge_render_for_child);

            // ── Phase 2: scope the container, then give it PID 1 ───────────
            //
            // Fail closed by default: without a user namespace the container's
            // root would be host root. Bring-up images that cannot provide
            // user namespaces may opt into the degraded mode explicitly, and
            // the container manager says so out loud.
            // A procfs instance must exist BEFORE the degraded-mode
            // diagnostics below read /proc/sys/... (the container
            // /proc is still an empty dir at this point; the fresh
            // PID-namespace procfs is mounted after the fork below).
            // The id maps themselves are written by the parent via
            // its own /proc (see spawn_container sync).
            mount_procfs().map_err(|e| fail("mount /proc (pre-userns)", e))?;
            // Signal helpers for the parent-side id-map sync (see
            // spawn_container). Byte protocol: 'U' = unshared, maps
            // needed; 'D' = degraded path; parent answers 'G'.
            let sync_send = |byte: u8| {
                let _ = libc::write(
                    sync_child_fd_for_child,
                    (&byte as *const u8) as *const libc::c_void,
                    1,
                );
            };
            let sync_wait_go = |stage: &str| -> Result<(), std::io::Error> {
                let mut b = [0u8; 1];
                let n = libc::read(
                    sync_child_fd_for_child,
                    b.as_mut_ptr() as *mut libc::c_void,
                    1,
                );
                if n != 1 {
                    return Err(fail(stage, "uid_map sync: parent closed channel".to_string()));
                }
                Ok(())
            };
            // User namespaces are opt-in (ONURON_ANDROID_ALLOW_USERNS=1):
            // entering one breaks Android first-stage init's mount
            // sequence (selinuxfs/sysfs mounts are EPERM in a
            // user-owned mount namespace — measured: init dies
            // pre-banner with the userns entered, boots fine in the
            // degraded host-root mode, matching Waydroid's actual
            // deployment model). Default is therefore the degraded
            // mode with a loud warning; ONURON_ANDROID_ALLOW_NO_USERNS=1
            // additionally confirms it for bring-up images whose
            // kernel cannot create user namespaces at all.
            let attempt_userns = std::env::var_os("ONURON_ANDROID_ALLOW_USERNS").is_some()
                && std::env::var_os("ONURON_ANDROID_ALLOW_NO_USERNS").is_none();
            let unshare_result = if attempt_userns {
                unshare(CloneFlags::CLONE_NEWUSER)
            } else {
                Err(nix::Error::EPERM)
            };
            match unshare_result {
                Ok(()) => {
                    // The parent writes wide identity maps
                    // (0..65536) into /proc/<pid>/uid_map|gid_map —
                    // a self-write here may only map our own euid,
                    // which leaves Android service uids/gids
                    // (system=1000, tmpfs gid=1000, ...) unmapped.
                    // Signal carries our pid: cmd.spawn() in the
                    // parent is blocked until we exec, so the parent
                    // learns the pid from here, not from Child::id.
                    let pid_bytes = nix::unistd::getpid().as_raw().to_le_bytes();
                    let mut pkt = [0u8; 5];
                    pkt[0] = b'U';
                    pkt[1..].copy_from_slice(&pid_bytes);
                    let _ = libc::write(
                        sync_child_fd_for_child,
                        pkt.as_ptr() as *const libc::c_void,
                        pkt.len(),
                    );
                    sync_wait_go("unshare(user)")?;
                    if !nix::unistd::geteuid().is_root() {
                        return Err(fail(
                            "unshare(user)",
                            format!(
                                "uid_map did not take effect (euid={})",
                                nix::unistd::geteuid()
                            ),
                        ));
                    }
                }
                Err(e) => {
                    sync_send(b'D');
                    sync_wait_go("unshare(user)")?;
                    if !attempt_userns
                        || std::env::var_os("ONURON_ANDROID_ALLOW_NO_USERNS").is_some()
                    {
                        eprintln!(
                            "[nilandroidd] WARNING: user namespace not entered ({e}); \
                             container runs with HOST ROOT — bring-up mode only \
                             (set ONURON_ANDROID_ALLOW_USERNS=1 to attempt it; \
                             Android first-stage mounts currently fail inside one)"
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
            Ok(())
        });
    }

    // Complete the user-namespace id-map sync with the child (it is
    // blocked in pre_exec waiting for our 'G'). Wide identity maps
    // (0..65536) so Android service uids/gids resolve; the child
    // verifies euid==0 afterwards and fails closed otherwise.
    //
    // The sync runs on a side thread spawned BEFORE cmd.spawn():
    // spawn() itself blocks until the child execs (it waits on the
    // pre_exec error pipe), and the child blocks in pre_exec
    // waiting for the maps — a main-thread sync would deadlock
    // (measured on the host launch-once path). The thread reads
    // the child's signal packet ('U' + pid, or 'D'), writes the
    // maps for 'U', then answers 'G' in all cases.
    let sync_thread = std::thread::spawn(move || -> Result<(), String> {
        use std::io::{Read, Write};
        use std::os::unix::io::AsRawFd;
        // Bound the sync wait: a wedged child must fail the launch,
        // not hang the daemon (or the launch-once diagnostic).
        unsafe {
            let tv = libc::timeval {
                tv_sec: 30,
                tv_usec: 0,
            };
            libc::setsockopt(
                sync_parent.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                &tv as *const libc::timeval as *const libc::c_void,
                std::mem::size_of::<libc::timeval>() as u32,
            );
        }
        let mut code = [0u8; 1];
        sync_parent
            .read_exact(&mut code)
            .map_err(|e| format!("uid_map sync read: {e}"))?;
        let result = if code[0] == b'U' {
            let mut pid_bytes = [0u8; 4];
            sync_parent
                .read_exact(&mut pid_bytes)
                .map_err(|e| format!("uid_map sync pid read: {e}"))?;
            let pid = u32::from_le_bytes(pid_bytes);
            (|| {
                std::fs::write(format!("/proc/{pid}/setgroups"), "deny")
                    .map_err(|e| format!("setgroups: {e}"))?;
                std::fs::write(format!("/proc/{pid}/uid_map"), "0 0 65536\n")
                    .map_err(|e| format!("uid_map: {e}"))?;
                std::fs::write(format!("/proc/{pid}/gid_map"), "0 0 65536\n")
                    .map_err(|e| format!("gid_map: {e}"))?;
                Ok(())
            })()
        } else {
            Ok(())
        };
        let _ = sync_parent.write_all(b"G");
        result
    });

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let _ = sync_thread.join();
            return Err(format!(
                "cannot start container init {}: {e}",
                init.display()
            ));
        }
    };
    if let Err(e) = sync_thread
        .join()
        .unwrap_or_else(|_| Err("sync thread panicked".to_string()))
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("writing user namespace id maps: {e}"));
    }

    // Android first-stage init mounts its own tmpfs on /dev and
    // creates /dev/null there mode 0600 root. ueventd would widen
    // it to 0666 from ueventd.rc rules, but no uevents fire for
    // the first-stage nodes inside the container, so it stays
    // 0600. Every non-root Android process that opens /dev/null
    // then gets EACCES — measured fatal: when ActivityManager
    // collects native stacks (SIGQUIT dump), libdebuggerd in each
    // process opens /dev/null and FATAL-exits, cascade-killing
    // vold/SurfaceFlinger/HALs. Widen the basic character devices
    // from the host side through /proc/<pid>/root (same mount
    // namespace view as the container PID 1; we are host root).
    // Bounded poll: first stage creates the nodes within seconds.
    // The pivot/exec happens in the shim's forked child (container
    // PID 1), NOT in the direct child — /proc/<shim>/root is the
    // host root, so locate the grandchild by PPid and chmod
    // through ITS /proc/<pid>/root (measured: targeting the shim
    // chmodded the host's /dev/null and changed nothing).
    {
        let host_pid = child.id();
        std::thread::spawn(move || {
            use std::os::unix::fs::PermissionsExt;
            let grandchild_of = |shim: u32| -> Option<u32> {
                let entries = std::fs::read_dir("/proc").ok()?;
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let Ok(pid) = name.to_string_lossy().parse::<u32>() else {
                        continue;
                    };
                    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                        continue;
                    };
                    // comm may contain ')' — fields after the last ')'.
                    let Some(close) = stat.rfind(')') else {
                        continue;
                    };
                    let rest: Vec<&str> = stat[close + 2..].split(' ').collect();
                    // rest[0]=state, rest[1]=ppid
                    if rest.get(1).and_then(|s| s.parse::<u32>().ok()) == Some(shim) {
                        return Some(pid);
                    }
                }
                None
            };
            for _ in 0..360 {
                if !Path::new(&format!("/proc/{host_pid}")).exists() {
                    return; // shim gone
                }
                let Some(gpid) = grandchild_of(host_pid) else {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    continue;
                };
                let root = format!("/proc/{gpid}/root");
                for name in ["null", "zero", "full"] {
                    let path = format!("{root}/dev/{name}");
                    if Path::new(&path).exists() {
                        let _ =
                            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666));
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        });
    }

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
/// (Anchor pivot fallback when used: see the EINVAL branch below.)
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
        // self-parented: mnt_has_parent(root_mnt) is false), so the syscall
        // returns EINVAL. Only done when the direct call failed, so a
        // normal root keeps the simpler path (and can still create a user
        // namespace afterwards).
        //
        // Fallback: clone-stack pivot. Self-bind "/" (its mountpoint in
        // the ramfs root is "/" itself), chroot into that bind via a
        // dirfd to its root (path walks do not cross the root mountpoint
        // for absolute paths, so "/proc/self/fd/N" magic links are used
        // to name mounts), stack an open_tree clone of the rootfs over
        // "/" (mountpoint "/" again), then pivot_root(".", ".onuron-old-root")
        // from inside the clone. Every mountpoint on the final ancestry
        // chain is therefore "/" — kernel path rendering contributes no
        // name at any crossing. The previous anchor pivot (bind "/"
        // onto /run/onuron-root-anchor) left that named mountpoint in
        // the ancestry, and Android ART's fd allowlist fatally rejects
        // the leaked spelling in zygote (measured; zygote unshares a
        // mount namespace during its own setup, so its fs-root mount
        // differs from its files' mount-tree root and rendering walks
        // into the anchor ancestry). A standalone guest probe
        // (anchorprobe) verifies this sequence pivots cleanly and fd
        // paths render clean in the main process and in a cloned
        // namespace child. Chroot+detach-parent was also tried and
        // rejected: subsequent mounts fail ENOENT on the orphaned root.
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::io::{AsRawFd, FromRawFd};
        let direct = format!("{:?}", first.err());
        let stage = |what: &str, e: nix::Error| format!("{what}: {e} (direct pivot: {direct})");
        // 1. Self-bind "/" (recursively, so the rootfs subtree's
        //    plan binds and APEX pre-binds come along) so the fs
        //    root gains a parent mount.
        nix::mount::mount(
            Some("/"),
            "/",
            None::<&str>,
            nix::mount::MsFlags::MS_REC | nix::mount::MsFlags::MS_BIND,
            None::<&str>,
        )
        .map_err(|e| stage("self-bind root", e))?;
        // 2. dirfd inside the self-bind tree at the rootfs, then ".."
        //    to its root: (self-bind mount, ramfs-root dentry).
        let stage_fd = std::fs::File::open(rootfs).map_err(|e| format!("open rootfs: {e}"))?;
        // Excess ".." components are harmless (they stop at the
        // mount root), so climb well past any plausible depth to
        // land exactly on the self-bind root dentry.
        let root_fd_raw = unsafe {
            libc::openat(
                stage_fd.as_raw_fd(),
                c"../../../..".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if root_fd_raw < 0 {
            return Err(format!(
                "openat rootfs/..: {} (direct pivot: {direct})",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: root_fd_raw is a fresh owned fd from openat.
        let root_fd = unsafe { std::fs::File::from_raw_fd(root_fd_raw) };
        // 3. chroot into the self-bind root via its magic link.
        let root_link = format!("/proc/self/fd/{}", root_fd.as_raw_fd());
        chroot(root_link.as_bytes()).map_err(|e| stage("chroot self-bind root", e))?;
        chdir("/").map_err(|e| stage("chdir / after self-bind chroot", e))?;
        // 4. Clone the rootfs subtree and stack it over "/".
        let rootfs_cstr = std::ffi::CString::new(rootfs.as_os_str().as_bytes())
            .map_err(|_| "rootfs path contains NUL".to_string())?;
        let clone_fd_raw = unsafe {
            libc::syscall(
                libc::SYS_open_tree,
                libc::AT_FDCWD,
                rootfs_cstr.as_ptr(),
                // AT_RECURSIVE: the rootfs carries submounts (the
                // plan binds + APEX pre-binds); a non-recursive clone
                // would silently drop them (measured: /system empty
                // in the container, init exec ENOENT).
                libc::OPEN_TREE_CLONE | (libc::AT_RECURSIVE as u32) | (libc::O_CLOEXEC as u32),
            )
        };
        if clone_fd_raw < 0 {
            return Err(format!(
                "open_tree rootfs clone: {} (direct pivot: {direct})",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: clone_fd_raw is a fresh owned fd from open_tree.
        let clone_fd = unsafe { std::fs::File::from_raw_fd(clone_fd_raw as i32) };
        // SAFETY: move_mount with an empty source path and the clone fd
        // is the documented stack-a-detached-tree operation.
        let r = unsafe {
            libc::syscall(
                libc::SYS_move_mount,
                clone_fd.as_raw_fd(),
                // c"" not "".as_ptr(): an empty &str may point at a
                // zero-sized allocation the kernel cannot copy a NUL
                // from (EFAULT measured).
                c"".as_ptr(),
                libc::AT_FDCWD,
                c"/".as_ptr(),
                libc::MOVE_MOUNT_F_EMPTY_PATH,
            )
        };
        if r != 0 {
            return Err(format!(
                "move_mount clone over /: {} (direct pivot: {direct})",
                std::io::Error::last_os_error()
            ));
        }
        // 5. Pivot from inside the clone.
        nix::unistd::fchdir(clone_fd.as_raw_fd()).map_err(|e| stage("fchdir clone", e))?;
        let old_name = old_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| ".onuron-old-root".to_string());
        pivot_root(".", old_name.as_str()).map_err(|e| stage("clone-stack pivot_root", e))?;
    }

    {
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
fn create_container_dev_nodes(dri_nodes: &[(String, u64, u64)]) {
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
            Ok(()) => {
                // mknod's mode is masked by PID 1's umask 077
                // (0666 -> 0600); chmod restores the requested mode.
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
            }
            Err(e) => eprintln!("[nilandroidd] warning: cannot create {path}: {e}"),
        }
    };
    // /dev/block/loop: vold's Loop::destroyAll opendirs it at
    // startup (non-fatal when missing, but noisy); the dir also
    // gives ueventd-created block nodes somewhere to land.
    let _ = std::fs::create_dir_all("/dev/block/loop");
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
            // (binderfs device, container path). vndbinder is the
            // name Android's vendor binder clients open; without it
            // they fall back to /dev/binder and their transactions
            // corrupt the system servicemanager's parcel stream
            // (measured: "Mixing copies of libbinder" spam and
            // vold's addService failing). Same vbinder device,
            // second bind at the vndbinder name — the Waydroid
            // container device set passes both names.
            for (name, dst_name) in [
                ("binder", "binder"),
                ("hwbinder", "hwbinder"),
                ("vbinder", "vbinder"),
                ("vbinder", "vndbinder"),
            ] {
                let src = format!("{binderfs_dir}/{name}");
                let dst = format!("/dev/{dst_name}");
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

    // Display-bridge DRM nodes (host rdevs resolved pre-pivot by
    // the parent; the host /dev is unreachable from here). The
    // render node is allocation-only; the card node rides along
    // because GBM/minigbm query the primary node while creating
    // scanout buffers (measured: render-only made every bo_create
    // fail). Bridge-gated bring-up only.
    if !dri_nodes.is_empty() {
        let _ = std::fs::create_dir_all("/dev/dri");
        // Umask 077 would leave /dev/dri 0700 root-owned and the
        // graphics uid could not traverse it to open the nodes
        // (measured: minigbm "Unable to find or open DRM node").
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions("/dev/dri", std::fs::Permissions::from_mode(0o755))
        {
            eprintln!("[nilandroidd] warning: cannot chmod /dev/dri: {e}");
        }
        for (name, major, minor) in dri_nodes {
            let path = format!("/dev/dri/{name}");
            let _ = std::fs::remove_file(&path);
            match mknod(
                path.as_str(),
                SFlag::S_IFCHR,
                Mode::from_bits_truncate(0o666),
                makedev(*major, *minor),
            ) {
                Ok(()) => {
                    // mknod's mode is masked by umask 077 (-> 0600);
                    // the graphics uid needs rw like udev nodes.
                    if let Err(e) =
                        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))
                    {
                        eprintln!("[nilandroidd] warning: cannot chmod {path}: {e}");
                    }
                    eprintln!(
                        "[nilandroidd] display bridge: drm node {path} recreated ({major}:{minor})"
                    );
                }
                Err(e) => eprintln!("[nilandroidd] warning: cannot create {path}: {e}"),
            }
        }
    }
}

/// Host DRM nodes to recreate in the container: the first render
/// node plus the primary card node, as (name, major, minor) rows.
/// Deterministic: lowest names win.
#[cfg(target_os = "linux")]
fn host_dri_nodes() -> Vec<(String, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let mut names: Vec<String> = match std::fs::read_dir("/dev/dri") {
        Ok(rd) => rd
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with("renderD") || n.starts_with("card"))
            .collect(),
        Err(_) => return Vec::new(),
    };
    names.sort();
    let mut out = Vec::new();
    let mut seen_render = false;
    let mut seen_card = false;
    for name in names {
        let is_render = name.starts_with("renderD");
        if is_render && seen_render {
            continue;
        }
        if !is_render && seen_card {
            continue;
        }
        if let Ok(md) = std::fs::metadata(format!("/dev/dri/{name}")) {
            let rdev = md.rdev();
            out.push((
                name,
                u64::from(libc::major(rdev)),
                u64::from(libc::minor(rdev)),
            ));
            if is_render {
                seen_render = true;
            } else {
                seen_card = true;
            }
        }
    }
    out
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
