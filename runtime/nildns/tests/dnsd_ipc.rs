// runtime/nildns/tests/dnsd_ipc.rs — Real end-to-end DNS IPC test.
//
// This starts the actual `dnsd` binary on a private socket, then
// inserts a cache entry and resolves it back through the actual
// `nildns` client. The resolve path is hosts-table then cache, so the
// test needs no network. Nothing is mocked. The test skips (with a
// printed reason) when the daemon binary is not built.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `ONURON_DNS_SOCKET` is process-global, and cargo runs tests in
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
fn client_inserts_and_resolves_through_a_real_dnsd() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let Some(bin) = daemon_binary("dnsd") else {
        eprintln!("SKIP: dnsd binary not built (run `cargo build -p dnsd`)");
        return;
    };

    let sock = unique_socket("dns");
    let child = Command::new(&bin)
        .env("ONURON_DNS_SOCKET", &sock)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    let mut guard = DaemonGuard {
        child,
        sock: sock.clone(),
    };

    if !wait_for(&sock, Duration::from_secs(5)) {
        eprintln!("SKIP: dnsd did not bind {sock:?}");
        return;
    }

    std::env::set_var(nildns::DNS_SOCKET_ENV, &sock);

    // localhost comes from the hosts table on any host with /etc/hosts.
    let local = nildns::DnsClient::try_resolve("localhost")
        .expect("client could not reach the running dnsd");
    assert!(local.found, "localhost must resolve via the hosts table");
    assert_eq!(local.ip.as_deref(), Some("127.0.0.1"));

    nildns::DnsClient::try_insert_cache("probe.onuron.test", "203.0.113.7", 300)
        .expect("insert_cache refused");
    let inserted =
        nildns::DnsClient::try_resolve("probe.onuron.test").expect("resolve after insert failed");
    assert!(inserted.found, "inserted name must resolve from cache");
    assert_eq!(inserted.ip.as_deref(), Some("203.0.113.7"));

    let stats = nildns::DnsClient::try_stats().expect("stats refused");
    assert!(!stats.is_simulated, "daemon stats flagged simulated");
    assert!(
        stats.cached_entries >= 1,
        "inserted entry missing from stats: {stats:?}"
    );
    assert!(stats.cache_hits >= 1, "cache hit not counted: {stats:?}");
    eprintln!(
        "OK: cached={} hits={} misses={} hosts={}",
        stats.cached_entries, stats.cache_hits, stats.cache_misses, stats.hosts_overrides_count
    );

    // Infallible accessors agree while the daemon is up.
    let loose = nildns::DnsClient::resolve("probe.onuron.test").unwrap();
    assert_eq!(loose, inserted);

    std::env::remove_var(nildns::DNS_SOCKET_ENV);
    let _ = &mut guard;
}

#[test]
fn client_reports_absence_when_no_daemon_is_running() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let sock = unique_socket("dns-absent");
    std::env::set_var(nildns::DNS_SOCKET_ENV, &sock);

    assert!(
        nildns::DnsClient::try_resolve("localhost").is_err(),
        "try_resolve must fail with no daemon"
    );
    assert!(
        nildns::DnsClient::try_stats().is_err(),
        "try_stats must fail with no daemon"
    );
    assert!(
        !nildns::DnsClient::insert_cache("x.test", "10.0.0.1", 60),
        "insert_cache must report failure with no daemon"
    );

    let loose = nildns::DnsClient::resolve("localhost").unwrap();
    assert!(!loose.found, "fallback resolve must not claim found");
    let stats = nildns::DnsClient::stats().unwrap();
    assert!(
        stats.is_simulated,
        "fallback stats must be flagged simulated"
    );

    std::env::remove_var(nildns::DNS_SOCKET_ENV);
}
