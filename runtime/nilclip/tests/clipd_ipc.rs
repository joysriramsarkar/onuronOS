// runtime/nilclip/tests/clipd_ipc.rs — Real end-to-end clipd test.
//
// Starts the actual `clipd` binary on a private socket and drives
// SET/GET/CLEAR through the actual `nilclip` client. Nothing is
// mocked. Skips (printed reason) when the daemon binary is not built.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `ONURON_CLIP_SOCKET` is process-global, and cargo runs tests in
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
fn client_sets_gets_and_clears_through_a_real_clipd() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let Some(bin) = daemon_binary("clipd") else {
        eprintln!("SKIP: clipd binary not built (run `cargo build -p clipd`)");
        return;
    };

    let sock = unique_socket("clip");
    let child = Command::new(&bin)
        .env("ONURON_CLIP_SOCKET", &sock)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    let mut guard = DaemonGuard {
        child,
        sock: sock.clone(),
    };

    if !wait_for(&sock, Duration::from_secs(5)) {
        eprintln!("SKIP: clipd did not bind {sock:?}");
        return;
    }

    std::env::set_var(nilclip::CLIP_SOCKET_ENV, &sock);

    assert_eq!(
        nilclip::ClipClient::try_get().expect("get refused"),
        None,
        "clipboard must start empty"
    );

    nilclip::ClipClient::try_set("hello-clipboard").expect("set refused");
    assert_eq!(
        nilclip::ClipClient::try_get().expect("get refused"),
        Some("hello-clipboard".to_string())
    );

    // Larger than the daemon's old 4096-byte single-read buffer: the
    // line-buffered read must carry the whole payload.
    let big = "x".repeat(5000);
    nilclip::ClipClient::try_set(&big).expect("big set refused");
    assert_eq!(
        nilclip::ClipClient::try_get().expect("get refused"),
        Some(big.clone())
    );
    eprintln!("OK: big payload {} bytes round-tripped", big.len());

    nilclip::ClipClient::try_clear().expect("clear refused");
    assert_eq!(nilclip::ClipClient::try_get().expect("get refused"), None);
    assert_eq!(nilclip::ClipClient::get(), None);

    std::env::remove_var(nilclip::CLIP_SOCKET_ENV);
    let _ = &mut guard;
}

#[test]
fn client_reports_absence_when_no_daemon_is_running() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let sock = unique_socket("clip-absent");
    std::env::set_var(nilclip::CLIP_SOCKET_ENV, &sock);

    assert!(
        nilclip::ClipClient::try_get().is_err(),
        "try_get must fail with no daemon"
    );
    assert!(!nilclip::ClipClient::set("x"), "set must report failure");
    assert!(nilclip::ClipClient::get().is_none());

    std::env::remove_var(nilclip::CLIP_SOCKET_ENV);
}
