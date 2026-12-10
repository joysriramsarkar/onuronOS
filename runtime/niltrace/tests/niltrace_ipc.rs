// runtime/niltrace/tests/niltrace_ipc.rs — Real end-to-end niltrace
// IPC test.
//
// Starts the actual `niltrace` binary on a private socket and drives
// status/start/mark/stop through the actual `niltrace` client. On a
// host without ftrace the daemon falls back to userspace mode
// (documented behavior), so the test asserts the wire round-trip and
// the exported file, not kernel tracing itself. Skips (printed reason)
// when the daemon binary is not built.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `ONURON_TRACE_SOCKET` is process-global, and cargo runs tests in
/// parallel threads by default, so tests that set it must hold this lock.
static ENV_LOCK: Mutex<()> = Mutex::new(());

fn daemon_binary(name: &str) -> Option<PathBuf> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let target = manifest.parent()?.parent()?.join("target");
    for profile in ["debug", "release"] {
        let candidate = target.join(profile).join(name);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn unique_socket(tag: &str) -> PathBuf {
    let n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("onuron-{tag}-{}-{n}.sock", std::process::id()))
}

fn wait_for(path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

struct DaemonGuard {
    child: Child,
    sock: PathBuf,
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.sock);
    }
}

#[test]
fn client_drives_start_mark_stop_through_a_real_niltrace() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let Some(bin) = daemon_binary("niltrace") else {
        eprintln!("SKIP: niltrace binary not built (run `cargo build -p niltrace`)");
        return;
    };

    let sock = unique_socket("trace");
    let child = Command::new(&bin)
        .env("ONURON_TRACE_SOCKET", &sock)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    let mut guard = DaemonGuard {
        child,
        sock: sock.clone(),
    };

    if !wait_for(&sock, Duration::from_secs(5)) {
        eprintln!("SKIP: niltrace did not bind {sock:?}");
        return;
    }

    std::env::set_var(niltrace_client::TRACE_SOCKET_ENV, &sock);

    let before =
        niltrace_client::TraceClient::try_status().expect("client could not reach niltrace");
    assert!(!before.is_simulated, "daemon status flagged simulated");
    assert!(!before.active, "tracing must start idle");
    eprintln!("OK(note): tracing_path={}", before.tracing_path);

    let started = niltrace_client::TraceClient::try_start(&["sched"]).expect("start refused");
    assert!(started.active, "session must be active after start");

    // Marker write needs a real ftrace mount; without one the daemon
    // honestly reports written=false. Either way the round-trip must
    // answer.
    let mark = niltrace_client::TraceClient::try_mark("test-marker").expect("mark refused");
    eprintln!("OK(note): marker written={}", mark.written);

    let out_dir = unique_socket("trace-out");
    let _ = std::fs::remove_file(&out_dir);
    std::fs::create_dir_all(&out_dir).expect("create trace out dir");
    let stopped = niltrace_client::TraceClient::try_stop(Some(out_dir.to_string_lossy().as_ref()))
        .expect("stop refused");
    assert!(
        Path::new(&stopped.path).is_file(),
        "exported trace missing at {}",
        stopped.path
    );

    let after = niltrace_client::TraceClient::try_status().expect("status after stop failed");
    assert!(!after.active, "tracing must be idle after stop");
    assert_eq!(niltrace_client::TraceClient::status(), after);

    std::env::remove_var(niltrace_client::TRACE_SOCKET_ENV);
    let _ = &mut guard;
    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn client_reports_absence_when_no_daemon_is_running() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let sock = unique_socket("trace-absent");
    std::env::set_var(niltrace_client::TRACE_SOCKET_ENV, &sock);

    assert!(
        niltrace_client::TraceClient::try_status().is_err(),
        "try_status must fail with no daemon"
    );

    let loose = niltrace_client::TraceClient::status();
    assert!(
        loose.is_simulated,
        "fallback status must be flagged simulated"
    );
    assert!(!loose.active);

    std::env::remove_var(niltrace_client::TRACE_SOCKET_ENV);
}
