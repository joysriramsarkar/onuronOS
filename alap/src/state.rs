// alap/src/state.rs — Reactive state store and its on-disk persistence contract.
//
// The store owns `serde_json::Value` cells. A cell's *persisted* identity is a
// caller-supplied key string (`user.profile.name`, `settings.theme`), never a
// numeric position: an app that registers a new state must not shift the
// restored value of every later cell (ADR-0037).
//
// Record format v2 (`onuron.alap.state`):
//
//   {
//     "format": "onuron.alap.state",
//     "version": 2,
//     "schema": <u32>,                                  // caller-set app schema
//     "entries": [ { "key": "...", "value": ... }, ... ] // ascending key
//   }
//
// `entries` is a sorted array, never a map, and serde_json's `Value::Object`
// is a BTreeMap, so the serialized bytes are identical for identical state.
// The file is written through a temp file + fsync + rename so a reader sees
// either the previous complete record or the new one, never a torn file.
//
// Version 1 records (`{ "entries": [ { "id": 1, "value": ... } ] }`) are still
// read: id `n` maps to the key `__positional.<n>` and the report says so.
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Format marker written into every persistence record.
pub const STATE_RECORD_FORMAT: &str = "onuron.alap.state";
/// The record version this build writes.
pub const STATE_RECORD_VERSION: u32 = 2;
/// The legacy record version this build still reads (numeric ids).
pub const STATE_RECORD_VERSION_V1: u32 = 1;
/// Owner-only file mode for records on Unix (rw-------).
pub const STATE_FILE_MODE: u32 = 0o600;
/// Maximum length of a state key, in bytes.
pub const STATE_KEY_MAX_LEN: usize = 128;
/// Key prefix reserved for positional (order-dependent) cells.
pub const POSITIONAL_KEY_PREFIX: &str = "__positional.";

/// An in-memory handle for a reactive state cell.
///
/// A `StateId` is assigned in creation order and is **not** persisted: the
/// record stores the cell's key. Use `StateId` for dirty tracking and for
/// looking a cell up in this process, never as durable identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct StateId(pub u64);

/// Central store for reactive state variables within an Alap application.
#[derive(Default, Clone)]
pub struct StateStore {
    inner: Arc<Mutex<StateStoreInner>>,
}

/// Validate a caller-supplied state key.
///
/// A key is permanent app data: it must be unchanged across app versions.
/// Rules: non-empty, at most [`STATE_KEY_MAX_LEN`] bytes, ASCII only, and one
/// or more `.`-separated segments where each segment is non-empty and consists
/// of ASCII letters, digits, `_` or `-`. The [`POSITIONAL_KEY_PREFIX`] prefix
/// is reserved for [`StateStore::create_state`].
pub fn validate_state_key(key: &str) -> Result<(), StateError> {
    validate_key_shape(key, false)
}

/// Record-side key check: a `__positional.<n>` key is legitimate on disk (it is
/// what [`StateStore::create_state`] writes), it is only reserved for callers.
fn validate_record_key(key: &str) -> Result<(), StateError> {
    validate_key_shape(key, true)
}

fn validate_key_shape(key: &str, allow_positional: bool) -> Result<(), StateError> {
    if key.is_empty() {
        return Err(StateError::InvalidKey {
            key: key.to_string(),
            reason: "key is empty",
        });
    }
    if key.len() > STATE_KEY_MAX_LEN {
        return Err(StateError::InvalidKey {
            key: key.to_string(),
            reason: "key is longer than 128 bytes",
        });
    }
    if !key.is_ascii() {
        return Err(StateError::InvalidKey {
            key: key.to_string(),
            reason: "key must be ASCII",
        });
    }
    if !allow_positional && key.starts_with(POSITIONAL_KEY_PREFIX) {
        return Err(StateError::ReservedKey {
            key: key.to_string(),
        });
    }
    for segment in key.split('.') {
        if segment.is_empty() {
            return Err(StateError::InvalidKey {
                key: key.to_string(),
                reason: "empty segment (leading, trailing or doubled '.')",
            });
        }
        if !segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(StateError::InvalidKey {
                key: key.to_string(),
                reason: "segments may only contain ASCII letters, digits, '_' and '-'",
            });
        }
    }
    Ok(())
}

/// A schema migration hook: transform the store's values from `from` to `to`.
///
/// A hook runs after the record's known entries have been applied and may read
/// or write cells with [`StateStore::get_key`]/[`StateStore::set_key`] (or the
/// typed API). It must be deterministic and must not touch the filesystem.
/// There is no automatic migration framework: an app registers the exact steps
/// it supports with [`StateStore::with_migration`].
pub type StateMigration = fn(u32, u32, &StateStore) -> Result<(), StateError>;

#[derive(Clone)]
struct Migration {
    from: u32,
    to: u32,
    run: StateMigration,
}

#[derive(Default, Clone)]
struct StateStoreInner {
    next_id: u64,
    next_positional: u64,
    values: HashMap<StateId, serde_json::Value>,
    keys: HashMap<StateId, String>,
    by_key: HashMap<String, StateId>,
    dirty: Vec<StateId>,
    invalidation_count: u64,
    /// Per-app schema version; persisted as `schema`.
    schema: u32,
    migrations: Vec<Migration>,
}

impl StateStoreInner {
    fn insert(&mut self, key: String, value: serde_json::Value) -> StateId {
        self.next_id += 1;
        let id = StateId(self.next_id);
        self.values.insert(id, value);
        self.by_key.insert(key.clone(), id);
        self.keys.insert(id, key);
        id
    }
}

