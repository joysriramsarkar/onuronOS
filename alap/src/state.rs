// alap/src/state.rs — Reactive state store and its on-disk persistence contract.
//
// The store owns `serde_json::Value` cells addressed by a positional `StateId`.
// Persistence is deliberately part of this module: a saved record is only
// meaningful against the same registration order, so the file format and the
// id space must be documented (and tested) together.
//
// Record format v1 (`onuron.alap.state`):
//
//   {
//     "format": "onuron.alap.state",
//     "version": 1,
//     "entries": [ { "id": 1, "value": ... }, ... ]   // ascending id
//   }
//
// `entries` is a sorted array, never a map, and serde_json's `Value::Object`
// is a BTreeMap, so the serialized bytes are identical for identical state.
// The file is written through a temp file + rename so a reader sees either the
// previous complete record or the new one, never a torn file.
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Format marker written into every persistence record.
pub const STATE_RECORD_FORMAT: &str = "onuron.alap.state";
/// The only record version this build understands.
pub const STATE_RECORD_VERSION: u32 = 1;
/// Owner-only file mode for records on Unix (rw-------).
pub const STATE_FILE_MODE: u32 = 0o600;

/// A unique identifier for a reactive state cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct StateId(pub u64);

/// Central store for reactive state variables within an Alap application.
#[derive(Default, Clone)]
pub struct StateStore {
    inner: Arc<Mutex<StateStoreInner>>,
}

#[derive(Default)]
struct StateStoreInner {
    next_id: u64,
    values: HashMap<StateId, serde_json::Value>,
    dirty: Vec<StateId>,
    invalidation_count: u64,
}

impl StateStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a new managed state variable with an initial value.
    ///
    /// Ids are assigned in creation order. Persistence stores raw ids, so an
    /// app that wants `restore` to succeed must create its states in the same
    /// order on every launch.
    pub fn create_state<T: serde::Serialize>(&self, initial: T) -> State<T> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.next_id += 1;
        let id = StateId(inner.next_id);
        let val = serde_json::to_value(initial).unwrap_or(serde_json::Value::Null);
        inner.values.insert(id, val);
        State {
            id,
            store: self.clone(),
            _marker: std::marker::PhantomData,
        }
    }

    /// Read raw state value.
    pub fn get_raw(&self, id: StateId) -> Option<serde_json::Value> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.values.get(&id).cloned()
    }

    /// Update raw state value and mark dirty.
    pub fn set_raw(&self, id: StateId, val: serde_json::Value) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = inner.values.get_mut(&id) {
            if *existing != val {
                *existing = val;
                inner.dirty.push(id);
                inner.invalidation_count += 1;
            }
        }
    }

    /// Take all dirty state changes.
    pub fn flush_dirty(&self) -> Vec<StateId> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut inner.dirty)
    }

    /// Check if any state is dirty.
    pub fn is_dirty(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        !inner.dirty.is_empty()
    }

    pub fn invalidation_count(&self) -> u64 {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.invalidation_count
    }

    /// Number of live state cells.
    pub fn len(&self) -> usize {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    // ── Persistence ──────────────────────────────────────────────────────────

    /// Deterministic in-memory record of every state cell, ascending by id.
    pub fn snapshot(&self) -> StateRecord {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries: Vec<StateEntry> = inner
            .values
            .iter()
            .map(|(id, value)| StateEntry {
                id: id.0,
                value: value.clone(),
            })
            .collect();
        entries.sort_by_key(|entry| entry.id);
        StateRecord {
            format: STATE_RECORD_FORMAT.to_string(),
            version: STATE_RECORD_VERSION,
            entries,
        }
    }

    /// Serialize the current state as the v1 record document (with a trailing
    /// newline). Identical state produces identical bytes.
    pub fn to_json(&self) -> Result<String, StateError> {
        let mut json = serde_json::to_string_pretty(&self.snapshot())
            .map_err(|e| StateError::Serialize(e.to_string()))?;
        json.push('\n');
        Ok(json)
    }

    /// Atomically write the current state to `path` with owner-only mode.
    ///
    /// A failed write leaves the previous record intact and no temp file
    /// behind. The parent directory is created if missing.
    pub fn save(&self, path: &Path) -> Result<(), StateError> {
        let json = self.to_json()?;
        write_file_atomic(path, json.as_bytes(), STATE_FILE_MODE)
    }

    /// Read and validate a record, then apply it to this store.
    ///
    /// All-or-nothing: a wrong format, unsupported version, duplicate id, or
    /// an id this store does not know is reported *before* any value changes.
    /// Cells that exist in the store but not in the record are left alone
    /// (they are new state added by a newer app build) and counted as
    /// `untouched`.
    pub fn restore(&self, path: &Path) -> Result<RestoreReport, StateError> {
        let bytes = fs::read(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => StateError::NotFound {
                path: path.to_path_buf(),
            },
            _ => StateError::Io {
                path: path.to_path_buf(),
                reason: e.to_string(),
            },
        })?;
        let text = std::str::from_utf8(&bytes).map_err(|e| StateError::Corrupt {
            path: path.to_path_buf(),
            reason: format!("record is not UTF-8: {e}"),
        })?;
        let record: StateRecord = serde_json::from_str(text).map_err(|e| StateError::Corrupt {
            path: path.to_path_buf(),
            reason: e.to_string(),
        })?;
        self.restore_record(&record)
    }

    /// Apply an already-parsed record; see [`StateStore::restore`].
    pub fn restore_record(&self, record: &StateRecord) -> Result<RestoreReport, StateError> {
        record.validate()?;

        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        let unknown: Vec<u64> = record
            .entries
            .iter()
            .filter(|entry| !inner.values.contains_key(&StateId(entry.id)))
            .map(|entry| entry.id)
            .collect();
        if !unknown.is_empty() {
            return Err(StateError::UnknownState { ids: unknown });
        }

        for entry in &record.entries {
            let id = StateId(entry.id);
            let existing = inner
                .values
                .get_mut(&id)
                .expect("every id was checked above");
            if *existing != entry.value {
                *existing = entry.value.clone();
                inner.dirty.push(id);
                inner.invalidation_count += 1;
            }
        }

        Ok(RestoreReport {
            restored: record.entries.len(),
            untouched: inner.values.len() - record.entries.len(),
        })
    }
}

