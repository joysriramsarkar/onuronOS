// nilinit/src/main.rs — Onuron OS PID 1: Mount, Disk Init, Mobile Storage Hierarchy, SELinux, Supervisor, Socket Activation
use serde::Deserialize;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

mod activate;
mod boot_manifest;

mod recovery;
mod supervisor;
use activate::SocketActivationManager;
use recovery::BootDecision;
use supervisor::{ServiceSpec, Supervisor};

/// Read the kernel command line and the persisted failed-boot counter, and
/// decide whether to continue a normal boot or drop into recovery.
fn decide_boot() -> BootDecision {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let previous = recovery::read_boot_count(recovery::BOOT_COUNT_PATH);
    recovery::plan_boot(&cmdline, previous)
}

/// Run the recovery menu and then reboot. Never returns.
fn enter_recovery(reason: &str) -> ! {
    kmsg(&format!(
        "\x1b[1;33m[ WARN ]\x1b[0m Entering recovery mode: {}",
        reason
    ));
    match Command::new("/usr/bin/nilrecovery").status() {
        Ok(status) => log_info(&format!("Recovery menu exited with {}", status)),
        Err(e) => log_warn(&format!("Could not start /usr/bin/nilrecovery: {}", e)),
    }
    #[cfg(target_os = "linux")]
    {
        unsafe {
            libc::sync();
            libc::reboot(libc::RB_AUTOBOOT);
        }
    }
    // If the reboot syscall failed (for example when not actually PID 1), do
    // not fall through into normal boot; stay parked so the operator can see
    // the failure.
    loop {
        thread::sleep(Duration::from_secs(60));
    }
}

#[derive(Deserialize, Clone)]
struct Service {
    name: String,
    exec: String,
    #[serde(default)]
    restart: String,
    #[serde(default)]
    socket_activation: Option<String>,
    /// SELinux type the activation listener is created with. Confined services
    /// need it: PID 1's own `init_t` socket cannot be accepted by another
    /// domain.
    #[serde(default)]
    socket_label: Option<String>,
}

#[derive(Deserialize)]
struct Config {
    #[serde(default)]
    #[allow(dead_code)]
    version: Option<u32>,
    services: Vec<Service>,
}

impl Config {
    fn validate(&self) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        for s in &self.services {
            let name = s.name.trim();
            if name.is_empty() {
                return Err("Service name cannot be empty".into());
            }
            if !seen.insert(name) {
                return Err(format!("Duplicate service name: '{}'", name));
            }
            if s.exec.trim().is_empty() {
                return Err(format!("Service '{}' has empty exec path", name));
            }
        }
        Ok(())
    }
}

fn kmsg(msg: &str) {
    if let Ok(mut f) = fs::OpenOptions::new().write(true).open("/dev/kmsg") {
        let _ = writeln!(f, "<1>{}", msg);
    }
    println!("{}", msg);
    let _ = std::io::stdout().flush();
}

fn log_ok(msg: &str) {
    kmsg(&format!("\x1b[1;32m[  OK  ]\x1b[0m {}", msg));
}

fn log_warn(msg: &str) {
    kmsg(&format!("\x1b[1;33m[ WARN ]\x1b[0m {}", msg));
}

fn log_info(msg: &str) {
    kmsg(&format!("\x1b[1;36m[ INFO ]\x1b[0m {}", msg));
}

/// Remove every `*.grant` file left in the broker grants directory and
/// return how many were removed (ADR-0044 amendment). Only files with the
/// grant suffix are touched; anything else in the directory is left alone.
/// A missing directory is not an error -- it means no launcher ran yet.
fn sweep_stale_app_grants(dir: &std::path::Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_grant = path.extension().map(|ext| ext == "grant").unwrap_or(false);
        if is_grant && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn mount_early_fs() {
    #[cfg(target_os = "linux")]
    {
        let mounts = [
            ("proc", "/proc", "proc", 0),
            ("sysfs", "/sys", "sysfs", 0),
            ("devtmpfs", "/dev", "devtmpfs", 0),
            ("devpts", "/dev/pts", "devpts", 0),
            ("binder", "/dev/binderfs", "binder", 0),
            ("tmpfs", "/run", "tmpfs", 0),
            ("tmpfs", "/tmp", "tmpfs", 0),
            ("cgroup2", "/sys/fs/cgroup", "cgroup2", 0),
            ("selinuxfs", "/sys/fs/selinux", "selinuxfs", 0),
        ];

        for (src, target, fstype, flags) in mounts {
            let _ = fs::create_dir_all(target);
            let _ = nix::mount::mount(
                Some(src),
                target,
                Some(fstype),
                nix::mount::MsFlags::from_bits_truncate(flags),
                None::<&str>,
            );
        }
        let _ = fs::create_dir_all("/run/onuron");
        let _ = fs::create_dir_all("/run/onuron/ready");
        let _ = fs::create_dir_all("/run/nilos"); // backward-compatibility alias
                                                  // No launcher has run yet in this boot, so no broker grant file may
                                                  // legitimately exist (ADR-0044 amendment). `/run` is a fresh tmpfs
                                                  // above, making this normally a no-op; sweep anyway so a persisted
                                                  // or bind-mounted `/run` can never carry a previous boot's grants
                                                  // into this one. nilsd's grant-age bound covers the in-boot case
                                                  // where a launcher dies without revoking.
        let swept = sweep_stale_app_grants(std::path::Path::new("/run/nilos/app-grants"));
        if swept > 0 {
            log_warn(&format!(
                "Removed {swept} stale app broker grant file(s) from a previous boot"
            ));
        }
        // Socket dirs are world-traversable from the start (ADR-0044): PID 1's
        // umask 077 would otherwise make them 0700 and every daemon's connectable
        // chmod a cross-domain setattr. Authorization is peer-cred + policy.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in ["/run/onuron", "/run/onuron/ready", "/run/nilos"] {
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
            }
        }

        // Attach stdout/stderr to console or ttyS0
        unsafe {
            let mut fd = libc::open(c"/dev/console".as_ptr(), libc::O_RDWR);
            if fd < 0 {
                fd = libc::open(c"/dev/ttyS0".as_ptr(), libc::O_RDWR);
            }
            if fd >= 0 {
                libc::dup2(fd, 0);
                libc::dup2(fd, 1);
                libc::dup2(fd, 2);
                if fd > 2 {
                    libc::close(fd);
                }
            }
        }
    }
    log_ok("Early virtual filesystems mounted (/proc, /sys, /dev, /run, /tmp)");
}

