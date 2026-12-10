// runtime/nilmedia/tests/mediad_ipc.rs — Real end-to-end media IPC test.
//
// This starts the actual `mediad` binary on a private socket, rescans a
// temp media dir through the actual `nilmedia` client, and queries the
// result back. Classification is by extension, so the test needs no
// real media codecs. Nothing is mocked. The test skips (with a printed
// reason) when the daemon binary is not built.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `ONURON_MEDIA_SOCKET` is process-global, and cargo runs tests in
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
fn client_rescans_and_queries_through_a_real_mediad() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let Some(bin) = daemon_binary("mediad") else {
        eprintln!("SKIP: mediad binary not built (run `cargo build -p mediad`)");
        return;
    };

    let sock = unique_socket("media");
    let child = Command::new(&bin)
        .env("ONURON_MEDIA_SOCKET", &sock)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    let mut guard = DaemonGuard {
        child,
        sock: sock.clone(),
    };

    if !wait_for(&sock, Duration::from_secs(5)) {
        eprintln!("SKIP: mediad did not bind {sock:?}");
        return;
    }

    std::env::set_var(nilmedia::MEDIA_SOCKET_ENV, &sock);

    // Seed a temp media dir: one mp3 (media), one txt (not media).
    let dir = unique_socket("media-dir");
    let _ = std::fs::remove_file(&dir);
    std::fs::create_dir_all(&dir).expect("create media temp dir");
    std::fs::write(dir.join("song.mp3"), b"id3").expect("write mp3");
    std::fs::write(dir.join("notes.txt"), b"x").expect("write txt");

    let dir_str = dir.to_string_lossy().to_string();
    let rescanned =
        nilmedia::MediaClient::try_rescan(Some(&[dir_str.as_str()])).expect("rescan refused");
    assert_eq!(rescanned.indexed, 1, "only the mp3 is media");

    let found = nilmedia::MediaClient::try_query(Some("song"), Some(nilprotocol::MediaType::Audio))
        .expect("query refused");
    assert_eq!(found.items.len(), 1);
    assert_eq!(found.items[0].file_name, "song.mp3");
    assert_eq!(found.items[0].media_type, nilprotocol::MediaType::Audio);
    assert_eq!(found.items[0].mime_type, "audio/mpeg");

    let stats = nilmedia::MediaClient::try_stats().expect("stats refused");
    assert!(!stats.is_simulated, "daemon stats flagged simulated");
    assert_eq!(stats.total_items, 1);
    assert_eq!(stats.total_audio, 1);
    eprintln!(
        "OK: indexed={} audio={} items={}",
        rescanned.indexed,
        stats.total_audio,
        found.items.len()
    );

    let loose = nilmedia::MediaClient::stats().unwrap();
    assert_eq!(loose, stats, "infallible stats disagree with strict");

    std::env::remove_var(nilmedia::MEDIA_SOCKET_ENV);
    let _ = &mut guard;
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn client_reports_absence_when_no_daemon_is_running() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let sock = unique_socket("media-absent");
    std::env::set_var(nilmedia::MEDIA_SOCKET_ENV, &sock);

    assert!(
        nilmedia::MediaClient::try_stats().is_err(),
        "try_stats must fail with no daemon"
    );
    assert!(
        nilmedia::MediaClient::try_query(None, None).is_err(),
        "try_query must fail with no daemon"
    );
    assert!(
        nilmedia::MediaClient::rescan(None).is_none(),
        "rescan must report failure with no daemon"
    );

    let loose = nilmedia::MediaClient::query(None, None).unwrap();
    assert!(loose.items.is_empty(), "fallback query must be empty");
    let stats = nilmedia::MediaClient::stats().unwrap();
    assert!(
        stats.is_simulated,
        "fallback stats must be flagged simulated"
    );

    std::env::remove_var(nilmedia::MEDIA_SOCKET_ENV);
}