/// One persisted state cell.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StateEntry {
    pub id: u64,
    pub value: serde_json::Value,
}

/// The on-disk state document. See the module comment for the format.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StateRecord {
    pub format: String,
    pub version: u32,
    pub entries: Vec<StateEntry>,
}

impl StateRecord {
    /// Check format, version and id uniqueness without touching a store.
    pub fn validate(&self) -> Result<(), StateError> {
        if self.format != STATE_RECORD_FORMAT {
            return Err(StateError::WrongFormat {
                found: self.format.clone(),
            });
        }
        if self.version != STATE_RECORD_VERSION {
            return Err(StateError::UnsupportedVersion {
                found: self.version,
                supported: STATE_RECORD_VERSION,
            });
        }
        let mut seen = std::collections::HashSet::with_capacity(self.entries.len());
        for entry in &self.entries {
            if !seen.insert(entry.id) {
                return Err(StateError::DuplicateState { id: entry.id });
            }
        }
        Ok(())
    }
}

/// Outcome of a successful restore.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestoreReport {
    /// Cells overwritten from the record.
    pub restored: usize,
    /// Cells that exist in the store but not in the record (left at their
    /// current value).
    pub untouched: usize,
}

/// Why a state record could not be written, read, or applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateError {
    /// No record at `path` (first launch). Not an error to treat as corruption.
    NotFound { path: PathBuf },
    /// A filesystem operation failed.
    Io { path: PathBuf, reason: String },
    /// The file exists but is not a valid v1 record.
    Corrupt { path: PathBuf, reason: String },
    /// Valid JSON, but not an Alap state document.
    WrongFormat { found: String },
    /// A record written by a newer (or unknown) version was refused, not reset.
    UnsupportedVersion { found: u32, supported: u32 },
    /// The record lists the same state id twice.
    DuplicateState { id: u64 },
    /// The record references cells this store does not have.
    UnknownState { ids: Vec<u64> },
    /// The in-memory value could not be serialized.
    Serialize(String),
}