fn load_kernel_modules() {
    #[cfg(target_os = "linux")]
    {
        let module_dir = std::path::Path::new("/lib/modules/storage");
        if !module_dir.exists() {
            return;
        }

        // Required order: virtio_blk first for /dev/vda, then crc32c crypto stack, crc16, mbcache, jbd2, ext4
        let module_order = [
            "virtio_blk.ko",
            "crc32c_generic.ko",
            "crc32c-intel.ko",
            "libcrc32c.ko",
            "crc16.ko",
            "mbcache.ko",
            "jbd2.ko",
            "ext4.ko",
        ];

        for mod_name in &module_order {
            let mod_path = module_dir.join(mod_name);
            if mod_path.exists() {
                if let Ok(file) = fs::File::open(&mod_path) {
                    use std::os::unix::io::AsRawFd;
                    let fd = file.as_raw_fd();
                    let ret = unsafe {
                        libc::syscall(libc::SYS_finit_module, fd, c"".as_ptr(), 0 as libc::c_int)
                    };
                    if ret == 0 {
                        log_ok(&format!("Kernel module loaded: {}", mod_name));
                    } else {
                        let err = std::io::Error::last_os_error();
                        if err.raw_os_error() == Some(libc::EEXIST) {
                            log_ok(&format!(
                                "Kernel module already built-in/loaded: {}",
                                mod_name
                            ));
                        } else {
                            log_warn(&format!("Failed loading module {}: {}", mod_name, err));
                        }
                    }
                }
            }
        }
    }
}

fn mount_data_partition() {
    load_kernel_modules();
    let _ = fs::create_dir_all("/data");

    #[cfg(target_os = "linux")]
    {
        // Try real mobile hardware partitions first, then virtio-blk disk (/dev/vda), then IDE (/dev/sda)
        let candidates = [
            "/dev/disk/by-partlabel/userdata",
            "/dev/sda15",
            "/dev/vda",
            "/dev/vda1",
            "/dev/sda",
            "/dev/sda1",
            "/dev/hda",
        ];
        let mut attempts: Vec<(String, Result<(), String>)> = Vec::new();

        for dev in &candidates {
            // Wait briefly for device to appear
            let mut tries = 0;
            while tries < 10 && !std::path::Path::new(dev).exists() {
                thread::sleep(Duration::from_millis(100));
                tries += 1;
            }

            if std::path::Path::new(dev).exists() {
                // Try mounting as ext4/ext2
                let result = nix::mount::mount(
                    Some(*dev),
                    "/data",
                    Some("ext4"),
                    nix::mount::MsFlags::empty(),
                    None::<&str>,
                )
                .or_else(|_| {
                    nix::mount::mount(
                        Some(*dev),
                        "/data",
                        Some("ext2"),
                        nix::mount::MsFlags::empty(),
                        None::<&str>,
                    )
                });

                match result {
                    Ok(_) => {
                        attempts.push(((*dev).to_string(), Ok(())));
                        break;
                    }
                    Err(e) => {
                        log_warn(&format!(
                            "Could not mount {} as ext4/ext2: {} — trying next",
                            dev, e
                        ));
                        attempts.push(((*dev).to_string(), Err(e.to_string())));
                    }
                }
            }
        }

        match recovery::evaluate_data_mount_attempts(&attempts) {
            recovery::DataMountOutcome::Mounted { device } => {
                log_ok(&format!("Persistent storage mounted: {} → /data", device));
            }
            recovery::DataMountOutcome::CorruptDisk { failed_devices } => {
                let summary: Vec<String> = failed_devices
                    .iter()
                    .map(|(d, e)| format!("{}: {}", d, e))
                    .collect();
                log_warn(&format!(
                    "CORRUPT DISK DETECTED: persistent block device(s) present but unmountable ({}) — mounting emergency tmpfs on /data",
                    summary.join("; ")
                ));
                let _ = nix::mount::mount(
                    Some("tmpfs"),
                    "/data",
                    Some("tmpfs"),
                    nix::mount::MsFlags::empty(),
                    Some("size=64M"),
                );
                let _ = fs::write("/run/onuron/data_corrupt", summary.join("\n"));
            }
            recovery::DataMountOutcome::NoDiskPresent => {
                // Fall back to tmpfs — data will not persist across reboots
                let _ = nix::mount::mount(
                    Some("tmpfs"),
                    "/data",
                    Some("tmpfs"),
                    nix::mount::MsFlags::empty(),
                    Some("size=64M"),
                );
                log_warn("No persistent disk found — /data is tmpfs (ephemeral)");
            }
        }
    }

    // Standard Android/Linux mobile storage hierarchy:
    // /system, /vendor, /cache, /recovery, /metadata
    // /data/user, /data/app, /data/system, /data/media, /data/config
    for dir in &[
        "/system",
        "/vendor",
        "/cache",
        "/recovery",
        "/metadata",
        "/data/user",
        "/data/app",
        "/data/system",
        "/data/media",
        "/data/config",
        "/data/contacts",
        "/data/sms",
        "/data/logs",
        "/data/nilos", // backward compatibility for existing prototypes
    ] {
        let _ = fs::create_dir_all(dir);
    }
    log_ok(
        "Mobile filesystem hierarchy initialized (/data/user, /data/app, /data/system, /system)",
    );
}

/// Active A/B slot suffix (`_a`/`_b`) from the kernel command line.
/// Pure parser so it is unit-testable; defaults to `_a` when absent.
fn slot_suffix_from_cmdline(cmdline: &str) -> &'static str {
    for tok in cmdline.split_whitespace() {
        if let Some(v) = tok.strip_prefix("androidboot.slot_suffix=") {
            return if v == "_b" { "_b" } else { "_a" };
        }
    }
    "_a"
}

