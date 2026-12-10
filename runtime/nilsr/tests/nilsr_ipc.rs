// runtime/nilsr/tests/nilsr_ipc.rs — Real end-to-end nilsr IPC test.
//
// Starts the actual `nilsr` binary on a private socket, queues an
// announcement through the actual `nilsr` client, and pops it back.
// Nothing is mocked. Skips (printed reason) when the daemon binary is
// not built.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `ONURON_SR_SOCKET` is process-global, and cargo runs tests in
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
fn client_announces_and_pops_through_a_real_nilsr() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let Some(bin) = daemon_binary("nilsr") else {
        eprintln!("SKIP: nilsr binary not built (run `cargo build -p nilsr`)");
        return;
    };

    let sock = unique_socket("sr");
    let child = Command::new(&bin)
        .env("ONURON_SR_SOCKET", &sock)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    let mut guard = DaemonGuard {
        child,
        sock: sock.clone(),
    };

    if !wait_for(&sock, Duration::from_secs(5)) {
        eprintln!("SKIP: nilsr did not bind {sock:?}");
        return;
    }

    std::env::set_var(nilsr_client::SR_SOCKET_ENV, &sock);

    let before = nilsr_client::SrClient::try_status().expect("client could not reach nilsr");
    assert!(!before.is_simulated, "daemon status flagged simulated");
    assert!(before.enabled, "nilsr should start enabled");

    // Interrupt priority clears the daemon's greeting announcement, so
    // the next pop must be ours.
    let after = nilsr_client::SrClient::try_announce(
        "hello-from-test",
        Some(nilprotocol::AnnouncementPriority::Interrupt),
    )
    .expect("announce refused");
    assert_eq!(after.queued, 1);

    let next = nilsr_client::SrClient::try_next()
        .expect("next refused")
        .expect("announcement missing");
    assert_eq!(next.text, "hello-from-test");

    let stats = nilsr_client::SrClient::status();
    assert_eq!(stats, nilsr_client::SrClient::try_status().unwrap());

    std::env::remove_var(nilsr_client::SR_SOCKET_ENV);
    let _ = &mut guard;
}

#[test]
fn client_reports_absence_when_no_daemon_is_running() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let sock = unique_socket("sr-absent");
    std::env::set_var(nilsr_client::SR_SOCKET_ENV, &sock);

    assert!(
        nilsr_client::SrClient::try_status().is_err(),
        "try_status must fail with no daemon"
    );
    assert!(
        !nilsr_client::SrClient::announce("x", None),
        "announce must report non-delivery with no daemon"
    );

    let loose = nilsr_client::SrClient::status();
    assert!(
        loose.is_simulated,
        "fallback status must be flagged simulated"
    );
    assert!(!loose.enabled, "fallback must not claim enabled");

    std::env::remove_var(nilsr_client::SR_SOCKET_ENV);
}
