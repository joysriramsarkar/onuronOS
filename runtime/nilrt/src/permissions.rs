// runtime/nilrt/src/permissions.rs — App permission policy (E2).
//
// This module is deliberately *pure*: it turns (granted permissions, a
// requested operation) into a decision and into a concrete restriction plan.
// The kernel-level application of that plan lives in `sandbox.rs`; keeping the
// decision logic dependency-free means it can be unit-tested on the Windows
// dev host, where namespaces/seccomp/mounts are unavailable.
//
// HONESTY NOTE: `check_path` is *lexical* and does not resolve symlinks or
// account for TOCTOU races. It remains the pure decision unit; the sandbox's
// seccomp user-notification supervisor (`notify.rs`) resolves the path the
// kernel would actually reach (inside the app's root) and then calls
// [`AppPolicy::check_mediated_path`], which also knows about the private
// scratch mounts and the read-only runtime files every app needs to start.
// Full race-freedom between the check and the kernel's own lookup is not
// claimed: see ADR-0022.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// Outcome of a permission check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    Allowed,
    Denied { permission: String, reason: String },
}

impl PermissionDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, PermissionDecision::Allowed)
    }

    pub fn denied_permission(&self) -> Option<&str> {
        match self {
            PermissionDecision::Denied { permission, .. } => Some(permission.as_str()),
            PermissionDecision::Allowed => None,
        }
    }
}

/// The single source of truth: is `requested` in the app's granted set?
///
/// `granted` is the set of permissions the user/OS actually granted, *not* the
/// set the package asked for in its manifest. A package declaring `camera` but
/// not being granted it must be denied.
pub fn check_app_permissions(granted: &[String], requested: &str) -> PermissionDecision {
    if granted.iter().any(|g| g == requested) {
        PermissionDecision::Allowed
    } else {
        PermissionDecision::Denied {
            permission: requested.to_string(),
            reason: format!("app does not hold the '{requested}' permission"),
        }
    }
}

/// Map a device node path to the permission that gates it. `None` means the
/// path is not a recognised permission-bearing device (it is then governed by
/// the ordinary storage rules).
///
/// Rationale: `/dev/video*` is the V4L2 camera interface, `/dev/snd/*` the
/// ALSA audio devices, `/dev/gps*` a GNSS receiver, `/dev/rfkill` the radio
/// kill switch. A package without the matching permission must not open these.
pub fn device_permission(path: &Path) -> Option<&'static str> {
    let s = path.to_string_lossy();
    if s.starts_with("/dev/video") {
        Some("camera")
    } else if s.starts_with("/dev/snd") || s.starts_with("/dev/dsp") || s.starts_with("/dev/audio")
    {
        Some("audio")
    } else if s.starts_with("/dev/gps") {
        Some("location")
    } else if s.starts_with("/dev/rfkill") || s.starts_with("/dev/bluetooth") {
        Some("bluetooth")
    } else {
        None
    }
}

/// Read-only paths every sandboxed app needs, whatever its manifest says:
/// the dynamic loader and system libraries, the locale database, its own
/// `/proc` (a fresh instance scoped to the app's PID namespace) and the
/// pseudo-devices that carry no user data.
///
/// These are *runtime* paths, not user storage. They are only consulted for
/// reads by the seccomp supervisor; an app that wants to read user files still
/// needs `storage.read`.
pub const RUNTIME_READ_PREFIXES: &[&str] = &[
    "/lib",
    "/lib64",
    "/usr/lib",
    "/usr/lib64",
    "/usr/local/lib",
    "/etc/ld.so.cache",
    "/etc/ld.so.preload",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/localtime",
    "/proc",
];

/// Pseudo-devices that are safe for any app. They expose no user data and no
/// hardware; unlike `/dev/video*` they are not permission-bearing.
pub const SAFE_DEVICE_PATHS: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
];

/// A granted permission that opens exactly one system-service socket to the
/// app through the broker (ADR-0044). The launcher issues a per-uid grant
/// file for `service`, the sandbox makes `path` visible (bind mount in
/// rootfs mode; already visible in no-rootfs mode), and the daemon checks
/// the kernel-attested peer uid against the grant. No permission, no
/// visibility, no grant — three independent denials, any of which suffices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServiceSocket {
    pub permission: &'static str,
    pub service: &'static str,
    pub path: &'static str,
}