/// Mount the vendor partition read-only at /mnt/vendor so the
/// rootfs firmware symlinks (`/lib/firmware/<top>` ->
/// `/mnt/vendor/firmware/<top>`, staged by make_fajita_rootfs.py in
/// `partitions` mode) resolve. Firmware does not fit the ramdisk
/// under the boot_a bound (measured: 102,772,736 B image vs
/// 67,108,864 B bound), so it lives on its partitions at runtime.
/// Best-effort like the data candidates: absent partition (QEMU)
/// logs a warning and boot continues — drivers then fail
/// individually on missing firmware, init does not.
fn mount_firmware_partitions() {
    #[cfg(target_os = "linux")]
    {
        load_kernel_modules();
        let _ = fs::create_dir_all("/mnt/vendor");
        let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
        let slot = slot_suffix_from_cmdline(&cmdline);
        let dev = format!("/dev/disk/by-partlabel/vendor{slot}");
        let mut tries = 0;
        while tries < 10 && !std::path::Path::new(&dev).exists() {
            thread::sleep(Duration::from_millis(100));
            tries += 1;
        }
        if !std::path::Path::new(&dev).exists() {
            log_warn(&format!(
                "No vendor partition at {dev} — /lib/firmware symlinks dangle (firmware unavailable)"
            ));
            return;
        }
        match nix::mount::mount(
            Some(dev.as_str()),
            "/mnt/vendor",
            Some("ext4"),
            nix::mount::MsFlags::MS_RDONLY,
            None::<&str>,
        ) {
            Ok(()) => {
                log_ok(&format!(
                    "Vendor partition mounted: {dev} → /mnt/vendor (ro)"
                ));
                link_firmware_dirs();
            }
            Err(e) => log_warn(&format!(
                "Could not mount vendor partition {dev}: {e} — firmware unavailable"
            )),
        }
    }
}

/// Link `/lib/firmware/<top>` -> `/mnt/vendor/firmware/<top>` for
/// every top directory the mounted vendor partition actually
/// provides. The staging rootfs carries empty placeholder dirs
/// (mkinitramfs rejects symlinks in an initramfs); a placeholder is
/// replaced, a real non-empty dir is left alone and logged.
fn link_firmware_dirs() {
    let vendor_fw = std::path::Path::new("/mnt/vendor/firmware");
    let Ok(entries) = fs::read_dir(vendor_fw) else {
        log_warn("Vendor partition has no firmware/ directory — kernel firmware unavailable");
        return;
    };
    let _ = fs::create_dir_all("/lib/firmware");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let target = format!("/mnt/vendor/firmware/{}", name.to_string_lossy());
        let link = std::path::Path::new("/lib/firmware").join(&name);
        match fs::symlink_metadata(&link) {
            Ok(md) if md.file_type().is_symlink() => continue,
            Ok(md) if md.is_dir() => {
                // Placeholder from staging: replace only when empty.
                let empty = match fs::read_dir(&link) {
                    Ok(mut rd) => rd.next().is_none(),
                    Err(_) => false,
                };
                if empty {
                    let _ = fs::remove_dir(&link);
                } else {
                    log_warn(&format!(
                        "Keeping non-empty {} instead of firmware symlink",
                        link.display()
                    ));
                    continue;
                }
            }
            Ok(_) => continue,
            Err(_) => {}
        }
        match std::os::unix::fs::symlink(&target, &link) {
            Ok(()) => log_info(&format!("Firmware link: {} -> {target}", link.display())),
            Err(e) => log_warn(&format!("Could not link {}: {e}", link.display())),
        }
    }
}

fn check_live_install() {
    if let Ok(cmdline) = fs::read_to_string("/proc/cmdline") {
        if cmdline.contains("onuron.install=1") || cmdline.contains("nilos.install=1") {
            log_info("Detected live installer mode! Launching nilinstall...");
            let _ = Command::new("/usr/bin/nilinstall").status();
        }
    }
}

/// Applies the shipped file contexts with `nilselinux` before any policy exists.
///
/// Returns the reason on any failure; the caller refuses to continue. A missing
/// labeler or contexts file is a hard error: the image says it has an enforcing
/// policy, so it must also have the means to label for it.
fn label_rootfs_before_policy() -> Result<(), String> {
    const LABELER: &str = "/usr/bin/nilselinux";
    const CONTEXTS: &str = "/etc/selinux/targeted/file_contexts";
    if !std::path::Path::new(CONTEXTS).exists() {
        return Err(format!(
            "file contexts missing at {CONTEXTS}: refusing to load a policy without labels"
        ));
    }
    let output = Command::new(LABELER)
        .args([
            "label",
            "--root",
            "/",
            "--contexts",
            CONTEXTS,
            "--default",
            "system_u:object_r:rootfs_t",
        ])
        .output()
        .map_err(|e| format!("could not run {LABELER}: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        return Err(format!(
            "{LABELER} exited {}: {} {}",
            output.status,
            stdout.trim(),
            stderr.trim()
        ));
    }
    log_ok(&format!(
        "SELinux file contexts applied before policy load: {}",
        stdout.trim()
    ));
    Ok(())
}

/// Binds PID 1 to `init_t` after the policy is loaded.
///
/// The kernel assigns the kernel SID to processes that already existed when the
/// policy was loaded, so without this step PID 1 would stay `kernel_t` (which
/// has no service-exec rules) even though an init_t exists in the policy. A
/// non-MLS policy has no sensitivity in its canonical strings, hence no `:s0`.
fn bind_to_init_domain() -> Result<(), String> {
    const WANT: &str = "system_u:system_r:init_t";
    {
        let mut current = OpenOptions::new()
            .write(true)
            .open("/proc/self/attr/current")
            .map_err(|e| format!("open /proc/self/attr/current: {e}"))?;
        current
            .write_all(WANT.as_bytes())
            .map_err(|e| format!("write context: {e}"))?;
    }
    let got = fs::read_to_string("/proc/self/attr/current")
        .map_err(|e| format!("read back /proc/self/attr/current: {e}"))?;
    // The kernel returns the context NUL-terminated inside the proc file.
    let got = got.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    if got != WANT {
        return Err(format!("kernel reports {got:?}, expected {WANT}"));
    }
    Ok(())
}

