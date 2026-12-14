// runtime/nilrt/tests/memory_limit.rs — reduced-memory launch (E1).
//
// The "app" is this test binary re-invoked with `--exact memory_probe`. The
// sandbox sets NIL_DATA_DIR, which is how the probe knows it is the child.
//
// The state directory is under /var/tmp, not /tmp: the sandbox mounts a private
// tmpfs on /tmp, and the parent must be able to read the probe's verdict from
// outside that mount.
//
// No root is required: when `unshare` is refused, the documented CI/dev
// fallback (CI=true or NILRT_ALLOW_INSECURE_DEV=1) applies the same RLIMIT_AS
// through pre_exec.

use std::fs;
use std::path::PathBuf;

use nilrt::lifecycle::{self, LaunchSpec};

const APP_ID: &str = "org.onuron.memory.test";

fn temp_root(tag: &str) -> PathBuf {
    let base = if cfg!(unix) {
        PathBuf::from("/var/tmp")
    } else {
        std::env::temp_dir()
    };
    base.join(format!(
        "nilrt-mem-{}-{}-{tag}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

/// Child mode: a 1 GiB reservation under a 256 MiB RLIMIT_AS must fail
/// gracefully, not crash the launcher or the host.
#[test]
fn memory_probe() {
    let Ok(dir) = std::env::var("NIL_DATA_DIR") else {
        return; // normal test run: not launched as the app
    };
    let dir = PathBuf::from(dir);
    fs::create_dir_all(&dir).unwrap();
    let mut v: Vec<u8> = Vec::new();
    let result = v.try_reserve_exact(1024 * 1024 * 1024);
    let verdict = if result.is_ok() { "ok" } else { "denied" };
    fs::write(dir.join("memory_probe.txt"), verdict).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn reduced_memory_limit_is_reported_not_fatal() {
    let root = temp_root("limit");
    let data_dir = root.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o777));
    }

    let probe = std::env::current_exe().expect("test binary path");
    let args = vec![
        "--exact".to_string(),
        "memory_probe".to_string(),
        "--nocapture".to_string(),
    ];
    let spec = LaunchSpec {
        app_id: APP_ID.to_string(),
        rootfs: String::new(),
        data_dir: data_dir.to_string_lossy().into_owned(),
        uid: 1000,
        gid: 1000,
        permissions: Vec::new(),
        strict_permissions: false,
        mediate_paths: false,
        read_only_paths: Vec::new(),
        memory_limit_bytes: Some(256 * 1024 * 1024),
        selinux_context: None,
    };
    let probe = probe.to_string_lossy().into_owned();
    // Namespace entry is per-thread; leave the test harness in its original
    // mount namespace so it can read the app's verdict after launch.
    std::thread::spawn(move || lifecycle::launch(&spec, &probe, &args))
        .join()
        .expect("sandbox launcher thread must not panic")
        .expect("launch with memory limit");

    let verdict = fs::read_to_string(data_dir.join("memory_probe.txt"))
        .expect("the app did not report the allocation result");
    assert_eq!(
        verdict.trim(),
        "denied",
        "a 1 GiB reservation succeeded under a 256 MiB RLIMIT_AS"
    );

    let _ = fs::remove_dir_all(&root);
}