impl StateStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Per-app schema version carried in every saved record.
    pub fn schema(&self) -> u32 {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.schema
    }

    /// Set the schema version this app writes (see [`StateStore::with_schema`]).
    pub fn set_schema(&self, schema: u32) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.schema = schema;
    }

    /// Builder form of [`StateStore::set_schema`].
    pub fn with_schema(self, schema: u32) -> Self {
        self.set_schema(schema);
        self
    }

    /// Register a migration step from schema `from` to schema `to`.
    ///
    /// `restore` builds a chain of registered steps; a missing step is a
    /// `SchemaMismatch` error, never a wipe.
    pub fn with_migration(self, from: u32, to: u32, run: StateMigration) -> Self {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.migrations.push(Migration { from, to, run });
        drop(inner);
        self
    }

    /// Create a managed state cell under a permanent, caller-supplied key.
    ///
    /// The key is the persisted identity (see [`validate_state_key`]) and must
    /// never change across app versions. A key that is already registered is a
    /// [`StateError::DuplicateKey`], never an overwrite. A value serde_json
    /// cannot represent (for example `f64::NAN`) is
    /// [`StateError::Serialize`] and leaves the store unchanged.
    pub fn create_named_state<T: serde::Serialize>(
        &self,
        key: impl Into<String>,
        initial: T,
    ) -> Result<State<T>, StateError> {
        let key = key.into();
        validate_state_key(&key)?;
        // Serialize before touching the store so a failure cannot consume a
        // cell or a positional slot.
        let value = to_state_value(&initial)?;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.by_key.contains_key(&key) {
            return Err(StateError::DuplicateKey { key });
        }
        let id = inner.insert(key.clone(), value);
        drop(inner);
        Ok(State {
            id,
            key,
            store: self.clone(),
            _marker: std::marker::PhantomData,
        })
    }

    /// Create a positional state cell (`__positional.1`, `__positional.2`, …).
    ///
    /// **Order-dependent and not for persisted data.** The key is derived from
    /// the number of positional cells created so far, so a build that adds a
    /// positional state before an existing one shifts every later value. Old
    /// v1 records still restore because version 1 ids map onto exactly these
    /// keys, but new persisted state must use
    /// [`StateStore::create_named_state`].
    pub fn create_state<T: serde::Serialize>(&self, initial: T) -> Result<State<T>, StateError> {
        let value = to_state_value(&initial)?;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let position = inner.next_positional + 1;
        let key = format!("{POSITIONAL_KEY_PREFIX}{position}");
        if inner.by_key.contains_key(&key) {
            return Err(StateError::DuplicateKey { key });
        }
        let id = inner.insert(key.clone(), value);
        inner.next_positional = position;
        drop(inner);
        Ok(State {
            id,
            key,
            store: self.clone(),
            _marker: std::marker::PhantomData,
        })
    }

    /// Read raw state value by in-memory id.
    pub fn get_raw(&self, id: StateId) -> Option<serde_json::Value> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.values.get(&id).cloned()
    }

    /// Read raw state value by persisted key.
    pub fn get_key(&self, key: &str) -> Option<serde_json::Value> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let id = *inner.by_key.get(key)?;
        inner.values.get(&id).cloned()
    }

    /// Key of an in-memory cell.
    pub fn key_of(&self, id: StateId) -> Option<String> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.keys.get(&id).cloned()
    }

    /// Whether a key is registered in this store.
    pub fn contains_key(&self, key: &str) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.by_key.contains_key(key)
    }

    /// Update a raw value by key, creating the cell when it is new.
    ///
    /// Intended for schema migration hooks; the value is already JSON, so only
    /// the key can be invalid. Returns the key's identifier.
    pub fn set_key(&self, key: &str, value: serde_json::Value) -> Result<StateId, StateError> {
        validate_state_key(key)?;
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match inner.by_key.get(key).copied() {
            Some(id) => {
                if let Some(existing) = inner.values.get_mut(&id) {
                    if *existing != value {
                        *existing = value;
                        inner.dirty.push(id);
                        inner.invalidation_count += 1;
                    }
                }
                Ok(id)
            }
            None => Ok(inner.insert(key.to_string(), value)),
        }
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

    /// Deterministic in-memory record of every state cell, ascending by key.
    pub fn snapshot(&self) -> StateRecord {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries: Vec<StateEntry> = inner
            .values
            .iter()
            .filter_map(|(id, value)| {
                inner.keys.get(id).map(|key| StateEntry {
                    key: key.clone(),
                    value: value.clone(),
                })
            })
            .collect();
        entries.sort_by(|a, b| a.key.cmp(&b.key));
        StateRecord {
            format: STATE_RECORD_FORMAT.to_string(),
            version: STATE_RECORD_VERSION,
            schema: inner.schema,
            entries,
        }
    }

    /// Serialize the current state as the v2 record document (with a trailing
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
    /// Validation errors (corrupt JSON, wrong format, unknown version,
    /// duplicate or invalid keys, an unmigratable schema) are reported before
    /// any value changes. Entries whose key this store does not have are
    /// applied nowhere and listed in [`RestoreReport::unknown_keys`]; cells
    /// that exist in the store but not in the record are left alone and counted
    /// as `untouched`. Version 1 files are read as schema 0 and their numeric
    /// ids map to `__positional.<id>` keys.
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
        match parse_record(text, path)? {
            ParsedRecord::V1(entries) => {
                let mapped = entries
                    .into_iter()
                    .map(|(id, value)| (format!("{POSITIONAL_KEY_PREFIX}{id}"), value))
                    .collect();
                self.apply_entries(mapped, 0, Some(STATE_RECORD_VERSION_V1))
            }
            ParsedRecord::V2(record) => {
                let schema = record.schema;
                let entries = record
                    .entries
                    .into_iter()
                    .map(|entry| (entry.key, entry.value))
                    .collect();
                self.apply_entries(entries, schema, None)
            }
        }
    }

    /// Apply an already-parsed v2 record; see [`StateStore::restore`].
    pub fn restore_record(&self, record: &StateRecord) -> Result<RestoreReport, StateError> {
        record.validate()?;
        let entries = record
            .entries
            .iter()
            .map(|entry| (entry.key.clone(), entry.value.clone()))
            .collect();
        self.apply_entries(entries, record.schema, None)
    }

    fn apply_entries(
        &self,
        entries: Vec<(String, serde_json::Value)>,
        record_schema: u32,
        migrated_from: Option<u32>,
    ) -> Result<RestoreReport, StateError> {
        // Resolve the migration chain before changing anything: a schema we
        // cannot reach is an error, not a wipe.
        let (target_schema, chain) = {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let chain = if record_schema == inner.schema {
                Vec::new()
            } else {
                find_migration_chain(record_schema, inner.schema, &inner.migrations)?
            };
            (inner.schema, chain)
        };

        let (before, restored, untouched, unknown_keys) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // Rollback image for a failing migration hook.
            let before = inner.clone();

            let mut unknown_keys = Vec::new();
            let mut restored = 0usize;
            for (key, value) in entries {
                let Some(id) = inner.by_key.get(&key).copied() else {
                    unknown_keys.push(key);
                    continue;
                };
                restored += 1;
                if let Some(existing) = inner.values.get_mut(&id) {
                    if *existing != value {
                        *existing = value;
                        inner.dirty.push(id);
                        inner.invalidation_count += 1;
                    }
                }
            }
            unknown_keys.sort();
            let untouched = inner.values.len().saturating_sub(restored);
            (before, restored, untouched, unknown_keys)
        };

        for migration in &chain {
            if let Err(error) = (migration.run)(migration.from, migration.to, self) {
                let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                *inner = before;
                return Err(StateError::MigrationFailed {
                    from: migration.from,
                    to: migration.to,
                    reason: error.to_string(),
                });
            }
        }

        {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.schema = target_schema;
        }

        Ok(RestoreReport {
            restored,
            untouched,
            unknown_keys,
            migrated_from,
            schema: target_schema,
        })
    }
}

