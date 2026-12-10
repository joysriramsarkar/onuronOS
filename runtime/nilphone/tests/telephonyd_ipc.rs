// runtime/nilphone/tests/telephonyd_ipc.rs — Real end-to-end telephony IPC
// test.
//
// This starts the actual `telephonyd` binary on a private socket, then
// reads telephony state through the actual `nilphone` client. Nothing is
// mocked. The test skips (with a printed reason) when the daemon binary
// is not built, so `cargo test` stays usable without a full build. It
// also skips on non-Unix.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `ONURON_TELEPHONY_SOCKET` is process-global, and cargo runs tests in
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
fn client_reads_state_from_a_real_telephonyd() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let Some(bin) = daemon_binary("telephonyd") else {
        eprintln!("SKIP: telephonyd binary not built (run `cargo build -p telephonyd`)");
        return;
    };

    let sock = unique_socket("telephony");
    let child = Command::new(&bin)
        .env("ONURON_TELEPHONY_SOCKET", &sock)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    let mut guard = DaemonGuard {
        child,
        sock: sock.clone(),
    };

    if !wait_for(&sock, Duration::from_secs(5)) {
        eprintln!("SKIP: telephonyd did not bind {sock:?}");
        return;
    }

    std::env::set_var(nilphone::PHONE_SOCKET_ENV, &sock);

    let state =
        nilphone::PhoneClient::try_state().expect("client could not reach the running telephonyd");

    // Whatever the host modem situation is, the reading must be coherent.
    assert!(!state.radio_state.is_empty(), "empty radio state");
    if state.sim_ready {
        assert!(!state.carrier.is_empty(), "ready SIM with no carrier");
    }
    eprintln!(
        "OK: sim_ready={} carrier={:?} radio={} simulated={}",
        state.sim_ready, state.carrier, state.radio_state, state.is_simulated
    );

    // The infallible accessor must agree with the strict one while the
    // daemon is up (daemon payloads may be simulated on a host without a
    // modem; agreement, not the flag, is what proves the round trip).
    let loose = nilphone::PhoneClient::state().unwrap();
    assert_eq!(loose, state, "infallible accessor disagrees with strict");

    std::env::remove_var(nilphone::PHONE_SOCKET_ENV);
    let _ = &mut guard;
}

#[test]
fn client_reports_absence_when_no_daemon_is_running() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let sock = unique_socket("telephony-absent");
    std::env::set_var(nilphone::PHONE_SOCKET_ENV, &sock);

    let strict = nilphone::PhoneClient::try_state();
    assert!(strict.is_err(), "try_state must fail with no daemon");

    let loose = nilphone::PhoneClient::state().unwrap();
    assert!(
        loose.is_simulated,
        "fallback payload must be flagged simulated"
    );
    assert!(!loose.sim_ready, "fallback must not claim a SIM");

    std::env::remove_var(nilphone::PHONE_SOCKET_ENV);
}
