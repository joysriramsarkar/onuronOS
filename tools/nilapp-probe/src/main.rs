// tools/nilapp-probe — native application end-to-end probe.
//
// Builds a signed `.nilax` from the shipped `appcheck` payload, installs it with
// nilpkg, then launches the *installed* copy through nilrt with the app SELinux
// domain. It is the bring-up proof for the chain
//
//   payload -> sign -> .nilax -> install -> nilrt launch -> nilos_app_t
//
// and it never fakes a step: a missing key, a rejected signature, an install
// error or a refused transition is printed and returned.
//
// The signing key is generated at run time under /run (tmpfs, gone on reboot).
// It is a development key for this probe, not a release trust anchor, and it is
// never committed.

use std::path::{Path, PathBuf};

use nilrt::lifecycle::{self, LaunchSpec};

const APP_ID: &str = "org.onuron.appcheck";
const APP_VERSION: &str = "1.0.0";
const PAYLOAD: &str = "/usr/bin/appcheck";
const APP_ROOT: &str = "/data/app";
const WORK_DIR: &str = "/run/onuron/appprobe";
const KEY_DIR: &str = "/run/onuron/appprobe/keys";
const APP_CONTEXT: &str = "system_u:system_r:nilos_app_t";

fn fail(label: &str, reason: impl std::fmt::Display) -> i32 {
    println!("APP PROBE: {label}=fail {reason}");
    1
}

/// Deterministic per-app uid in the isolated range, like nilrt-launch's
/// allocator. The probe uses one app, so a hash is enough; the registry exists
/// for the multi-app case.
fn app_uid(app_id: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in app_id.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    10_000 + (hash % 20_000)
}

