// services/nilkeyd/src/durable.rs — Crash-safe writes for key material.
//
// The wrapped-key record, the device secret and the unwrapped master key are
// the only copies of material that cannot be regenerated. A plain
// `fs::write(path, ...)` truncates the destination first, so a power cut in
// the middle leaves a short/garbage file and the key is gone. Every write in
// this crate that touches key material goes through `write_file_atomic`:
//
//   1. create a fresh temp file in the *same* directory (rename must not cross
//      filesystems) with O_CREAT|O_EXCL and the final mode,
//   2. write the whole payload, fsync the file,
//   3. rename it over the destination (atomic: a reader sees the old complete
//      file or the new complete file, never a mix),
//   4. fsync the directory so the rename itself survives power loss.
//
// On any failure the temp file is removed and the destination is untouched.
// A failed directory fsync still returns an error even though the new file is
// in place, because the caller must not be told "durable" when it is not.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Distinguishes temp files created by concurrent calls in the same process.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Open a brand-new file; fails with `AlreadyExists` rather than reusing one.
fn create_new(path: &Path, mode: u32) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
    }
    options.open(path)
}

/// A temp name that cannot collide: same directory, hidden, pid + counter +
/// nanoseconds, and O_EXCL on creation.
fn temp_path(path: &Path) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "record".to_string());
    let counter = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    parent.join(format!(
        ".{name}.tmp.{}.{counter}.{nanos}",
        std::process::id()
    ))
}

/// fsync a directory so a rename/create inside it is durable.
pub fn sync_dir(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let file = File::open(dir)
            .map_err(|e| format!("could not open {} to fsync: {e}", dir.display()))?;
        file.sync_all()
            .map_err(|e| format!("could not fsync {}: {e}", dir.display()))
    }
    #[cfg(not(unix))]
    {
        // Windows has no directory fsync through std; the file-level
        // sync_all above plus NTFS metadata journaling is the guarantee.
        let _ = dir;
        Ok(())
    }
}

/// Write `data` to `path` atomically and durably, with `mode` on Unix.
pub fn write_file_atomic(path: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => return Err(format!("{} has no parent directory", path.display())),
    };
    fs::create_dir_all(&parent)
        .map_err(|e| format!("could not create {}: {e}", parent.display()))?;

    // Retry only on the (never expected) name collision; everything else is a
    // real error. `create_new` is what makes "never overwrite another writer's
    // temp file" true.
    let mut attempt = 0;
    let (tmp, mut file) = loop {
        let candidate = temp_path(path);
        match create_new(&candidate, mode) {
            Ok(file) => break (candidate, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
            }
            Err(e) => {
                return Err(format!(
                    "could not create a temp file next to {}: {e}",
                    path.display()
                ))
            }
        }
    };

    let write_result = (|| -> io::Result<()> {
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(e) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not write {}: {e}", path.display()));
    }

    if let Err(e) = fs::rename(&tmp, path) {
        // Never leave the temp file behind on a failed replace.
        let _ = fs::remove_file(&tmp);
        return Err(format!("could not replace {}: {e}", path.display()));
    }
    sync_dir(&parent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nilkeyd-durable-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp."))
            .collect()
    }

    #[test]
    fn atomic_write_replaces_content_without_leftover_temp_files() {
        let dir = temp_dir("replace");
        let path = dir.join("record");
        write_file_atomic(&path, b"first", 0o600).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"first");
        write_file_atomic(&path, b"second", 0o600).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_creates_missing_parent_directories() {
        let dir = temp_dir("nested");
        let path = dir.join("a").join("b").join("record");
        write_file_atomic(&path, b"x", 0o600).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"x");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_replace_leaves_the_destination_and_no_temp_file() {
        let dir = temp_dir("failed-replace");
        // A destination that cannot be replaced by a plain file: rename(2)
        // returns EISDIR. This is deterministic even when the tests run as
        // root, unlike a read-only directory.
        let path = dir.join("record");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("keep"), b"still here").unwrap();

        let err = write_file_atomic(&path, b"new", 0o600).unwrap_err();
        assert!(err.contains("could not replace"), "{err}");
        assert!(path.is_dir(), "the destination must not be replaced");
        assert_eq!(fs::read(path.join("keep")).unwrap(), b"still here");
        assert!(
            leftovers(&dir).is_empty(),
            "temp file left behind: {:?}",
            leftovers(&dir)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_directory_fails_loudly_and_leaves_no_temp_file() {
        use std::os::unix::fs::PermissionsExt;
        // Root ignores directory permissions, so the check is meaningless
        // there; CI runs this crate unprivileged.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = temp_dir("read-only");
        let path = dir.join("record");
        write_file_atomic(&path, b"original", 0o600).unwrap();

        fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
        let result = write_file_atomic(&path, b"replacement", 0o600);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();

        assert!(result.is_err(), "a read-only directory must fail");
        assert_eq!(fs::read(&path).unwrap(), b"original");
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_applies_the_requested_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("mode");
        let record = dir.join("record");
        write_file_atomic(&record, b"{}", 0o600).unwrap();
        assert_eq!(
            fs::metadata(&record).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let secret = dir.join("secret");
        write_file_atomic(&secret, b"k", 0o400).unwrap();
        assert_eq!(
            fs::metadata(&secret).unwrap().permissions().mode() & 0o777,
            0o400
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_concurrent_reader_only_ever_sees_a_complete_record() {
        // Readers run while the writer replaces the file; each successful read
        // must parse as one of the two complete payloads.
        let dir = temp_dir("concurrent");
        let path = dir.join("record.json");
        let payload_a = br#"{"version":1,"body":"aaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#.to_vec();
        let payload_b = br#"{"version":1,"body":"bbbbbbbbbbbbbbbbbbbbbbbbbbbb"}"#.to_vec();
        write_file_atomic(&path, &payload_a, 0o600).unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let reader = {
            let path = path.clone();
            let done = Arc::clone(&done);
            let payload_a = payload_a.clone();
            let payload_b = payload_b.clone();
            std::thread::spawn(move || {
                let mut reads = 0usize;
                while !done.load(Ordering::Relaxed) {
                    let bytes = fs::read(&path).expect("the record must always exist");
                    assert!(
                        bytes == payload_a || bytes == payload_b,
                        "torn read: {:?}",
                        String::from_utf8_lossy(&bytes)
                    );
                    reads += 1;
                }
                reads
            })
        };

        for i in 0..200 {
            let payload = if i % 2 == 0 { &payload_b } else { &payload_a };
            write_file_atomic(&path, payload, 0o600).unwrap();
        }
        done.store(true, Ordering::Relaxed);
        let reads = reader.join().unwrap();
        assert!(reads > 0, "the reader never observed a record");
        let _ = fs::remove_dir_all(&dir);
    }
}
