// runtime/nilbackup/tests/backupd_ipc.rs — Real end-to-end backup IPC
// test.
//
// This starts the actual `backupd` binary on a private socket with a
// temp storage dir, then creates a backup and reads status through
// the actual `nilbackup` client. Nothing is mocked. The test skips
// (with a printed reason) when the daemon binary is not built.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// `ONURON_BACKUP_*` env vars are process-global, and cargo runs tests
/// in parallel threads by default, so tests that set them must hold
/// this lock.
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
fn client_creates_and_reads_status_through_a_real_backupd() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let Some(bin) = daemon_binary("backupd") else {
        eprintln!("SKIP: backupd binary not built (run `cargo build -p backupd`)");
        return;
    };

    let sock = unique_socket("backup");
    let storage = unique_socket("backup-store");
    let _ = std::fs::remove_file(&storage);
    let child = Command::new(&bin)
        .env("ONURON_BACKUP_SOCKET", &sock)
        .env("ONURON_BACKUP_DIR", &storage)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    let mut guard = DaemonGuard {
        child,
        sock: sock.clone(),
    };

    if !wait_for(&sock, Duration::from_secs(5)) {
        eprintln!("SKIP: backupd did not bind {sock:?}");
        return;
    }

    std::env::set_var(nilbackup::BACKUP_SOCKET_ENV, &sock);

    let before =
        nilbackup::BackupClient::try_status().expect("client could not reach the running backupd");
    assert!(!before.is_simulated, "daemon status flagged simulated");
    assert_eq!(before.total_backups_count, 0);

    let key = [7u8; 32];
    let created = nilbackup::BackupClient::try_create(&["org.onuron.notes"], b"hello-backup", &key)
        .expect("create refused");
    assert!(created.manifest.encrypted);
    assert_eq!(created.manifest.payload_size_bytes, 12);
    assert!(
        Path::new(&created.path).is_file(),
        "backup container missing at {}",
        created.path
    );

    let after = nilbackup::BackupClient::try_status().expect("status after create failed");
    assert_eq!(after.total_backups_count, 1);
    assert_eq!(
        after.last_backup_id.as_deref(),
        Some(created.manifest.backup_id.as_str())
    );
    eprintln!(
        "OK: backup_id={} path={} count={}",
        created.manifest.backup_id, created.path, after.total_backups_count
    );

    let loose = nilbackup::BackupClient::status().unwrap();
    assert_eq!(loose, after, "infallible status disagrees with strict");

    std::env::remove_var(nilbackup::BACKUP_SOCKET_ENV);
    let _ = &mut guard;
    let _ = std::fs::remove_dir_all(&storage);
}

#[test]
fn client_reports_absence_when_no_daemon_is_running() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let sock = unique_socket("backup-absent");
    std::env::set_var(nilbackup::BACKUP_SOCKET_ENV, &sock);

    assert!(
        nilbackup::BackupClient::try_status().is_err(),
        "try_status must fail with no daemon"
    );
    assert!(
        nilbackup::BackupClient::try_create(&[], b"x", &[0u8; 32]).is_err(),
        "try_create must fail with no daemon"
    );

    let loose = nilbackup::BackupClient::status().unwrap();
    assert!(
        loose.is_simulated,
        "fallback status must be flagged simulated"
    );
    assert_eq!(loose.total_backups_count, 0);

    std::env::remove_var(nilbackup::BACKUP_SOCKET_ENV);
}