fn load_selinux() {
    let policy_path = "/etc/selinux/targeted/policy/policy.33";
    let selinux_load_path = "/sys/fs/selinux/load";
    if !std::path::Path::new(selinux_load_path).exists() {
        log_info("SELinux filesystem not present at /sys/fs/selinux/load (kernel disabled or not mounted)");
        return;
    }

    let policy = match fs::read(policy_path) {
        Ok(p) => p,
        Err(e) => {
            // Explicit, loudly-logged bring-up opt-out: a developer image whose
            // kernel has SELinux but which ships no policy can ask for an
            // unenforced boot on the kernel command line. The default stays
            // "refuse", because a device that silently runs unenforced is worse
            // than one that stops.
            let unenforced_requested = fs::read_to_string("/proc/cmdline")
                .map(|cmdline| {
                    cmdline
                        .split_ascii_whitespace()
                        .any(|token| token == "onuron.selinux=off")
                })
                .unwrap_or(false);
            if unenforced_requested {
                kmsg(&format!(
                    "\\x1b[1;33m[ WARN ]\\x1b[0m SELinux policy missing at {} and onuron.selinux=off was requested: booting WITHOUT SELinux (bring-up only)",
                    policy_path
                ));
                return;
            }
            kmsg(&format!(
                "\\x1b[1;31m[ FATAL ]\\x1b[0m SELinux policy file not found at {}: {} (refusing unenforced boot)",
                policy_path, e
            ));
            loop {
                thread::sleep(Duration::from_secs(60));
            }
        }
    };

    // Labels must exist before the policy becomes active: the kernel applies
    // the policy to the inode the moment it is loaded, and a domain transition
    // can only fire on a correctly labeled binary. At this point no policy is
    // loaded yet, so `setxattr(security.selinux)` is a kernel-capability
    // operation rather than a policy decision. A mislabeled enforcing boot is
    // worse than a refused one, so any labeling failure stops the boot.
    if let Err(reason) = label_rootfs_before_policy() {
        kmsg(&format!(
            "\\x1b[1;31m[ FATAL ]\\x1b[0m SELinux labeling failed: {reason} (refusing to load a policy over unlabeled files)"
        ));
        loop {
            thread::sleep(Duration::from_secs(60));
        }
    }

    match OpenOptions::new().write(true).open(selinux_load_path) {
        Ok(mut f) => match f.write_all(&policy) {
            Ok(_) => {
                log_ok(
                    "SELinux binary policy successfully committed to kernel (/sys/fs/selinux/load)",
                );
                // The kernel gives PID 1 the kernel SID at load time. Bind it to
                // init_t before enforcing, or no exec transition can ever fire.
                if let Err(e) = bind_to_init_domain() {
                    kmsg(&format!(
                        "\\x1b[1;31m[ FATAL ]\\x1b[0m could not bind PID 1 to init_t: {e} (refusing to boot as kernel_t)"
                    ));
                    loop {
                        thread::sleep(Duration::from_secs(60));
                    }
                }
                log_ok("PID 1 context bound to system_u:system_r:init_t");
                let mut verified_enforcing = false;
                let enforce_path = "/sys/fs/selinux/enforce";
                if let Ok(mut enforce_file) = OpenOptions::new().write(true).open(enforce_path) {
                    if enforce_file.write_all(b"1").is_ok() {
                        // Read back to verify kernel accepted enforcing mode
                        if let Ok(val) = fs::read_to_string(enforce_path) {
                            if val.trim() == "1" {
                                verified_enforcing = true;
                                log_ok("SELinux policy active and verified in enforcing mode (enforce=1)");
                            }
                        }
                    }
                }
                if !verified_enforcing {
                    kmsg("\\x1b[1;31m[ FATAL ]\\x1b[0m SELinux policy loaded but enforcing mode could not be verified; refusing to boot unenforced");
                    loop {
                        thread::sleep(Duration::from_secs(60));
                    }
                }
            }
            Err(e) => {
                log_warn(&format!(
                    "Failed writing SELinux binary policy to kernel: {}",
                    e
                ));
            }
        },
        Err(e) => {
            log_warn(&format!(
                "Cannot open {} with write permissions: {}",
                selinux_load_path, e
            ));
        }
    }
}

/// fscrypt v2 is intentionally *not* applied here.
///
/// The user-data key is derived from the PIN, which does not exist at boot, and
/// nilkeyd deliberately refuses to emit the unwrapped key over its socket. The
/// key handoff happens at the unlock event instead (`nilshell` runs
/// `nilkeyd fscrypt --pin …`), so claiming encryption before then would be
/// false. Boot metadata (`/data/system`, `/data/nilos`) stays readable so the
/// unlock path can run at all.
fn note_fscrypt_deferred() {
    log_info(
        "fscrypt: encrypted user data stays locked until PIN unlock (nilkeyd applies the policy)",
    );
}

fn setup_cgroups() {
    let cgroup_root = std::path::Path::new("/sys/fs/cgroup");
    let controllers_file = cgroup_root.join("cgroup.controllers");
    let subtree_control = cgroup_root.join("cgroup.subtree_control");

    let system_slice = cgroup_root.join("system.slice");
    let onuron_slice = cgroup_root.join("onuron.slice");
    let nilos_slice = cgroup_root.join("nilos.slice");

    let _ = fs::create_dir_all(&system_slice);
    let _ = fs::create_dir_all(&onuron_slice);
    let _ = fs::create_dir_all(&nilos_slice);

    if !controllers_file.exists() {
        log_info("cgroups v2 controllers file not present (kernel restricted or virtual)");
        return;
    }

    if let Ok(controllers_text) = fs::read_to_string(&controllers_file) {
        let available: Vec<&str> = controllers_text.split_whitespace().collect();
        let targets = ["cpu", "memory", "pids", "io"];
        let to_enable: Vec<String> = targets
            .iter()
            .filter(|t| available.contains(t))
            .map(|t| format!("+{}", t))
            .collect();

        if !to_enable.is_empty() {
            let enable_cmd = to_enable.join(" ");
            let _ = fs::write(&subtree_control, &enable_cmd);
            let onuron_subtree = onuron_slice.join("cgroup.subtree_control");
            let _ = fs::write(&onuron_subtree, &enable_cmd);

            let active = fs::read_to_string(&subtree_control).unwrap_or_default();
            let clean_active = active.trim();
            if !clean_active.is_empty() {
                log_ok(&format!(
                    "cgroups v2 controllers verified active: [{}] (system.slice, onuron.slice)",
                    clean_active
                ));
                return;
            } else {
                log_warn("cgroups v2 subtree_control write did not activate requested controllers");
            }
        }
    }

    log_ok("Cgroups v2 control group initialized (/sys/fs/cgroup/onuron.slice)");
}

