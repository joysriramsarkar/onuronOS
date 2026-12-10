// runtime/nilsd/src/auth.rs — Unix-socket peer authorization (improvement C1).
//
// Every service that opens a Unix socket should verify *who* connected before
// acting on the request. On Linux this is available without trusting anything
// the client sends: `SO_PEERCRED` returns the connecting process's pid/uid/gid
// as recorded by the kernel at `connect(2)` time.
//
// Policy is loaded from `/etc/nilos/ipc-policy.toml` (see the embedded default
// below). A missing service entry is denied by default — new sockets must be
// explicitly granted, which is the property the audit is trying to establish.

use std::collections::HashMap;
use std::path::Path;

/// The kernel-attested identity of a connected Unix-socket peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerCred {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

/// Default location of the IPC authorization policy.
pub const DEFAULT_POLICY_PATH: &str = "/etc/nilos/ipc-policy.toml";

/// Shipped default: privileged daemons accept root plus the Onuron UI user.
/// `keyd` and the Android bridge accept root only.
pub const DEFAULT_POLICY_TOML: &str = include_str!("../../../etc/nilos/ipc-policy.toml");

/// Per-service allow rules. A peer is accepted when any rule matches.
#[derive(Debug, Clone, Default, serde::Deserialize, PartialEq, Eq)]
pub struct ServicePolicy {
    /// Accept any peer (only for genuinely public sockets).
    #[serde(default)]
    pub allow_all: bool,
    /// Accepted uid values.
    #[serde(default)]
    pub allowed_uids: Vec<u32>,
    /// Accepted gid values.
    #[serde(default)]
    pub allowed_gids: Vec<u32>,
}

impl ServicePolicy {
    pub fn permits(&self, cred: PeerCred) -> bool {
        if self.allow_all {
            return true;
        }
        self.allowed_uids.contains(&cred.uid) || self.allowed_gids.contains(&cred.gid)
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
struct PolicyFile {
    #[serde(default)]
    services: HashMap<String, ServicePolicy>,
}

/// Default directory holding per-app broker grants (ADR-0044).
///
/// The launcher (running as root, e.g. nilrt via `lifecycle::launch`) writes
/// one `<uid>.grant` file per granted app uid, listing the services that
/// uid may use. Daemons read it at connect time; the directory is on the
/// tmpfs `/run`, is recreated every boot, and is invisible to apps (0700
/// root). A missing directory simply means "no app grants" (fail closed).
pub const DEFAULT_APP_GRANTS_DIR: &str = "/run/nilos/app-grants";

/// Environment override for the app-grants directory (tests, bring-up).
pub const APP_GRANTS_ENV: &str = "ONURON_APP_GRANTS_DIR";

/// Maximum age of a broker grant file (ADR-0044 amendment). The launcher
/// rewrites the file at every launch, so a file older than this belongs to a
/// launcher that died without revoking (its `BrokerGrantGuard` drop never
/// ran). Daemons refuse grants past this age even though the file lingers on
/// the tmpfs `/run` until reboot; nilinit additionally sweeps the directory
/// at boot.
pub const MAX_APP_GRANT_AGE_SECS: u64 = 24 * 60 * 60;

/// Whether a peer was admitted by the static policy
/// ([`ServicePolicy::permits`]) or by a launcher-issued per-app broker grant
/// (ADR-0044). Daemons that serve both kinds of client use this to scope
/// broker peers to their read-only message set (powerd wakelocks, netd wifi
/// scans stay privileged-client operations).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorizationBasis {
    StaticPolicy,
    AppGrant,
}

/// A parsed IPC authorization policy.
#[derive(Debug, Clone, Default)]
pub struct IpcPolicy {
    services: HashMap<String, ServicePolicy>,
    /// Per-app broker grants (ADR-0044). `None` = static policy only.
    app_grants_dir: Option<std::path::PathBuf>,
}

impl IpcPolicy {
    /// Parse a policy from TOML text.
    pub fn from_toml(text: &str) -> Result<Self, String> {
        let file: PolicyFile =
            toml::from_str(text).map_err(|e| format!("invalid IPC policy: {e}"))?;
        Ok(IpcPolicy {
            services: file.services,
            app_grants_dir: None,
        })
    }