/// The broker socket table. One row per permission-gated service socket;
/// adding a row is a security decision and needs the matching SELinux /
/// ipc-policy review in the same change.
pub const SERVICE_SOCKETS: &[ServiceSocket] = &[
    ServiceSocket {
        permission: "power.read",
        service: "powerd",
        path: "/run/onuron/power.sock",
    },
    // Read-only network *state* (ADR-0044 amendment): the daemon restricts
    // broker peers to Ping/status/NetGetState; a wifi scan discloses nearby
    // networks and stays a privileged-client operation.
    ServiceSocket {
        permission: "network.state",
        service: "netd",
        path: "/run/onuron/net.sock",
    },
    // Posting notifications (ADR-0044 amendment 2): a *write*, so unlike
    // the rows above the daemon must attribute it — notifyd overrides the
    // claimed app with the grant file's app_id for broker peers.
    ServiceSocket {
        permission: "notify.post",
        service: "notifyd",
        path: "/run/nilos/notify.sock",
    },
    // DNS resolution (ADR-0044 amendment 3): read-only resolve/stats;
    // cache insertion stays a privileged-client operation (poisoning).
    ServiceSocket {
        permission: "dns.resolve",
        service: "dnsd",
        path: "/run/nilos/dns.sock",
    },
    // Media catalog reads (ADR-0044 amendment 4): read-only query/stats;
    // rescanning stays a privileged-client operation (it rewrites the
    // shared catalog index other clients trust).
    ServiceSocket {
        permission: "media.read",
        service: "mediad",
        path: "/run/nilos/media.sock",
    },
    // Perf aggregates (ADR-0044 amendment 5): CPU load + frame pacing
    // only. The snapshot's launch history names other apps, so the
    // daemon strips it for broker peers; recording stays privileged.
    ServiceSocket {
        permission: "perf.read",
        service: "nilperf",
        path: "/run/nilos/perf.sock",
    },
];

/// The broker socket a granted permission unlocks, if any.
pub fn service_socket_for_permission(permission: &str) -> Option<&'static ServiceSocket> {
    SERVICE_SOCKETS.iter().find(|s| s.permission == permission)
}

/// Every broker socket unlocked by a granted-permission set.
pub fn broker_sockets_for(granted: &[String]) -> Vec<&'static ServiceSocket> {
    SERVICE_SOCKETS
        .iter()
        .filter(|s| granted.iter().any(|g| g == s.permission))
        .collect()
}

/// A per-app policy: where its private data lives and what it may do.
#[derive(Debug, Clone)]
pub struct AppPolicy {
    /// The app's private data directory. Reads/writes here need no storage
    /// permission because the directory is already app-isolated.
    pub data_dir: PathBuf,
    /// Permissions actually granted to the app.
    pub granted: Vec<String>,
    /// Extra read-only paths granted to this app (its installed image, the
    /// interpreter running it). Only used by [`AppPolicy::check_mediated_path`].
    pub read_only_paths: Vec<PathBuf>,
}

impl AppPolicy {
    pub fn new(data_dir: impl Into<PathBuf>, granted: Vec<String>) -> Self {
        Self {
            data_dir: data_dir.into(),
            granted,
            read_only_paths: Vec::new(),
        }
    }