/// One persisted state cell.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StateEntry {
    pub key: String,
    pub value: serde_json::Value,
}

/// The v2 on-disk state document. See the module comment for the format.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StateRecord {
    pub format: String,
    pub version: u32,
    pub schema: u32,
    pub entries: Vec<StateEntry>,
}

impl StateRecord {
    /// Check format, version, key validity and key uniqueness without touching
    /// a store.
    pub fn validate(&self) -> Result<(), StateError> {
        if self.format != STATE_RECORD_FORMAT {
            return Err(StateError::WrongFormat {
                found: self.format.clone(),
            });
        }
        if self.version != STATE_RECORD_VERSION {
            return Err(StateError::UnsupportedVersion {
                found: self.version,
            });
        }
        let mut seen = HashSet::with_capacity(self.entries.len());
        for entry in &self.entries {
            validate_record_key(&entry.key)?;
            if !seen.insert(entry.key.as_str()) {
                return Err(StateError::DuplicateKey {
                    key: entry.key.clone(),
                });
            }
        }
        Ok(())
    }
}

enum ParsedRecord {
    /// Legacy entries: numeric id + value, in file order.
    V1(Vec<(u64, serde_json::Value)>),
    V2(StateRecord),
}

fn parse_record(text: &str, path: &Path) -> Result<ParsedRecord, StateError> {
    let corrupt = |reason: String| StateError::Corrupt {
        path: path.to_path_buf(),
        reason,
    };
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| corrupt(e.to_string()))?;
    if !value.is_object() {
        return Err(corrupt("record is not a JSON object".to_string()));
    }
    let format = value
        .get("format")
        .and_then(|v| v.as_str())
        .ok_or_else(|| corrupt("record has no string 'format' field".to_string()))?;
    if format != STATE_RECORD_FORMAT {
        return Err(StateError::WrongFormat {
            found: format.to_string(),
        });
    }
    let version = value
        .get("version")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| corrupt("record has no integer 'version' field".to_string()))?;
    let version = u32::try_from(version).unwrap_or(u32::MAX);
    match version {
        STATE_RECORD_VERSION_V1 => {
            #[derive(serde::Deserialize)]
            struct V1Record {
                entries: Vec<V1Entry>,
            }
            #[derive(serde::Deserialize)]
            struct V1Entry {
                id: u64,
                value: serde_json::Value,
            }
            let record: V1Record = serde_json::from_value(value)
                .map_err(|e| corrupt(format!("invalid version 1 record: {e}")))?;
            let mut seen = HashSet::with_capacity(record.entries.len());
            let mut entries = Vec::with_capacity(record.entries.len());
            for entry in record.entries {
                if !seen.insert(entry.id) {
                    return Err(StateError::DuplicateState { id: entry.id });
                }
                entries.push((entry.id, entry.value));
            }
            Ok(ParsedRecord::V1(entries))
        }
        STATE_RECORD_VERSION => {
            let record: StateRecord = serde_json::from_value(value)
                .map_err(|e| corrupt(format!("invalid version 2 record: {e}")))?;
            record.validate()?;
            Ok(ParsedRecord::V2(record))
        }
        other => Err(StateError::UnsupportedVersion { found: other }),
    }
}

/// Follow registered migration steps from `from` to `to`.
fn find_migration_chain(
    from: u32,
    to: u32,
    migrations: &[Migration],
) -> Result<Vec<Migration>, StateError> {
    if from == to {
        return Ok(Vec::new());
    }
    let mut chain = Vec::new();
    let mut current = from;
    for _ in 0..=migrations.len() {
        if current == to {
            return Ok(chain);
        }
        match migrations.iter().find(|m| m.from == current) {
            Some(step) if step.to != current => {
                current = step.to;
                chain.push(step.clone());
            }
            _ => break,
        }
    }
    if current == to {
        Ok(chain)
    } else {
        Err(StateError::SchemaMismatch {
            found: from,
            expected: to,
        })
    }
}

/// Outcome of a successful restore.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RestoreReport {
    /// Cells overwritten from the record.
    pub restored: usize,
    /// Cells that exist in the store but not in the record (left at their
    /// current value).
    pub untouched: usize,
    /// Keys present in the record that this store does not register. They are
    /// reported, never silently dropped and never fabricated into a cell.
    pub unknown_keys: Vec<String>,
    /// `Some(1)` when a legacy positional record was read; the numeric ids were
    /// mapped to `__positional.<id>` keys.
    pub migrated_from: Option<u32>,
    /// Schema version the store now reports (the app's target schema).
    pub schema: u32,
}

