// runtime/nilrt/tests/background.rs — background / suspend / resume lifecycle (E1).
//
// The "app" is this test binary re-invoked with `--exact background_probe`. The
// sandbox sets NIL_DATA_DIR, which is how the probe knows it is the child.
//
// `launch_background` goes through nilrt-sandbox-helper: the helper unshares
// and mounts, the supervisor's namespaces stay intact. State lives under
// /var/tmp (not /tmp, which the sandbox replaces with a private tmpfs).

use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use nilrt::lifecycle::{self, LaunchSpec};

const APP_ID: &str = "org.onuron.background.test";

fn temp_root(tag: &str) -> PathBuf {
    let base = if cfg!(unix) {
        PathBuf::from("/var/tmp")
    } else {
        std::env::temp_dir()
    };
    base.join(format!(
        "nilrt-bg-{}-{}-{tag}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

fn probe_spec(data_dir: &Path) -> LaunchSpec {
    LaunchSpec {
        app_id: APP_ID.to_string(),
        rootfs: String::new(),
        data_dir: data_dir.to_string_lossy().into_owned(),
        uid: 1000,
        gid: 1000,
        permissions: Vec::new(),
        strict_permissions: false,
        mediate_paths: false,
        read_only_paths: Vec::new(),
        memory_limit_bytes: None,
        selinux_context: None,
    }
}

fn read_counter(dir: &Path) -> Option<u64> {
    fs::read_to_string(dir.join("heartbeat"))
        .ok()
        .and_then(|s| s.trim().parse().ok())
}

fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut f: F) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        thread::sleep(Duration::from_millis(25));
    }
    f()
}

/// Child mode: increment a heartbeat file until the parent stops/kills us.
#[test]
fn background_probe() {
    let Ok(dir) = std::env::var("NIL_DATA_DIR") else {
        return; // normal test run: not launched as the app
    };
    let dir = PathBuf::from(dir);
    fs::create_dir_all(&dir).unwrap();
    let mut n = 0u64;
    while n < 400 {
        n += 1;
        // Write + rename so the parent never reads a truncated file.
        let tmp = dir.join("heartbeat.tmp");
        let _ = fs::write(&tmp, n.to_string());
        let _ = fs::rename(&tmp, dir.join("heartbeat"));
        thread::sleep(Duration::from_millis(40));
    }
}

#[cfg(unix)]
#[test]
fn background_suspend_resume_and_kill() {
    // The helper is a separate binary in this package; Cargo provides its path.
    std::env::set_var(
        "NILRT_SANDBOX_HELPER",
        env!("CARGO_BIN_EXE_nilrt-sandbox-helper"),
    );

    let root = temp_root("suspend");
    let data_dir = root.join("data");
    fs::create_dir_all(&data_dir).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&data_dir, fs::Permissions::from_mode(0o777));
    }

    let probe = std::env::current_exe().expect("test binary path");
    let args = vec![
        "--exact".to_string(),
        "background_probe".to_string(),
        "--nocapture".to_string(),
    ];
    let spec = probe_spec(&data_dir);
    let mut app = lifecycle::launch_background(&spec, &probe.to_string_lossy(), &args)
        .expect("launch_background");

    // The helper must not have unshared/mounted in this process: if it had,
    // the parent's /proc would be the app's fresh procfs and this would fail.
    let parent_status =
        fs::read_to_string("/proc/self/status").expect("helper mutated the caller's /proc");
    assert!(parent_status.contains("Name:"));

    assert!(
        wait_until(Duration::from_secs(10), || read_counter(&data_dir)
            .unwrap_or(0)
            >= 2),
        "app did not produce a heartbeat"
    );

    app.suspend().expect("suspend app process group");
    // SIGNAL is asynchronous for a group; wait until the counter is stable.
    let frozen = wait_for_stable(&data_dir, Duration::from_secs(3))
        .expect("app never became quiescent after suspend");
    thread::sleep(Duration::from_millis(350));
    let after_pause = read_counter(&data_dir).unwrap_or(0);
    assert_eq!(
        after_pause, frozen,
        "a suspended app kept writing (it was not stopped)"
    );

    app.resume().expect("resume app process group");
    assert!(
        wait_until(Duration::from_secs(5), || read_counter(&data_dir)
            .unwrap_or(0)
            > frozen),
        "a resumed app did not continue"
    );

    app.kill().expect("kill app process group");
    let status = app.wait().expect("reap the helper");
    assert!(!status.success(), "the probe should have been killed");
    assert!(
        data_dir.join("heartbeat").exists(),
        "app data disappeared across background/resume"
    );

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
fn wait_for_stable(dir: &Path, timeout: Duration) -> Option<u64> {
    let deadline = Instant::now() + timeout;
    let mut last = read_counter(dir)?;
    let mut unchanged_since = Instant::now();
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(40));
        let now = read_counter(dir)?;
        if now == last {
            if unchanged_since.elapsed() >= Duration::from_millis(200) {
                return Some(now);
            }
        } else {
            last = now;
            unchanged_since = Instant::now();
        }
    }
    None
}