impl std::fmt::Display for StateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound { path } => {
                write!(f, "no Alap state record at {}", path.display())
            }
            Self::Io { path, reason } => {
                write!(
                    f,
                    "state record I/O failed for {}: {reason}",
                    path.display()
                )
            }
            Self::Corrupt { path, reason } => {
                write!(f, "corrupt Alap state record {}: {reason}", path.display())
            }
            Self::WrongFormat { found } => {
                write!(f, "not an Alap state record (format '{found}')")
            }
            Self::UnsupportedVersion { found, supported } => write!(
                f,
                "unsupported Alap state record version {found} (this build supports {supported})"
            ),
            Self::DuplicateState { id } => {
                write!(f, "duplicate state id {id} in the record")
            }
            Self::UnknownState { ids } => write!(
                f,
                "record references state ids this app does not have: {ids:?}"
            ),
            Self::Serialize(reason) => {
                write!(f, "could not serialize app state: {reason}")
            }
        }
    }
}

impl std::error::Error for StateError {}

// ── Atomic write ─────────────────────────────────────────────────────────────

/// Distinguishes temp files created by concurrent calls in one process.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn write_file_atomic(path: &Path, data: &[u8], mode: u32) -> Result<(), StateError> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => {
            return Err(StateError::Io {
                path: path.to_path_buf(),
                reason: "path has no parent directory".to_string(),
            })
        }
    };
    fs::create_dir_all(&parent).map_err(|e| StateError::Io {
        path: parent.clone(),
        reason: e.to_string(),
    })?;

    let file_name = path
        .file_name()
        .ok_or_else(|| StateError::Io {
            path: path.to_path_buf(),
            reason: "path has no file name".to_string(),
        })?
        .to_string_lossy()
        .into_owned();

    let (tmp, mut file) = {
        let mut attempt = 0u32;
        loop {
            let counter = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate =
                parent.join(format!(".{file_name}.tmp.{}.{counter}", std::process::id()));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(mode);
            }
            #[cfg(not(unix))]
            let _ = mode;
            match options.open(&candidate) {
                Ok(file) => break (candidate, file),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => {
                    attempt += 1;
                }
                Err(e) => {
                    return Err(StateError::Io {
                        path: candidate,
                        reason: e.to_string(),
                    })
                }
            }
        }
    };

    let written = file.write_all(data).and_then(|()| file.sync_all());
    drop(file);
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(StateError::Io {
            path: tmp,
            reason: e.to_string(),
        });
    }

    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(StateError::Io {
            path: path.to_path_buf(),
            reason: format!("could not replace the record: {e}"),
        });
    }

    sync_dir(&parent)
}

fn sync_dir(dir: &Path) -> Result<(), StateError> {
    #[cfg(unix)]
    {
        let file = fs::File::open(dir).map_err(|e| StateError::Io {
            path: dir.to_path_buf(),
            reason: e.to_string(),
        })?;
        file.sync_all().map_err(|e| StateError::Io {
            path: dir.to_path_buf(),
            reason: e.to_string(),
        })
    }
    #[cfg(not(unix))]
    {
        // Windows has no directory fsync reachable without Win32 calls; NTFS
        // journaling plus the file-level sync_all is the practical guarantee.
        let _ = dir;
        Ok(())
    }
}

/// A strongly typed reference to a reactive state variable.
pub struct State<T> {
    pub id: StateId,
    store: StateStore,
    _marker: std::marker::PhantomData<T>,
}

impl<T: serde::Serialize + serde::de::DeserializeOwned + Clone> State<T> {
    pub fn get(&self) -> Option<T> {
        let raw = self.store.get_raw(self.id)?;
        serde_json::from_value(raw).ok()
    }

    pub fn set(&self, value: T) {
        if let Ok(raw) = serde_json::to_value(value) {
            self.store.set_raw(self.id, raw);
        }
    }

    pub fn update<F: FnOnce(&mut T)>(&self, f: F) {
        if let Some(mut current) = self.get() {
            f(&mut current);
            self.set(current);
        }
    }
}

impl<T> Clone for State<T> {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            store: self.store.clone(),
            _marker: std::marker::PhantomData,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("alap-state-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn save_and_restore_round_trip_marks_cells_dirty() {
        let dir = temp_dir("round-trip");
        let path = dir.join("state.json");

        let store = StateStore::new();
        let count = store.create_state(0i32);
        let name = store.create_state(String::from("Onuron"));
        assert_eq!(name.get(), Some(String::from("Onuron")));
        count.set(41);
        let _ = store.flush_dirty();

        store.save(&path).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.ends_with('\n'));