    /// Add app-specific read-only paths (installed image / interpreter).
    pub fn with_read_only_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.read_only_paths = paths;
        self
    }

    fn require(&self, permission: &str) -> PermissionDecision {
        check_app_permissions(&self.granted, permission)
    }

    /// Decide an explicit open()/write on `path`.
    ///
    /// * Paths inside the app's own data dir are always allowed — the data dir
    ///   is the app's private storage and needs no storage permission.
    ///   (Computed lexically; see the module honesty note.)
    /// * A recognised device node is gated by its specific permission
    ///   (`camera`, `audio`, …), regardless of `write`.
    /// * Writing anywhere else requires `storage.write`; reading requires
    ///   `storage.read`.
    pub fn check_path(&self, path: &Path, write: bool) -> PermissionDecision {
        if is_within(path, &self.data_dir) {
            return PermissionDecision::Allowed;
        }
        if let Some(perm) = device_permission(path) {
            return self.require(perm);
        }
        let perm = if write {
            "storage.write"
        } else {
            "storage.read"
        };
        self.require(perm)
    }

    pub fn has_permission(&self, perm: &str) -> bool {
        self.granted.iter().any(|g| g == perm)
    }

    /// Decide a syscall path resolved by the seccomp supervisor.
    ///
    /// Differences from [`AppPolicy::check_path`]:
    ///  * the private scratch mounts (`/tmp`, `/dev/shm`) stay writable, as
    ///    they are in `plan_restrictions` / `plan_sandbox_mounts`;
    ///  * reads of the runtime files an app cannot start without (loader,
    ///    libraries, locale, its own `/proc`, safe pseudo-devices) are allowed;
    ///  * reads of this app's installed image / interpreter are allowed.
    ///
    /// Everything else follows the pure policy: a permission-bearing device is
    /// gated by its permission, a write needs `storage.write`, a read needs
    /// `storage.read`.
    /// Like [`AppPolicy::check_mediated_path`], but `host_path` is the
    /// same target expressed in the supervisor's (host) namespace —
    /// `/proc/<app-pid>/root` + the logical path — for pivot_root
    /// launches where the app's view (`/data/...`) differs from the
    /// host layout (`<rootfs>/data/...`, which is where `data_dir`
    /// points). A host-mapped path inside `data_dir` is the app's
    /// private storage regardless of its in-rootfs spelling.
    pub fn check_mediated_path_mapped(
        &self,
        path: &Path,
        host_path: Option<&Path>,
        write: bool,
    ) -> PermissionDecision {
        if let Some(host) = host_path {
            if is_within(host, &self.data_dir) {
                return PermissionDecision::Allowed;
            }
        }
        self.check_mediated_path(path, write)
    }

    pub fn check_mediated_path(&self, path: &Path, write: bool) -> PermissionDecision {
        if is_within(path, &self.data_dir) {
            return PermissionDecision::Allowed;
        }
        if is_scratch_path(path) {
            return PermissionDecision::Allowed;
        }
        if let Some(perm) = device_permission(path) {
            return self.require(perm);
        }
        if is_safe_device_path(path) {
            return PermissionDecision::Allowed;
        }
        if !write
            && (is_runtime_read_path(path)
                || self
                    .read_only_paths
                    .iter()
                    .any(|allowed| is_within(path, allowed)))
        {
            return PermissionDecision::Allowed;
        }
        let perm = if write {
            "storage.write"
        } else {
            "storage.read"
        };
        self.require(perm)
    }
}

/// The always-writable private scratch mounts. They are per-app tmpfs
/// instances, so allowing them does not widen access to shared storage.
pub fn is_scratch_path(path: &Path) -> bool {
    is_within(path, Path::new("/tmp")) || is_within(path, Path::new("/dev/shm"))
}

pub fn is_safe_device_path(path: &Path) -> bool {
    let p = path.to_string_lossy();
    SAFE_DEVICE_PATHS.iter().any(|safe| p == *safe)
}

pub fn is_runtime_read_path(path: &Path) -> bool {
    RUNTIME_READ_PREFIXES
        .iter()
        .any(|prefix| is_within(path, Path::new(prefix)))
}

/// Concrete restrictions the sandbox should apply for a policy.
///
/// This is the bridge from *policy* to *kernel mechanism*:
///  * `read_only_root` + `writable_paths`: when the app lacks
///    `storage.write`, the sandbox root is remounted read-only and only these
///    paths are bind-mounted back writable.
///  * `device_masks`: device nodes matching these glob patterns are masked by
///    bind-mounting `/dev/null` over them.
///
/// TODO(kernel-enforcement): the mount plan above is the mechanism wired in
/// `sandbox.rs`; a path-checking seccomp user-notification supervisor is the
/// follow-up for finer-grained, race-free mediation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RestrictionPlan {
    pub read_only_root: bool,
    pub writable_paths: Vec<String>,
    pub device_masks: Vec<String>,
}

