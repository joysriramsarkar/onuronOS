// services/nilupd/src/payload.rs — signed multi-file system update payload.
//
// The legacy update is one `image` file plus a signed `update.json`. A real
// system update is a tree (kernel, init, services, config). This module adds a
// versioned multi-file payload without changing the legacy path:
//
//   <update-dir>/
//     payload.json          signed root manifest (this file's trust anchor)
//     files/<relative-path> one file per manifest entry
//
// The manifest lists every file with its relative path, byte size, SHA-256 and
// permission bits. Path traversal, absolute paths, duplicate paths, a path that
// is both a file and a directory, and symlinked payload files are rejected
// before anything is staged.
//
// Apply is transactional:
//
//   1. verify every manifest/file digest against the signed manifest;
//   2. stage all files under `slots/<target>/.root.staging`;
//   3. fsync every staged file and directory, then verify every staged digest;
//   4. write + fsync the pending journal;
//   5. rename the complete tree to `slots/<target>/trees/<id>`;
//   6. write + fsync the slot metadata;
//   7. atomically flip the active pointer, repair `running.json`, and clear the
//      journal.
//
// The active pointer never names a tree that was not fully staged, fsynced and
// read back. `recover_pending` discards staging and unreferenced trees, repairs
// a completed flip, and falls back to the previous slot if an active payload
// tree is incomplete. `rollback` re-verifies the target tree before flipping.
//
// Limits are recorded in docs/adr/0021-multi-file-update-payload.md.

use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ed25519_dalek::{Signer, SigningKey};
use serde::{Deserialize, Serialize};

use nilpkg::durable::{sync_dir, sync_tree, write_file_atomic};
use nilpkg::lockfile::PackageLock;
use nilpkg::{compute_sha256, hex};

use crate::crash::{crash_point, CrashPoint};
use crate::{
    hash_file, other_slot, read_active, read_running, read_slot_meta, regular_file, slot_dir,
    slot_image_path, slot_meta_path, verify_signed_envelope, BootControl, PendingUpdate,
    RunningState, SimulatedBootControl, SlotMeta, ACTIVE_FILE, MAX_IMAGE_BYTES, PENDING_FILE,
    RUNNING_FILE, SLOTS,
};

/// `payload.json` marker. A file with any other `format` is not ours.
pub const PAYLOAD_FORMAT: &str = "onuron-update-payload";
/// Current on-disk schema version. Older/newer versions are rejected rather
/// than parsed optimistically.
pub const PAYLOAD_FORMAT_VERSION: u32 = 2;

pub(crate) const PAYLOAD_MANIFEST_FILE: &str = "payload.json";
pub(crate) const PAYLOAD_FILES_DIR: &str = "files";
pub(crate) const PAYLOAD_STAGING_DIR: &str = ".root.staging";
pub(crate) const TREES_DIR: &str = "trees";

/// The signed manifest is larger than the single-image one because it lists
/// every file, but it is still bounded before parsing.
pub(crate) const MAX_PAYLOAD_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PAYLOAD_FILES: usize = 4096;
const MAX_PAYLOAD_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 1024;

static TREE_SEQ: AtomicU64 = AtomicU64::new(1);

/// One file in a multi-file payload.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PayloadFile {
    /// Relative path using `/` separators, e.g. `system/bin/nilinit`.
    pub path: String,
    pub size: u64,
    /// Lower-case hex SHA-256 of the file contents.
    pub sha256: String,
    /// Permission bits (0o000–0o777). Applied on Unix; ignored on Windows.
    #[serde(default = "default_file_mode")]
    pub mode: u32,
    /// Owner uid (v2 payloads). Ignored on Windows; applied only when running
    /// as root, otherwise a mismatch fails the apply instead of silently
    /// keeping the wrong owner.
    #[serde(default)]
    pub uid: u32,
    /// Owner gid (v2 payloads).
    #[serde(default)]
    pub gid: u32,
}

fn default_file_mode() -> u32 {
    0o644
}

/// The signed root manifest of a multi-file update.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct PayloadManifest {
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub format_version: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    /// Inactive slot this payload must be written to ("A" or "B").
    #[serde(default)]
    pub target_slot: String,
    /// Digest of the currently running system (image digest for an image slot,
    /// file-list digest for a payload slot). The anti-replay anchor.
    #[serde(default)]
    pub current_image_sha256: String,
    #[serde(default)]
    pub target_device: String,
    /// Monotonically increasing anti-downgrade index.
    #[serde(default)]
    pub rollback_index: u32,
    /// Every file in the payload, with its digest and mode.
    #[serde(default)]
    pub files: Vec<PayloadFile>,
    /// Hex Ed25519 signature over the canonical manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_hex: Option<String>,
    /// Hex Ed25519 publisher key; must be in the local trust store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key_hex: Option<String>,
}

impl PayloadManifest {
    /// The exact bytes the signature covers: this manifest with the signature
    /// and key fields cleared. Mirrors `UpdateManifest::canonical_bytes`.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>, String> {
        let mut canonical = self.clone();
        canonical.signature_hex = None;
        canonical.public_key_hex = None;
        serde_json::to_vec(&canonical)
            .map_err(|e| format!("Could not serialize payload manifest: {e}"))
    }
}

/// Sign a payload manifest in place, reusing the same Ed25519 key format as the
/// single-image manifest.
pub fn sign_payload(manifest: &mut PayloadManifest, signing_key: &SigningKey) {
    manifest.signature_hex = None;
    manifest.public_key_hex = None;
    let bytes = manifest
        .canonical_bytes()
        .expect("serializing a PayloadManifest is infallible");
    let sig = signing_key.sign(&bytes);
    manifest.signature_hex = Some(hex::encode(sig.to_bytes()));
    manifest.public_key_hex = Some(hex::encode(signing_key.verifying_key().to_bytes()));
}

// ── Path and manifest validation ────────────────────────────────────────────

/// Reject anything that could escape the payload root or name a device path.
fn validate_relative_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("Payload path is empty".into());
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(format!(
            "Payload path is longer than {MAX_PATH_BYTES} bytes"
        ));
    }
    if path.starts_with('/') {
        return Err(format!(
            "Payload path '{path}' is absolute; absolute paths are rejected"
        ));
    }
    if path.contains('\\') {
        return Err(format!(
            "Payload path '{path}' contains a backslash; use '/' separators"
        ));
    }
    if path.contains('\0') {
        return Err("Payload path contains a NUL byte".into());
    }
    // A colon enables Windows drive/ADS syntax even though the target is Linux.
    if path.contains(':') {
        return Err(format!("Payload path '{path}' contains ':'"));
    }
    for component in path.split('/') {
        if component.is_empty() {
            return Err(format!(
                "Payload path '{path}' has an empty component (trailing or doubled '/')"
            ));
        }
        if component == "." || component == ".." {
            return Err(format!(
                "Payload path '{path}' contains path traversal ('{component}')"
            ));
        }
    }
    Ok(())
}