/// Why a state record could not be written, read, or applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateError {
    /// No record at `path` (first launch). Not an error to treat as corruption.
    NotFound { path: PathBuf },
    /// A filesystem operation failed.
    Io { path: PathBuf, reason: String },
    /// The file exists but is not a valid state record.
    Corrupt { path: PathBuf, reason: String },
    /// Valid JSON, but not an Alap state document.
    WrongFormat { found: String },
    /// A record from an unsupported version was refused, not reset.
    UnsupportedVersion { found: u32 },
    /// The record lists the same state key twice.
    DuplicateKey { key: String },
    /// A legacy record lists the same numeric id twice.
    DuplicateState { id: u64 },
    /// A key does not follow the documented naming rule.
    InvalidKey { key: String, reason: &'static str },
    /// A caller tried to claim the reserved positional key space.
    ReservedKey { key: String },
    /// The in-memory value could not be serialized as JSON.
    Serialize(String),
    /// The stored value could not be read back as the requested type.
    Deserialize(String),
    /// The record's schema cannot be migrated to the store's schema.
    SchemaMismatch { found: u32, expected: u32 },
    /// A registered migration step failed; the store was rolled back.
    MigrationFailed { from: u32, to: u32, reason: String },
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
            Self::UnsupportedVersion { found } => write!(
                f,
                "unsupported Alap state record version {found} (this build supports 1 and 2)"
            ),
            Self::DuplicateKey { key } => {
                write!(f, "duplicate state key '{key}'")
            }
            Self::DuplicateState { id } => {
                write!(f, "duplicate state id {id} in the record")
            }
            Self::InvalidKey { key, reason } => {
                write!(f, "invalid state key '{key}': {reason}")
            }
            Self::ReservedKey { key } => write!(
                f,
                "state key '{key}' uses the reserved positional prefix '{POSITIONAL_KEY_PREFIX}'"
            ),
            Self::Serialize(reason) => {
                write!(f, "could not serialize app state: {reason}")
            }
            Self::Deserialize(reason) => {
                write!(f, "could not read app state: {reason}")
            }
            Self::SchemaMismatch { found, expected } => write!(
                f,
                "state record schema {found} cannot be migrated to schema {expected}"
            ),
            Self::MigrationFailed { from, to, reason } => {
                write!(f, "state migration {from} -> {to} failed: {reason}")
            }
        }
    }
}

impl std::error::Error for StateError {}

// ── Serialization ───────────────────────────────────────────────────────────

/// Serialize a state value, rejecting anything JSON cannot represent.
///
/// `serde_json::to_value` maps a non-finite `f32`/`f64` to `Value::Null`
/// instead of failing (it does not go through the fallible number path), so a
/// `NaN` would be silently persisted as `null`. The value is therefore first
/// serialized through a sink that rejects non-finite floats, then converted.
fn to_state_value<T: serde::Serialize + ?Sized>(
    input: &T,
) -> Result<serde_json::Value, StateError> {
    input
        .serialize(FiniteFloatGuard)
        .map_err(|e| StateError::Serialize(e.to_string()))?;
    serde_json::to_value(input).map_err(|e| StateError::Serialize(e.to_string()))
}

struct FiniteFloatGuard;

#[derive(Debug)]
struct NonFiniteFloatError(String);

impl std::fmt::Display for NonFiniteFloatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NonFiniteFloatError {}

impl serde::ser::Error for NonFiniteFloatError {
    fn custom<T: std::fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

macro_rules! accept_scalar {
    ($($method:ident($ty:ty)),* $(,)?) => {
        $(
            fn $method(self, _value: $ty) -> Result<(), Self::Error> {
                Ok(())
            }
        )*
    };
}

impl serde::Serializer for FiniteFloatGuard {
    type Ok = ();
    type Error = NonFiniteFloatError;
    type SerializeSeq = Self;
    type SerializeTuple = Self;
    type SerializeTupleStruct = Self;
    type SerializeTupleVariant = Self;
    type SerializeMap = Self;
    type SerializeStruct = Self;
    type SerializeStructVariant = Self;

    accept_scalar!(
        serialize_bool(bool),
        serialize_i8(i8),
        serialize_i16(i16),
        serialize_i32(i32),
        serialize_i64(i64),
        serialize_i128(i128),
        serialize_u8(u8),
        serialize_u16(u16),
        serialize_u32(u32),
        serialize_u64(u64),
        serialize_u128(u128),
        serialize_char(char),
    );

    fn serialize_f32(self, value: f32) -> Result<(), Self::Error> {
        if value.is_finite() {
            Ok(())
        } else {
            Err(NonFiniteFloatError(format!(
                "state value contains a non-finite f32 ({value}); JSON cannot represent NaN or infinity"
            )))
        }
    }

    fn serialize_f64(self, value: f64) -> Result<(), Self::Error> {
        if value.is_finite() {
            Ok(())
        } else {
            Err(NonFiniteFloatError(format!(
                "state value contains a non-finite f64 ({value}); JSON cannot represent NaN or infinity"
            )))
        }
    }