pub fn plan_restrictions(policy: &AppPolicy) -> RestrictionPlan {
    let can_write = policy.has_permission("storage.write");
    let mut device_masks = Vec::new();
    if !policy.has_permission("camera") {
        device_masks.push("/dev/video*".to_string());
    }
    if !policy.has_permission("audio") {
        device_masks.push("/dev/snd/*".to_string());
        device_masks.push("/dev/dsp*".to_string());
        device_masks.push("/dev/audio*".to_string());
    }
    if !policy.has_permission("location") {
        device_masks.push("/dev/gps*".to_string());
    }
    if !policy.has_permission("bluetooth") {
        // `device_permission` already classifies these; without a mask a
        // strict app could still open the radio nodes.
        device_masks.push("/dev/rfkill".to_string());
        device_masks.push("/dev/bluetooth*".to_string());
    }

    let mut writable_paths = Vec::new();
    if !can_write {
        // Even without storage.write an app needs its own data dir and a
        // scratch space; both are exposed read-write explicitly.
        writable_paths.push(policy.data_dir.to_string_lossy().into_owned());
        writable_paths.push("/tmp".to_string());
    }

    RestrictionPlan {
        read_only_root: !can_write,
        writable_paths,
        device_masks,
    }
}

/// Does `path` sit inside `dir` after lexical normalisation?
///
/// `..` is resolved textually so `<data>/../etc/passwd` is *not* treated as
/// being inside `<data>`. This is intentionally conservative and does not
/// touch the filesystem.
pub fn is_within(path: &Path, dir: &Path) -> bool {
    let p = normalize(path);
    let d = normalize(dir);
    if d.is_empty() || p.len() < d.len() {
        return false;
    }
    p[..d.len()]
        .iter()
        .zip(d.iter())
        .all(|(a, b)| component_eq(a, b))
}