fn validate_payload_manifest(manifest: &PayloadManifest) -> Result<(), String> {
    if manifest.format != PAYLOAD_FORMAT {
        return Err(format!(
            "Unsupported payload format '{}' (expected '{PAYLOAD_FORMAT}')",
            manifest.format
        ));
    }
    if !(1..=PAYLOAD_FORMAT_VERSION).contains(&manifest.format_version) {
        return Err(format!(
            "Unsupported payload format version {} (this updater understands 1..={PAYLOAD_FORMAT_VERSION})",
            manifest.format_version
        ));
    }
    if !SLOTS.contains(&manifest.target_slot.as_str()) {
        return Err(format!(
            "Payload targets unknown slot '{}' (expected A or B)",
            manifest.target_slot
        ));
    }
    if manifest.files.is_empty() {
        return Err("Payload manifest lists no files".into());
    }
    if manifest.files.len() > MAX_PAYLOAD_FILES {
        return Err(format!(
            "Payload lists {} files; the limit is {MAX_PAYLOAD_FILES}",
            manifest.files.len()
        ));
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut total: u64 = 0;
    for file in &manifest.files {
        validate_relative_path(&file.path)?;
        if file.size > MAX_IMAGE_BYTES {
            return Err(format!(
                "Payload file '{}' is larger than the {} byte per-file limit",
                file.path, MAX_IMAGE_BYTES
            ));
        }
        if file.sha256.len() != 64 || !file.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "Payload file '{}' has an invalid SHA-256 '{}'",
                file.path, file.sha256
            ));
        }
        if file.mode > 0o777 {
            return Err(format!(
                "Payload file '{}' has invalid mode {:#o} (only 0o000–0o777 are allowed)",
                file.path, file.mode
            ));
        }
        // The staged copy must remain readable by the updater so it can be
        // re-hashed before commit; a mode without owner-read would make the
        // post-staging verification fail on a non-root updater.
        if file.mode & 0o400 == 0 {
            return Err(format!(
                "Payload file '{}' mode {:#o} must include owner-read (0o400) for verification",
                file.path, file.mode
            ));
        }
        total = total
            .checked_add(file.size)
            .ok_or("Payload total size overflow")?;
        // Case-insensitive duplicate detection: the target filesystem may be
        // case-insensitive, and two entries must never resolve to one file.
        let key = file.path.to_ascii_lowercase();
        if !seen.insert(key) {
            return Err(format!("Duplicate payload path '{}'", file.path));
        }
    }
    if total > MAX_PAYLOAD_TOTAL_BYTES {
        return Err(format!(
            "Payload totals {total} bytes; the limit is {MAX_PAYLOAD_TOTAL_BYTES}"
        ));
    }

    // A path cannot be both a file and a directory prefix of another file.
    let mut paths: Vec<&str> = manifest.files.iter().map(|f| f.path.as_str()).collect();
    paths.sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
    for pair in paths.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if b.len() > a.len()
            && b.as_bytes()[a.len()] == b'/'
            && b.as_bytes().starts_with(a.as_bytes())
        {
            return Err(format!(
                "Payload path '{a}' is both a file and a directory prefix of '{b}'"
            ));
        }
    }
    Ok(())
}

// ── Digests ─────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct DigestEntryV1<'a> {
    path: &'a str,
    size: u64,
    sha256: &'a str,
}

#[derive(Serialize)]
struct DigestEntryV2<'a> {
    path: &'a str,
    size: u64,
    sha256: &'a str,
    mode: u32,
    uid: u32,
    gid: u32,
}

/// Digest over the manifest's file list, sorted by path.
///
/// v1 deliberately excluded mode so the digest was identical on Unix and
/// Windows. v2 includes mode/uid/gid so a post-signature mode or owner change
/// is detected; v1 payloads are still accepted and use the old digest.
fn digest_file_list(files: &[PayloadFile], format_version: u32) -> Result<String, String> {
    let bytes = if format_version >= 2 {
        let mut entries: Vec<DigestEntryV2<'_>> = files
            .iter()
            .map(|f| DigestEntryV2 {
                path: &f.path,
                size: f.size,
                sha256: &f.sha256,
                mode: f.mode,
                uid: f.uid,
                gid: f.gid,
            })
            .collect();
        entries.sort_unstable_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
        serde_json::to_vec(&entries)
    } else {
        let mut entries: Vec<DigestEntryV1<'_>> = files
            .iter()
            .map(|f| DigestEntryV1 {
                path: &f.path,
                size: f.size,
                sha256: &f.sha256,
            })
            .collect();
        entries.sort_unstable_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
        serde_json::to_vec(&entries)
    }
    .map_err(|e| format!("Could not serialize payload digest: {e}"))?;
    Ok(compute_sha256(&bytes))
}

/// The digest the next update's `current_image_sha256` must name.
pub(crate) fn manifest_tree_digest(manifest: &PayloadManifest) -> Result<String, String> {
    digest_file_list(&manifest.files, manifest.format_version)
}

