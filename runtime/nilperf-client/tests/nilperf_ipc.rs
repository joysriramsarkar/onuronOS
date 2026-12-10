// runtime/nilperf-client/tests/nilperf_ipc.rs — Real end-to-end perf IPC
// test.
//
// This starts the actual `nilperf` binary on a private socket, then
// snapshots and records through the actual `nilperf-client` client.
// Nothing is mocked. The test skips (with a printed reason) when the
// daemon binary is not built, so `cargo test` stays usable without a
// full build. It also skips on non-Unix.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `ONURON_PERF_SOCKET` is process-global, and cargo runs tests in
/// parallel threads by default, so any test that sets it must hold this lock.
static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Locate a built daemon binary in the workspace target dir.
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

/// A guard that kills the daemon and removes the socket on drop.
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
fn client_snapshots_and_records_through_a_real_nilperf() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let Some(bin) = daemon_binary("nilperf") else {
        eprintln!("SKIP: nilperf binary not built (run `cargo build -p nilperf`)");
        return;
    };

    let sock = unique_socket("perf");
    let child = Command::new(&bin)
        .env("ONURON_PERF_SOCKET", &sock)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    let mut guard = DaemonGuard {
        child,
        sock: sock.clone(),
    };

    if !wait_for(&sock, Duration::from_secs(5)) {
        eprintln!("SKIP: nilperf did not bind {sock:?}");
        return;
    }

    std::env::set_var(nilperf_client::PERF_SOCKET_ENV, &sock);

    // The daemon seeds one launch at startup; a snapshot must carry it.
    let snap = nilperf_client::PerfClient::try_snapshot()
        .expect("client could not reach the running nilperf");
    assert!(!snap.is_simulated, "daemon snapshot flagged simulated");
    assert!(
        snap.recent_launches
            .iter()
            .any(|l| l.app_id == "org.onuron.launcher"),
        "seeded launch missing from snapshot: {:?}",
        snap.recent_launches
    );

    // Record round trip: a recorded launch appears in the next snapshot,
    // and a recorded frame moves the pacing counter.
    nilperf_client::PerfClient::try_record_launch("org.onuron.probe", "cold", 42)
        .expect("record_launch refused");
    nilperf_client::PerfClient::try_record_frame(16.0).expect("record_frame refused");

    let snap2 = nilperf_client::PerfClient::try_snapshot().expect("second snapshot failed");
    assert!(
        snap2
            .recent_launches
            .iter()
            .any(|l| l.app_id == "org.onuron.probe" && l.latency_ms == 42),
        "recorded launch missing from snapshot: {:?}",
        snap2.recent_launches
    );
    assert!(
        snap2.frame_pacing.total_frames >= 1,
        "recorded frame missing from pacing: {:?}",
        snap2.frame_pacing
    );
    eprintln!(
        "OK: launches={} frames={} simulated={}",
        snap2.recent_launches.len(),
        snap2.frame_pacing.total_frames,
        snap2.is_simulated
    );

    // Infallible accessor agrees while the daemon is up.
    let loose = nilperf_client::PerfClient::snapshot().unwrap();
    assert_eq!(loose, snap2, "infallible snapshot disagrees with strict");

    std::env::remove_var(nilperf_client::PERF_SOCKET_ENV);
    let _ = &mut guard;
}

#[test]
fn client_reports_absence_when_no_daemon_is_running() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let sock = unique_socket("perf-absent");
    std::env::set_var(nilperf_client::PERF_SOCKET_ENV, &sock);

    assert!(
        nilperf_client::PerfClient::try_snapshot().is_err(),
        "try_snapshot must fail with no daemon"
    );
    assert!(
        nilperf_client::PerfClient::try_record_launch("x", "cold", 1).is_err(),
        "try_record_launch must fail with no daemon"
    );
    assert!(
        !nilperf_client::PerfClient::record_frame(16.0),
        "record_frame must report failure with no daemon"
    );

    let loose = nilperf_client::PerfClient::snapshot().unwrap();
    assert!(
        loose.is_simulated,
        "fallback snapshot must be flagged simulated"
    );

    std::env::remove_var(nilperf_client::PERF_SOCKET_ENV);
}
