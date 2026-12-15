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

/// A rootfs launch needs the probe's ELF interpreter and shared libraries.
/// The normal cases execute on the host root, but the pivot case deliberately
/// removes that view, so stage the resolved runtime dependencies beside it.
fn copy_runtime_deps(binary: &Path, rootfs: &Path) {
    let output = Command::new("ldd")
        .arg(binary)
        .output()
        .expect("run ldd to stage probe runtime dependencies");
    assert!(
        output.status.success(),
        "ldd failed for {}: {}",
        binary.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let listing = String::from_utf8_lossy(&output.stdout);
    for line in listing.lines() {
        let path = if let Some((_, resolved)) = line.split_once("=>") {
            let resolved = resolved.trim();
            if resolved.starts_with("not found") {
                panic!("missing probe runtime dependency: {line}");
            }
            resolved.split_whitespace().next().unwrap_or("")
        } else {
            let first = line.split_whitespace().next().unwrap_or("");
            if first.starts_with('/') {
                first
            } else {
                continue;
            }
        };
        if path.is_empty() {
            continue;
        }
        let source = Path::new(path);
        let target = rootfs.join(path.trim_start_matches('/'));
        fs::create_dir_all(target.parent().expect("runtime dependency parent")).unwrap();
        fs::copy(source, &target).unwrap_or_else(|e| {
            panic!(
                "stage runtime dependency {} into {}: {e}",
                source.display(),
                target.display()
            )
        });
    }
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
    match only.as_deref() {
        Some("camera") => run_case("camera"),
        Some("deny") => run_case("deny"),
        Some("rootfs") => run_case("rootfs"),
        _ => {
            run_case("deny");
            run_case("camera");
            run_case("rootfs");
        }
    }
}

fn run_case(case: &str) {
    let scratch = temp_root(case);
    // The pivot_root case keeps data/outside inside the app rootfs:
    // after pivot the host paths no longer exist, so fixtures the
    // probe must reach EACCES on (or write through) live under the
    // rootfs tree the sandbox pivots into.
    let rootfs_case = case == "rootfs";
    let rootfs = scratch.join("rootfs");
    let data = if rootfs_case {
        rootfs.join("data")
    } else {
        scratch.join("data")
    };
    let outside = if rootfs_case {
        rootfs.join("outside")
    } else {
        scratch.join("outside")
    };
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&outside).unwrap();
    if rootfs_case {
        fs::create_dir_all(rootfs.join("dev")).unwrap();
    }
    for dir in [&scratch, &data, &outside] {
        chmod(dir, 0o777);
    }
    if rootfs_case {
        chmod(&rootfs, 0o755);
        // The probe binary the sandbox execs lives at /probe inside
        // the rootfs (its in-container path).
    }
    let secret = scratch.join("secret.txt");
    fs::write(&secret, b"top secret").unwrap();
    chmod(&secret, 0o644);
    symlink(&secret, data.join("escape")).unwrap();

    let device = device_path();
    fs::write(&device, DEVICE_BYTES).unwrap();
    chmod(&device, 0o666);

    let probe_src = std::env::var_os("NILRT_MEDIATION_PROBE_SRC")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_nilrt-permission-probe")));
    let probe = if rootfs_case {
        let p = rootfs.join("probe");
        fs::copy(&probe_src, &p).unwrap();
        chmod(&p, 0o755);
        copy_runtime_deps(&probe_src, &rootfs);
        PathBuf::from("/probe")
    } else {
        let p = scratch.join("nilrt-permission-probe");
        fs::copy(&probe_src, &p).unwrap();
        chmod(&p, 0o755);
        p
    };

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
    // Host-side data dir: inside <rootfs>/data for the pivot case
    // (the fixture builds it there), else <scratch>/data.
    let data = if case == "rootfs" {
        scratch.join("rootfs").join("data")
    } else {
        scratch.join("data")
    };
    let outside = scratch.join("outside");
    let secret = scratch.join("secret.txt");
    let device = PathBuf::from(std::env::var("NILRT_MEDIATION_DEVICE").unwrap());
    let probe = PathBuf::from(std::env::var("NILRT_MEDIATION_PROBE").unwrap());

    let rootfs_case = case == "rootfs";
    // In the pivot_root case the probe sees in-container paths: the
    // data dir is bound into the rootfs at /data (its host path is
    // <rootfs>/data, which the supervisor resolves through
    // /proc/<pid>/root). Device/secret stay host paths — after the
    // pivot they do not exist inside the root, so mediation must
    // fail closed with EACCES on resolution/permission.
    let (data_arg, outside_arg) = if rootfs_case {
        ("/data".to_string(), "/outside".to_string())
    } else {
        (
            data.to_string_lossy().into_owned(),
            outside.to_string_lossy().into_owned(),
        )
    };
    let (permissions, args): (Vec<String>, Vec<String>) = match case.as_str() {
        "deny" | "rootfs" => (
            Vec::new(),
            vec![
                "deny-suite".to_string(),
                device.to_string_lossy().into_owned(),
                data_arg,
                outside_arg,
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

    let rootfs_path = if rootfs_case {
        scratch.join("rootfs")
    } else {
        PathBuf::new()
    };
    let mut config = SandboxConfig::new(
        format!("org.onuron.mediation.{case}"),
        UID,
        GID,
        rootfs_path.to_string_lossy().into_owned(),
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