        let restored = StateStore::new();
        let count2 = restored.create_state(0i32);
        let name2 = restored.create_state(String::new());
        assert_eq!(count2.get(), Some(0));

        let report = restored.restore(&path).unwrap();
        assert_eq!(
            report,
            RestoreReport {
                restored: 2,
                untouched: 0
            }
        );
        assert_eq!(count2.get(), Some(41));
        assert_eq!(name2.get(), Some(String::from("Onuron")));
        assert_eq!(restored.flush_dirty(), vec![count2.id, name2.id]);
        assert_eq!(restored.invalidation_count(), 2);

        // A no-op restore does not fabricate invalidation.
        let report = restored.restore(&path).unwrap();
        assert_eq!(
            report,
            RestoreReport {
                restored: 2,
                untouched: 0
            }
        );
        assert!(restored.flush_dirty().is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_is_deterministic_and_ids_are_sorted() {
        let dir = temp_dir("deterministic");
        let store = StateStore::new();
        store.create_state(7i32);
        store.create_state(vec![1, 2, 3]);
        store.create_state(serde_json::json!({"b": 2, "a": 1}));

        let first = store.to_json().unwrap();
        let second = store.to_json().unwrap();
        assert_eq!(first, second);

        let record: StateRecord = serde_json::from_str(&first).unwrap();
        assert_eq!(record.format, STATE_RECORD_FORMAT);
        assert_eq!(record.version, STATE_RECORD_VERSION);
        let ids: Vec<u64> = record.entries.iter().map(|e| e.id).collect();
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        assert_eq!(ids, sorted);

        store.save(&dir.join("a.json")).unwrap();
        store.save(&dir.join("b.json")).unwrap();
        assert_eq!(
            fs::read(dir.join("a.json")).unwrap(),
            fs::read(dir.join("b.json")).unwrap()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn newer_version_is_refused_without_resetting_state() {
        let dir = temp_dir("version");
        let path = dir.join("state.json");
        fs::write(
            &path,
            r#"{"format":"onuron.alap.state","version":2,"entries":[{"id":1,"value":99}]}"#,
        )
        .unwrap();

        let store = StateStore::new();
        let count = store.create_state(5i32);
        let err = store.restore(&path).unwrap_err();
        assert_eq!(
            err,
            StateError::UnsupportedVersion {
                found: 2,
                supported: 1
            }
        );
        assert!(err.to_string().contains("version 2"));
        assert_eq!(count.get(), Some(5), "state is untouched, not reset");

        let err = StateRecord {
            format: STATE_RECORD_FORMAT.to_string(),
            version: 0,
            entries: Vec::new(),
        }
        .validate()
        .unwrap_err();
        assert!(matches!(
            err,
            StateError::UnsupportedVersion { found: 0, .. }
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_format_is_refused() {
        let dir = temp_dir("format");
        let path = dir.join("state.json");
        fs::write(
            &path,
            r#"{"format":"org.example.other","version":1,"entries":[]}"#,
        )
        .unwrap();

        let store = StateStore::new();
        let err = store.restore(&path).unwrap_err();
        assert_eq!(
            err,
            StateError::WrongFormat {
                found: "org.example.other".to_string()
            }
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_record_is_reported_and_never_zeroed() {
        let dir = temp_dir("corrupt");
        let path = dir.join("state.json");
        fs::write(&path, br#"{"format":"onuron.alap.state","version":1,"ent"#).unwrap();

        let store = StateStore::new();
        let count = store.create_state(3i32);
        let err = store.restore(&path).unwrap_err();
        match err {
            StateError::Corrupt { path: reported, .. } => assert_eq!(reported, path),
            other => panic!("expected Corrupt, got {other:?}"),
        }
        assert_eq!(count.get(), Some(3), "corrupt file must not reset state");
        assert!(!fs::read(&path).unwrap().is_empty());

        // Not UTF-8 is also corruption, not a reset.
        fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(matches!(
            store.restore(&path).unwrap_err(),
            StateError::Corrupt { .. }
        ));

        // A missing file is its own, explicit outcome (first launch).
        assert_eq!(
            store.restore(&dir.join("absent.json")).unwrap_err(),
            StateError::NotFound {
                path: dir.join("absent.json")
            }
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_state_ids_reject_the_whole_record() {
        let dir = temp_dir("unknown");
        let path = dir.join("state.json");
        fs::write(
            &path,
            r#"{"format":"onuron.alap.state","version":1,"entries":[
                {"id":1,"value":42},
                {"id":99,"value":"from a newer build"}
            ]}"#,
        )
        .unwrap();

        let store = StateStore::new();
        let count = store.create_state(0i32);
        let err = store.restore(&path).unwrap_err();
        assert_eq!(err, StateError::UnknownState { ids: vec![99] });
        assert_eq!(count.get(), Some(0), "no partial apply");
        assert!(store.flush_dirty().is_empty());

        let duplicate = StateRecord {
            format: STATE_RECORD_FORMAT.to_string(),
            version: 1,
            entries: vec![
                StateEntry {
                    id: 1,
                    value: serde_json::json!(1),
                },
                StateEntry {
                    id: 1,
                    value: serde_json::json!(2),
                },
            ],
        };
        assert_eq!(
            store.restore_record(&duplicate).unwrap_err(),
            StateError::DuplicateState { id: 1 }
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_leaves_newer_cells_alone() {
        let dir = temp_dir("newer");
        let path = dir.join("state.json");
        let old = StateStore::new();
        old.create_state(1i32);
        old.save(&path).unwrap();

        let new = StateStore::new();
        let count = new.create_state(0i32);
        let added = new.create_state(String::from("new"));
        let report = new.restore(&path).unwrap();
        assert_eq!(
            report,
            RestoreReport {
                restored: 1,
                untouched: 1
            }
        );
        assert_eq!(count.get(), Some(1));
        assert_eq!(added.get(), Some(String::from("new")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn record_is_owner_only_and_stays_owner_only_on_rewrite() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("perms");
        let path = dir.join("state.json");

        let store = StateStore::new();
        store.create_state(true);
        store.save(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, STATE_FILE_MODE);
        assert_eq!(mode & STATE_FILE_MODE, STATE_FILE_MODE);

        // Replacing the file must not fall back to the process umask.
        store.create_state(2i32);
        store.save(&path).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            STATE_FILE_MODE
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reader_never_observes_a_torn_record() {
        let dir = temp_dir("atomic");
        let path = dir.join("state.json");

        let small = StateStore::new();
        small.create_state(0i32);
        small.create_state(String::from("aaaa"));
        small.save(&path).unwrap();

        let large = StateStore::new();
        large.create_state(123_456i32);
        large.create_state(String::from("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"));
        // Pad the record so a torn write would be visible to a reader.
        for i in 0..64 {
            large.create_state(serde_json::json!({ "pad": i, "text": "x".repeat(64) }));
        }

        let done = Arc::new(AtomicBool::new(false));
        let reader_path = path.clone();
        let reader_done = Arc::clone(&done);
        let reader = std::thread::spawn(move || {
            let mut reads = 0usize;
            loop {
                match fs::read(&reader_path) {
                    Ok(bytes) => {
                        reads += 1;
                        let record: StateRecord = serde_json::from_slice(&bytes)
                            .unwrap_or_else(|e| panic!("torn record observed: {e}"));
                        record.validate().expect("record validated");
                        assert!(record.entries.len() >= 2);
                        let first = &record.entries[0].value;
                        assert!(
                            first == &serde_json::json!(0) || first == &serde_json::json!(123_456),
                            "reader saw a value from neither complete record: {first}"
                        );
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        panic!("record disappeared during rewrite: {e}")
                    }
                    Err(e) => panic!("unexpected read error: {e}"),
                }
                if reader_done.load(Ordering::SeqCst) {
                    break;
                }
            }
            reads
        });

        for i in 0..200 {
            if i % 2 == 0 {
                large.save(&path).unwrap();
            } else {
                small.save(&path).unwrap();
            }
        }
        done.store(true, Ordering::SeqCst);
        let reads = reader.join().unwrap();
        assert!(reads > 0, "the reader never sampled the record");

        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp."))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp files left behind: {leftovers:?}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
