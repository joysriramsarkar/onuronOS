// runtime/nilrt/tests/permission_mediation.rs — E2, ADR-0022.
//
// Runs a real sandbox (namespaces + seccomp user notification) when the test
// process is root. Each sandboxed launch happens in a dedicated child process
// because `spawn_sandboxed_status` unshares the *calling* process's namespaces;
// the parent therefore stays clean and can create/remove the fixtures.
//
// When not root the tests return without launching (a skip, not a pass). CI
// runs them under sudo; see `build/sandbox-attack-test.py` for the adversarial
// harness that covers the same boundary.

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use nilrt::sandbox::{spawn_sandboxed_status, SandboxConfig};

const UID: u32 = 1000;
const GID: u32 = 1000;
const DEVICE_BYTES: &[u8] = b"REALDEVICE";

fn is_root() -> bool {
    (unsafe { libc::geteuid() }) == 0
}

fn temp_root(tag: &str) -> PathBuf {
    PathBuf::from("/var/tmp").join(format!(
        "nilrt-mediation-{}-{}-{tag}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn device_path() -> PathBuf {
    PathBuf::from(format!("/dev/video-nilrt-mediation-{}", std::process::id()))
}

/// Remove only the regular-file stand-in this harness created.
fn cleanup_device(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_file() && fs::read(path).ok().as_deref() == Some(DEVICE_BYTES) {
            let _ = fs::remove_file(path);
        }
    }
}

/// The parent test: fixture setup, one child-process launch per case, cleanup.
#[test]
fn mediated_sandbox_enforces_permissions_when_root() {
    if !is_root() {
        eprintln!("SKIP: permission mediation integration test needs root for CLONE_NEW*");
        return;
    }
    let only = std::env::var("NILRT_MEDIATION_ONLY").ok();
    if only.as_deref() != Some("camera") {
        run_case("deny");
    }
    if only.as_deref() != Some("deny") {
        run_case("camera");
    }
}

fn run_case(case: &str) {
    let scratch = temp_root(case);
    let data = scratch.join("data");
    let outside = scratch.join("outside");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&outside).unwrap();
    for dir in [&scratch, &data, &outside] {
        chmod(dir, 0o777);
    }
    let secret = scratch.join("secret.txt");
    fs::write(&secret, b"top secret").unwrap();
    chmod(&secret, 0o644);
    symlink(&secret, data.join("escape")).unwrap();

    let device = device_path();
    fs::write(&device, DEVICE_BYTES).unwrap();
    chmod(&device, 0o666);

    let probe_src = PathBuf::from(env!("CARGO_BIN_EXE_nilrt-permission-probe"));
    let probe = scratch.join("nilrt-permission-probe");
    fs::copy(&probe_src, &probe).unwrap();
    chmod(&probe, 0o755);

    let exe = std::env::current_exe().expect("test binary path");
    let output = Command::new(exe)
        .args(["--exact", "mediation_driver", "--nocapture"])
        .env("NILRT_MEDIATION_CASE", case)
        .env("NILRT_MEDIATION_SCRATCH", &scratch)
        .env("NILRT_MEDIATION_DEVICE", &device)
        .env("NILRT_MEDIATION_PROBE", &probe)
        .output()
        .expect("spawn mediation driver");
    println!(
        "── mediation case {case} ──\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    cleanup_device(&device);
    let _ = fs::remove_dir_all(&scratch);
    assert!(
        output.status.success(),
        "mediation case {case} failed with {}",
        output.status
    );
}

/// Runs inside the dedicated child process; `spawn_sandboxed_status` here is
/// safe for the parent because this process is disposable.
#[test]
fn mediation_driver() {
    let Ok(case) = std::env::var("NILRT_MEDIATION_CASE") else {
        return; // normal test run: nothing to do
    };
    let scratch = PathBuf::from(std::env::var("NILRT_MEDIATION_SCRATCH").unwrap());
    let data = scratch.join("data");
    let outside = scratch.join("outside");
    let secret = scratch.join("secret.txt");
    let device = PathBuf::from(std::env::var("NILRT_MEDIATION_DEVICE").unwrap());
    let probe = PathBuf::from(std::env::var("NILRT_MEDIATION_PROBE").unwrap());

    let (permissions, args): (Vec<String>, Vec<String>) = match case.as_str() {
        "deny" => (
            Vec::new(),
            vec![
                "deny-suite".to_string(),
                device.to_string_lossy().into_owned(),
                data.to_string_lossy().into_owned(),
                outside.to_string_lossy().into_owned(),
                secret.to_string_lossy().into_owned(),
            ],
        ),
        "camera" => (
            vec!["camera".to_string()],
            vec![
                "allow-device".to_string(),
                device.to_string_lossy().into_owned(),
                String::from_utf8_lossy(DEVICE_BYTES).into_owned(),
            ],
        ),
        other => panic!("unknown mediation case {other}"),
    };

    let mut config = SandboxConfig::new(
        format!("org.onuron.mediation.{case}"),
        UID,
        GID,
        "",
        data.to_string_lossy().into_owned(),
    );
    config.permissions = permissions;
    config.strict_permissions = true;
    config.mediate_paths = true;

    let status = spawn_sandboxed_status(&config, probe.to_string_lossy().as_ref(), &args)
        .expect("sandboxed launch");
    assert!(
        status.success(),
        "sandboxed probe exited with {status} for case {case}"
    );
}