    /// The built-in policy shipped with the OS.
    pub fn builtin() -> Self {
        Self::from_toml(DEFAULT_POLICY_TOML).expect("embedded IPC policy must parse")
    }

    /// Load from `path`, falling back to the built-in policy when the file is
    /// absent or malformed (logged, not fatal — an unreadable policy must not
    /// stop daemons from booting, but it must also not silently allow).
    pub fn load_or_builtin(path: &Path) -> Self {
        let mut policy = match std::fs::read_to_string(path) {
            Ok(text) => match Self::from_toml(&text) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("[nilsd:auth] {e}; falling back to built-in IPC policy");
                    Self::builtin()
                }
            },
            Err(_) => Self::builtin(),
        };
        policy.app_grants_dir = Some(app_grants_dir());
        policy
    }

    /// Attach (or replace) the per-app broker-grants directory.
    pub fn with_app_grants_dir(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.app_grants_dir = Some(dir.into());
        self
    }

    /// The policy for a service, if defined.
    pub fn service(&self, service: &str) -> Option<&ServicePolicy> {
        self.services.get(service)
    }

    /// Decide whether `cred` may talk to `service`. Unknown services are
    /// denied so every new socket has to be added to the policy deliberately.
    ///
    /// Order: the static policy first; then the per-app broker grants
    /// (ADR-0044) — a launcher-issued grant file naming this peer uid and
    /// this exact service. The uid is kernel-attested (`SO_PEERCRED`), and
    /// only the root launcher may write grant files, so an app cannot
    /// self-grant. A grant for one service never implies another.
    pub fn authorize(&self, service: &str, cred: PeerCred) -> Result<(), String> {
        self.authorize_with_basis(service, cred).map(|_| ())
    }

    /// Like [`Self::authorize`], but reports *which* layer admitted the peer,
    /// so a daemon can restrict broker-granted app peers to read-only
    /// operations while static-policy clients (root, the shell) keep the
    /// full message set.
    pub fn authorize_with_basis(
        &self,
        service: &str,
        cred: PeerCred,
    ) -> Result<AuthorizationBasis, String> {
        match self.services.get(service) {
            Some(policy) if policy.permits(cred) => Ok(AuthorizationBasis::StaticPolicy),
            Some(_) if self.app_grant_allows(service, cred.uid) => Ok(AuthorizationBasis::AppGrant),
            Some(_) => Err(format!(
                "denied: uid {} gid {} pid {} is not permitted to use '{}'",
                cred.uid, cred.gid, cred.pid, service
            )),
            None => Err(format!(
                "denied: no IPC policy entry for service '{}' (add it to {DEFAULT_POLICY_PATH})",
                service
            )),
        }
    }

    fn app_grant_allows(&self, service: &str, uid: u32) -> bool {
        let Some(dir) = &self.app_grants_dir else {
            return false;
        };
        grant_file_allows(dir, uid, service)
    }

    /// The `app_id` the launcher recorded in this peer's grant file, when
    /// the peer was admitted *by that grant* (ADR-0044 amendment). Daemons
    /// that act on behalf of an app (notifyd posts) use this instead of
    /// any identity the client asserts in its request: the grant file is
    /// written by the root launcher, the uid is kernel-attested, so the
    /// pair cannot be spoofed by the app. Static-policy peers (root, the
    /// shell) return `None` — they keep their asserted identity.
    pub fn app_grant_app_id(&self, service: &str, cred: PeerCred) -> Option<String> {
        let policy = self.services.get(service)?;
        if policy.permits(cred) {
            return None;
        }
        let dir = self.app_grants_dir.as_ref()?;
        grant_file_app_id(dir, cred.uid, service)
    }
}

/// The app-grants directory for this process: env override, else default.
pub fn app_grants_dir() -> std::path::PathBuf {
    match std::env::var(APP_GRANTS_ENV) {
        Ok(v) if !v.is_empty() => std::path::PathBuf::from(v),
        _ => std::path::PathBuf::from(DEFAULT_APP_GRANTS_DIR),
    }
}

