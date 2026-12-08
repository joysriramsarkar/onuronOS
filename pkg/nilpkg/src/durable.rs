// pkg/nilpkg/src/durable.rs — Crash- and power-loss-safe filesystem helpers.
//
// A plain rename() orders the metadata operation, but the *data* may still be
// in the page cache when power is lost. These helpers fsync the file, then the
// containing directory, so the rename itself is durable. The temp file is
// created with O_CREAT|O_EXCL in the same directory, so a concurrent writer
// cannot adopt another process's partial file and a failed write never leaves
// one behind.

#[cfg(windows)]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Distinguishes temp files created by concurrent calls in the same process.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// fsync a directory so a rename/create inside it survives power loss.
/// Directory fsync is not supported on every platform; unsupported errors are
/// reported but not treated as fatal by callers that already fsynced the file.
pub fn sync_dir(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let file = File::open(dir)
            .map_err(|e| format!("Could not open {} to fsync: {e}", dir.display()))?;
        file.sync_all()
            .map_err(|e| format!("Could not fsync {}: {e}", dir.display()))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        // Windows has no directory fsync; opening a directory handle for
        // FlushFileBuffers requires a raw Win32 call. NTFS journaling plus the
        // file-level sync_all in write_file_atomic is the practical guarantee.
        let _ = dir;
        Ok(())
    }
}

/// A temp path next to `path`: same directory (rename stays on one
/// filesystem), hidden, unique per process and call.
fn temp_path(path: &Path) -> Result<PathBuf, String> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => return Err(format!("{} has no parent directory", path.display())),
    };
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("{} has no file name", path.display()))?
        .to_string_lossy()
        .into_owned();
    let counter = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(".{file_name}.tmp.{}.{counter}", std::process::id())))
}

/// Create the temp file exclusively; `mode` applies on Unix.
fn create_exclusive(path: &Path, mode: Option<u32>) -> std::io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        if let Some(mode) = mode {
            options.mode(mode);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
    }
    options.open(path)
}

/// Write `data` to `path` durably and atomically: fsync the temp file, rename,
/// then fsync the directory so the rename is not lost on power failure.
pub fn write_file_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    write_file_atomic_impl(path, data, None)
}

/// Like [`write_file_atomic`], but creates the file with `mode` (Unix). Used
/// for owner-only records such as PIN hashes and encrypted private keys.
pub fn write_file_atomic_mode(path: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    write_file_atomic_impl(path, data, Some(mode))
}

fn write_file_atomic_impl(path: &Path, data: &[u8], mode: Option<u32>) -> Result<(), String> {
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => return Err(format!("{} has no parent directory", path.display())),
    };
    fs::create_dir_all(&parent)
        .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;

    let mut attempt = 0;
    let (tmp, mut file) = loop {
        let candidate = temp_path(path)?;
        match create_exclusive(&candidate, mode) {
            Ok(file) => break (candidate, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
            }
            Err(e) => {
                return Err(format!(
                    "Could not create a temp file next to {}: {e}",
                    path.display()
                ))
            }
        }
    };

    let written = (|| -> std::io::Result<()> {
        file.write_all(data)?;
        file.sync_all()
    })();
    drop(file);
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Could not write {}: {e}", tmp.display()));
    }

    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("Could not replace {}: {e}", path.display()));
    }
    sync_dir(&parent)
}

/// fsync a single file, using the access mode each platform actually requires.
fn sync_file(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    let file = {
        // Windows FlushFileBuffers requires a handle with write access, so a
        // read-only File::open handle fails with ERROR_ACCESS_DENIED. Fall back
        // to skipping only for files we cannot open for writing, since those
        // are not files this process just wrote.
        match OpenOptions::new().write(true).open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => return Ok(()),
            Err(e) => return Err(format!("Could not open {} to fsync: {e}", path.display())),
        }
    };
    #[cfg(not(windows))]
    let file =
        File::open(path).map_err(|e| format!("Could not open {} to fsync: {e}", path.display()))?;

    file.sync_all()
        .map_err(|e| format!("Could not fsync {}: {e}", path.display()))
}

/// fsync a whole staged tree (files first, then directories) so a package is
/// fully on disk before the rename that makes it live.
pub fn sync_tree(root: &Path) -> Result<(), String> {
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        let entries =
            fs::read_dir(&dir).map_err(|e| format!("Could not read {}: {e}", dir.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|e| format!("Could not stat {}: {e}", path.display()))?;
            if file_type.is_dir() {
                dirs.push(path);
            } else if file_type.is_file() {
                sync_file(&path)?;
            }
        }
        sync_dir(&dir)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("nilpkg-durable-{}-{}", std::process::id(), name))
    }

    #[test]
    fn atomic_write_replaces_content_without_leftover_temp_files() {
        let dir = temp_dir("write");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("data.json");
        write_file_atomic(&path, b"first").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"first");
        write_file_atomic(&path, b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files left behind: {leftovers:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn atomic_write_creates_missing_parent_directories() {
        let dir = temp_dir("nested");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("a").join("b").join("file");
        write_file_atomic(&path, b"x").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"x");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sync_tree_succeeds_on_a_populated_tree() {
        let dir = temp_dir("tree");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("bin/app"), b"payload").unwrap();
        fs::write(dir.join("manifest.json"), b"{}").unwrap();
        sync_tree(&dir).unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp."))
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn mode_aware_write_creates_owner_only_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("mode");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("pin_hash");
        write_file_atomic_mode(&path, b"v2$argon2id$...", 0o600).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Replacing an existing file keeps the requested mode.
        write_file_atomic_mode(&path, b"v2$argon2id$...#2", 0o600).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_replace_keeps_the_old_file_and_leaves_no_temp() {
        let dir = temp_dir("failed");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("record");
        write_file_atomic(&path, b"old").unwrap();
        // A directory cannot be replaced by a file rename: deterministic even
        // when the tests run as root.
        let blocked = dir.join("blocked");
        fs::create_dir(&blocked).unwrap();
        let err = write_file_atomic(&blocked, b"new").unwrap_err();
        assert!(err.contains("Could not replace"), "{err}");
        assert!(blocked.is_dir());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert!(leftovers(&dir).is_empty(), "{:?}", leftovers(&dir));
        let _ = fs::remove_dir_all(&dir);
    }
}
