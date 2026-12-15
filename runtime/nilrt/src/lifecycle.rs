// runtime/nilrt/src/lifecycle.rs — App lifecycle helpers (E1).
//
// A thin, testable layer over the package manager and the sandbox:
//   install (nilpkg) → launch (sandbox) → app writes its data dir →
//   relaunch (data persists) → uninstall (app dir + data removed).
//
// The launch path is split from process execution so it can be integration
// tested on the Windows dev host, where the native payloads cannot run.

use crate::sandbox::{spawn_sandboxed, spawn_sandboxed_child, SandboxConfig, SandboxedChild};

/// Root of installed application directories (normally `/data/app`).
pub fn app_dir(app_root: &std::path::Path, app_id: &str) -> std::path::PathBuf {
    app_root.join(app_id)
}

/// App-private data directory (kept *outside* the app dir so that a package
/// upgrade, which replaces the app dir, cannot destroy user data).
pub fn app_data_dir(data_root: &std::path::Path, app_id: &str) -> std::path::PathBuf {
    data_root.join(app_id)
}

/// Marker written while a launch is in progress. A crashed launch leaves one
/// behind; `cleanup_stale_launches` removes them so they never accumulate.
pub fn launch_stage_path(app_root: &std::path::Path, app_id: &str) -> std::path::PathBuf {
    app_root.join(format!(".nilrt-launch-{app_id}"))
}

/// RAII guard for a launch. Dropping it always removes the staging marker, so
/// an aborted or failed launch leaves no residue.
pub struct LaunchGuard {
    path: std::path::PathBuf,
    armed: bool,
}

impl LaunchGuard {
    pub fn begin(app_root: &std::path::Path, app_id: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(app_root)?;
        let path = launch_stage_path(app_root, app_id);
        std::fs::write(&path, b"launching\n")?;
        Ok(Self { path, armed: true })
    }