fn component_eq(a: &OsString, b: &OsString) -> bool {
    // Windows filesystems are case-insensitive; fold case there so a path
    // spelled with different capitalisation cannot dodge the data-dir check.
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

fn normalize(path: &Path) -> Vec<OsString> {
    let mut out: Vec<OsString> = Vec::new();
    for c in path.components() {
        match c {
            Component::Prefix(p) => out.push(p.as_os_str().to_os_string()),
            Component::RootDir => out.push(OsString::from("/")),
            Component::CurDir => {}
            Component::ParentDir => {
                // Only pop a real component; never pop past the root sentinel.
                if out.last().map(|s| s != "/").unwrap_or(false) {
                    out.pop();
                }
            }
            Component::Normal(s) => out.push(s.to_os_string()),
        }
    }
    out
}

/// Match a single-`*` glob (the only form the plan emits) against a path.
pub fn matches_device_pattern(pattern: &str, path: &Path) -> bool {
    let p = path.to_string_lossy();
    match pattern.split_once('*') {
        Some((prefix, suffix)) => p.starts_with(prefix) && p.ends_with(suffix),
        None => p == pattern,
    }
}

/// Reserved for callers that want to reason about an existing path.
pub fn data_dir_for(data_root: &Path, app_id: &str) -> PathBuf {
    data_root.join(app_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(granted: &[&str]) -> AppPolicy {
        AppPolicy::new(
            PathBuf::from("/data/data/org.onuron.app"),
            granted.iter().map(|s| s.to_string()).collect(),
        )
    }

    #[test]
    fn missing_permission_is_denied_and_present_is_allowed() {
        let granted = vec!["storage.read".to_string()];
        assert!(check_app_permissions(&granted, "storage.read").is_allowed());
        let denied = check_app_permissions(&granted, "camera");
        assert_eq!(denied.denied_permission(), Some("camera"));
    }

    #[test]
    fn camera_is_required_for_video_devices() {
        let without = policy(&["storage.read"]);
        let denied = without.check_path(Path::new("/dev/video0"), true);
        assert_eq!(denied.denied_permission(), Some("camera"), "{denied:?}");

        let with = policy(&["camera"]);
        assert!(with.check_path(Path::new("/dev/video0"), true).is_allowed());
        // A different device still needs its own permission.
        assert_eq!(
            with.check_path(Path::new("/dev/snd/pcmC0D0p"), true)
                .denied_permission(),
            Some("audio")
        );
    }

    #[test]
    fn storage_write_is_required_outside_the_data_dir() {
        let without = policy(&["storage.read"]);
        let denied = without.check_path(Path::new("/etc/shadow"), true);
        assert_eq!(denied.denied_permission(), Some("storage.write"));

        let with = policy(&["storage.write"]);
        assert!(with
            .check_path(Path::new("/sdcard/notes.txt"), true)
            .is_allowed());
    }

    #[test]
    fn writing_inside_the_data_dir_needs_no_storage_permission() {
        let p = policy(&[]);
        assert!(p
            .check_path(Path::new("/data/data/org.onuron.app/state.json"), true)
            .is_allowed());
        assert!(p
            .check_path(Path::new("/data/data/org.onuron.app/sub/dir/file"), false)
            .is_allowed());
    }

    #[test]
    fn traversal_out_of_the_data_dir_is_not_inside() {
        let p = policy(&[]);
        // `<data>/../secret` must not be mistaken for app-private state.
        let escape = Path::new("/data/data/org.onuron.app/../secret");
        assert!(!is_within(escape, &p.data_dir));
        assert_eq!(
            p.check_path(escape, false).denied_permission(),
            Some("storage.read")
        );
    }

    #[test]
    fn reading_outside_requires_storage_read() {
        let without = policy(&[]);
        assert_eq!(
            without
                .check_path(Path::new("/etc/hosts"), false)
                .denied_permission(),
            Some("storage.read")
        );
        let with = policy(&["storage.read"]);
        assert!(with.check_path(Path::new("/etc/hosts"), false).is_allowed());
    }

    #[test]
    fn restriction_plan_matches_permissions() {
        let locked = plan_restrictions(&policy(&[]));
        assert!(
            locked.read_only_root,
            "no storage.write must mean a read-only root"
        );
        assert!(locked
            .writable_paths
            .contains(&"/data/data/org.onuron.app".to_string()));
        assert!(locked.writable_paths.contains(&"/tmp".to_string()));
        assert!(
            locked.device_masks.iter().any(|m| m == "/dev/video*"),
            "camera-less app must have video devices masked"
        );
        assert!(
            locked.device_masks.iter().any(|m| m == "/dev/audio*"),
            "audio-less app must mask the OSS audio nodes"
        );
        assert!(
            locked.device_masks.iter().any(|m| m == "/dev/rfkill"),
            "bluetooth-less app must mask the radio kill switch"
        );

        let full = plan_restrictions(&policy(&[
            "storage.write",
            "camera",
            "audio",
            "location",
            "bluetooth",
        ]));
        assert!(!full.read_only_root);
        assert!(full.writable_paths.is_empty());
        assert!(full.device_masks.is_empty());
    }

    #[test]
    fn device_patterns_are_single_star_globs() {
        assert!(matches_device_pattern(
            "/dev/video*",
            Path::new("/dev/video0")
        ));
        assert!(!matches_device_pattern(
            "/dev/video*",
            Path::new("/dev/snd/pcmC0D0p")
        ));
        assert!(matches_device_pattern(
            "/dev/snd/*",
            Path::new("/dev/snd/pcmC0D0p")
        ));
        assert!(!matches_device_pattern("/dev/snd/*", Path::new("/dev/snd")));
        assert!(matches_device_pattern("/dev/gps", Path::new("/dev/gps")));
    }

    #[test]
    fn mediated_policy_keeps_device_gating_ahead_of_storage() {
        // Holding storage.read must not turn into camera access.
        let p = policy(&["storage.read"]);
        assert_eq!(
            p.check_mediated_path(Path::new("/dev/video0"), false)
                .denied_permission(),
            Some("camera")
        );
        let q = policy(&["camera"]);
        assert!(q
            .check_mediated_path(Path::new("/dev/video0"), false)
            .is_allowed());
    }

    #[test]
    fn mediated_policy_allows_scratch_and_safe_devices() {
        let p = policy(&[]);
        assert!(p
            .check_mediated_path(Path::new("/tmp/scratch"), true)
            .is_allowed());
        assert!(p
            .check_mediated_path(Path::new("/dev/shm/x"), true)
            .is_allowed());
        assert!(p
            .check_mediated_path(Path::new("/data/data/org.onuron.app/state"), true)
            .is_allowed());
        assert!(p
            .check_mediated_path(Path::new("/dev/null"), true)
            .is_allowed());
    }

    #[test]
    fn mapped_mediated_check_allows_rootfs_data_spelling() {
        // pivot_root launch: data_dir is host-spelled
        // (<rootfs>/data) while the app sees /data. The host-mapped
        // path must be recognised as private storage; the logical
        // spelling alone (previous behaviour) denied it.
        let mut p = policy(&[]);
        p.data_dir = PathBuf::from("/var/tmp/app/rootfs/data");
        assert_eq!(
            p.check_mediated_path(Path::new("/data/ok.txt"), true)
                .denied_permission(),
            Some("storage.write"),
            "unmapped logical spelling is not under the host data dir"
        );
        assert!(p
            .check_mediated_path_mapped(
                Path::new("/data/ok.txt"),
                Some(Path::new("/var/tmp/app/rootfs/data/ok.txt")),
                true,
            )
            .is_allowed());
        // A host path outside the mapped data dir stays denied.
        assert_eq!(
            p.check_mediated_path_mapped(
                Path::new("/data/../secret"),
                Some(Path::new("/var/tmp/app/rootfs/secret")),
                true,
            )
            .denied_permission(),
            Some("storage.write")
        );
    }

    #[test]
    fn mediated_policy_allows_runtime_reads_but_not_user_reads() {
        let p = policy(&[]);
        for runtime in [
            "/lib/x86_64-linux-gnu/libc.so.6",
            "/usr/lib/locale/locale-archive",
            "/etc/ld.so.cache",
            "/proc/self/status",
        ] {
            assert!(
                p.check_mediated_path(Path::new(runtime), false)
                    .is_allowed(),
                "{runtime} should be readable without storage.read"
            );
        }
        assert_eq!(
            p.check_mediated_path(Path::new("/home/user/notes.txt"), false)
                .denied_permission(),
            Some("storage.read")
        );
        // The runtime allowlist is read-only.
        assert_eq!(
            p.check_mediated_path(Path::new("/usr/lib/x"), true)
                .denied_permission(),
            Some("storage.write")
        );
    }

    #[test]
    fn mediated_policy_honours_app_specific_read_only_paths() {
        let p = policy(&[]).with_read_only_paths(vec![PathBuf::from("/data/app/org.onuron.app")]);
        assert!(p
            .check_mediated_path(Path::new("/data/app/org.onuron.app/bin/app"), false)
            .is_allowed());
        assert_eq!(
            p.check_mediated_path(Path::new("/data/app/org.onuron.other/bin/app"), false)
                .denied_permission(),
            Some("storage.read")
        );
    }

    #[test]
    fn mediated_policy_denies_writes_outside_the_data_dir() {
        let p = policy(&[]);
        assert_eq!(
            p.check_mediated_path(Path::new("/etc/shadow"), true)
                .denied_permission(),
            Some("storage.write")
        );
        let q = policy(&["storage.write"]);
        assert!(q
            .check_mediated_path(Path::new("/sdcard/notes.txt"), true)
            .is_allowed());
    }

    #[test]
    fn broker_sockets_follow_granted_permissions_only() {
        assert!(broker_sockets_for(&[]).is_empty());
        assert!(broker_sockets_for(&["camera".to_string()]).is_empty());
        let granted = broker_sockets_for(&["power.read".to_string()]);
        assert_eq!(granted.len(), 1);
        assert_eq!(granted[0].service, "powerd");
        assert_eq!(granted[0].path, "/run/onuron/power.sock");
        assert!(service_socket_for_permission("power.read").is_some());
        assert!(service_socket_for_permission("power.write").is_none());
        let net = broker_sockets_for(&["network.state".to_string()]);
        assert_eq!(net.len(), 1);
        assert_eq!(net[0].service, "netd");
        assert_eq!(net[0].path, "/run/onuron/net.sock");
        // All rows together, each permission implying only its own socket.
        let all: Vec<String> = SERVICE_SOCKETS
            .iter()
            .map(|s| s.permission.to_string())
            .collect();
        assert_eq!(broker_sockets_for(&all).len(), SERVICE_SOCKETS.len());
        let notify = broker_sockets_for(&["notify.post".to_string()]);
        assert_eq!(notify.len(), 1);
        assert_eq!(notify[0].service, "notifyd");
        assert_eq!(notify[0].path, "/run/nilos/notify.sock");
    }

    #[test]
    fn scratch_and_runtime_checks_do_not_match_by_prefix_accident() {
        assert!(!is_scratch_path(Path::new("/tmpfoo/x")));
        assert!(!is_runtime_read_path(Path::new("/liberation")));
        assert!(!is_runtime_read_path(Path::new("/procfoo/x")));
        assert!(is_runtime_read_path(Path::new("/proc")));
    }
}