/// Write the development key and its trust-store copy the way nilsend does.
fn ensure_dev_key(key_dir: &Path) -> Result<nilpkg::Ed25519SigningKey, String> {
    let key_path = key_dir.join("nilpkg-dev.key");
    let trusted = key_dir.join("trusted").join("developer.pub");
    std::fs::create_dir_all(trusted.parent().unwrap_or(key_dir))
        .map_err(|e| format!("trust dir: {e}"))?;

    let key = if let Ok(text) = std::fs::read_to_string(&key_path) {
        let bytes = hex::decode(text.trim()).map_err(|e| format!("dev key: {e}"))?;
        nilpkg::signing_key_from_bytes(&bytes)?
    } else {
        let (key, _public) = nilpkg::generate_keypair();
        std::fs::write(&key_path, hex::encode(key.to_bytes()))
            .map_err(|e| format!("write dev key: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
        }
        key
    };
    std::fs::write(&trusted, hex::encode(nilpkg::verifying_key_bytes(&key)))
        .map_err(|e| format!("trust key: {e}"))?;
    Ok(key)
}

/// Broker probe permissions (ADR-0044 + amendments): the six rows the
/// boot gate proves -- battery state via powerd, network state via netd,
/// an attributed notification post via notifyd, DNS resolution via
/// dnsd, media catalog reads via mediad, and perf aggregates via
/// nilperf (no launch history for broker peers).
const BROKER_PERMISSIONS: &[&str] = &[
    "power.read",
    "network.state",
    "notify.post",
    "dns.resolve",
    "media.read",
    "perf.read",
];

/// Broker probe mode (ADR-0044): `ONURON_APP_IPC_PROBE=granted|denied` (set
/// by nilinit from the `onuron.app_ipc_probe=1` cmdline token; bare `1` is
/// treated as granted). Both halves pack the app *requesting* the broker
/// permissions; granted additionally puts them in the granted set (broker
/// issues the grants), denied launches with an empty granted set. nilinit
/// runs the two halves as separate processes, like the product launcher
/// does per app launch.
#[derive(PartialEq, Eq)]
enum PowerProbe {
    Off,
    Granted,
    Denied,
}

fn power_probe_mode() -> PowerProbe {
    match std::env::var("ONURON_APP_IPC_PROBE") {
        Ok(v) if v == "denied" => PowerProbe::Denied,
        Ok(v) if !v.is_empty() => PowerProbe::Granted,
        _ => PowerProbe::Off,
    }
}

fn build_and_install() -> Result<PathBuf, String> {
    std::fs::create_dir_all(WORK_DIR).map_err(|e| format!("work dir: {e}"))?;
    let key_dir = Path::new(KEY_DIR);
    let key = ensure_dev_key(key_dir)?;

    let package = Path::new(WORK_DIR).join(format!("{APP_ID}.nilax"));
    let permissions: Vec<String> = if power_probe_mode() != PowerProbe::Off {
        BROKER_PERMISSIONS.iter().map(|p| p.to_string()).collect()
    } else {
        Vec::new()
    };
    nilpkg::pack_package(
        APP_ID,
        "App check",
        APP_VERSION,
        "headless native app payload",
        permissions,
        Path::new(PAYLOAD),
        &package,
        &key,
    )?;
    println!("APP PROBE: built={}", package.display());

    let app_root = Path::new(APP_ROOT);
    let installed = app_root.join(APP_ID);
    if installed.is_dir() {
        nilpkg::verify_installed(APP_ID, app_root, key_dir)?;
    } else {
        // Everything nilpkg creates in the app root is app data. Without this
        // the payload's type would follow the filesystem: `nilos_app_data_t` on
        // an xattr /data, but `tmpfs_t` on the diskless QEMU boot, and the
        // entrypoint/execute rules would not match.
        set_fscreate(Some("system_u:object_r:nilos_app_data_t"))?;
        let result = nilpkg::install_local(&package, app_root, key_dir);
        let cleared = set_fscreate(None);
        result?;
        cleared?;
        nilpkg::verify_installed(APP_ID, app_root, key_dir)?;
    }
    println!("APP PROBE: installed={}", installed.display());

    let (manifest, _payload) = nilpkg::read_package(&installed)?;
    let executable = installed.join(&manifest.exec);
    if !executable.is_file() {
        return Err(format!("manifest exec {} is missing", executable.display()));
    }
    Ok(executable)
}

/// Label what this process creates next (`/proc/self/attr/fscreate`), or clear
/// it with `None`. Same write-only open as `sockcreate`: `O_TRUNC` on a procfs
/// attribute logs a `dac_override` denial.
fn set_fscreate(context: Option<&str>) -> Result<(), String> {
    use std::io::Write;
    let value = match context {
        Some(ctx) => format!("{ctx}\0"),
        None => "\0".to_string(),
    };
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .open("/proc/self/attr/fscreate")
        .map_err(|e| format!("open fscreate: {e}"))?;
    file.write_all(value.as_bytes())
        .map_err(|e| format!("write fscreate: {e}"))
}

fn launch(executable: &Path, granted: &[String], args: &[String]) -> Result<(), String> {
    let uid = app_uid(APP_ID);
    let spec = LaunchSpec {
        app_id: APP_ID.to_string(),
        // The package has no `root/` directory, so the sandbox runs with mount
        // namespace isolation only (documented: a trusted development payload).
        rootfs: Path::new(APP_ROOT)
            .join(APP_ID)
            .join("root")
            .to_string_lossy()
            .into_owned(),
        data_dir: Path::new("/data/data")
            .join(APP_ID)
            .to_string_lossy()
            .into_owned(),
        uid,
        gid: uid,
        permissions: granted.to_vec(),
        strict_permissions: true,
        mediate_paths: true,
        read_only_paths: vec![Path::new(APP_ROOT)
            .join(APP_ID)
            .to_string_lossy()
            .into_owned()],
        memory_limit_bytes: Some(64 * 1024 * 1024),
        selinux_context: Some(APP_CONTEXT.to_string()),
    };
    println!("APP PROBE: launching pid-domain={APP_CONTEXT} uid={uid} granted={granted:?}");
    lifecycle::launch(&spec, &executable.to_string_lossy(), args).map_err(|e| e.to_string())
}

fn main() -> std::process::ExitCode {
    let executable = match build_and_install() {
        Ok(path) => path,
        Err(e) => return std::process::ExitCode::from(fail("install", e) as u8),
    };
    match power_probe_mode() {
        PowerProbe::Granted => {
            // Manifest requests the broker permissions, launcher grants them,
            // so lifecycle issues the broker grants and powerd/netd answer.
            let granted: Vec<String> = BROKER_PERMISSIONS.iter().map(|p| p.to_string()).collect();
            if let Err(e) = launch(
                &executable,
                &granted,
                &[
                    "--power".to_string(),
                    "--net".to_string(),
                    "--notify".to_string(),
                    "--dns".to_string(),
                    "--media".to_string(),
                    "--perf".to_string(),
                ],
            ) {
                return std::process::ExitCode::from(fail("launch-granted", e) as u8);
            }
            println!("APP PROBE: launch-granted=ok");
            println!("APP PROBE: launch=ok");
            return std::process::ExitCode::SUCCESS;
        }
        PowerProbe::Denied => {
            // Same installed app, same requests, NO grants issued. The app's
            // own lines must read `APP POWER: denied ...` / `APP NET: denied ...`
            // / `APP NOTIFY: denied ...` / `APP DNS: denied ...` /
            // `APP MEDIA: denied ...` / `APP PERF: denied ...`.
            if let Err(e) = launch(
                &executable,
                &[],
                &[
                    "--power".to_string(),
                    "--net".to_string(),
                    "--notify".to_string(),
                    "--dns".to_string(),
                    "--media".to_string(),
                    "--perf".to_string(),
                ],
            ) {
                return std::process::ExitCode::from(fail("launch-denied", e) as u8);
            }
            println!("APP PROBE: launch-denied=ok");
            return std::process::ExitCode::SUCCESS;
        }
        PowerProbe::Off => {}
    }
    if let Err(e) = launch(&executable, &[], &[]) {
        return std::process::ExitCode::from(fail("launch", e) as u8);
    }
    println!("APP PROBE: launch=ok");
    std::process::ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uid_is_deterministic_and_isolated() {
        let uid = app_uid(APP_ID);
        assert_eq!(uid, app_uid(APP_ID));
        assert!((10_000..30_000).contains(&uid), "uid {uid} out of range");
        assert_ne!(uid, app_uid("org.onuron.other"));
    }

    #[test]
    fn app_context_is_a_canonical_non_mls_context() {
        assert!(APP_CONTEXT.starts_with("system_u:system_r:"));
        assert_eq!(APP_CONTEXT.split(':').count(), 3);
    }
}