    /// Explicitly disarm before drop (equivalent to simply letting it drop).
    pub fn commit(mut self) {
        self.armed = false;
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for LaunchGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Remove stale launch markers left by a crashed launcher. Runs on every
/// launch; returns how many were removed.
pub fn cleanup_stale_launches(app_root: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(app_root) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(".nilrt-launch-") && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Parameters for a sandboxed launch, decoupled from any particular binary so
/// the same path is exercised by tests and by `nilrt-launch`.
#[derive(Debug, Clone)]
pub struct LaunchSpec {
    pub app_id: String,
    pub rootfs: String,
    pub data_dir: String,
    pub uid: u32,
    pub gid: u32,
    /// Permissions the app was actually granted.
    pub permissions: Vec<String>,
    /// Enable sandbox permission enforcement (read-only root, masked devices).
    pub strict_permissions: bool,
    /// Route path-relevant syscalls through a seccomp user-notification
    /// supervisor (ADR-0022). `launch_installed` turns this on for strict
    /// installed apps; direct/dev callers opt in explicitly.
    pub mediate_paths: bool,
    /// Extra read-only paths (installed image / interpreter) the app may read.
    pub read_only_paths: Vec<String>,
    /// Optional `RLIMIT_AS` applied to the app in the forked child on Linux;
    /// the launcher process is not limited. Ignored by the non-Linux
    /// passthrough.
    pub memory_limit_bytes: Option<u64>,
    /// SELinux context the app must run in (`system_u:system_r:nilos_app_t`).
    ///
    /// Applied with `setexeccon` after the privilege drop and before the
    /// seccomp filter, so the transition happens on `execve`. A strict launch
    /// refuses to continue when the context cannot be set: an app that asked to
    /// be confined must not run unconfined because a write failed.
    pub selinux_context: Option<String>,
}

/// Directory holding per-app broker grant files (ADR-0044). Env override for
/// tests/bring-up; the production default is the same path nilsd reads.
pub fn broker_grants_dir() -> std::path::PathBuf {
    match std::env::var("ONURON_APP_GRANTS_DIR") {
        Ok(v) if !v.is_empty() => std::path::PathBuf::from(v),
        _ => std::path::PathBuf::from("/run/nilos/app-grants"),
    }
}

fn read_grant_services(path: &std::path::Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("service="))
        .map(|s| s.trim().to_string())
        .collect()
}

fn write_grant_file(
    path: &std::path::Path,
    services: &[String],
    app_id: &str,
) -> std::io::Result<()> {
    let mut body = String::new();
    for service in services {
        body.push_str(&format!("service={service}\n"));
    }
    body.push_str(&format!("app_id={app_id}\n"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        file.write_all(body.as_bytes())?;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        use std::io::Write;
        file.write_all(body.as_bytes())?;
    }
    Ok(())
}

/// RAII handle for broker grants issued to one app uid. Dropping it removes
/// exactly this launch's services from the grant file (deleting the file
/// when none remain), so a finished/crashed app keeps no standing access.
/// If the *launcher* dies first, the stale file lives until reboot (the
/// grants dir is on tmpfs) -- recorded in ADR-0044.
pub struct BrokerGrantGuard {
    path: std::path::PathBuf,
    services: Vec<String>,
}

impl Drop for BrokerGrantGuard {
    fn drop(&mut self) {
        let remaining: Vec<String> = read_grant_services(&self.path)
            .into_iter()
            .filter(|s| !self.services.contains(s))
            .collect();
        if remaining.is_empty() {
            let _ = std::fs::remove_file(&self.path);
        } else {
            let _ = write_grant_file(&self.path, &remaining, "unknown");
        }
    }
}

/// Issue broker grants for every broker permission in `spec.permissions`
/// (ADR-0044). Returns `Ok(None)` when the app holds no broker permission.
/// Failing to issue a requested grant is an error: the launch must not
/// proceed believing the app can reach a service it cannot.
pub fn issue_app_broker_grants(spec: &LaunchSpec) -> std::io::Result<Option<BrokerGrantGuard>> {
    let sockets = crate::permissions::broker_sockets_for(&spec.permissions);
    if sockets.is_empty() {
        return Ok(None);
    }
    let dir = broker_grants_dir();
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let path = dir.join(format!("{}.grant", spec.uid));
    let mut services = read_grant_services(&path);
    for socket in &sockets {
        if !services.iter().any(|s| s == socket.service) {
            services.push(socket.service.to_string());
        }
    }
    services.sort();
    write_grant_file(&path, &services, &spec.app_id)?;
    Ok(Some(BrokerGrantGuard {
        path,
        services: sockets.iter().map(|s| s.service.to_string()).collect(),
    }))
}

/// Launch a command through the sandbox with the given spec.
pub fn launch(spec: &LaunchSpec, cmd: &str, args: &[String]) -> std::io::Result<()> {
    let _broker_guard = issue_app_broker_grants(spec)?;
    let config = SandboxConfig {
        app_id: spec.app_id.clone(),
        uid: spec.uid,
        gid: spec.gid,
        rootfs: spec.rootfs.clone(),
        data_dir: spec.data_dir.clone(),
        permissions: spec.permissions.clone(),
        strict_permissions: spec.strict_permissions,
        hide_sysfs: true,
        selinux_context: spec.selinux_context.clone(),
        memory_limit_bytes: spec.memory_limit_bytes,
        mediate_paths: spec.mediate_paths,
        read_only_paths: spec.read_only_paths.clone(),
    };
    spawn_sandboxed(&config, cmd, args)
}

/// Like [`launch`], but returns a handle without waiting. The helper process
/// performs the namespace/mount setup, so the caller's namespaces stay intact.
pub fn launch_background(
    spec: &LaunchSpec,
    cmd: &str,
    args: &[String],
) -> std::io::Result<SandboxedChild> {
    let config = SandboxConfig {
        app_id: spec.app_id.clone(),
        uid: spec.uid,
        gid: spec.gid,
        rootfs: spec.rootfs.clone(),
        data_dir: spec.data_dir.clone(),
        permissions: spec.permissions.clone(),
        strict_permissions: spec.strict_permissions,
        hide_sysfs: true,
        selinux_context: spec.selinux_context.clone(),
        memory_limit_bytes: spec.memory_limit_bytes,
        mediate_paths: spec.mediate_paths,
        read_only_paths: spec.read_only_paths.clone(),
    };
    let broker_guard = issue_app_broker_grants(spec)?;
    let mut child = spawn_sandboxed_child(&config, cmd, args)?;
    if let Some(guard) = broker_guard {
        child.set_broker_guard(guard);
    }
    Ok(child)
}

/// Resolve the installed executable for an app, refusing path-like IDs.
pub fn resolve_executable(
    app_root: &std::path::Path,
    app_id: &str,
) -> Result<std::path::PathBuf, String> {
    if !is_valid_app_id(app_id) {
        return Err(format!("invalid app id: {app_id}"));
    }
    let app_dir = app_root.join(app_id);

    // 1. Check if manifest.json specifies an explicit executable path
    let manifest_path = app_dir.join("manifest.json");
    if let Ok(text) = std::fs::read_to_string(&manifest_path) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
            if let Some(exec_rel) = val.get("exec").and_then(|v| v.as_str()) {
                let candidate = app_dir.join(exec_rel);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }

    // 2. Default binary paths: bin/<app_id>
    let bin = app_dir.join("bin").join(app_id);
    if bin.is_file() {
        return Ok(bin);
    }
    #[cfg(target_os = "windows")]
    {
        let bin_exe = app_dir.join("bin").join(format!("{app_id}.exe"));
        if bin_exe.is_file() {
            return Ok(bin_exe);
        }
    }

    // 3. Compiled NilLang bytecode direct placement: <app_id>.nib
    let nib_direct = app_dir.join(format!("{app_id}.nib"));
    if nib_direct.is_file() {
        return Ok(nib_direct);
    }

    Err(format!("no installed executable at {}", bin.display()))
}

/// Full launch path: create the data dir, arm the staging guard, resolve the
/// installed binary, and run it through the sandbox. Any failure unwinds the
/// guard so no staging residue remains.
pub fn launch_installed(
    app_root: &std::path::Path,
    spec: &LaunchSpec,
    args: &[String],
) -> Result<(), String> {
    cleanup_stale_launches(app_root);
    let exe = resolve_executable(app_root, &spec.app_id)?;
    let data_dir = std::path::Path::new(&spec.data_dir);
    std::fs::create_dir_all(data_dir)
        .map_err(|e| format!("could not create data dir {}: {e}", data_dir.display()))?;
    prepare_private_data_dir(data_dir, spec.uid, spec.gid)
        .map_err(|e| format!("could not secure app data dir {}: {e}", data_dir.display()))?;
    let guard = LaunchGuard::begin(app_root, &spec.app_id).map_err(|e| e.to_string())?;

    let is_nib = exe.extension().and_then(|s| s.to_str()) == Some("nib")
        || std::fs::read(&exe)
            .map(|bytes| {
                bytes.starts_with(b"NILB")
                    || bytes.starts_with(b"NIB1")
                    || bytes.starts_with(br#"{"magic""#)
            })
            .unwrap_or(false);

    // Installed apps are the production path: when they are strict, mediate
    // their path syscalls by default (ADR-0022). Their installed image is
    // read-only code/assets, not user storage, so it stays readable.
    let mut effective = spec.clone();
    effective.mediate_paths = spec.mediate_paths || spec.strict_permissions;
    let app_dir = app_root.join(&spec.app_id);
    effective
        .read_only_paths
        .push(app_dir.to_string_lossy().into_owned());
    effective
        .read_only_paths
        .push(exe.to_string_lossy().into_owned());

    let result = if is_nib {
        let mut launch_args = args.to_vec();
        launch_args.insert(0, exe.to_string_lossy().into_owned());
        launch_args.insert(0, "run".to_string());

        let nilc_cmd = if let Ok(custom) = std::env::var("NILC_PATH") {
            custom
        } else if std::path::Path::new("/usr/bin/nilc").is_file() {
            "/usr/bin/nilc".to_string()
        } else if let Ok(current) = std::env::current_exe() {
            let candidate = current.with_file_name(if cfg!(windows) { "nilc.exe" } else { "nilc" });
            if candidate.is_file() {
                candidate.to_string_lossy().into_owned()
            } else {
                "nilc".to_string()
            }
        } else {
            "nilc".to_string()
        };

        launch(&effective, &nilc_cmd, &launch_args).map_err(|e| e.to_string())
    } else {
        let exe_str = exe.to_string_lossy().into_owned();
        launch(&effective, &exe_str, args).map_err(|e| e.to_string())
    };

    guard.commit();
    result
}

/// Keep app data outside the replaceable package and make it private to the
/// app's stable uid. Rootless development runs retain their current owner; the
/// sandbox itself still refuses to drop to another uid without privilege.
#[cfg(unix)]
fn prepare_private_data_dir(path: &std::path::Path, uid: u32, gid: u32) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.file_type().is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "app data path is not a real directory",
        ));
    }
    if unsafe { libc::geteuid() } == 0 {
        let path_c = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in data path")
        })?;
        if unsafe { libc::chown(path_c.as_ptr(), uid, gid) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn prepare_private_data_dir(_path: &std::path::Path, _uid: u32, _gid: u32) -> std::io::Result<()> {
    Ok(())
}

/// Uninstall: remove the app directory *and* its data, as documented.
pub fn remove_app(
    app_root: &std::path::Path,
    data_root: &std::path::Path,
    app_id: &str,
) -> Result<(), String> {
    if !is_valid_app_id(app_id) {
        return Err(format!("invalid app id: {app_id}"));
    }
    let app = app_root.join(app_id);
    let data = data_root.join(app_id);
    if !app.exists() && !data.exists() {
        return Err(format!("app {app_id} is not installed"));
    }
    if app.exists() {
        std::fs::remove_dir_all(&app)
            .map_err(|e| format!("could not remove {}: {e}", app.display()))?;
    }
    if data.exists() {
        std::fs::remove_dir_all(&data)
            .map_err(|e| format!("could not remove {}: {e}", data.display()))?;
    }
    Ok(())
}

/// Same validation the launcher uses: package IDs are portable identifiers,
/// never filesystem paths.
pub fn is_valid_app_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("nilrt-lifecycle-{}-{tag}", std::process::id()))
    }

    #[test]
    fn app_id_validation_rejects_traversal() {
        assert!(is_valid_app_id("org.onuron.app"));
        assert!(!is_valid_app_id("../escape"));
        assert!(!is_valid_app_id("a/b"));
        assert!(!is_valid_app_id(""));
    }

    #[test]
    fn launch_guard_leaves_no_staging_residue_and_stale_markers_are_cleaned() {
        let root = temp_root("stage");
        let _ = std::fs::remove_dir_all(&root);
        let marker = launch_stage_path(&root, "org.onuron.app");

        {
            let _guard = LaunchGuard::begin(&root, "org.onuron.app").unwrap();
            assert!(launch_stage_path(&root, "org.onuron.app").exists());
        }
        assert!(
            !launch_stage_path(&root, "org.onuron.app").exists(),
            "dropping the guard must remove the staging marker"
        );

        // Simulate a crash: leave a marker behind, then a later launch sweeps it.
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&marker, b"stale").unwrap();
        assert_eq!(cleanup_stale_launches(&root), 1);
        assert!(!marker.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_executable_is_reported_not_launched() {
        let root =
            std::env::temp_dir().join(format!("nilrt-lifecycle-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let spec = LaunchSpec {
            app_id: "org.onuron.missing".into(),
            rootfs: String::new(),
            data_dir: root.join("data").to_string_lossy().into_owned(),
            uid: 1000,
            gid: 1000,
            permissions: vec![],
            strict_permissions: false,
            mediate_paths: false,
            read_only_paths: Vec::new(),
            memory_limit_bytes: None,
            selinux_context: None,
        };
        let err = launch_installed(&root, &spec, &[]).unwrap_err();
        assert!(err.contains("no installed executable"), "{err}");
        assert!(!launch_stage_path(&root, &spec.app_id).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn broker_grant_issues_and_revokes_for_the_app_uid() {
        let root = std::env::temp_dir().join(format!("nilrt-broker-grant-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::env::set_var("ONURON_APP_GRANTS_DIR", &root);
        let spec = LaunchSpec {
            app_id: "org.onuron.appcheck".into(),
            rootfs: String::new(),
            data_dir: root.join("data").to_string_lossy().into_owned(),
            uid: 18441,
            gid: 18441,
            permissions: vec!["power.read".into()],
            strict_permissions: true,
            mediate_paths: false,
            read_only_paths: Vec::new(),
            memory_limit_bytes: None,
            selinux_context: None,
        };
        {
            let guard = issue_app_broker_grants(&spec)
                .unwrap()
                .expect("grant issued");
            let file = root.join("18441.grant");
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(text.contains("service=powerd"), "{text}");
            drop(guard);
            assert!(!file.exists(), "dropping the guard revokes the grant");
        }
        // No broker permission -> no grant, no file.
        let plain = LaunchSpec {
            permissions: vec![],
            ..spec.clone()
        };
        assert!(issue_app_broker_grants(&plain).unwrap().is_none());
        assert!(!root.join("18441.grant").exists());
        std::env::remove_var("ONURON_APP_GRANTS_DIR");
        let _ = std::fs::remove_dir_all(&root);
    }
}