/// Read a grant file after applying the owner and age checks shared by
/// every grant lookup. Returns `None` when the file is missing, wrongly
/// owned, or stale. Owner rule (Unix): the file must be owned by root or
/// by this process's euid (the production case is root-owned files read
/// by a root daemon; unit tests run as the file owner).
fn grant_file_text(dir: &Path, uid: u32) -> Option<String> {
    let path = dir.join(format!("{uid}.grant"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match std::fs::metadata(&path) {
            Ok(md) => {
                let owner = md.uid();
                let euid = unsafe { libc::geteuid() };
                if owner != 0 && owner != euid {
                    return None;
                }
                // A grant the launcher never rewrote within a day is stale:
                // its revoker died with the guard. Bound the standing access
                // a dead launcher leaves behind (ADR-0044 amendment).
                if let Ok(modified) = md.modified() {
                    if grant_expired(modified, std::time::SystemTime::now()) {
                        return None;
                    }
                }
            }
            Err(_) => return None,
        }
    }
    std::fs::read_to_string(&path).ok()
}

/// True when `<dir>/<uid>.grant` exists, is acceptably owned, and names
/// `service`.
pub fn grant_file_allows(dir: &Path, uid: u32, service: &str) -> bool {
    let Some(text) = grant_file_text(dir, uid) else {
        return false;
    };
    text.lines()
        .any(|line| line.trim() == format!("service={service}"))
}

/// The `app_id` recorded in `<dir>/<uid>.grant`, when the file (owner- and
/// age-checked) also names `service`. The app_id is written by the root
/// launcher at issue time, never by the app.
pub fn grant_file_app_id(dir: &Path, uid: u32, service: &str) -> Option<String> {
    let text = grant_file_text(dir, uid)?;
    let granted = text
        .lines()
        .any(|line| line.trim() == format!("service={service}"));
    if !granted {
        return None;
    }
    text.lines()
        .find_map(|line| line.trim().strip_prefix("app_id="))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// True when a grant file modified at `modified` is older than
/// [`MAX_APP_GRANT_AGE_SECS`] at `now`. A future mtime (clock skew) is not
/// treated as expired: the owner and service checks still apply, and
/// refusing on skew would lock out every app after an RTC fault.
pub fn grant_expired(modified: std::time::SystemTime, now: std::time::SystemTime) -> bool {
    match now.duration_since(modified) {
        Ok(age) => age.as_secs() > MAX_APP_GRANT_AGE_SECS,
        Err(_) => false,
    }
}

/// Look up an already-open policy, or the built-in one if loading failed.
pub fn load_default_policy() -> IpcPolicy {
    IpcPolicy::load_or_builtin(Path::new(DEFAULT_POLICY_PATH))
}

/// Authorize a `std` Unix socket connection, logging and returning `false` on
/// denial or when peer credentials cannot be read (fail closed).
#[cfg(unix)]
pub fn authorize_stream(
    policy: &IpcPolicy,
    service: &str,
    stream: &std::os::unix::net::UnixStream,
) -> bool {
    authorize_stream_with_basis(policy, service, stream).is_some()
}

/// Like [`authorize_stream`], but reports which layer admitted the peer so
/// the daemon can scope broker-granted app peers to read-only operations.
/// `None` is a denial (already logged, fail closed).
#[cfg(unix)]
pub fn authorize_stream_with_basis(
    policy: &IpcPolicy,
    service: &str,
    stream: &std::os::unix::net::UnixStream,
) -> Option<AuthorizationBasis> {
    match peer_cred(stream) {
        Ok(cred) => match policy.authorize_with_basis(service, cred) {
            Ok(basis) => Some(basis),
            Err(reason) => {
                eprintln!("[nilsd:auth] {reason}");
                None
            }
        },
        Err(e) => {
            eprintln!("[nilsd:auth] cannot read peer credentials for '{service}': {e}");
            None
        }
    }
}

/// Authorize a connection by raw fd (for tokio `UnixStream`). Fail-closed.
#[cfg(unix)]
pub fn authorize_fd(policy: &IpcPolicy, service: &str, fd: std::os::unix::io::RawFd) -> bool {
    match peer_cred_fd(fd) {
        Ok(cred) => match policy.authorize(service, cred) {
            Ok(()) => true,
            Err(reason) => {
                eprintln!("[nilsd:auth] {reason}");
                false
            }
        },
        Err(e) => {
            eprintln!("[nilsd:auth] cannot read peer credentials for '{service}': {e}");
            false
        }
    }
}

/// Read peer credentials directly from a raw file descriptor. Works for both
/// `std` and tokio Unix sockets (call `AsRawFd::as_raw_fd` first).
#[cfg(unix)]
pub fn peer_cred_fd(fd: std::os::unix::io::RawFd) -> std::io::Result<PeerCred> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(PeerCred {
        pid: cred.pid,
        uid: cred.uid,
        gid: cred.gid,
    })
}

/// Non-Unix fallback: there is no SO_PEERCRED. Callers on these platforms are
/// expected to run in "simulated" mode and not gate on peer identity.
#[cfg(not(unix))]
pub fn peer_cred_fd(_fd: i32) -> std::io::Result<PeerCred> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "SO_PEERCRED is not available on this platform",
    ))
}