fn write_system_env() {
    // Set ONURON_OOBE_DONE / NILOS_OOBE_DONE env variable for spawned services
    let oobe_done = std::path::Path::new("/data/config/oobe_done").exists()
        || std::path::Path::new("/data/nilos/oobe_done").exists();

    let env_content = format!(
        "ONURON_OOBE_DONE={}\nNILOS_OOBE_DONE={}\n",
        if oobe_done { "1" } else { "0" },
        if oobe_done { "1" } else { "0" }
    );
    let _ = fs::write("/run/onuron/env", &env_content);
    let _ = fs::write("/run/nilos/env", &env_content);
}

fn handle_system_shutdown(action: &str, supervisor: &mut Supervisor) {
    log_info(&format!("Initiating system {}", action));
    supervisor.shutdown();
    #[cfg(target_os = "linux")]
    unsafe {
        libc::sync();
        if action == "poweroff" || action == "halt" {
            libc::reboot(libc::RB_POWER_OFF);
        } else if action == "reboot" {
            libc::reboot(libc::RB_AUTOBOOT);
        }
    }
    log_ok("All storage buffers synchronized to disk. System halted safely.");
    std::process::exit(0);
}

fn readiness_budget_ms() -> u64 {
    // `onuron.readiness_ms=<n>` overrides the core-service readiness budget
    // on development/QEMU hosts. The device default stays at 10 s so a stuck
    // service is still surfaced quickly on real hardware.
    if let Ok(cmdline) = fs::read_to_string("/proc/cmdline") {
        for token in cmdline.split_ascii_whitespace() {
            if let Some(rest) = token.strip_prefix("onuron.readiness_ms=") {
                if let Ok(ms) = rest.trim().parse::<u64>() {
                    if ms > 0 && ms <= 600_000 {
                        return ms;
                    }
                }
            }
        }
    }
    10_000
}

fn check_persistence_test(supervisor: &mut Supervisor) {
    if let Ok(cmdline) = fs::read_to_string("/proc/cmdline") {
        if cmdline.contains("onuron.test_persistence=write") {
            log_info("Executing automated persistence test: WRITE phase...");
            let marker_path = "/data/persistence_test_marker.bin";
            let test_payload = b"ONURON_EXT4_PERSISTENCE_TEST_PAYLOAD_V1_VERIFIED";

            // Verify /data is NOT tmpfs
            if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
                let is_block_mount = mounts
                    .lines()
                    .any(|l| l.contains("/data ext4") || l.contains("/data ext2"));
                if !is_block_mount {
                    kmsg("\x1b[1;31m[ FAIL ]\x1b[0m Persistence test failed: /data is not mounted from real ext block device!");
                    handle_system_shutdown("halt", supervisor);
                    return;
                }
            }

            match fs::write(marker_path, test_payload) {
                Ok(_) => {
                    #[cfg(target_os = "linux")]
                    unsafe {
                        libc::sync();
                    }
                    log_ok("Persistence marker written and synced to /data");
                    log_ok("Persistence test WRITE phase completed successfully");
                    handle_system_shutdown("poweroff", supervisor);
                }
                Err(e) => {
                    kmsg(&format!(
                        "\x1b[1;31m[ FAIL ]\x1b[0m Failed writing persistence marker: {}",
                        e
                    ));
                    handle_system_shutdown("halt", supervisor);
                }
            }
        } else if cmdline.contains("onuron.test_persistence=verify") {
            log_info("Executing automated persistence test: VERIFY phase...");
            let marker_path = "/data/persistence_test_marker.bin";
            let expected_payload = b"ONURON_EXT4_PERSISTENCE_TEST_PAYLOAD_V1_VERIFIED";

            // Verify /data is NOT tmpfs
            if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
                let is_block_mount = mounts
                    .lines()
                    .any(|l| l.contains("/data ext4") || l.contains("/data ext2"));
                if !is_block_mount {
                    kmsg(
                        "\x1b[1;31m[ FAIL ]\x1b[0m Persistence test verify failed: /data is tmpfs!",
                    );
                    handle_system_shutdown("halt", supervisor);
                    return;
                }
            }

            match fs::read(marker_path) {
                Ok(content) if content == expected_payload => {
                    log_ok(
                        "Persistence marker verified across reboot: payload matches byte-for-byte",
                    );
                    log_ok("Persistence test VERIFY phase completed successfully");
                    handle_system_shutdown("poweroff", supervisor);
                }
                Ok(content) => {
                    kmsg(&format!(
                        "\x1b[1;31m[ FAIL ]\x1b[0m Persistence marker corrupt (read {} bytes)",
                        content.len()
                    ));
                    handle_system_shutdown("halt", supervisor);
                }
                Err(e) => {
                    kmsg(&format!(
                        "\x1b[1;31m[ FAIL ]\x1b[0m Persistence marker missing after reboot: {}",
                        e
                    ));
                    handle_system_shutdown("halt", supervisor);
                }
            }
        }
    }
}