    fn serialize_str(self, _value: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn serialize_bytes(self, _value: &[u8]) -> Result<(), Self::Error> {
        Ok(())
    }

    fn serialize_none(self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn serialize_some<T: ?Sized + serde::Serialize>(self, value: &T) -> Result<(), Self::Error> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn serialize_newtype_struct<T: ?Sized + serde::Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + serde::Serialize>(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        value.serialize(self)
    }

    fn serialize_seq(self, _len: Option<usize>) -> Result<Self, Self::Error> {
        Ok(self)
    }

    fn serialize_tuple(self, _len: usize) -> Result<Self, Self::Error> {
        Ok(self)
    }

    fn serialize_tuple_struct(self, _name: &'static str, _len: usize) -> Result<Self, Self::Error> {
        Ok(self)
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self, Self::Error> {
        Ok(self)
    }

    fn serialize_map(self, _len: Option<usize>) -> Result<Self, Self::Error> {
        Ok(self)
    }

    fn serialize_struct(self, _name: &'static str, _len: usize) -> Result<Self, Self::Error> {
        Ok(self)
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self, Self::Error> {
        Ok(self)
    }
}

impl serde::ser::SerializeSeq for FiniteFloatGuard {
    type Ok = ();
    type Error = NonFiniteFloatError;

    fn serialize_element<T: ?Sized + serde::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        value.serialize(FiniteFloatGuard)
    }

    fn end(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl serde::ser::SerializeTuple for FiniteFloatGuard {
    type Ok = ();
    type Error = NonFiniteFloatError;

    fn serialize_element<T: ?Sized + serde::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        value.serialize(FiniteFloatGuard)
    }

    fn end(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl serde::ser::SerializeTupleStruct for FiniteFloatGuard {
    type Ok = ();
    type Error = NonFiniteFloatError;

    fn serialize_field<T: ?Sized + serde::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        value.serialize(FiniteFloatGuard)
    }

    fn end(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl serde::ser::SerializeTupleVariant for FiniteFloatGuard {
    type Ok = ();
    type Error = NonFiniteFloatError;

    fn serialize_field<T: ?Sized + serde::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        value.serialize(FiniteFloatGuard)
    }

    fn end(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl serde::ser::SerializeMap for FiniteFloatGuard {
    type Ok = ();
    type Error = NonFiniteFloatError;

    fn serialize_key<T: ?Sized + serde::Serialize>(&mut self, key: &T) -> Result<(), Self::Error> {
        key.serialize(FiniteFloatGuard)
    }

    fn serialize_value<T: ?Sized + serde::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), Self::Error> {
        value.serialize(FiniteFloatGuard)
    }

    fn end(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl serde::ser::SerializeStruct for FiniteFloatGuard {
    type Ok = ();
    type Error = NonFiniteFloatError;

    fn serialize_field<T: ?Sized + serde::Serialize>(
        &mut self,
        _key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        value.serialize(FiniteFloatGuard)
    }

    fn end(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

impl serde::ser::SerializeStructVariant for FiniteFloatGuard {
    type Ok = ();
    type Error = NonFiniteFloatError;

    fn serialize_field<T: ?Sized + serde::Serialize>(
        &mut self,
        _key: &'static str,
        value: &T,
    ) -> Result<(), Self::Error> {
        value.serialize(FiniteFloatGuard)
    }

    fn end(self) -> Result<(), Self::Error> {
        Ok(())
    }
}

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
    key: String,
    store: StateStore,
    _marker: std::marker::PhantomData<T>,
}

impl<T> std::fmt::Debug for State<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("id", &self.id)
            .field("key", &self.key)
            .finish()
    }
}

impl<T> State<T> {
    /// The persisted key this cell was created under.
    pub fn key(&self) -> &str {
        &self.key
    }
}

impl<T: serde::Serialize + serde::de::DeserializeOwned + Clone> State<T> {
    pub fn get(&self) -> Option<T> {
        let raw = self.store.get_raw(self.id)?;
        serde_json::from_value(raw).ok()
    }

    /// Store a new value. A value JSON cannot represent is an error and leaves
    /// the previous value in place.
    pub fn set(&self, value: T) -> Result<(), StateError> {
        let raw = to_state_value(&value)?;
        self.store.set_raw(self.id, raw);
        Ok(())
    }

    pub fn update<F: FnOnce(&mut T)>(&self, f: F) -> Result<(), StateError> {
        let mut current = self.get().ok_or_else(|| {
            StateError::Deserialize(format!(
                "state '{}' does not hold a value of the requested type",
                self.key
            ))
        })?;
        f(&mut current);
        self.set(current)
    }
}

impl<T> Clone for State<T> {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            key: self.key.clone(),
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
        let count = store.create_named_state("counter", 0i32).unwrap();
        let name = store
            .create_named_state("name", String::from("Onuron"))
            .unwrap();
        assert_eq!(count.key(), "counter");
        assert_eq!(name.get(), Some(String::from("Onuron")));
        count.set(41).unwrap();
        let _ = store.flush_dirty();

        store.save(&path).unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.ends_with('\n'));

        let restored = StateStore::new();
        let count2 = restored.create_named_state("counter", 0i32).unwrap();
        let name2 = restored.create_named_state("name", String::new()).unwrap();
        assert_eq!(count2.get(), Some(0));

        let report = restored.restore(&path).unwrap();
        assert_eq!(report.restored, 2);
        assert_eq!(report.untouched, 0);
        assert!(report.unknown_keys.is_empty());
        assert_eq!(report.migrated_from, None);
        assert_eq!(count2.get(), Some(41));
        assert_eq!(name2.get(), Some(String::from("Onuron")));
        assert_eq!(restored.flush_dirty(), vec![count2.id, name2.id]);
        assert_eq!(restored.invalidation_count(), 2);

        // A no-op restore does not fabricate invalidation.
        let report = restored.restore(&path).unwrap();
        assert_eq!(report.restored, 2);
        assert!(restored.flush_dirty().is_empty());

        // The on-disk identity is the key, not the creation order.
        let record: StateRecord = serde_json::from_str(&saved).unwrap();
        assert_eq!(record.version, 2);
        let keys: Vec<&str> = record.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, vec!["counter", "name"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn creation_order_does_not_change_restored_values() {
        let dir = temp_dir("order");
        let path = dir.join("state.json");

        let first = StateStore::new();
        first.create_named_state("a", 1i32).unwrap();
        first.create_named_state("b", 2i32).unwrap();
        first.create_named_state("c", 3i32).unwrap();
        first.save(&path).unwrap();

        // Same keys, different registration order: every value must land on
        // its own key.
        let second = StateStore::new();
        let c = second.create_named_state("c", 0i32).unwrap();
        let a = second.create_named_state("a", 0i32).unwrap();
        let b = second.create_named_state("b", 0i32).unwrap();
        let report = second.restore(&path).unwrap();
        assert_eq!(report.restored, 3);
        assert_eq!(report.unknown_keys, Vec::<String>::new());
        assert_eq!(a.get(), Some(1));
        assert_eq!(b.get(), Some(2));
        assert_eq!(c.get(), Some(3));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn positional_states_use_generated_keys_and_do_not_consume_named_slots() {
        let store = StateStore::new();
        let first = store.create_state(1i32).unwrap();
        let named = store.create_named_state("named.cell", 2i32).unwrap();
        let second = store.create_state(3i32).unwrap();

        assert_eq!(first.key(), "__positional.1");
        assert_eq!(second.key(), "__positional.2");
        assert_eq!(named.key(), "named.cell");
        assert_eq!(store.key_of(first.id).as_deref(), Some("__positional.1"));
        assert!(store.contains_key("__positional.2"));
        assert!(!store.contains_key("__positional.0"));
    }

    #[test]
    fn v1_record_migrates_numeric_ids_to_positional_keys() {
        let dir = temp_dir("v1");
        let path = dir.join("state.json");
        fs::write(
            &path,
            r#"{"format":"onuron.alap.state","version":1,"entries":[
                {"id":1,"value":42},
                {"id":2,"value":"legacy"}
            ]}"#,
        )
        .unwrap();

        let store = StateStore::new();
        let count = store.create_state(0i32).unwrap();
        let name = store.create_state(String::new()).unwrap();
        assert_eq!(count.key(), "__positional.1");
        assert_eq!(name.key(), "__positional.2");

        let report = store.restore(&path).unwrap();
        assert_eq!(report.restored, 2);
        assert_eq!(report.untouched, 0);
        assert_eq!(report.migrated_from, Some(STATE_RECORD_VERSION_V1));
        assert_eq!(count.get(), Some(42));
        assert_eq!(name.get(), Some(String::from("legacy")));

        // Rewriting upgrades the record to v2 with the mapped keys.
        store.save(&path).unwrap();
        let record: StateRecord =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(record.version, 2);
        let keys: Vec<&str> = record.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, vec!["__positional.1", "__positional.2"]);

        // A v1 id with no matching positional cell is reported, not dropped.
        fs::write(
            &path,
            r#"{"format":"onuron.alap.state","version":1,"entries":[{"id":9,"value":1}]}"#,
        )
        .unwrap();
        let report = store.restore(&path).unwrap();
        assert_eq!(report.restored, 0);
        assert_eq!(report.unknown_keys, vec!["__positional.9".to_string()]);
        assert_eq!(
            count.get(),
            Some(42),
            "unknown legacy entries change nothing"
        );

        // A v2 record written by positional cells reads back: the reserved
        // prefix is legal on disk even though callers cannot claim it.
        store.save(&path).unwrap();
        let fresh = StateStore::new();
        let fresh_count = fresh.create_state(0i32).unwrap();
        let fresh_name = fresh.create_state(String::new()).unwrap();
        let report = fresh.restore(&path).unwrap();
        assert_eq!(report.restored, 2);
        assert_eq!(report.migrated_from, None);
        assert_eq!(fresh_count.get(), Some(42));
        assert_eq!(fresh_name.get(), Some(String::from("legacy")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_keys_are_reported_and_never_applied() {
        let dir = temp_dir("unknown");
        let path = dir.join("state.json");
        fs::write(
            &path,
            r#"{"format":"onuron.alap.state","version":2,"schema":0,"entries":[
                {"key":"counter","value":7},
                {"key":"from.a.newer.build","value":"ignored"}
            ]}"#,
        )
        .unwrap();

        let store = StateStore::new();
        let count = store.create_named_state("counter", 0i32).unwrap();
        let report = store.restore(&path).unwrap();
        assert_eq!(report.restored, 1);
        assert_eq!(report.untouched, 0);
        assert_eq!(
            report.unknown_keys,
            vec!["from.a.newer.build".to_string()],
            "an unknown key is reported instead of being silently dropped"
        );
        assert_eq!(count.get(), Some(7));
        assert_eq!(store.len(), 1, "no cell is fabricated for an unknown key");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_keys_are_rejected() {
        let store = StateStore::new();
        store.create_named_state("settings.theme", "dark").unwrap();
        let err = store
            .create_named_state("settings.theme", "light")
            .expect_err("a duplicate key must not overwrite the first cell");
        assert_eq!(
            err,
            StateError::DuplicateKey {
                key: "settings.theme".to_string()
            }
        );
        assert_eq!(
            store.get_key("settings.theme"),
            Some(serde_json::json!("dark"))
        );
        assert_eq!(store.len(), 1);

        // The record format rejects the same key twice too.
        let record = StateRecord {
            format: STATE_RECORD_FORMAT.to_string(),
            version: STATE_RECORD_VERSION,
            schema: 0,
            entries: vec![
                StateEntry {
                    key: "a".to_string(),
                    value: serde_json::json!(1),
                },
                StateEntry {
                    key: "a".to_string(),
                    value: serde_json::json!(2),
                },
            ],
        };
        assert_eq!(
            store.restore_record(&record).unwrap_err(),
            StateError::DuplicateKey {
                key: "a".to_string()
            }
        );

        // A legacy record with the same numeric id twice is also rejected.
        let dir = temp_dir("dup-v1");
        let path = dir.join("state.json");
        fs::write(
            &path,
            r#"{"format":"onuron.alap.state","version":1,"entries":[
                {"id":1,"value":1},{"id":1,"value":2}
            ]}"#,
        )
        .unwrap();
        assert_eq!(
            store.restore(&path).unwrap_err(),
            StateError::DuplicateState { id: 1 }
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_keys_are_rejected() {
        let store = StateStore::new();
        for key in [
            "",
            ".leading",
            "trailing.",
            "double..dot",
            "has space",
            "non\u{e9}ascii",
            "colon:separated",
            "__positional.7",
        ] {
            let err = store
                .create_named_state(key, 1i32)
                .err()
                .unwrap_or_else(|| {
                    panic!("key {key:?} should have been rejected");
                });
            assert!(
                matches!(
                    err,
                    StateError::InvalidKey { .. } | StateError::ReservedKey { .. }
                ),
                "key {key:?} produced {err:?}"
            );
        }
        assert!(store.is_empty(), "a rejected key creates no cell");

        let long = "a".repeat(STATE_KEY_MAX_LEN + 1);
        assert!(matches!(
            store.create_named_state(long, 1i32).err().unwrap(),
            StateError::InvalidKey { .. }
        ));
        let max = "a".repeat(STATE_KEY_MAX_LEN);
        assert!(store.create_named_state(max, 1i32).is_ok());

        let record = StateRecord {
            format: STATE_RECORD_FORMAT.to_string(),
            version: STATE_RECORD_VERSION,
            schema: 0,
            entries: vec![StateEntry {
                key: "not a key".to_string(),
                value: serde_json::json!(1),
            }],
        };
        assert!(matches!(
            store.restore_record(&record).unwrap_err(),
            StateError::InvalidKey { .. }
        ));
    }

    #[test]
    fn non_finite_values_are_errors_and_leave_the_store_unchanged() {
        let store = StateStore::new();
        let err = store
            .create_named_state("bad", f64::NAN)
            .expect_err("NaN cannot be represented in JSON");
        assert!(matches!(err, StateError::Serialize(_)));
        assert!(err.to_string().contains("non-finite"));
        assert!(store.is_empty(), "a failed creation adds no cell");
        assert_eq!(store.schema(), 0);

        let err = store.create_state(f32::INFINITY).err().unwrap();
        assert!(matches!(err, StateError::Serialize(_)));
        assert!(
            store.is_empty(),
            "a failed positional creation consumes no id"
        );

        #[derive(serde::Serialize)]
        struct Nested {
            inner: f64,
        }
        assert!(matches!(
            store
                .create_named_state(
                    "nested",
                    Nested {
                        inner: f64::NEG_INFINITY
                    }
                )
                .err()
                .unwrap(),
            StateError::Serialize(_)
        ));

        // Non-string map keys are unrepresentable too.
        let mut map = std::collections::BTreeMap::new();
        map.insert((1u8, 2u8), 3u8);
        assert!(matches!(
            store.create_named_state("map", map).err().unwrap(),
            StateError::Serialize(_)
        ));
        assert!(store.is_empty());
    }

    #[test]
    fn set_rejects_non_finite_values_and_keeps_the_previous_value() {
        let store = StateStore::new();
        let value = store.create_named_state("ratio", 0.5f64).unwrap();
        assert_eq!(value.get(), Some(0.5));
        let err = value.set(f64::NAN).unwrap_err();
        assert!(matches!(err, StateError::Serialize(_)));
        assert_eq!(value.get(), Some(0.5));
        assert!(!store.is_dirty());
        assert_eq!(store.invalidation_count(), 0);
    }

    #[test]
    fn record_is_deterministic_and_sorted_by_key() {
        let dir = temp_dir("deterministic");
        let store = StateStore::new().with_schema(3);
        store.create_named_state("z.last", 7i32).unwrap();
        store.create_named_state("a.first", vec![1, 2, 3]).unwrap();
        store
            .create_named_state("m.middle", serde_json::json!({"b": 2, "a": 1}))
            .unwrap();

        let first = store.to_json().unwrap();
        let second = store.to_json().unwrap();
        assert_eq!(first, second);

        let record: StateRecord = serde_json::from_str(&first).unwrap();
        assert_eq!(record.format, STATE_RECORD_FORMAT);
        assert_eq!(record.version, STATE_RECORD_VERSION);
        assert_eq!(record.schema, 3);
        let keys: Vec<&str> = record.entries.iter().map(|e| e.key.as_str()).collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        assert_eq!(keys, sorted);
        assert_eq!(keys, vec!["a.first", "m.middle", "z.last"]);

        store.save(&dir.join("a.json")).unwrap();
        store.save(&dir.join("b.json")).unwrap();
        assert_eq!(
            fs::read(dir.join("a.json")).unwrap(),
            fs::read(dir.join("b.json")).unwrap()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_leaves_unrecorded_cells_alone() {
        let dir = temp_dir("newer");
        let path = dir.join("state.json");
        let old = StateStore::new();
        old.create_named_state("counter", 1i32).unwrap();
        old.save(&path).unwrap();

        let new = StateStore::new();
        let count = new.create_named_state("counter", 0i32).unwrap();
        let added = new
            .create_named_state("added.by.new.build", String::from("new"))
            .unwrap();
        let report = new.restore(&path).unwrap();
        assert_eq!(report.restored, 1);
        assert_eq!(report.untouched, 1);
        assert!(report.unknown_keys.is_empty());
        assert_eq!(count.get(), Some(1));
        assert_eq!(added.get(), Some(String::from("new")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unsupported_version_is_refused_without_resetting_state() {
        let dir = temp_dir("version");
        let path = dir.join("state.json");
        fs::write(
            &path,
            r#"{"format":"onuron.alap.state","version":3,"schema":0,"entries":[{"key":"counter","value":99}]}"#,
        )
        .unwrap();

        let store = StateStore::new();
        let count = store.create_named_state("counter", 5i32).unwrap();
        let err = store.restore(&path).unwrap_err();
        assert_eq!(err, StateError::UnsupportedVersion { found: 3 });
        assert!(err.to_string().contains("version 3"));
        assert_eq!(count.get(), Some(5), "state is untouched, not reset");

        fs::write(
            &path,
            r#"{"format":"onuron.alap.state","version":0,"entries":[]}"#,
        )
        .unwrap();
        assert!(matches!(
            store.restore(&path).unwrap_err(),
            StateError::UnsupportedVersion { found: 0 }
        ));

        assert!(matches!(
            StateRecord {
                format: STATE_RECORD_FORMAT.to_string(),
                version: 1,
                schema: 0,
                entries: Vec::new(),
            }
            .validate()
            .unwrap_err(),
            StateError::UnsupportedVersion { found: 1 }
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_format_is_refused() {
        let dir = temp_dir("format");
        let path = dir.join("state.json");
        fs::write(
            &path,
            r#"{"format":"org.example.other","version":2,"entries":[]}"#,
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

        // A missing format and a non-object record are corruption, not a reset.
        fs::write(&path, r#"{"version":2,"entries":[]}"#).unwrap();
        assert!(matches!(
            store.restore(&path).unwrap_err(),
            StateError::Corrupt { .. }
        ));
        fs::write(&path, "[]").unwrap();
        assert!(matches!(
            store.restore(&path).unwrap_err(),
            StateError::Corrupt { .. }
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_record_is_reported_and_never_zeroed() {
        let dir = temp_dir("corrupt");
        let path = dir.join("state.json");
        fs::write(&path, br#"{"format":"onuron.alap.state","version":2,"ent"#).unwrap();

        let store = StateStore::new();
        let count = store.create_named_state("counter", 3i32).unwrap();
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
    fn schema_mismatch_without_migration_is_refused() {
        let dir = temp_dir("schema-mismatch");
        let path = dir.join("state.json");
        let old = StateStore::new().with_schema(1);
        old.create_named_state("counter", 1i32).unwrap();
        old.save(&path).unwrap();

        let new = StateStore::new().with_schema(2);
        let counter = new.create_named_state("counter", 0i32).unwrap();
        let err = new.restore(&path).unwrap_err();
        assert_eq!(
            err,
            StateError::SchemaMismatch {
                found: 1,
                expected: 2
            }
        );
        assert_eq!(
            counter.get(),
            Some(0),
            "an unmigratable record is refused, not wiped into the store"
        );
        assert_eq!(new.schema(), 2, "the store keeps its own schema");

        let _ = fs::remove_dir_all(&dir);
    }

    fn counter_plus_hundred(_from: u32, _to: u32, store: &StateStore) -> Result<(), StateError> {
        let value = store
            .get_key("counter")
            .and_then(|v| v.as_i64())
            .unwrap_or_default();
        store.set_key("counter", serde_json::json!(value + 100))?;
        store.set_key("migrated.at", serde_json::json!("schema-2"))?;
        Ok(())
    }

    #[test]
    fn schema_migration_runs_and_persists() {
        let dir = temp_dir("schema-migrate");
        let path = dir.join("state.json");
        let old = StateStore::new().with_schema(1);
        old.create_named_state("counter", 1i64).unwrap();
        old.save(&path).unwrap();

        let new = StateStore::new()
            .with_schema(2)
            .with_migration(1, 2, counter_plus_hundred);
        let counter = new.create_named_state("counter", 0i64).unwrap();
        let report = new.restore(&path).unwrap();
        assert_eq!(report.restored, 1);
        assert_eq!(report.unknown_keys, Vec::<String>::new());
        assert_eq!(report.schema, 2);
        assert_eq!(report.migrated_from, None);
        assert_eq!(counter.get(), Some(101));
        assert_eq!(
            new.get_key("migrated.at"),
            Some(serde_json::json!("schema-2"))
        );
        assert_eq!(new.schema(), 2);

        // The migrated state is written back as schema 2 and a second restore
        // of that file needs no migration.
        new.save(&path).unwrap();
        let reloaded = StateStore::new().with_schema(2);
        let counter = reloaded.create_named_state("counter", 0i64).unwrap();
        let report = reloaded.restore(&path).unwrap();
        assert_eq!(report.schema, 2);
        assert_eq!(report.migrated_from, None);
        assert_eq!(counter.get(), Some(101));
        assert_eq!(
            report.unknown_keys,
            vec!["migrated.at".to_string()],
            "a cell the reloaded store did not register is reported"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn broken_migration(_from: u32, _to: u32, _store: &StateStore) -> Result<(), StateError> {
        Err(StateError::Serialize("migration exploded".to_string()))
    }

    #[test]
    fn failed_schema_migration_rolls_back() {
        let dir = temp_dir("schema-rollback");
        let path = dir.join("state.json");
        let old = StateStore::new().with_schema(1);
        old.create_named_state("counter", 9i64).unwrap();
        old.save(&path).unwrap();

        let new = StateStore::new()
            .with_schema(2)
            .with_migration(1, 2, broken_migration);
        let counter = new.create_named_state("counter", 0i64).unwrap();
        let err = new.restore(&path).unwrap_err();
        match err {
            StateError::MigrationFailed { from, to, reason } => {
                assert_eq!((from, to), (1, 2));
                assert!(reason.contains("migration exploded"), "reason: {reason}");
            }
            other => panic!("expected MigrationFailed, got {other:?}"),
        }
        assert_eq!(
            counter.get(),
            Some(0),
            "the applied entries are rolled back when a migration fails"
        );
        assert_eq!(new.schema(), 2);
        assert!(!new.is_dirty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn record_is_owner_only_and_stays_owner_only_on_rewrite() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("perms");
        let path = dir.join("state.json");

        let store = StateStore::new();
        store.create_named_state("flag", true).unwrap();
        store.save(&path).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, STATE_FILE_MODE);
        assert_eq!(mode & STATE_FILE_MODE, STATE_FILE_MODE);

        // Replacing the file must not fall back to the process umask.
        store.create_named_state("count", 2i32).unwrap();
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
        small.create_named_state("__probe.marker", 0i32).unwrap();
        small
            .create_named_state("__probe.text", String::from("aaaa"))
            .unwrap();
        small.save(&path).unwrap();

        let large = StateStore::new();
        large
            .create_named_state("__probe.marker", 123_456i32)
            .unwrap();
        large
            .create_named_state(
                "__probe.text",
                String::from("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"),
            )
            .unwrap();
        // Pad the record so a torn write would be visible to a reader.
        for i in 0..64 {
            large
                .create_named_state(
                    format!("__probe.pad.{i:02}"),
                    serde_json::json!({ "pad": i, "text": "x".repeat(64) }),
                )
                .unwrap();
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
                        let marker = record
                            .entries
                            .iter()
                            .find(|entry| entry.key == "__probe.marker")
                            .map(|entry| entry.value.clone())
                            .expect("marker present");
                        assert!(
                            marker == serde_json::json!(0) || marker == serde_json::json!(123_456),
                            "reader saw a value from neither complete record: {marker}"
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
