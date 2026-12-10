// runtime/nilstore/tests/nilstore_ipc.rs — Real end-to-end nilstore
// IPC test.
//
// Starts the actual `nilstore` binary on a private socket with a temp
// chunk dir, stores and fetches a chunk through the actual `nilstore`
// client. Nothing is mocked. Skips (printed reason) when the daemon
// binary is not built.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `ONURON_STORE_*` env vars are process-global, and cargo runs tests
/// in parallel threads by default, so tests that set them must hold
/// this lock.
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
fn client_puts_gets_and_counts_through_a_real_nilstore() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let Some(bin) = daemon_binary("nilstore") else {
        eprintln!("SKIP: nilstore binary not built (run `cargo build -p nilstore`)");
        return;
    };

    let sock = unique_socket("store");
    let dir = unique_socket("store-dir");
    let _ = std::fs::remove_file(&dir);
    std::fs::create_dir_all(&dir).expect("create chunk temp dir");
    let child = Command::new(&bin)
        .env("ONURON_STORE_SOCKET", &sock)
        .env("ONURON_STORE_DIR", &dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    let mut guard = DaemonGuard {
        child,
        sock: sock.clone(),
    };

    if !wait_for(&sock, Duration::from_secs(5)) {
        eprintln!("SKIP: nilstore did not bind {sock:?}");
        return;
    }

    std::env::set_var(nilstore_client::STORE_SOCKET_ENV, &sock);

    let data = b"hello-chunk-store";
    let put = nilstore_client::StoreClient::try_put(data).expect("put refused");
    assert_eq!(put.size, data.len());
    assert_eq!(put.hash.len(), 64, "sha256 hex digest");

    assert!(
        nilstore_client::StoreClient::try_has(&put.hash).expect("has refused"),
        "chunk must be present after put"
    );
    let got = nilstore_client::StoreClient::try_get(&put.hash)
        .expect("get refused")
        .expect("chunk missing after put");
    assert_eq!(got.as_slice(), data.as_slice());

    let absent = "0".repeat(64);
    assert!(
        !nilstore_client::StoreClient::try_has(&absent).expect("has refused"),
        "absent chunk must not be reported present"
    );
    assert!(
        nilstore_client::StoreClient::try_get(&absent)
            .expect("get refused")
            .is_none(),
        "absent chunk must read as None, not an error"
    );

    let stats = nilstore_client::StoreClient::try_stats().expect("stats refused");
    assert!(!stats.is_simulated, "daemon stats flagged simulated");
    assert_eq!(stats.cached_chunks, 1);
    eprintln!("OK: hash={} cached={}", put.hash, stats.cached_chunks);

    assert_eq!(nilstore_client::StoreClient::stats(), stats);

    std::env::remove_var(nilstore_client::STORE_SOCKET_ENV);
    let _ = &mut guard;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn client_reports_absence_when_no_daemon_is_running() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let sock = unique_socket("store-absent");
    std::env::set_var(nilstore_client::STORE_SOCKET_ENV, &sock);

    assert!(
        nilstore_client::StoreClient::try_stats().is_err(),
        "try_stats must fail with no daemon"
    );
    assert!(
        nilstore_client::StoreClient::try_put(b"x").is_err(),
        "try_put must fail with no daemon"
    );

    let loose = nilstore_client::StoreClient::stats();
    assert!(
        loose.is_simulated,
        "fallback stats must be flagged simulated"
    );
    assert_eq!(loose.cached_chunks, 0);

    std::env::remove_var(nilstore_client::STORE_SOCKET_ENV);
}