/// Read the peer credentials of a connected `std` Unix socket.
#[cfg(unix)]
pub fn peer_cred(stream: &std::os::unix::net::UnixStream) -> std::io::Result<PeerCred> {
    use std::os::unix::io::AsRawFd;
    peer_cred_fd(stream.as_raw_fd())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cred(uid: u32, gid: u32, pid: i32) -> PeerCred {
        PeerCred { uid, gid, pid }
    }

    #[test]
    fn builtin_policy_parses_and_gates_keyd_to_root() {
        let policy = IpcPolicy::builtin();
        assert!(policy.authorize("keyd", cred(0, 0, 1)).is_ok());
        assert!(policy.authorize("keyd", cred(1000, 1000, 2)).is_err());
    }

    #[test]
    fn unknown_service_is_denied() {
        let policy = IpcPolicy::builtin();
        let err = policy
            .authorize("does-not-exist", cred(0, 0, 1))
            .unwrap_err();
        assert!(err.contains("no IPC policy entry"), "{err}");
    }

    #[test]
    fn gid_rule_can_authorize_a_group() {
        let policy = IpcPolicy::from_toml(
            r#"
            [services.example]
            allowed_gids = [42]
            "#,
        )
        .unwrap();
        assert!(policy.authorize("example", cred(500, 42, 9)).is_ok());
        assert!(policy.authorize("example", cred(500, 7, 9)).is_err());
    }

    #[test]
    fn allow_all_bypasses_uid_and_gid() {
        let policy = IpcPolicy::from_toml(
            r#"
            [services.public]
            allow_all = true
            "#,
        )
        .unwrap();
        assert!(policy.authorize("public", cred(12345, 12345, 9)).is_ok());
    }

    #[test]
    fn root_is_not_implicitly_trusted_for_a_uid_listed_service() {
        // A service that only lists uid 1000 must still reject root.
        let policy = IpcPolicy::from_toml(
            r#"
            [services.shellonly]
            allowed_uids = [1000]
            "#,
        )
        .unwrap();
        assert!(policy.authorize("shellonly", cred(1000, 0, 1)).is_ok());
        assert!(policy.authorize("shellonly", cred(0, 0, 1)).is_err());
    }

    #[test]
    fn app_grant_allows_only_the_named_service_for_that_uid() {
        let dir = std::env::temp_dir().join(format!("nilpolicy-grants-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("18441.grant"),
            "service=powerd\napp_id=org.onuron.appcheck\n",
        )
        .unwrap();
        let policy = IpcPolicy::from_toml(DEFAULT_POLICY_TOML)
            .unwrap()
            .with_app_grants_dir(&dir);
        // Granted: the exact service for the exact (kernel-attested) uid.
        assert!(policy.authorize("powerd", cred(18441, 18441, 7)).is_ok());
        // Same uid, different service: no grant.
        assert!(policy.authorize("netd", cred(18441, 18441, 7)).is_err());
        // Different uid, same service: no grant.
        assert!(policy.authorize("powerd", cred(18442, 18442, 7)).is_err());
        // Static policy still wins for its own uids without any grant file.
        assert!(policy.authorize("powerd", cred(1000, 1000, 7)).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_grant_app_id_comes_from_the_launcher_written_file() {
        let dir = std::env::temp_dir().join(format!("nilpolicy-appid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("18441.grant"),
            "service=notifyd\napp_id=org.onuron.appcheck\n",
        )
        .unwrap();
        let policy = IpcPolicy::from_toml(DEFAULT_POLICY_TOML)
            .unwrap()
            .with_app_grants_dir(&dir);
        // Broker peer: identity from the launcher-written grant file.
        assert_eq!(
            policy
                .app_grant_app_id("notifyd", cred(18441, 18441, 7))
                .as_deref(),
            Some("org.onuron.appcheck")
        );
        // Same uid, service the grant does not name: no identity.
        assert_eq!(
            policy.app_grant_app_id("powerd", cred(18441, 18441, 7)),
            None
        );
        // Static-policy peer: no attribution (keeps its asserted identity).
        assert_eq!(
            policy.app_grant_app_id("notifyd", cred(1000, 1000, 7)),
            None
        );
        // Ungranted uid: no identity.
        assert_eq!(
            policy.app_grant_app_id("notifyd", cred(18442, 18442, 7)),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_grants_dir_means_no_app_access() {
        let policy = IpcPolicy::from_toml(DEFAULT_POLICY_TOML).unwrap();
        assert!(policy.authorize("powerd", cred(18441, 18441, 7)).is_err());
    }

    #[test]
    fn authorize_with_basis_distinguishes_static_from_app_grant() {
        let dir = std::env::temp_dir().join(format!("nilpolicy-basis-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("18441.grant"),
            "service=netd\napp_id=org.onuron.appcheck\n",
        )
        .unwrap();
        let policy = IpcPolicy::from_toml(DEFAULT_POLICY_TOML)
            .unwrap()
            .with_app_grants_dir(&dir);
        // Static-policy uid (the shell) keeps the static basis even though a
        // grant file exists for a different uid.
        assert_eq!(
            policy
                .authorize_with_basis("netd", cred(1000, 1000, 7))
                .unwrap(),
            AuthorizationBasis::StaticPolicy
        );
        // The granted app uid is admitted on the broker basis -- the signal
        // a daemon uses to restrict it to read-only operations.
        assert_eq!(
            policy
                .authorize_with_basis("netd", cred(18441, 18441, 7))
                .unwrap(),
            AuthorizationBasis::AppGrant
        );
        // A grant for netd implies nothing for powerd.
        assert!(policy
            .authorize_with_basis("powerd", cred(18441, 18441, 7))
            .is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grant_expiry_bounds_a_dead_launchers_stale_file() {
        let now = std::time::SystemTime::now();
        let hour = std::time::Duration::from_secs(3600);
        assert!(!grant_expired(now, now));
        assert!(!grant_expired(now - hour, now));
        assert!(!grant_expired(
            now - std::time::Duration::from_secs(MAX_APP_GRANT_AGE_SECS),
            now
        ));
        assert!(grant_expired(
            now - std::time::Duration::from_secs(MAX_APP_GRANT_AGE_SECS + 1),
            now
        ));
        // Clock skew (mtime in the future) is not expiry.
        assert!(!grant_expired(now + hour, now));
    }

    #[test]
    fn malformed_policy_is_rejected() {
        assert!(IpcPolicy::from_toml("this is not = = toml").is_err());
    }

    #[test]
    fn embedded_policy_covers_every_socket_service() {
        // Every daemon that calls authorize_stream must have an entry here; a
        // missing entry denies all peers (this happened to clipd/authd before).
        let policy = IpcPolicy::from_toml(DEFAULT_POLICY_TOML).expect("embedded policy");
        for service in [
            "keyd",
            "notifyd",
            "nilimed",
            "nilttsd",
            "nilandroidd",
            "softbus",
            "android-agent",
            "clipd",
            "authd",
            "backupd",
            "dnsd",
            "mediad",
            "nilsr",
            "nilstore",
            "niltrace",
            "audiod",
            "btd",
            "camerad",
            "inputd",
            "netd",
            "powerd",
            "telephonyd",
            "nilperf",
            "nilupd",
        ] {
            assert!(
                policy.authorize(service, cred(0, 0, 1)).is_ok(),
                "embedded policy has no entry for socket service '{service}'"
            );
        }
    }
}