fn walk_tree(base: &Path, dir: &Path, found: &mut Vec<PayloadFile>) -> Result<(), String> {
    let mut entries: Vec<std::fs::DirEntry> = std::fs::read_dir(dir)
        .map_err(|e| format!("Could not read staged tree {}: {e}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("Could not read staged tree {}: {e}", dir.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|e| format!("Could not stat {}: {e}", path.display()))?;
        if file_type.is_dir() {
            walk_tree(base, &path, found)?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(base)
                .map_err(|_| format!("{} is outside the payload tree", path.display()))?
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let (sha256, size) = hash_file(&path)?;
            let (mode, uid, gid) = file_metadata(&path);
            found.push(PayloadFile {
                path: rel,
                size,
                sha256,
                mode,
                uid,
                gid,
            });
        } else {
            return Err(format!(
                "Payload tree contains a non-regular entry: {}",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Digest of an on-disk tree, using the same canonical file list as the
/// manifest. Missing, extra, truncated, modified or symlinked entries all
/// change the result.
fn digest_tree(root: &Path, format_version: u32) -> Result<String, String> {
    let mut found = Vec::new();
    walk_tree(root, root, &mut found)?;
    digest_file_list(&found, format_version)
}

#[cfg(unix)]
fn file_metadata(path: &Path) -> (u32, u32, u32) {
    use std::os::unix::fs::MetadataExt;
    match std::fs::metadata(path) {
        Ok(meta) => (meta.mode() & 0o777, meta.uid(), meta.gid()),
        Err(_) => (0o644, 0, 0),
    }
}

#[cfg(not(unix))]
fn file_metadata(_path: &Path) -> (u32, u32, u32) {
    (0o644, 0, 0)
}

// ── Verification ────────────────────────────────────────────────────────────

/// Resolve `rel` under `base` one component at a time and require every
/// component to be a real directory/file. A symlinked *component* (including
/// the final file) is rejected, so a payload cannot read outside its own tree.
fn checked_source_path(base: &Path, rel: &str) -> Result<PathBuf, String> {
    let components: Vec<&str> = rel.split('/').collect();
    let mut path = base.to_path_buf();
    for (i, component) in components.iter().enumerate() {
        path.push(component);
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("Payload file '{rel}' is missing: {e}"))?;
        let is_last = i + 1 == components.len();
        if is_last {
            if !meta.file_type().is_file() {
                return Err(format!(
                    "Payload path '{rel}' is not a regular file (directories and symlinks are rejected)"
                ));
            }
        } else if !meta.file_type().is_dir() {
            return Err(format!(
                "Payload path component '{component}' of '{rel}' is not a directory"
            ));
        }
    }
    Ok(path)
}

fn verify_source_file(payload_dir: &Path, file: &PayloadFile) -> Result<(), String> {
    let path = checked_source_path(&payload_dir.join(PAYLOAD_FILES_DIR), &file.path)?;
    let (sha, size) = hash_file(&path)?;
    if size != file.size {
        return Err(format!(
            "Payload file '{}' size mismatch: manifest says {} bytes, file is {size} bytes",
            file.path, file.size
        ));
    }
    if sha != file.sha256 {
        return Err(format!(
            "Payload file '{}' SHA-256 mismatch: expected {}, got {sha}",
            file.path, file.sha256
        ));
    }
    Ok(())
}

/// Verify a signed payload manifest that has been read into memory (used by the
/// remote fetch path before any file is downloaded).
pub fn verify_payload_manifest_bytes(
    bytes: &[u8],
    key_dir: &Path,
) -> Result<PayloadManifest, String> {
    if bytes.len() as u64 > MAX_PAYLOAD_MANIFEST_BYTES {
        return Err("Payload manifest is too large".into());
    }
    let manifest: PayloadManifest =
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid payload manifest: {e}"))?;
    validate_payload_manifest(&manifest)?;
    let canonical = manifest.canonical_bytes()?;
    verify_signed_envelope(
        &canonical,
        manifest.signature_hex.as_deref(),
        manifest.public_key_hex.as_deref(),
        key_dir,
    )?;
    Ok(manifest)
}

/// Verify a signed multi-file payload *before anything is written to the
/// installation*.
///
/// Order: schema and path validation, Ed25519 signature + local trust (the same
/// implementation as the single-image path), then every file's size and digest.
/// Nothing is staged until all of it passes.
pub fn verify_payload(payload_dir: &Path, key_dir: &Path) -> Result<PayloadManifest, String> {
    let dir_meta = std::fs::symlink_metadata(payload_dir).map_err(|e| {
        format!(
            "Payload directory {} is not readable: {e}",
            payload_dir.display()
        )
    })?;
    if !dir_meta.file_type().is_dir() {
        return Err("Payload directory must be a directory (not a symlink or file)".into());
    }

    let manifest_path = payload_dir.join(PAYLOAD_MANIFEST_FILE);
    regular_file(&manifest_path)?;
    let manifest_size = std::fs::metadata(&manifest_path)
        .map_err(|e| e.to_string())?
        .len();
    if manifest_size > MAX_PAYLOAD_MANIFEST_BYTES {
        return Err("Payload manifest is too large".into());
    }
    let manifest: PayloadManifest =
        serde_json::from_slice(&std::fs::read(&manifest_path).map_err(|e| e.to_string())?)
            .map_err(|e| format!("Invalid payload manifest: {e}"))?;

    validate_payload_manifest(&manifest)?;

    let canonical = manifest.canonical_bytes()?;
    verify_signed_envelope(
        &canonical,
        manifest.signature_hex.as_deref(),
        manifest.public_key_hex.as_deref(),
        key_dir,
    )?;

    // Boundary: the manifest is signed by a trusted publisher, but no payload
    // file has been read for staging yet.
    crash_point(CrashPoint::AfterManifestSignature);

    let files_dir = payload_dir.join(PAYLOAD_FILES_DIR);
    let files_meta = std::fs::symlink_metadata(&files_dir).map_err(|e| {
        format!(
            "Payload files directory is missing ({}): {e}",
            files_dir.display()
        )
    })?;
    if !files_meta.file_type().is_dir() {
        return Err("Payload 'files' entry must be a real directory (not a symlink)".into());
    }

    for file in &manifest.files {
        verify_source_file(payload_dir, file)?;
    }
    Ok(manifest)
}

// ── Apply ───────────────────────────────────────────────────────────────────

fn new_tree_id(tree_digest: &str) -> String {
    let seq = TREE_SEQ.fetch_add(1, Ordering::Relaxed);
    let prefix = &tree_digest[..16.min(tree_digest.len())];
    format!("{prefix}-{}-{seq}", std::process::id())
}

fn prepare_payload_update(
    payload_dir: &Path,
    install_root: &Path,
    key_dir: &Path,
) -> Result<(PayloadManifest, String, String), String> {
    let manifest = verify_payload(payload_dir, key_dir)?;

    let active = read_active(install_root)?;
    let inactive = other_slot(&active)?;
    if manifest.target_slot != inactive {
        return Err(format!(
            "Payload targets slot {} but the inactive slot is {inactive}",
            manifest.target_slot
        ));
    }

    let running = read_running(install_root)?;
    if manifest.current_image_sha256 != running.image_sha256 {
        return Err(format!(
            "Running image hash does not match the payload's expected current image \
             (running {}, manifest expects {}); refusing to apply",
            running.image_sha256, manifest.current_image_sha256
        ));
    }
    if manifest.rollback_index < running.rollback_index {
        return Err(format!(
            "Anti-rollback violation: manifest rollback_index ({}) is less than running rollback_index ({}); downgrade rejected",
            manifest.rollback_index, running.rollback_index
        ));
    }
    if !manifest.target_device.is_empty()
        && !running.target_device.is_empty()
        && manifest.target_device != running.target_device
    {
        return Err(format!(
            "Target device mismatch: payload is built for '{}', but running device is '{}'",
            manifest.target_device, running.target_device
        ));
    }

    let tree_digest = manifest_tree_digest(&manifest)?;
    let tree_id = new_tree_id(&tree_digest);
    Ok((manifest, tree_digest, tree_id))
}

fn stage_one_file(src: &Path, dest: &Path, mode: u32, uid: u32, gid: u32) -> Result<(), String> {
    let mut reader =
        File::open(src).map_err(|e| format!("Could not open {}: {e}", src.display()))?;
    let mut writer = File::create(dest)
        .map_err(|e| format!("Could not create staged file {}: {e}", dest.display()))?;

    let mut buffer = [0u8; 64 * 1024];
    let mut first_chunk = true;
    loop {
        let n = reader
            .read(&mut buffer)
            .map_err(|e| format!("Could not read {}: {e}", src.display()))?;
        if n == 0 {
            break;
        }
        if first_chunk {
            first_chunk = false;
            // Leave a genuinely half-written file behind at the mid-write crash
            // point, exactly as a power cut would.
            let cut = n / 2;
            writer
                .write_all(&buffer[..cut])
                .map_err(|e| format!("Could not write {}: {e}", dest.display()))?;
            crash_point(CrashPoint::MidFileWrite);
            writer
                .write_all(&buffer[cut..n])
                .map_err(|e| format!("Could not write {}: {e}", dest.display()))?;
        } else {
            writer
                .write_all(&buffer[..n])
                .map_err(|e| format!("Could not write {}: {e}", dest.display()))?;
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        std::fs::set_permissions(dest, std::fs::Permissions::from_mode(mode))
            .map_err(|e| format!("Could not set mode on {}: {e}", dest.display()))?;
        let meta = std::fs::metadata(dest)
            .map_err(|e| format!("Could not stat staged file {}: {e}", dest.display()))?;
        if meta.uid() != uid || meta.gid() != gid {
            std::os::unix::fs::chown(dest, Some(uid), Some(gid)).map_err(|e| {
                format!(
                    "Could not set owner {uid}:{gid} on {}: {e} (apply must run as root to change ownership)",
                    dest.display()
                )
            })?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (mode, uid, gid);
    }

    writer
        .sync_all()
        .map_err(|e| format!("Could not fsync {}: {e}", dest.display()))?;
    crash_point(CrashPoint::AfterFileFsync);
    Ok(())
}

/// Stage every manifest file into the inactive slot and write the journal.
/// The previously committed tree in that slot is untouched.
fn stage_payload(
    payload_dir: &Path,
    install_root: &Path,
    manifest: &PayloadManifest,
    tree_digest: &str,
    tree_id: &str,
) -> Result<(), String> {
    let active = read_active(install_root)?;
    let target = manifest.target_slot.clone();
    let slot = slot_dir(install_root, &target);
    let staging = slot.join(PAYLOAD_STAGING_DIR);

    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .map_err(|e| format!("Could not remove stale staging tree: {e}"))?;
    }
    std::fs::create_dir_all(&staging)
        .map_err(|e| format!("Could not create {}: {e}", staging.display()))?;

    for file in &manifest.files {
        let src = checked_source_path(&payload_dir.join(PAYLOAD_FILES_DIR), &file.path)?;
        let dest = staging.join(&file.path);
        let parent = dest
            .parent()
            .ok_or_else(|| format!("{} has no parent directory", dest.display()))?;
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
        stage_one_file(&src, &dest, file.mode, file.uid, file.gid)?;
    }

    // Files first, then every directory, so the whole staging tree is durable.
    sync_tree(&staging)?;
    sync_dir(&slot)?;
    crash_point(CrashPoint::AfterSlotDirFsync);

    // Verify every digest *after* staging, against the signed manifest. This
    // also closes the verify-then-copy race: source bytes changed between the
    // two passes cannot match here.
    for file in &manifest.files {
        let staged = staging.join(&file.path);
        let (sha, size) = hash_file(&staged)?;
        if size != file.size {
            return Err(format!(
                "Staged payload file '{}' size mismatch: expected {}, got {size}",
                file.path, file.size
            ));
        }
        if sha != file.sha256 {
            return Err(format!(
                "Staged payload file '{}' failed re-verification; aborting",
                file.path
            ));
        }
    }
    let staged_digest = digest_tree(&staging, manifest.format_version)?;
    if staged_digest != tree_digest {
        return Err("Staged payload tree failed re-verification; aborting".into());
    }

    let pending = PendingUpdate {
        from_slot: active,
        target_slot: target,
        version: manifest.version.clone(),
        image_sha256: tree_digest.to_string(),
        format: "payload".into(),
        tree: format!("{TREES_DIR}/{tree_id}"),
    };
    write_file_atomic(
        &install_root.join(PENDING_FILE),
        &serde_json::to_vec(&pending).map_err(|e| e.to_string())?,
    )?;
    crash_point(CrashPoint::AfterJournalWrite);
    Ok(())
}

fn write_running(install_root: &Path, slot: &str, meta: &SlotMeta) -> Result<(), String> {
    let running = RunningState {
        slot: slot.to_string(),
        image_sha256: meta.image_sha256.clone(),
        target_device: meta.target_device.clone(),
        rollback_index: meta.rollback_index,
    };
    write_file_atomic(
        &install_root.join(RUNNING_FILE),
        &serde_json::to_vec(&running).map_err(|e| e.to_string())?,
    )
}

fn commit_payload(
    install_root: &Path,
    manifest: &PayloadManifest,
    tree_digest: &str,
    tree_id: &str,
) -> Result<(), String> {
    let target = manifest.target_slot.clone();
    let slot = slot_dir(install_root, &target);
    let staging = slot.join(PAYLOAD_STAGING_DIR);
    if !staging.is_dir() {
        return Err("No staged payload tree found to commit".into());
    }

    let trees = slot.join(TREES_DIR);
    std::fs::create_dir_all(&trees).map_err(|e| format!("Could not create trees dir: {e}"))?;
    sync_dir(&slot)?;
    let final_tree = trees.join(tree_id);

    crash_point(CrashPoint::BeforeTreeRename);
    std::fs::rename(&staging, &final_tree)
        .map_err(|e| format!("Could not move staged payload tree into slot {target}: {e}"))?;
    sync_dir(&trees)?;
    sync_dir(&slot)?;
    crash_point(CrashPoint::AfterTreeRename);

    let readback = digest_tree(&final_tree, manifest.format_version)?;
    if readback != tree_digest {
        return Err(format!(
            "Destination payload tree read-back verification failed: expected {tree_digest}, got {readback}"
        ));
    }

    let meta = SlotMeta {
        version: manifest.version.clone(),
        image_sha256: tree_digest.to_string(),
        target_device: manifest.target_device.clone(),
        rollback_index: manifest.rollback_index,
        format: "payload".into(),
        tree: format!("{TREES_DIR}/{tree_id}"),
        payload_format_version: manifest.format_version,
    };
    write_file_atomic(
        &slot_meta_path(install_root, &target),
        &serde_json::to_vec(&meta).map_err(|e| e.to_string())?,
    )?;
    sync_dir(&slot)?;

    // The complete tree and its metadata are durable; now the single atomic
    // pointer flip that makes the new system current.
    write_file_atomic(&install_root.join(ACTIVE_FILE), target.as_bytes())?;
    crash_point(CrashPoint::AfterActiveFlip);

    let boot_ctrl = SimulatedBootControl::new(install_root);
    let _ = boot_ctrl.set_active_boot_slot(&target);
    write_running(install_root, &target, &meta)?;

    // Transaction complete; dropping the journal is the commit record.
    let _ = std::fs::remove_file(install_root.join(PENDING_FILE));
    sync_dir(install_root)?;
    clean_unreferenced_trees(install_root, &target);
    crash_point(CrashPoint::AfterJournalCommit);
    Ok(())
}

/// Verify and atomically apply a signed multi-file payload.
pub fn apply_payload(
    payload_dir: &Path,
    install_root: &Path,
    key_dir: &Path,
) -> Result<(), String> {
    let _lock = PackageLock::acquire(install_root)?;
    crate::recover_pending(install_root)?;
    // Boundary: a fetched payload exists on disk; the installation is untouched.
    crash_point(CrashPoint::AfterFetch);

    let (manifest, tree_digest, tree_id) =
        prepare_payload_update(payload_dir, install_root, key_dir)?;
    stage_payload(payload_dir, install_root, &manifest, &tree_digest, &tree_id)?;
    commit_payload(install_root, &manifest, &tree_digest, &tree_id)?;
    eprintln!(
        "[nilupd] Applied multi-file payload {} to slot {} ({} files; previous slot left intact for rollback)",
        manifest.version,
        manifest.target_slot,
        manifest.files.len()
    );
    Ok(())
}

// ── Recovery and slot verification ──────────────────────────────────────────

/// Verify that a slot holds a complete, bootable system and return its
/// metadata. Image slots are checked against the recorded image digest; payload
/// slots are re-hashed as a whole tree.
pub(crate) fn verify_slot_tree(install_root: &Path, slot: &str) -> Result<SlotMeta, String> {
    let meta =
        read_slot_meta(install_root, slot).ok_or_else(|| format!("Slot {slot} has no metadata"))?;
    if meta.tree.is_empty() {
        let image = slot_image_path(install_root, slot);
        let (sha, _) = hash_file(&image)
            .map_err(|e| format!("Slot {slot} image is missing or unreadable: {e}"))?;
        if !meta.image_sha256.is_empty() && sha != meta.image_sha256 {
            return Err(format!(
                "Slot {slot} image does not match its recorded digest"
            ));
        }
        return Ok(meta);
    }

    let tree = slot_dir(install_root, slot).join(&meta.tree);
    let digest = digest_tree(&tree, meta.payload_format_version)
        .map_err(|e| format!("Slot {slot} payload tree {} is incomplete: {e}", meta.tree))?;
    if digest != meta.image_sha256 {
        return Err(format!(
            "Slot {slot} payload tree does not match its recorded digest; refusing to use it"
        ));
    }
    Ok(meta)
}

/// Remove payload trees in `slot` that its committed metadata does not
/// reference. Called after a successful commit and during crash recovery.
pub(crate) fn clean_unreferenced_trees(install_root: &Path, slot: &str) {
    let keep = read_slot_meta(install_root, slot)
        .map(|m| m.tree)
        .unwrap_or_default();
    let trees = slot_dir(install_root, slot).join(TREES_DIR);
    let Ok(entries) = std::fs::read_dir(&trees) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let relative = format!("{TREES_DIR}/{name}");
        if relative != keep {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Repair an interrupted payload transaction.
///
/// * The flip had not happened: the previous slot stays active, staging and
///   unreferenced trees are removed, the journal is dropped by the caller.
/// * The flip happened: the new tree is re-verified and `running.json` is
///   repaired. If the new tree is somehow incomplete, fall back to the previous
///   slot rather than ever pointing the active marker at a half-applied system.
pub(crate) fn recover_interrupted(
    install_root: &Path,
    pending: &PendingUpdate,
    active: Option<&str>,
) -> Result<(), String> {
    if active != Some(pending.target_slot.as_str()) {
        eprintln!(
            "[nilupd] Recovered interrupted payload update; slot {} remains active",
            pending.from_slot
        );
        return Ok(());
    }

    match verify_slot_tree(install_root, &pending.target_slot) {
        Ok(meta) => {
            write_running(install_root, &pending.target_slot, &meta)?;
            let boot_ctrl = SimulatedBootControl::new(install_root);
            let _ = boot_ctrl.set_active_boot_slot(&pending.target_slot);
            sync_dir(install_root)?;
            eprintln!(
                "[nilupd] Recovered completed payload update to slot {}",
                pending.target_slot
            );
            Ok(())
        }
        Err(error) => {
            eprintln!(
                "[nilupd] Active slot {} is incomplete after an interrupted payload update ({error}); falling back to slot {}",
                pending.target_slot, pending.from_slot
            );
            let fallback = verify_slot_tree(install_root, &pending.from_slot).map_err(|e| {
                format!(
                    "Active slot {} is incomplete ({error}) and fallback slot {} is also incomplete ({e}); refusing to guess a bootable slot",
                    pending.target_slot, pending.from_slot
                )
            })?;
            write_file_atomic(
                &install_root.join(ACTIVE_FILE),
                pending.from_slot.as_bytes(),
            )?;
            write_running(install_root, &pending.from_slot, &fallback)?;
            let boot_ctrl = SimulatedBootControl::new(install_root);
            let _ = boot_ctrl.set_active_boot_slot(&pending.from_slot);
            sync_dir(install_root)?;
            eprintln!("[nilupd] Fell back to complete slot {}", pending.from_slot);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crash::{arm_crash_point, CrashPoint};
    use crate::{
        apply_payload as apply, boot_status, initialize_install_root, recover_pending, rollback,
        status, PayloadFile, PayloadManifest,
    };
    use std::panic::AssertUnwindSafe;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "nilupd-payload-{}-{name}-{nanos}",
            std::process::id()
        ))
    }

    struct Fixture {
        root: PathBuf,
        install: PathBuf,
        keys: PathBuf,
        signer: SigningKey,
        initial: Vec<u8>,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn fixture(name: &str) -> Fixture {
        let root = temp_root(name);
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let keys = root.join("keys");
        std::fs::create_dir_all(keys.join("trusted")).unwrap();
        let (signer, verifier) = nilpkg::generate_keypair();
        std::fs::write(
            keys.join("trusted/system.pub"),
            nilpkg::hex::encode(verifier.to_bytes()),
        )
        .unwrap();
        let install = root.join("install");
        let initial = b"initial-system-image".to_vec();
        initialize_install_root(&install, &initial).unwrap();
        Fixture {
            root,
            install,
            keys,
            signer,
            initial,
        }
    }

    const SAMPLE_FILES: &[(&str, &[u8], u32)] = &[
        ("etc/os-release", b"NAME=OnuronOS\nVERSION=2.0\n", 0o644),
        ("system/bin/nilinit", b"#!/bin/false\nnilinit-v2\n", 0o755),
        ("system/lib/libnil.so", b"shared-library-bytes-v2", 0o644),
        ("boot/vmlinuz", b"kernel-image-bytes-v2", 0o644),
    ];

    fn test_owner(path: &Path) -> (u32, u32) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            match std::fs::metadata(path) {
                Ok(meta) => (meta.uid(), meta.gid()),
                Err(_) => (0, 0),
            }
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            (0, 0)
        }
    }

    fn make_payload(
        dir: &Path,
        signer: &SigningKey,
        target_slot: &str,
        current_sha: &str,
        rollback_index: u32,
        files: &[(&str, &[u8], u32)],
    ) -> PayloadManifest {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir.join(PAYLOAD_FILES_DIR)).unwrap();
        let (owner_uid, owner_gid) = test_owner(dir);
        let mut entries = Vec::new();
        for (path, content, mode) in files {
            let dest = dir.join(PAYLOAD_FILES_DIR).join(path);
            std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
            std::fs::write(&dest, content).unwrap();
            entries.push(PayloadFile {
                path: (*path).into(),
                size: content.len() as u64,
                sha256: compute_sha256(content),
                mode: *mode,
                uid: owner_uid,
                gid: owner_gid,
            });
        }
        let mut manifest = PayloadManifest {
            format: PAYLOAD_FORMAT.into(),
            format_version: PAYLOAD_FORMAT_VERSION,
            name: "onuron-system-payload".into(),
            version: "2.0.0".into(),
            target_slot: target_slot.into(),
            current_image_sha256: current_sha.into(),
            target_device: String::new(),
            rollback_index,
            files: entries,
            signature_hex: None,
            public_key_hex: None,
        };
        sign_payload(&mut manifest, signer);
        write_manifest(dir, &manifest);
        manifest
    }

    fn write_manifest(dir: &Path, manifest: &PayloadManifest) {
        std::fs::write(
            dir.join(PAYLOAD_MANIFEST_FILE),
            serde_json::to_vec(manifest).unwrap(),
        )
        .unwrap();
    }

    fn trust(keys: &Path, name: &str, signer: &SigningKey) {
        std::fs::create_dir_all(keys.join("trusted")).unwrap();
        std::fs::write(
            keys.join("trusted").join(format!("{name}.pub")),
            nilpkg::hex::encode(signer.verifying_key().to_bytes()),
        )
        .unwrap();
    }

    fn revoke(keys: &Path, name: &str, signer: &SigningKey) {
        std::fs::create_dir_all(keys.join("revoked")).unwrap();
        std::fs::write(
            keys.join("revoked").join(format!("{name}.pub")),
            nilpkg::hex::encode(signer.verifying_key().to_bytes()),
        )
        .unwrap();
    }

    fn active(fx: &Fixture) -> String {
        std::fs::read_to_string(fx.install.join(ACTIVE_FILE))
            .unwrap()
            .trim()
            .to_string()
    }

    fn bootable_slot(fx: &Fixture, slot: &str) -> SlotMeta {
        let meta = read_slot_meta(&fx.install, slot)
            .unwrap_or_else(|| panic!("slot {slot} has no metadata"));
        let image = slot_image_path(&fx.install, slot);
        if meta.tree.is_empty() {
            assert_eq!(
                hash_file(&image).unwrap().0,
                meta.image_sha256,
                "image slot {slot} is incomplete"
            );
        } else {
            let tree = slot_dir(&fx.install, slot).join(&meta.tree);
            assert_eq!(
                digest_tree(&tree, meta.payload_format_version).unwrap(),
                meta.image_sha256,
                "payload slot {slot} is incomplete"
            );
        }
        meta
    }

    fn apply_ok(fx: &Fixture, payload: &Path) {
        apply(payload, &fx.install, &fx.keys).expect("payload apply should succeed");
    }

    /// Assert that apply stopped at the armed crash point (rather than panicking
    /// for an unrelated reason, which would make the matrix vacuous).
    fn assert_injected_crash(result: std::thread::Result<Result<(), String>>, point: CrashPoint) {
        match result {
            Ok(Ok(())) => panic!("{point:?} did not inject a crash"),
            Ok(Err(error)) => {
                panic!("{point:?} returned an error instead of crashing: {error}")
            }
            Err(payload) => {
                let message = payload
                    .downcast_ref::<&'static str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(|s| s.as_str()))
                    .unwrap_or("");
                assert!(
                    message.contains("nilupd crash injection"),
                    "{point:?}: unexpected panic: {message}"
                );
            }
        }
    }

    #[test]
    fn payload_applies_every_file_and_flips_the_slot() {
        let fx = fixture("apply");
        let payload = fx.root.join("payload");
        let manifest = make_payload(
            &payload,
            &fx.signer,
            "B",
            &compute_sha256(&fx.initial),
            2,
            SAMPLE_FILES,
        );
        let expected_digest = manifest_tree_digest(&manifest).unwrap();

        apply_ok(&fx, &payload);

        assert_eq!(active(&fx), "B");
        let meta = read_slot_meta(&fx.install, "B").unwrap();
        assert_eq!(meta.format, "payload");
        assert_eq!(meta.image_sha256, expected_digest);
        assert!(!meta.tree.is_empty());
        assert!(!fx.install.join(PENDING_FILE).exists());
        assert_eq!(active(&fx), "B");
        assert_eq!(
            std::fs::read(fx.install.join("slots/A/image")).unwrap(),
            fx.initial,
            "the previous slot must stay untouched"
        );

        let tree = slot_dir(&fx.install, "B").join(&meta.tree);
        for (path, content, mode) in SAMPLE_FILES {
            assert_eq!(std::fs::read(tree.join(path)).unwrap(), *content);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let actual = std::fs::metadata(tree.join(path))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777;
                assert_eq!(actual, *mode, "mode of {path}");
            }
        }
        assert_eq!(bootable_slot(&fx, "B").image_sha256, expected_digest);

        let st = status(&fx.install).unwrap();
        assert_eq!(st.active_slot, "B");
        assert_eq!(st.running_format, "payload");
        assert_eq!(st.running_image_sha256, expected_digest);
        assert_eq!(
            st.slots.iter().find(|s| s.slot == "B").unwrap().format,
            "payload"
        );
        assert_eq!(boot_status(&fx.install).unwrap().current_slot, "B");
    }

    #[test]
    fn apply_any_dispatches_the_payload_layout() {
        let fx = fixture("apply-any");
        let payload = fx.root.join("payload");
        make_payload(
            &payload,
            &fx.signer,
            "B",
            &compute_sha256(&fx.initial),
            1,
            SAMPLE_FILES,
        );

        let verified = crate::verify_any(&payload, &fx.keys).unwrap();
        assert_eq!(verified.format(), crate::UpdateFormat::Payload);
        let format = crate::apply_any(&payload, &fx.install, &fx.keys).unwrap();
        assert_eq!(format, crate::UpdateFormat::Payload);
        assert_eq!(active(&fx), "B");
    }

    #[test]
    fn payload_rollback_restores_the_previous_payload_and_is_reversible() {
        let fx = fixture("rollback");
        let v2 = fx.root.join("payload-v2");
        let v3 = fx.root.join("payload-v3");
        let m2 = make_payload(
            &v2,
            &fx.signer,
            "B",
            &compute_sha256(&fx.initial),
            1,
            SAMPLE_FILES,
        );
        apply_ok(&fx, &v2);
        assert_eq!(active(&fx), "B");
        let digest_v2 = manifest_tree_digest(&m2).unwrap();

        let files_v3: &[(&str, &[u8], u32)] = &[
            ("etc/os-release", b"NAME=OnuronOS\nVERSION=3.0\n", 0o644),
            ("system/bin/nilinit", b"nilinit-v3", 0o755),
        ];
        let m3 = make_payload(&v3, &fx.signer, "A", &digest_v2, 2, files_v3);
        apply_ok(&fx, &v3);
        assert_eq!(active(&fx), "A");
        let digest_v3 = manifest_tree_digest(&m3).unwrap();

        rollback(&fx.install).unwrap();
        assert_eq!(active(&fx), "B");
        let meta_b = read_slot_meta(&fx.install, "B").unwrap();
        assert_eq!(meta_b.image_sha256, digest_v2);
        let tree_b = slot_dir(&fx.install, "B").join(&meta_b.tree);
        assert_eq!(
            std::fs::read(tree_b.join("etc/os-release")).unwrap(),
            SAMPLE_FILES[0].1
        );

        // Reversible: flip back to the newer payload slot.
        rollback(&fx.install).unwrap();
        assert_eq!(active(&fx), "A");
        assert_eq!(status(&fx.install).unwrap().running_image_sha256, digest_v3);
        let meta_a = read_slot_meta(&fx.install, "A").unwrap();
        let tree_a = slot_dir(&fx.install, "A").join(&meta_a.tree);
        assert_eq!(
            std::fs::read(tree_a.join("system/bin/nilinit")).unwrap(),
            b"nilinit-v3"
        );
    }

    #[test]
    fn rollback_refuses_a_payload_slot_with_a_corrupted_tree() {
        let fx = fixture("rollback-corrupt");
        let payload = fx.root.join("payload");
        make_payload(
            &payload,
            &fx.signer,
            "B",
            &compute_sha256(&fx.initial),
            1,
            SAMPLE_FILES,
        );
        apply_ok(&fx, &payload);
        assert_eq!(active(&fx), "B");

        // Move back to A, then corrupt the payload tree that rollback would use.
        rollback(&fx.install).unwrap();
        assert_eq!(active(&fx), "A");
        let meta = read_slot_meta(&fx.install, "B").unwrap();
        let tree = slot_dir(&fx.install, "B").join(&meta.tree);
        std::fs::write(tree.join("etc/os-release"), b"corrupt").unwrap();

        let err = rollback(&fx.install).unwrap_err();
        assert!(
            err.contains("does not match") || err.contains("incomplete"),
            "unexpected error: {err}"
        );
        assert_eq!(
            active(&fx),
            "A",
            "a broken payload must never become active"
        );
    }

    // ── rejection paths ────────────────────────────────────────────────────

    #[test]
    fn unsigned_payload_is_rejected() {
        let fx = fixture("unsigned");
        let payload = fx.root.join("payload");
        let mut manifest = make_payload(
            &payload,
            &fx.signer,
            "B",
            &compute_sha256(&fx.initial),
            1,
            SAMPLE_FILES,
        );
        manifest.signature_hex = None;
        manifest.public_key_hex = None;
        write_manifest(&payload, &manifest);

        let err = apply(&payload, &fx.install, &fx.keys).unwrap_err();
        assert!(err.contains("unsigned"), "unexpected error: {err}");
        assert_eq!(active(&fx), "A");
        assert!(!fx.install.join(PENDING_FILE).exists());
    }

    #[test]
    fn payload_tampered_after_signing_has_a_bad_signature() {
        let fx = fixture("bad-signature");
        let payload = fx.root.join("payload");
        let mut manifest = make_payload(
            &payload,
            &fx.signer,
            "B",
            &compute_sha256(&fx.initial),
            1,
            SAMPLE_FILES,
        );
        manifest.version = "9.9.9".into();
        write_manifest(&payload, &manifest);

        let err = verify_payload(&payload, &fx.keys).unwrap_err();
        assert!(
            err.contains("signature verification failed"),
            "unexpected error: {err}"
        );
        assert_eq!(active(&fx), "A");
    }

    #[test]
    fn wrong_publisher_is_rejected() {
        let fx = fixture("wrong-publisher");
        let payload = fx.root.join("payload");
        let (other, _) = nilpkg::generate_keypair();
        make_payload(
            &payload,
            &other,
            "B",
            &compute_sha256(&fx.initial),
            1,
            SAMPLE_FILES,
        );

        let err = apply(&payload, &fx.install, &fx.keys).unwrap_err();
        assert!(err.contains("trusted"), "unexpected error: {err}");
        assert_eq!(active(&fx), "A");
    }

    #[test]
    fn revoked_publisher_is_rejected() {
        let fx = fixture("revoked");
        let payload = fx.root.join("payload");
        let (other, _) = nilpkg::generate_keypair();
        trust(&fx.keys, "other", &other);
        revoke(&fx.keys, "other", &other);
        make_payload(
            &payload,
            &other,
            "B",
            &compute_sha256(&fx.initial),
            1,
            SAMPLE_FILES,
        );

        let err = apply(&payload, &fx.install, &fx.keys).unwrap_err();
        assert!(err.contains("revoked"), "unexpected error: {err}");
        assert_eq!(active(&fx), "A");
    }

    #[test]
    fn tampered_and_truncated_and_missing_files_are_rejected() {
        for case in ["tamper", "truncate", "missing"] {
            let fx = fixture(case);
            let payload = fx.root.join("payload");
            make_payload(
                &payload,
                &fx.signer,
                "B",
                &compute_sha256(&fx.initial),
                1,
                SAMPLE_FILES,
            );
            let victim = payload.join(PAYLOAD_FILES_DIR).join("system/bin/nilinit");
            match case {
                // Same length, different bytes.
                "tamper" => std::fs::write(&victim, b"#!/bin/false\nTAMPERED\n").unwrap(),
                "truncate" => std::fs::write(&victim, b"nilinit").unwrap(),
                "missing" => std::fs::remove_file(&victim).unwrap(),
                _ => unreachable!(),
            }

            let err = apply(&payload, &fx.install, &fx.keys).unwrap_err();
            assert!(
                err.contains("mismatch") || err.contains("missing"),
                "{case}: unexpected error: {err}"
            );
            assert_eq!(active(&fx), "A", "{case}: slot must not flip");
            assert!(
                !slot_dir(&fx.install, "B")
                    .join(PAYLOAD_STAGING_DIR)
                    .exists(),
                "{case}: no staging may survive a rejected update"
            );
        }
    }

    #[test]
    fn path_traversal_absolute_and_duplicate_paths_are_rejected() {
        let cases: &[(&str, Vec<PayloadFile>)] = &[
            (
                "traversal",
                vec![PayloadFile {
                    path: "../escape".into(),
                    size: 1,
                    sha256: compute_sha256(b"x"),
                    mode: 0o644,
                    uid: 0,
                    gid: 0,
                }],
            ),
            (
                "nested-traversal",
                vec![PayloadFile {
                    path: "a/../../escape".into(),
                    size: 1,
                    sha256: compute_sha256(b"x"),
                    mode: 0o644,
                    uid: 0,
                    gid: 0,
                }],
            ),
            (
                "absolute",
                vec![PayloadFile {
                    path: "/etc/passwd".into(),
                    size: 1,
                    sha256: compute_sha256(b"x"),
                    mode: 0o644,
                    uid: 0,
                    gid: 0,
                }],
            ),
            (
                "backslash",
                vec![PayloadFile {
                    path: "a\\b".into(),
                    size: 1,
                    sha256: compute_sha256(b"x"),
                    mode: 0o644,
                    uid: 0,
                    gid: 0,
                }],
            ),
            (
                "duplicate",
                vec![
                    PayloadFile {
                        path: "etc/os-release".into(),
                        size: 1,
                        sha256: compute_sha256(b"x"),
                        mode: 0o644,
                        uid: 0,
                        gid: 0,
                    },
                    PayloadFile {
                        path: "etc/os-release".into(),
                        size: 1,
                        sha256: compute_sha256(b"x"),
                        mode: 0o644,
                        uid: 0,
                        gid: 0,
                    },
                ],
            ),
            (
                "case-duplicate",
                vec![
                    PayloadFile {
                        path: "etc/OS-RELEASE".into(),
                        size: 1,
                        sha256: compute_sha256(b"x"),
                        mode: 0o644,
                        uid: 0,
                        gid: 0,
                    },
                    PayloadFile {
                        path: "etc/os-release".into(),
                        size: 1,
                        sha256: compute_sha256(b"x"),
                        mode: 0o644,
                        uid: 0,
                        gid: 0,
                    },
                ],
            ),
            (
                "file-and-directory",
                vec![
                    PayloadFile {
                        path: "etc".into(),
                        size: 1,
                        sha256: compute_sha256(b"x"),
                        mode: 0o644,
                        uid: 0,
                        gid: 0,
                    },
                    PayloadFile {
                        path: "etc/os-release".into(),
                        size: 1,
                        sha256: compute_sha256(b"x"),
                        mode: 0o644,
                        uid: 0,
                        gid: 0,
                    },
                ],
            ),
        ];

        for (name, files) in cases {
            let fx = fixture(&format!("path-{name}"));
            let payload = fx.root.join("payload");
            std::fs::create_dir_all(payload.join(PAYLOAD_FILES_DIR)).unwrap();
            let mut manifest = PayloadManifest {
                format: PAYLOAD_FORMAT.into(),
                format_version: PAYLOAD_FORMAT_VERSION,
                name: "bad-paths".into(),
                version: "1.0.0".into(),
                target_slot: "B".into(),
                current_image_sha256: compute_sha256(&fx.initial),
                target_device: String::new(),
                rollback_index: 1,
                files: files.clone(),
                signature_hex: None,
                public_key_hex: None,
            };
            sign_payload(&mut manifest, &fx.signer);
            write_manifest(&payload, &manifest);

            let err = apply(&payload, &fx.install, &fx.keys).unwrap_err();
            assert!(
                err.contains("traversal")
                    || err.contains("absolute")
                    || err.contains("backslash")
                    || err.contains("Duplicate")
                    || err.contains("both a file and a directory"),
                "{name}: unexpected error: {err}"
            );
            assert_eq!(active(&fx), "A", "{name}: slot must not flip");
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_payload_file_is_rejected() {
        use std::os::unix::fs::symlink;
        let fx = fixture("symlink");
        let payload = fx.root.join("payload");
        let outside = fx.root.join("outside");
        std::fs::write(&outside, b"outside-the-payload").unwrap();
        std::fs::create_dir_all(payload.join(PAYLOAD_FILES_DIR)).unwrap();
        symlink(&outside, payload.join(PAYLOAD_FILES_DIR).join("evil")).unwrap();

        let mut manifest = PayloadManifest {
            format: PAYLOAD_FORMAT.into(),
            format_version: PAYLOAD_FORMAT_VERSION,
            name: "symlink".into(),
            version: "1.0.0".into(),
            target_slot: "B".into(),
            current_image_sha256: compute_sha256(&fx.initial),
            target_device: String::new(),
            rollback_index: 1,
            files: vec![PayloadFile {
                path: "evil".into(),
                size: 18,
                sha256: compute_sha256(b"outside-the-payload"),
                mode: 0o644,
                uid: 0,
                gid: 0,
            }],
            signature_hex: None,
            public_key_hex: None,
        };
        sign_payload(&mut manifest, &fx.signer);
        write_manifest(&payload, &manifest);

        let err = verify_payload(&payload, &fx.keys).unwrap_err();
        assert!(
            err.contains("not a regular file") || err.contains("symlink"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn unsupported_format_version_is_rejected() {
        let fx = fixture("format-version");
        let payload = fx.root.join("payload");
        let mut manifest = make_payload(
            &payload,
            &fx.signer,
            "B",
            &compute_sha256(&fx.initial),
            1,
            SAMPLE_FILES,
        );
        manifest.format_version = PAYLOAD_FORMAT_VERSION + 1;
        sign_payload(&mut manifest, &fx.signer);
        write_manifest(&payload, &manifest);

        let err = verify_payload(&payload, &fx.keys).unwrap_err();
        assert!(
            err.contains("Unsupported payload format version"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn unsafe_file_modes_are_rejected() {
        for mode in [0o000, 0o200, 0o4755, 0o7777] {
            let fx = fixture(&format!("mode-{mode:o}"));
            let payload = fx.root.join("payload");
            let mut manifest = make_payload(
                &payload,
                &fx.signer,
                "B",
                &compute_sha256(&fx.initial),
                1,
                &[("etc/os-release", b"mode-test", mode)],
            );
            // make_payload only records the mode; rewrite the signed manifest so
            // the rejection is about validation, not a stale signature.
            manifest.files[0].mode = mode;
            sign_payload(&mut manifest, &fx.signer);
            write_manifest(&payload, &manifest);

            let err = verify_payload(&payload, &fx.keys).unwrap_err();
            assert!(
                err.contains("mode"),
                "mode {mode:o}: unexpected error: {err}"
            );
        }
    }

    #[test]
    fn wrong_slot_replay_and_rollback_indices_are_rejected() {
        // Targets the active slot rather than the inactive one.
        {
            let fx = fixture("wrong-slot");
            let payload = fx.root.join("payload");
            make_payload(
                &payload,
                &fx.signer,
                "A",
                &compute_sha256(&fx.initial),
                1,
                SAMPLE_FILES,
            );
            let err = apply(&payload, &fx.install, &fx.keys).unwrap_err();
            assert!(err.contains("inactive slot is B"), "unexpected: {err}");
            assert_eq!(active(&fx), "A");
        }

        // Stale base image digest (replay onto a different system).
        {
            let fx = fixture("stale-base");
            let payload = fx.root.join("payload");
            make_payload(&payload, &fx.signer, "B", &"0".repeat(64), 1, SAMPLE_FILES);
            let err = apply(&payload, &fx.install, &fx.keys).unwrap_err();
            assert!(err.contains("Running image hash"), "unexpected: {err}");
            assert_eq!(active(&fx), "A");
        }

        // Downgrade index below the running one.
        {
            let fx = fixture("downgrade");
            let payload = fx.root.join("payload");
            let mut running = read_running(&fx.install).unwrap();
            running.rollback_index = 5;
            std::fs::write(
                fx.install.join(RUNNING_FILE),
                serde_json::to_vec(&running).unwrap(),
            )
            .unwrap();
            make_payload(
                &payload,
                &fx.signer,
                "B",
                &compute_sha256(&fx.initial),
                4,
                SAMPLE_FILES,
            );
            let err = apply(&payload, &fx.install, &fx.keys).unwrap_err();
            assert!(err.contains("Anti-rollback"), "unexpected: {err}");
            assert_eq!(active(&fx), "A");
        }
    }

    #[test]
    fn ambiguous_or_missing_manifests_are_refused() {
        let fx = fixture("detect");
        let payload = fx.root.join("payload");
        std::fs::create_dir_all(&payload).unwrap();
        assert!(crate::detect_update_format(&payload)
            .unwrap_err()
            .contains("No update manifest"));

        std::fs::write(payload.join("update.json"), b"{}").unwrap();
        std::fs::write(payload.join("payload.json"), b"{}").unwrap();
        assert!(crate::detect_update_format(&payload)
            .unwrap_err()
            .contains("Ambiguous"));
    }

    // ── power-cut matrix ────────────────────────────────────────────────────

    const CRASH_POINTS: [CrashPoint; 10] = [
        CrashPoint::AfterFetch,
        CrashPoint::AfterManifestSignature,
        CrashPoint::MidFileWrite,
        CrashPoint::AfterFileFsync,
        CrashPoint::AfterSlotDirFsync,
        CrashPoint::AfterJournalWrite,
        CrashPoint::BeforeTreeRename,
        CrashPoint::AfterTreeRename,
        CrashPoint::AfterActiveFlip,
        CrashPoint::AfterJournalCommit,
    ];

    #[test]
    fn power_cut_at_every_payload_boundary_recovers_to_a_complete_slot() {
        for point in CRASH_POINTS {
            let fx = fixture(&format!("crash-{point:?}"));
            let payload = fx.root.join("payload");
            let manifest = make_payload(
                &payload,
                &fx.signer,
                "B",
                &compute_sha256(&fx.initial),
                2,
                SAMPLE_FILES,
            );
            let old_digest = compute_sha256(&fx.initial);
            let new_digest = manifest_tree_digest(&manifest).unwrap();

            arm_crash_point(Some(point));
            let caught = std::panic::catch_unwind(AssertUnwindSafe(|| {
                apply(&payload, &fx.install, &fx.keys)
            }));
            arm_crash_point(None);
            assert_injected_crash(caught, point);

            recover_pending(&fx.install)
                .unwrap_or_else(|e| panic!("{point:?}: recovery failed: {e}"));

            assert!(
                !fx.install.join(PENDING_FILE).exists(),
                "{point:?}: journal must be cleared by recovery"
            );
            assert!(
                !slot_dir(&fx.install, "B")
                    .join(PAYLOAD_STAGING_DIR)
                    .exists(),
                "{point:?}: staging tree must be removed by recovery"
            );

            let st = status(&fx.install).unwrap();
            let meta = bootable_slot(&fx, &st.active_slot);
            assert_eq!(
                st.running_image_sha256, meta.image_sha256,
                "{point:?}: running.json does not match the active slot"
            );
            assert_eq!(
                boot_status(&fx.install).unwrap().current_slot,
                st.active_slot,
                "{point:?}: boot control disagrees with the active slot"
            );

            let expected = if st.active_slot == "B" {
                &new_digest
            } else {
                &old_digest
            };
            assert_eq!(
                &meta.image_sha256, expected,
                "{point:?}: recovered system is neither the old nor the new complete system (active {})",
                st.active_slot
            );

            if st.active_slot == "B" {
                let tree = slot_dir(&fx.install, "B").join(&meta.tree);
                for (path, content, _) in SAMPLE_FILES {
                    assert_eq!(
                        std::fs::read(tree.join(path)).unwrap(),
                        *content,
                        "{point:?}: new slot has a missing or mixed file {path}"
                    );
                }
            } else {
                assert_eq!(
                    std::fs::read(fx.install.join("slots/A/image")).unwrap(),
                    fx.initial,
                    "{point:?}: old slot image changed"
                );
            }

            // A subsequent apply and rollback must still work after recovery.
            if st.active_slot == "A" {
                apply_ok(&fx, &payload);
                assert_eq!(active(&fx), "B", "{point:?}: re-apply failed");
                rollback(&fx.install).unwrap();
                assert_eq!(active(&fx), "A", "{point:?}: rollback failed");
            } else {
                rollback(&fx.install).unwrap();
                assert_eq!(active(&fx), "A", "{point:?}: rollback failed");
                apply_ok(&fx, &payload);
                assert_eq!(active(&fx), "B", "{point:?}: re-apply failed");
            }
        }
    }

    #[test]
    fn recovery_falls_back_if_the_active_payload_tree_is_incomplete() {
        let fx = fixture("fallback");
        let payload = fx.root.join("payload");
        make_payload(
            &payload,
            &fx.signer,
            "B",
            &compute_sha256(&fx.initial),
            2,
            SAMPLE_FILES,
        );
        let old_digest = compute_sha256(&fx.initial);

        // Crash after the active pointer moved but before the journal cleared,
        // then simulate the (should not happen) case that the new tree is not
        // intact when recovery runs.
        arm_crash_point(Some(CrashPoint::AfterActiveFlip));
        let caught =
            std::panic::catch_unwind(AssertUnwindSafe(|| apply(&payload, &fx.install, &fx.keys)));
        arm_crash_point(None);
        assert_injected_crash(caught, CrashPoint::AfterActiveFlip);
        assert_eq!(active(&fx), "B");
        assert!(fx.install.join(PENDING_FILE).exists());

        let meta = read_slot_meta(&fx.install, "B").unwrap();
        let tree = slot_dir(&fx.install, "B").join(&meta.tree);
        std::fs::write(tree.join("etc/os-release"), b"damaged-after-flip").unwrap();

        recover_pending(&fx.install).unwrap();

        assert!(!fx.install.join(PENDING_FILE).exists());
        let st = status(&fx.install).unwrap();
        assert_eq!(st.active_slot, "A", "must fall back, never boot a mix");
        assert_eq!(st.running_image_sha256, old_digest);
        assert_eq!(boot_status(&fx.install).unwrap().current_slot, "A");
        assert_eq!(
            std::fs::read(fx.install.join("slots/A/image")).unwrap(),
            fx.initial
        );

        // The installation remains usable: a fresh apply completes.
        apply_ok(&fx, &payload);
        assert_eq!(active(&fx), "B");
    }

    #[test]
    fn v2_digest_covers_mode_and_owner() {
        let mut manifest = PayloadManifest {
            format: PAYLOAD_FORMAT.into(),
            format_version: 2,
            name: "digest".into(),
            version: "1".into(),
            target_slot: "B".into(),
            current_image_sha256: String::new(),
            target_device: String::new(),
            rollback_index: 1,
            files: vec![PayloadFile {
                path: "system/bin/tool".into(),
                size: 3,
                sha256: compute_sha256(b"abc"),
                mode: 0o644,
                uid: 0,
                gid: 0,
            }],
            signature_hex: None,
            public_key_hex: None,
        };
        let base = manifest_tree_digest(&manifest).unwrap();

        manifest.files[0].mode = 0o755;
        let mode_changed = manifest_tree_digest(&manifest).unwrap();
        assert_ne!(base, mode_changed, "v2 digest must cover mode");

        manifest.files[0].mode = 0o644;
        manifest.files[0].uid = 1000;
        let uid_changed = manifest_tree_digest(&manifest).unwrap();
        assert_ne!(base, uid_changed, "v2 digest must cover uid");
    }

    #[test]
    fn v1_digest_keeps_the_legacy_meaning() {
        let mut manifest = PayloadManifest {
            format: PAYLOAD_FORMAT.into(),
            format_version: 1,
            name: "digest-v1".into(),
            version: "1".into(),
            target_slot: "B".into(),
            current_image_sha256: String::new(),
            target_device: String::new(),
            rollback_index: 1,
            files: vec![PayloadFile {
                path: "etc/os-release".into(),
                size: 3,
                sha256: compute_sha256(b"abc"),
                mode: 0o644,
                uid: 0,
                gid: 0,
            }],
            signature_hex: None,
            public_key_hex: None,
        };
        let base = manifest_tree_digest(&manifest).unwrap();
        manifest.files[0].mode = 0o755;
        manifest.files[0].uid = 1000;
        assert_eq!(
            base,
            manifest_tree_digest(&manifest).unwrap(),
            "v1 digests must not change meaning"
        );
    }

}