/// `onuron.soak_secs=<n>` (and optional `onuron.soak_interval=<n>`) is a QEMU
/// test hook, not a product mode. It starts the guest sampler after boot so
/// the host harness can watch system RSS/FD/process counts over time.
fn start_soak_if_requested() {
    let Ok(cmdline) = fs::read_to_string("/proc/cmdline") else {
        return;
    };
    let mut secs: Option<u64> = None;
    let mut interval: u64 = 5;
    for token in cmdline.split_ascii_whitespace() {
        if let Some(rest) = token.strip_prefix("onuron.soak_secs=") {
            secs = rest.parse().ok();
        } else if let Some(rest) = token.strip_prefix("onuron.soak_interval=") {
            if let Ok(value) = rest.parse::<u64>() {
                interval = value.clamp(1, 3_600);
            }
        }
    }
    let Some(secs) = secs.filter(|s| *s > 0) else {
        return;
    };
    match Command::new("/usr/bin/nilsoak")
        .arg(secs.to_string())
        .arg(interval.to_string())
        .spawn()
    {
        Ok(mut child) => {
            log_info(&format!(
                "Soak sampler started for {secs}s (interval {interval}s)"
            ));
            // Reap it so PID 1 does not leave a zombie if poweroff is refused.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => log_warn(&format!("soak sampler could not start: {e}")),
    }
}

/// Start every service whose activation listener has a pending connection.
/// Returns the names started in this pass.
fn spawn_pending_activations(
    supervisor: &mut Supervisor,
    activator: &SocketActivationManager,
    config: &Config,
) -> Vec<String> {
    let mut started = Vec::new();
    for name in activator.check_pending() {
        if supervisor.is_running(&name) {
            continue;
        }
        if let Some(spec) = config.services.iter().find(|s| s.name == name) {
            log_info(&format!("Socket activation triggered for {name}"));
            supervisor.spawn_with_fd(
                &ServiceSpec {
                    name: spec.name.clone(),
                    exec: spec.exec.clone(),
                    restart: spec.restart.clone(),
                },
                activator.get_raw_fd(&name),
            );
            started.push(name);
        }
    }
    started
}

/// `onuron.activate=<name>[,<name>...]` is a QEMU/bring-up test hook: it opens
/// a connection to each activation socket, so the real activation path (label
/// the listener, queue the connection, start the daemon with the descriptor)
/// runs during a boot instead of being assumed to work.
///
/// Product boots stay lazy -- only a client connection starts these services.
fn activate_on_request(
    supervisor: &mut Supervisor,
    activator: &SocketActivationManager,
    config: &Config,
) {
    let Ok(cmdline) = fs::read_to_string("/proc/cmdline") else {
        return;
    };
    let mut requested: Vec<&str> = Vec::new();
    for token in cmdline.split_ascii_whitespace() {
        if let Some(rest) = token.strip_prefix("onuron.activate=") {
            requested.extend(rest.split(',').filter(|name| !name.is_empty()));
        }
    }
    if requested.is_empty() {
        return;
    }

    // The probe is the client: it connects (triggering activation), sends a
    // framed Ping and requires a Pong, so the peer rules and the read/write
    // path are exercised, not just the accept.
    let mut probes = Vec::new();
    for name in &requested {
        let Some(path) = activator.path(name) else {
            log_warn(&format!(
                "onuron.activate: '{name}' has no registered activation socket"
            ));
            continue;
        };
        match Command::new("/usr/bin/nilipcprobe").arg(path).spawn() {
            Ok(child) => {
                log_info(&format!("IPC probe started for '{name}'"));
                probes.push(child);
            }
            Err(e) => log_warn(&format!("onuron.activate: probe for '{name}' failed: {e}")),
        }
    }

    // Drive the supervisor while waiting for the readiness markers, so the
    // report that follows describes the services that were just activated.
    let deadline = Instant::now() + Duration::from_secs(5);
    let ready_dir = std::path::Path::new("/run/onuron/ready");
    while Instant::now() < deadline {
        spawn_pending_activations(supervisor, activator, config);
        if requested.iter().all(|name| ready_dir.join(name).exists()) {
            break;
        }
        supervisor.tick();
        thread::sleep(Duration::from_millis(50));
    }
    // The probe has its own read timeout, so this cannot hang the boot; reaping
    // it keeps PID 1 from leaving a zombie.
    for mut probe in probes {
        let _ = probe.wait();
    }
}

/// `onuron.app_probe=1` is a QEMU/bring-up hook: it runs the native app
/// end-to-end probe (sign -> .nilax -> nilpkg install -> nilrt launch in the
/// app SELinux domain) and waits for it, so the boot log carries the app's own
/// report instead of a claim that the path works.
fn run_app_probe_if_requested() {
    let Ok(cmdline) = fs::read_to_string("/proc/cmdline") else {
        return;
    };
    if !cmdline
        .split_ascii_whitespace()
        .any(|t| t == "onuron.app_probe=1")
    {
        return;
    }
    // ADR-0044 broker probe: forwarded as an env var (the probe reads env,
    // and a cmdline token is the only way the harness can ask for it). The
    // granted and denied halves run as separate processes, like the product
    // launcher does per app launch (a second in-process sandbox launch hits
    // supervisor-thread limits in the bring-up image).
    let app_ipc = cmdline
        .split_ascii_whitespace()
        .any(|t| t == "onuron.app_ipc_probe=1");
    let modes: &[Option<&str>] = if app_ipc {
        &[Some("granted"), Some("denied")]
    } else {
        &[None]
    };
    for mode in modes {
        let mut command = Command::new("/usr/bin/nilapp-probe");
        if let Some(mode) = mode {
            command.env("ONURON_APP_IPC_PROBE", *mode);
        }
        match command.spawn() {
            Ok(mut child) => {
                log_info("Native app probe started (sign, install, launch)");
                match child.wait() {
                    Ok(status) if status.success() => log_ok("Native app probe finished"),
                    Ok(status) => log_warn(&format!("Native app probe failed: {status}")),
                    Err(e) => log_warn(&format!("Native app probe could not be waited for: {e}")),
                }
            }
            Err(e) => log_warn(&format!("native app probe could not start: {e}")),
        }
    }
}

/// `onuron.selinux_report=1` asks the readiness markers to be read back and
/// logged as `SELinux service domain: <name>=<context>`.
///
/// Each service writes the context it is *actually running in* into its own
/// `/run/onuron/ready/<name>` marker (`nilsd::notify_ready`). PID 1 only reads
/// the marker, so proving a domain transition never requires `ptrace` over the
/// domain being checked -- a permission that would undo the confinement.
fn report_service_domains() {
    let Ok(cmdline) = fs::read_to_string("/proc/cmdline") else {
        return;
    };
    if !cmdline
        .split_ascii_whitespace()
        .any(|t| t == "onuron.selinux_report=1")
    {
        return;
    }
    let ready_dir = std::path::Path::new("/run/onuron/ready");
    let Ok(entries) = fs::read_dir(ready_dir) else {
        log_warn(&format!(
            "SELinux domain report requested but {} is unreadable",
            ready_dir.display()
        ));
        return;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    let mut reported = 0usize;
    for name in names {
        let Ok(content) = fs::read_to_string(ready_dir.join(&name)) else {
            continue;
        };
        let Some(context) = content
            .lines()
            .find_map(|line| line.strip_prefix("selinux="))
        else {
            continue;
        };
        log_ok(&format!("SELinux service domain: {name}={context}"));
        reported += 1;
    }
    if reported == 0 {
        log_warn("SELinux domain report requested, but no service reported a domain");
    }
}

fn main() {
    // Lock down the process umask before anything is created: all daemon IPC
    // sockets are born world-writable by default, which lets an unprivileged
    // local user talk to (and sometimes read from) any service. 077 keeps
    // sockets readable/writable only by the owning user.
    #[cfg(target_os = "linux")]
    {
        use libc::c_uint;
        unsafe {
            extern "C" {
                fn umask(mask: c_uint) -> c_uint;
            }
            let _ = umask(0o077);
        }
    }

    mount_early_fs();

    kmsg("\x1b[1;36m=========================================================\x1b[0m");
    kmsg("\x1b[1;36m       Onuron OS Initializing (PID 1 System Init)        \x1b[0m");
    kmsg("\x1b[1;36m=========================================================\x1b[0m");

    // Boot-manifest verification (P1-1.1, ADR-0046 slice 1): only when
    // the bootloader measured the initramfs and passed its content
    // digest on the command line. Mismatch refuses supervision and
    // drops to recovery. In QEMU the harness plays bootloader, so a
    // pass proves tamper evidence of the checking code, not a
    // hardware root of trust.
    match boot_manifest::verify() {
        Ok(Some(signer)) => log_ok(&format!(
            "Boot manifest verified (tamper evidence, ADR-0046 software root; signer {signer})"
        )),
        Ok(None) => {
            log_info("Boot manifest check skipped (no bootloader digest on kernel command line)")
        }
        Err(e) => enter_recovery(&format!("Boot manifest verification failed: {e}")),
    }

    setup_cgroups();
    mount_data_partition();
    mount_firmware_partitions();
    load_selinux();
    note_fscrypt_deferred();

    // Recovery decision: an explicit kernel flag or too many consecutive
    // failed boots drops the device into `nilrecovery` instead of the UI.
    match decide_boot() {
        BootDecision::Recovery { reason } => enter_recovery(&reason.describe()),
        BootDecision::Normal { failed_boots } => {
            // Persist the incremented counter *before* services start; it is
            // only cleared once boot genuinely completes below. If we die
            // before that point, the next boot sees the higher count.
            if let Err(e) = recovery::write_boot_count(recovery::BOOT_COUNT_PATH, failed_boots) {
                log_warn(&format!("Could not persist boot counter: {}", e));
            }
        }
    }

    check_live_install();
    write_system_env();

    let boot_start = Instant::now();

    let oobe_done = std::path::Path::new("/data/config/oobe_done").exists()
        || std::path::Path::new("/data/nilos/oobe_done").exists();

    if !oobe_done {
        log_info("First boot detected — OOBE setup wizard will be launched by shell");
    } else {
        log_ok("System configured — normal operational mode active");
    }

    let config_str = fs::read_to_string("/etc/nilos/services.toml")
        .unwrap_or_else(|_| include_str!("../../etc/nilos/services.toml").to_string());
    let config: Config = match toml::from_str::<Config>(&config_str) {
        Ok(c) => match c.validate() {
            Ok(()) => c,
            Err(err) => {
                kmsg(&format!(
                    "\x1b[1;31m[ FATAL ]\x1b[0m Invalid services.toml schema: {}",
                    err
                ));
                loop {
                    thread::sleep(Duration::from_secs(60));
                }
            }
        },
        Err(e) => {
            kmsg(&format!(
                "\x1b[1;31m[ FATAL ]\x1b[0m Could not parse services.toml: {}",
                e
            ));
            loop {
                thread::sleep(Duration::from_secs(60));
            }
        }
    };

    let mut activator = SocketActivationManager::new();

    for s in &config.services {
        if let Some(sock_path) = &s.socket_activation {
            if let Err(e) = activator.register(&s.name, sock_path, s.socket_label.as_deref()) {
                // Not fatal: the boot continues, the daemon's accept fails, and
                // the SELinux gate sees the denial. Never print success here.
                log_warn(&format!(
                    "socket activation for '{}' could not be registered: {}",
                    s.name, e
                ));
            }
        }
    }
    log_ok("Socket activation manager initialized");

    // Only start services that are not purely on-demand socket activated
    let services: Vec<ServiceSpec> = config
        .services
        .iter()
        .filter(|s| s.socket_activation.is_none())
        .map(|s| ServiceSpec {
            name: s.name.clone(),
            exec: s.exec.clone(),
            restart: s.restart.clone(),
        })
        .collect();
    let mut supervisor = Supervisor::new(services);
    supervisor.start_all();

    // Give services a brief moment to settle (50ms) to detect immediate launch crashes
    thread::sleep(Duration::from_millis(50));

    // Core services that MUST be running for Onuron OS to be considered operational
    let core_services = [
        "nild", "nilkeyd", "nilbus", "netd", "audiod", "powerd", "nilshell",
    ];
    let mut boot_failed = match supervisor.check_core_health(&core_services) {
        Ok(()) => false,
        Err(failed) => {
            for core in failed {
                kmsg(&format!(
                    "\x1b[1;31m[ FAIL ]\x1b[0m Core service '{}' failed to start or crashed!",
                    core
                ));
            }
            true
        }
    };

    // Core services readiness probes (socket existence and service liveness)
    // Readiness probes: nilshell has no socket/marker; verify by process
    // existence via supervisor.check_core_health instead.
    let readiness_probes: [(&str, Option<&std::path::Path>); 6] = [
        ("nild", Some(std::path::Path::new("/run/onuron/ready/nild"))),
        (
            "nilkeyd",
            Some(std::path::Path::new("/run/nilos/keyd.sock")),
        ),
        ("nilbus", Some(std::path::Path::new("/run/nilos/bus.sock"))),
        ("netd", Some(std::path::Path::new("/run/onuron/net.sock"))),
        (
            "audiod",
            Some(std::path::Path::new("/run/onuron/audio.sock")),
        ),
        (
            "powerd",
            Some(std::path::Path::new("/run/onuron/power.sock")),
        ),
    ];

    // Bounded retry loop for readiness checks. The default budget is tight
    // (10 s) to surface a genuinely stuck service quickly on device; virtual
    // development hosts can raise it with `onuron.readiness_ms=<n>` on the
    // kernel command line, which is what the QEMU smoke harness does — CI
    // runners can be slow enough under load that 10 s produces a false
    // degradation verdict while every service is healthy.
    let max_readiness_wait = Duration::from_millis(readiness_budget_ms());
    let poll_interval = Duration::from_millis(100);
    let readiness_start = Instant::now();
    let mut readiness_ok = false;
    let mut last_not_ready = Vec::new();

    while readiness_start.elapsed() < max_readiness_wait {
        supervisor.tick();
        match supervisor.check_readiness(&readiness_probes) {
            Ok(()) => {
                readiness_ok = true;
                break;
            }
            Err(not_ready) => {
                last_not_ready = not_ready;
                if let Err(failed) = supervisor.check_core_health(&core_services) {
                    for core in failed {
                        kmsg(&format!("\x1b[1;31m[ FAIL ]\x1b[0m Core service '{}' crashed during boot initialization!", core));
                    }
                    boot_failed = true;
                    break;
                }
                thread::sleep(poll_interval);
            }
        }
    }

    if boot_failed {
        kmsg("\x1b[1;31m[ FATAL ]\x1b[0m Onuron OS boot failed: core services not operational");
    } else if !readiness_ok {
        kmsg(&format!(
            "\x1b[1;33m[ WARN ]\x1b[0m Core service readiness timed out after {:.2} ms (pending: {:?})",
            readiness_start.elapsed().as_secs_f64() * 1000.0,
            last_not_ready
        ));
        kmsg("\x1b[1;33m[ WARN ]\x1b[0m Onuron OS boot degraded: core readiness incomplete");
    } else {
        log_ok("Core service sockets verified ready");
        log_ok(&format!(
            "Core services verified healthy ({}/{} active)",
            core_services.len(),
            core_services.len()
        ));
        activate_on_request(&mut supervisor, &activator, &config);
        report_service_domains();
        run_app_probe_if_requested();
        log_ok(&format!(
            "Onuron OS boot completed in {:.2} ms ({} services active, core services verified healthy)",
            boot_start.elapsed().as_secs_f64() * 1000.0,
            supervisor.live_count()
        ));

        // Boot reached completion: clear failed-boot counter
        if let Err(e) = recovery::write_boot_count(
            recovery::BOOT_COUNT_PATH,
            recovery::successful_boot_counter(),
        ) {
            log_warn(&format!("Could not clear boot counter: {}", e));
        }
    }

    // Check if booted with persistence test flag
    check_persistence_test(&mut supervisor);

    // Optional soak sampler (QEMU test hook); powers off when its run ends.
    start_soak_if_requested();

    // Supervision Loop
    loop {
        if !supervisor.tick() {
            break;
        }

        // On-demand socket activation poll
        spawn_pending_activations(&mut supervisor, &activator, &config);

        // Check for pending shutdown / reboot requests. Only a trusted writer
        // (root / the shell daemon's uid) may trigger a power action; the file
        // must be owned by uid 0. This closes the "any local uid can reboot"
        // hole: an unprivileged user can no longer drop a file here and force
        // a reboot/poweroff.
        let power_req = std::path::Path::new("/run/onuron/power_action");
        if power_req.exists() {
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::fs::MetadataExt;
                let trusted = std::fs::metadata(power_req)
                    .map(|m| m.uid() == 0)
                    .unwrap_or(false);
                if !trusted {
                    log_warn("Ignoring power_action: file not owned by root (untrusted writer)");
                    let _ = fs::remove_file(power_req);
                    // skip processing this cycle
                } else {
                    if let Ok(action) = fs::read_to_string(power_req) {
                        let action = action.trim();
                        let _ = fs::remove_file(power_req);
                        handle_system_shutdown(action, &mut supervisor);
                        break;
                    }
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                if let Ok(action) = fs::read_to_string(power_req) {
                    let action = action.trim();
                    let _ = fs::remove_file(power_req);
                    handle_system_shutdown(action, &mut supervisor);
                    break;
                }
            }
        }

        thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_suffix_parsing() {
        assert_eq!(
            slot_suffix_from_cmdline("console=ttyMSM0 androidboot.slot_suffix=_b"),
            "_b"
        );
        assert_eq!(
            slot_suffix_from_cmdline("androidboot.slot_suffix=_a quiet"),
            "_a"
        );
        assert_eq!(slot_suffix_from_cmdline("console=ttyS0"), "_a");
        assert_eq!(slot_suffix_from_cmdline("androidboot.slot_suffix=_x"), "_a");
        assert_eq!(slot_suffix_from_cmdline(""), "_a");
    }

    #[test]
    fn test_embedded_services_config_is_valid() {
        let config_str = include_str!("../../etc/nilos/services.toml");
        let config: Config =
            toml::from_str(config_str).expect("Embedded services.toml must be valid TOML");
        assert!(
            config.validate().is_ok(),
            "Embedded services.toml must pass schema validation"
        );
        assert!(
            config.services.len() >= 7,
            "Must contain all core mobile daemons"
        );
    }

    #[test]
    fn test_services_validation_rejects_duplicates_and_empty() {
        let duplicate_toml = r#"
            [[services]]
            name = "nild"
            exec = "/usr/bin/nild"

            [[services]]
            name = "nild"
            exec = "/usr/bin/nild_other"
        "#;
        let config: Config = toml::from_str(duplicate_toml).unwrap();
        let err = config.validate().unwrap_err();
        assert!(err.contains("Duplicate service name: 'nild'"));

        let empty_exec_toml = r#"
            [[services]]
            name = "powerd"
            exec = "   "
        "#;
        let config2: Config = toml::from_str(empty_exec_toml).unwrap();
        let err2 = config2.validate().unwrap_err();
        assert!(err2.contains("empty exec path"));
    }

    #[test]
    fn sweep_removes_only_grant_files_and_tolerates_a_missing_dir() {
        let dir = std::env::temp_dir().join(format!("nilinit-grant-sweep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // Missing directory: nothing to sweep, no error.
        assert_eq!(sweep_stale_app_grants(&dir), 0);

        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("18441.grant"), "service=powerd\n").unwrap();
        fs::write(dir.join("18442.grant"), "service=netd\n").unwrap();
        fs::write(dir.join("keep.txt"), "not a grant\n").unwrap();
        assert_eq!(sweep_stale_app_grants(&dir), 2);
        assert!(!dir.join("18441.grant").exists());
        assert!(!dir.join("18442.grant").exists());
        assert!(dir.join("keep.txt").exists(), "non-grant files stay put");
        let _ = fs::remove_dir_all(&dir);
    }
}
