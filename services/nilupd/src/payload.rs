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
// permission bits. Format v2 adds ownership (uid/gid); format v3 adds file
// xattrs, directory entries with mode/owner/xattrs, and covers all of it in the
// tree digest. v1/v2 manifests keep their old digest and canonical bytes.
// Path traversal, absolute paths, duplicate paths, a path that is both a file
// and a directory, a file/directory collision, an undeclared parent directory
// in v3, and symlinked payload files are rejected before anything is staged.
//
// Apply is transactional:
//
//   1. verify every manifest/file digest against the signed manifest;
//   2. stage all directories, files and metadata under
//      `slots/<target>/.root.staging`;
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
// Limits are recorded in docs/adr/0021-multi-file-update-payload.md,
// docs/adr/0024-payload-format-v2-metadata.md and
// docs/adr/0025-payload-format-v3-metadata.md.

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
pub const PAYLOAD_FORMAT_VERSION: u32 = 3;

pub(crate) const PAYLOAD_MANIFEST_FILE: &str = "payload.json";
pub(crate) const PAYLOAD_FILES_DIR: &str = "files";
pub(crate) const PAYLOAD_STAGING_DIR: &str = ".root.staging";
pub(crate) const TREES_DIR: &str = "trees";

/// The signed manifest is larger than the single-image one because it lists
/// every file, but it is still bounded before parsing.
pub(crate) const MAX_PAYLOAD_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PAYLOAD_FILES: usize = 4096;
const MAX_PAYLOAD_DIRECTORIES: usize = 4096;
const MAX_PAYLOAD_TOTAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 1024;

/// v3 xattrs are bounded before anything is written. The Linux limits are
/// 255 bytes for a name and 64 KiB for a value; the count bound is ours.
pub const MAX_XATTRS_PER_ENTRY: usize = 32;
pub const MAX_XATTR_NAME_BYTES: usize = 255;
pub const MAX_XATTR_VALUE_BYTES: usize = 64 * 1024;

/// The only xattr namespaces v3 carries. Capabilities and POSIX ACLs are
/// ordinary xattrs here — there is no second encoding for them.
///
/// `security.selinux` is deliberately **not** in this set: a label is only
/// meaningful with a matching policy, the kernel refuses the write without
/// one, and a fresh file gets a label from the filesystem anyway. Carrying
/// labels needs its own policy decision (ADR-0025).
pub const USER_XATTR_PREFIX: &str = "user.";
pub const CAPABILITY_XATTR: &str = "security.capability";
pub const POSIX_ACL_ACCESS_XATTR: &str = "system.posix_acl_access";
pub const POSIX_ACL_DEFAULT_XATTR: &str = "system.posix_acl_default";

static TREE_SEQ: AtomicU64 = AtomicU64::new(1);

/// One extended attribute, as a name plus the raw value bytes in lower-case
/// hex. POSIX ACLs (`system.posix_acl_*`) and file capabilities
/// (`security.capability`) use this same encoding.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PayloadXattr {
    pub name: String,
    /// Lower-case hex of the raw value bytes; empty for a zero-length value.
    pub value: String,
}

/// One directory in a v3 payload. v3 requires an entry for every directory in
/// the tree, so the digest of the manifest and the digest of the staged tree
/// enumerate the same set.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PayloadDirectory {
    /// Relative path using `/` separators, e.g. `system/bin`.
    pub path: String,
    /// Permission bits (0o000–0o777, owner read+search required).
    pub mode: u32,
    #[serde(default)]
    pub uid: u32,
    #[serde(default)]
    pub gid: u32,
    /// Sorted by name; applied after the directory's files are staged so a
    /// default ACL cannot silently rewrite the children.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub xattrs: Vec<PayloadXattr>,
}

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
    /// v3 extended attributes (name + hex value), sorted by name. Skipped in
    /// serialization when empty so a v1/v2 manifest's canonical signature
    /// bytes do not change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub xattrs: Vec<PayloadXattr>,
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
    /// Every directory in the payload (v3). Empty and omitted for v1/v2 so
    /// old manifests keep their exact canonical bytes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub directories: Vec<PayloadDirectory>,
    /// Hex Ed25519 signature over the canonical manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_hex: Option<String>,
    /// Hex Ed25519 publisher key; must be in the local trust store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key_hex: Option<String>,
    /// Boot content digest (ADR-0046 slice 2): the boot-manifest
    /// content digest over this payload's tree, covered by the
    /// signature when present. Skipped in canonical bytes when
    /// `None` so pre-slice manifests keep their exact signed bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_content_digest: Option<String>,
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

// ── Path, xattr and manifest validation ─────────────────────────────────────

/// Namespaces v3 carries. `trusted.*` (overlay/immutable attributes) and
/// `security.selinux` (policy-specific) are rejected rather than attempted.
fn xattr_name_is_supported(name: &str) -> bool {
    name.starts_with(USER_XATTR_PREFIX)
        || name == CAPABILITY_XATTR
        || name == POSIX_ACL_ACCESS_XATTR
        || name == POSIX_ACL_DEFAULT_XATTR
}

/// Reject an xattr the schema does not own, or a name the kernel could not
/// accept. Keeping the set closed is what makes the digest stable across
/// hosts: a filesystem-assigned `security.selinux` label never enters it.
fn validate_xattr_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Payload xattr name is empty".into());
    }
    if name.len() > MAX_XATTR_NAME_BYTES {
        return Err(format!(
            "Payload xattr name '{}' is longer than {MAX_XATTR_NAME_BYTES} bytes",
            truncate_for_error(name)
        ));
    }
    if !name.is_ascii() {
        return Err(format!(
            "Payload xattr name '{}' is not ASCII",
            truncate_for_error(name)
        ));
    }
    if name.contains('/') || name.contains('\0') {
        return Err(format!(
            "Payload xattr name '{}' contains a forbidden byte",
            truncate_for_error(name)
        ));
    }
    if name
        .chars()
        .any(|c| c.is_ascii_control() || c.is_ascii_whitespace())
    {
        return Err(format!(
            "Payload xattr name '{}' contains whitespace or a control character",
            truncate_for_error(name)
        ));
    }
    if !xattr_name_is_supported(name) {
        return Err(format!(
            "Payload xattr '{}' is not a supported name (allowed: 'user.*', '{CAPABILITY_XATTR}', '{POSIX_ACL_ACCESS_XATTR}', '{POSIX_ACL_DEFAULT_XATTR}')",
            truncate_for_error(name)
        ));
    }
    if name == USER_XATTR_PREFIX {
        return Err("Payload xattr name 'user.' has no attribute name after the namespace".into());
    }
    Ok(())
}

fn truncate_for_error(name: &str) -> String {
    // A rejected name may be non-ASCII or huge; never slice at a non-boundary.
    name.chars().take(96).collect()
}

fn validate_xattrs(owner: &str, xattrs: &[PayloadXattr]) -> Result<(), String> {
    if xattrs.len() > MAX_XATTRS_PER_ENTRY {
        return Err(format!(
            "Payload path '{owner}' lists {} xattrs; the limit is {MAX_XATTRS_PER_ENTRY}",
            xattrs.len()
        ));
    }
    let mut seen: HashSet<&str> = HashSet::new();
    for xattr in xattrs {
        validate_xattr_name(&xattr.name)?;
        if xattr.value.len() > MAX_XATTR_VALUE_BYTES * 2 {
            return Err(format!(
                "Payload xattr '{}' on '{owner}' is larger than {MAX_XATTR_VALUE_BYTES} bytes",
                truncate_for_error(&xattr.name)
            ));
        }
        if xattr.value.len() % 2 != 0 {
            return Err(format!(
                "Payload xattr '{}' on '{owner}' has an odd-length hex value",
                truncate_for_error(&xattr.name)
            ));
        }
        if !xattr
            .value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(format!(
                "Payload xattr '{}' on '{owner}' must be lower-case hex",
                truncate_for_error(&xattr.name)
            ));
        }
        if !seen.insert(xattr.name.as_str()) {
            return Err(format!(
                "Payload path '{owner}' lists xattr '{}' more than once",
                truncate_for_error(&xattr.name)
            ));
        }
    }
    Ok(())
}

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
    if let Some(digest) = &manifest.boot_content_digest {
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "Payload boot content digest '{digest}' is not a SHA-256 hex digest"
            ));
        }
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
    if manifest.directories.len() > MAX_PAYLOAD_DIRECTORIES {
        return Err(format!(
            "Payload lists {} directories; the limit is {MAX_PAYLOAD_DIRECTORIES}",
            manifest.directories.len()
        ));
    }
    // v1/v2 predate directories and xattrs. Accepting either on an old
    // manifest would apply metadata its digest does not cover, so reject it
    // instead of silently widening what a v2 signature means.
    if manifest.format_version < 3 {
        if !manifest.directories.is_empty() {
            return Err(format!(
                "Payload format version {} cannot carry directory entries; v3 is required",
                manifest.format_version
            ));
        }
        if manifest.files.iter().any(|f| !f.xattrs.is_empty()) {
            return Err(format!(
                "Payload format version {} cannot carry file xattrs; v3 is required",
                manifest.format_version
            ));
        }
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
        validate_xattrs(&file.path, &file.xattrs)?;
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

    // ── Directory entries (v3) ────────────────────────────────────────────
    let mut dir_keys: HashSet<String> = HashSet::new();
    for directory in &manifest.directories {
        validate_relative_path(&directory.path)?;
        if directory.mode > 0o777 {
            return Err(format!(
                "Payload directory '{}' has invalid mode {:#o} (only 0o000–0o777 are allowed)",
                directory.path, directory.mode
            ));
        }
        // The staged tree must stay traversable for the post-staging re-hash.
        if directory.mode & 0o500 != 0o500 {
            return Err(format!(
                "Payload directory '{}' mode {:#o} must include owner-read and owner-search (0o500) for verification",
                directory.path, directory.mode
            ));
        }
        validate_xattrs(&directory.path, &directory.xattrs)?;
        let key = directory.path.to_ascii_lowercase();
        if seen.contains(&key) || !dir_keys.insert(key) {
            return Err(format!(
                "Payload path '{}' is listed as both a file and a directory, or twice",
                directory.path
            ));
        }
        // A file can never be an ancestor directory of a listed directory.
        let mut prefix = String::new();
        for component in directory.path.split('/') {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(component);
            if seen.contains(&prefix.to_ascii_lowercase()) {
                return Err(format!(
                    "Payload path '{prefix}' is both a file and a directory prefix of '{}'",
                    directory.path
                ));
            }
        }
    }

    if manifest.format_version >= 3 {
        // Every directory in the staged tree must be declared, otherwise the
        // tree digest would include an entry the signed manifest does not.
        for file in &manifest.files {
            require_declared_ancestors("file", &file.path, &dir_keys)?;
        }
        for directory in &manifest.directories {
            require_declared_ancestors("directory", &directory.path, &dir_keys)?;
        }
    }
    Ok(())
}

/// v3 requires a `directories` entry for every non-root directory in the tree
/// (parent before child), so `digest_tree` sees exactly the signed set.
fn require_declared_ancestors(
    kind: &str,
    path: &str,
    dir_keys: &HashSet<String>,
) -> Result<(), String> {
    let mut prefix = String::new();
    for component in path.split('/') {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(component);
        if prefix.len() == path.len() {
            break;
        }
        if !dir_keys.contains(&prefix.to_ascii_lowercase()) {
            return Err(format!(
                "Payload {kind} '{path}' requires a directory entry for '{prefix}' (v3 payloads must list every directory)"
            ));
        }
    }
    Ok(())
}

/// Validate a manifest's schema, paths, xattr bounds and limits without reading
/// any payload file. Used by `nilup payload-pack` so it cannot sign a payload
/// the device would reject.
pub fn validate_payload(manifest: &PayloadManifest) -> Result<(), String> {
    validate_payload_manifest(manifest)
}

/// Top-level directories the boot-manifest digest never measures
/// (mirrors `EXCLUDED_TOPDIRS` in nilinit's `boot_manifest.rs`).
const BOOT_DIGEST_EXCLUDED_TOPDIRS: &[&str] = &["proc", "sys", "dev", "run", "tmp", "data", "root"];
/// Boot-manifest files inside the tree, never measured.
const BOOT_DIGEST_MANIFEST_REL: &str = "etc/nilos/boot-manifest.json";
const BOOT_DIGEST_SIG_REL: &str = "etc/nilos/boot-manifest.sig";

/// Content digest over a payload tree with the exact boot-manifest
/// algorithm (ADR-0046 slice 1): sorted relative paths, `D <rel>`
/// dirs, `F <rel> <size> <sha256>` files, `L <rel> <target>`
/// symlinks; excluded top-level dirs and the boot-manifest files
/// themselves are skipped. Must stay byte-identical to
/// `nilinit::boot_manifest::content_digest` and to
/// `boot_content_digest` in `build/mkinitramfs.py` — the digest
/// nilinit verifies at boot is the digest recorded here at apply
/// (ADR-0046 slice 2), so the three implementations are one spec.
pub fn boot_content_digest(tree: &Path) -> Result<String, String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    collect_boot_digest(tree, "", &mut entries)?;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let joined: String = entries.into_iter().map(|(_, line)| line).collect();
    Ok(compute_sha256(joined.as_bytes()))
}

fn collect_boot_digest(
    root: &Path,
    rel: &str,
    out: &mut Vec<(String, String)>,
) -> Result<(), String> {
    let dir = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let read = std::fs::read_dir(&dir).map_err(|e| format!("read_dir {rel}: {e}"))?;
    let mut names: Vec<String> = read
        .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect();
    names.sort();
    for name in names {
        let child = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        if rel.is_empty() && BOOT_DIGEST_EXCLUDED_TOPDIRS.contains(&name.as_str()) {
            continue;
        }
        if child == BOOT_DIGEST_MANIFEST_REL || child == BOOT_DIGEST_SIG_REL {
            continue;
        }
        let path = root.join(&child);
        let md = std::fs::symlink_metadata(&path).map_err(|e| format!("stat {child}: {e}"))?;
        let ft = md.file_type();
        if ft.is_symlink() {
            let target = std::fs::read_link(&path)
                .map_err(|e| format!("readlink {child}: {e}"))?
                .to_string_lossy()
                .into_owned();
            out.push((child.clone(), format!("L {child} {target}\n")));
        } else if ft.is_dir() {
            out.push((child.clone(), format!("D {child}\n")));
            collect_boot_digest(root, &child, out)?;
        } else if ft.is_file() {
            let (sha, size) = hash_file(&path).map_err(|e| format!("hash {child}: {e}"))?;
            out.push((child.clone(), format!("F {child} {size} {sha}\n")));
        }
        // Other types are not measured content — same exclusion as nilinit.
    }
    Ok(())
}

/// Test-only newc writer mirroring mkinitramfs's `CpioWriter` byte
/// layout (070701, 4-byte pads, TRAILER + 512 pad), so reader tests
/// exercise the producer's exact format.
#[cfg(test)]
pub(crate) fn build_test_cpio(entries: &[(&str, u32, &[u8])]) -> Vec<u8> {
    fn push_entry(out: &mut Vec<u8>, name: &str, mode: u32, data: &[u8], ino: u32) {
        let mut name_bytes = name.as_bytes().to_vec();
        name_bytes.push(0);
        let header = format!(
            "070701{ino:08X}{mode:08X}{0:08X}{0:08X}{1:08X}6553F100{:08X}{0:08X}{0:08X}{0:08X}{0:08X}{:08X}{0:08X}",
            data.len(),
            name_bytes.len()
        );
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(&name_bytes);
        let name_pad = (4 - ((110 + name_bytes.len()) % 4)) % 4;
        out.extend(std::iter::repeat_n(0, name_pad));
        out.extend_from_slice(data);
        let data_pad = (4 - (data.len() % 4)) % 4;
        out.extend(std::iter::repeat_n(0, data_pad));
    }
    let mut out = Vec::new();
    let mut ino = 1u32;
    for (name, mode, data) in entries {
        push_entry(&mut out, name, *mode, data, ino);
        ino += 1;
    }
    push_entry(&mut out, "TRAILER!!!", 0, b"", ino);
    let pad = (512 - (out.len() % 512)) % 512;
    out.extend(std::iter::repeat_n(0, pad));
    out
}

/// Upper bound on decompressed image size for boot-digest binding.
/// Real initramfs trees decompress to ~100 MiB; the cap only stops a
/// zip-bomb-style gzip from exhausting device memory.
const MAX_DECOMPRESSED_IMAGE_BYTES: u64 = 1024 * 1024 * 1024;

/// Boot content digest of a gzip'd newc cpio image (the single-image
/// update format): gunzip (bounded), then digest the archive entries
/// with the boot-manifest algorithm. Entry names are normalized
/// (leading `./` stripped); device/socket/fifo entries are skipped,
/// matching the live-tree walk in `boot_content_digest`.
pub fn boot_digest_of_cpio_gz(data: &[u8]) -> Result<String, String> {
    use std::io::Read as _;
    let mut dec = flate2::read::GzDecoder::new(data);
    let mut raw = Vec::new();
    dec.by_ref()
        .take(MAX_DECOMPRESSED_IMAGE_BYTES)
        .read_to_end(&mut raw)
        .map_err(|e| format!("gunzip image: {e}"))?;
    let mut extra = [0u8; 1];
    if dec
        .read(&mut extra)
        .map_err(|e| format!("gunzip image: {e}"))?
        > 0
    {
        return Err(format!(
            "decompressed image exceeds {MAX_DECOMPRESSED_IMAGE_BYTES} bytes"
        ));
    }
    boot_digest_of_cpio(&raw)
}

fn boot_digest_of_cpio(raw: &[u8]) -> Result<String, String> {
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut offset = 0usize;
    loop {
        let header = raw
            .get(offset..offset + 110)
            .ok_or("truncated cpio header")?;
        if &header[..6] != b"070701" {
            return Err("bad cpio magic (expected 070701 newc)".into());
        }
        let field = |i: usize| -> Result<u32, String> {
            let s = std::str::from_utf8(&header[6 + i * 8..6 + (i + 1) * 8])
                .map_err(|_| "cpio header is not ascii")?;
            u32::from_str_radix(s.trim(), 16).map_err(|_| "bad cpio header field".to_string())
        };
        let mode = field(1)?;
        let filesize = field(6)? as usize;
        let namesize = field(11)? as usize;
        if namesize == 0 {
            return Err("cpio entry with empty name".into());
        }
        let name_start = offset + 110;
        let name_end = name_start
            .checked_add(namesize)
            .ok_or("cpio name overflow")?;
        let name_bytes = raw.get(name_start..name_end).ok_or("truncated cpio name")?;
        let name = String::from_utf8_lossy(name_bytes)
            .split('\0')
            .next()
            .unwrap_or_default()
            .to_string();
        if name == "TRAILER!!!" {
            break;
        }
        let data_start = name_end + ((4 - ((110 + namesize) % 4)) % 4);
        let data_end = data_start
            .checked_add(filesize)
            .ok_or("cpio data overflow")?;
        let data = raw.get(data_start..data_end).ok_or("truncated cpio data")?;
        let rel = name.trim_start_matches("./").to_string();
        if !rel.is_empty() && rel != "." {
            let top = rel.split('/').next().unwrap_or("");
            let excluded = BOOT_DIGEST_EXCLUDED_TOPDIRS.contains(&top)
                || rel == BOOT_DIGEST_MANIFEST_REL
                || rel == BOOT_DIGEST_SIG_REL;
            if !excluded {
                match mode & 0o170000 {
                    0o040000 => entries.push((rel.clone(), format!("D {rel}\n"))),
                    0o100000 => entries.push((
                        rel.clone(),
                        format!("F {rel} {filesize} {}\n", compute_sha256(data)),
                    )),
                    0o120000 => entries.push((
                        rel.clone(),
                        format!("L {rel} {}\n", String::from_utf8_lossy(data)),
                    )),
                    _ => {} // devices/sockets/fifos are not measured content
                }
            }
        }
        offset = data_end + ((4 - (filesize % 4)) % 4);
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let joined: String = entries.into_iter().map(|(_, line)| line).collect();
    Ok(compute_sha256(joined.as_bytes()))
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

#[derive(Serialize)]
struct XattrDigest<'a> {
    name: &'a str,
    value: &'a str,
}

#[derive(Serialize)]
struct DigestEntryV3File<'a> {
    path: &'a str,
    size: u64,
    sha256: &'a str,
    mode: u32,
    uid: u32,
    gid: u32,
    xattrs: Vec<XattrDigest<'a>>,
}

#[derive(Serialize)]
struct DigestEntryV3Dir<'a> {
    path: &'a str,
    mode: u32,
    uid: u32,
    gid: u32,
    xattrs: Vec<XattrDigest<'a>>,
}

#[derive(Serialize)]
struct DigestV3<'a> {
    files: Vec<DigestEntryV3File<'a>>,
    directories: Vec<DigestEntryV3Dir<'a>>,
}

fn sorted_xattr_digests(xattrs: &[PayloadXattr]) -> Vec<XattrDigest<'_>> {
    let mut refs: Vec<&PayloadXattr> = xattrs.iter().collect();
    refs.sort_unstable_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    refs.into_iter()
        .map(|x| XattrDigest {
            name: &x.name,
            value: &x.value,
        })
        .collect()
}

/// Digest over the manifest's file list (and, for v3, its directory list),
/// sorted by path.
///
/// v1 deliberately excluded mode so the digest was identical on Unix and
/// Windows. v2 includes mode/uid/gid so a post-signature mode or owner change
/// is detected. v3 adds xattrs and directory entries, and hashes a JSON object
/// (`{"files":…,"directories":…}`) instead of a bare array, so a v3 digest can
/// never collide with a v2 one. v1/v2 payloads are still accepted and keep
/// their old digest exactly.
fn digest_file_list(
    files: &[PayloadFile],
    directories: &[PayloadDirectory],
    format_version: u32,
) -> Result<String, String> {
    let bytes = if format_version >= 3 {
        let mut file_entries: Vec<DigestEntryV3File<'_>> = files
            .iter()
            .map(|f| DigestEntryV3File {
                path: &f.path,
                size: f.size,
                sha256: &f.sha256,
                mode: f.mode,
                uid: f.uid,
                gid: f.gid,
                xattrs: sorted_xattr_digests(&f.xattrs),
            })
            .collect();
        file_entries.sort_unstable_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
        let mut dir_entries: Vec<DigestEntryV3Dir<'_>> = directories
            .iter()
            .map(|d| DigestEntryV3Dir {
                path: &d.path,
                mode: d.mode,
                uid: d.uid,
                gid: d.gid,
                xattrs: sorted_xattr_digests(&d.xattrs),
            })
            .collect();
        dir_entries.sort_unstable_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
        serde_json::to_vec(&DigestV3 {
            files: file_entries,
            directories: dir_entries,
        })
    } else if format_version == 2 {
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
    digest_file_list(
        &manifest.files,
        &manifest.directories,
        manifest.format_version,
    )
}

fn walk_tree(
    base: &Path,
    dir: &Path,
    format_version: u32,
    files: &mut Vec<PayloadFile>,
    directories: &mut Vec<PayloadDirectory>,
) -> Result<(), String> {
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
        let rel = path
            .strip_prefix(base)
            .map_err(|_| format!("{} is outside the payload tree", path.display()))?
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if file_type.is_dir() {
            if format_version >= 3 {
                let (mode, uid, gid) = path_metadata(&path);
                directories.push(PayloadDirectory {
                    path: rel,
                    mode,
                    uid,
                    gid,
                    xattrs: read_xattrs(&path)?,
                });
            }
            walk_tree(base, &path, format_version, files, directories)?;
        } else if file_type.is_file() {
            let (sha256, size) = hash_file(&path)?;
            let (mode, uid, gid) = path_metadata(&path);
            files.push(PayloadFile {
                path: rel,
                size,
                sha256,
                mode,
                uid,
                gid,
                xattrs: if format_version >= 3 {
                    read_xattrs(&path)?
                } else {
                    Vec::new()
                },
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

/// Digest of an on-disk tree, using the same canonical lists as the manifest.
/// Missing, extra, truncated, modified or symlinked entries all change the
/// result. For v3 the tree digest also covers directory modes/owners/xattrs.
fn digest_tree(root: &Path, format_version: u32) -> Result<String, String> {
    let mut files = Vec::new();
    let mut directories = Vec::new();
    walk_tree(root, root, format_version, &mut files, &mut directories)?;
    digest_file_list(&files, &directories, format_version)
}

#[cfg(unix)]
fn path_metadata(path: &Path) -> (u32, u32, u32) {
    use std::os::unix::fs::MetadataExt;
    match std::fs::metadata(path) {
        Ok(meta) => (meta.mode() & 0o777, meta.uid(), meta.gid()),
        Err(_) => (0o644, 0, 0),
    }
}

#[cfg(not(unix))]
fn path_metadata(_path: &Path) -> (u32, u32, u32) {
    (0o644, 0, 0)
}

// ── Extended attributes ─────────────────────────────────────────────────────

/// Decode a schema xattr value, or explain why it cannot be used.
fn xattr_value_bytes(xattr: &PayloadXattr) -> Result<Vec<u8>, String> {
    hex::decode(&xattr.value).map_err(|e| {
        format!(
            "Payload xattr '{}' has an invalid hex value: {e}",
            truncate_for_error(&xattr.name)
        )
    })
}

/// Read the xattrs v3 owns. Anything outside the supported set (including a
/// filesystem-assigned `security.selinux` label) is ignored, so the digest is
/// stable across hosts with different policies.
///
/// A filesystem that reports `ENOTSUP`/`ENOSYS` yields an empty list; a payload
/// that requires xattrs would already have failed at `setxattr`, and a payload
/// without xattrs compares equal. Nothing else is skipped.
#[cfg(unix)]
pub fn read_xattrs(path: &Path) -> Result<Vec<PayloadXattr>, String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("Path {} contains a NUL byte", path.display()))?;
    let Some(names) = list_xattr_names(&c_path, path)? else {
        return Ok(Vec::new());
    };

    let mut found = Vec::new();
    for name in names {
        if !xattr_name_is_supported(&name) {
            continue;
        }
        let c_name = CString::new(name.as_str())
            .map_err(|_| format!("xattr name '{name}' contains a NUL byte"))?;
        let value = read_one_xattr(&c_path, &c_name, path, &name)?;
        found.push(PayloadXattr {
            name,
            value: hex::encode(value),
        });
    }
    found.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    Ok(found)
}

#[cfg(unix)]
fn read_one_xattr(
    c_path: &std::ffi::CString,
    c_name: &std::ffi::CString,
    path: &Path,
    name: &str,
) -> Result<Vec<u8>, String> {
    loop {
        let size =
            unsafe { libc::getxattr(c_path.as_ptr(), c_name.as_ptr(), std::ptr::null_mut(), 0) };
        if size < 0 {
            return Err(format!(
                "Could not read xattr '{name}' on {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
        if size == 0 {
            return Ok(Vec::new());
        }
        let mut value = vec![0u8; size as usize];
        let n = unsafe {
            libc::getxattr(
                c_path.as_ptr(),
                c_name.as_ptr(),
                value.as_mut_ptr() as *mut libc::c_void,
                value.len(),
            )
        };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ERANGE) {
                continue;
            }
            return Err(format!(
                "Could not read xattr '{name}' on {}: {err}",
                path.display()
            ));
        }
        value.truncate(n as usize);
        return Ok(value);
    }
}

/// Capture pack-time xattrs from a source path.
///
/// `user.*` is captured always. `security.capability` and the POSIX ACLs are
/// captured only when the kernel lets this process read them (they need
/// privileges a non-root packer usually lacks); an unreadable privileged name
/// is skipped, never invented. A filesystem without xattr support yields an
/// empty list.
#[cfg(unix)]
pub fn capture_source_xattrs(path: &Path) -> Result<Vec<PayloadXattr>, String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("Path {} contains a NUL byte", path.display()))?;
    let names = match list_xattr_names(&c_path, path)? {
        Some(names) => names,
        None => return Ok(Vec::new()),
    };
    let mut found = Vec::new();
    for name in names {
        if !xattr_name_is_supported(&name) {
            continue;
        }
        let privileged = !name.starts_with(USER_XATTR_PREFIX);
        let c_name = match CString::new(name.as_str()) {
            Ok(c) => c,
            Err(_) => continue,
        };
        match read_one_xattr(&c_path, &c_name, path, &name) {
            Ok(value) => found.push(PayloadXattr {
                name,
                value: hex::encode(value),
            }),
            Err(_) if privileged => continue,
            Err(e) => return Err(e),
        }
    }
    found.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    Ok(found)
}

#[cfg(unix)]
fn list_xattr_names(
    c_path: &std::ffi::CString,
    path: &Path,
) -> Result<Option<Vec<String>>, String> {
    loop {
        let size = unsafe { libc::listxattr(c_path.as_ptr(), std::ptr::null_mut(), 0) };
        if size < 0 {
            let err = std::io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::ENOTSUP) | Some(libc::ENOSYS) => Ok(None),
                _ => Err(format!(
                    "Could not list xattrs on {}: {err}",
                    path.display()
                )),
            };
        }
        if size == 0 {
            return Ok(Some(Vec::new()));
        }
        let mut buf = vec![0u8; size as usize];
        let n = unsafe {
            libc::listxattr(
                c_path.as_ptr(),
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
            )
        };
        if n < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ERANGE) {
                continue;
            }
            return match err.raw_os_error() {
                Some(libc::ENOTSUP) | Some(libc::ENOSYS) => Ok(None),
                _ => Err(format!(
                    "Could not list xattrs on {}: {err}",
                    path.display()
                )),
            };
        }
        buf.truncate(n as usize);
        return Ok(Some(
            buf.split(|b| *b == 0)
                .filter(|raw| !raw.is_empty())
                .filter_map(|raw| std::str::from_utf8(raw).ok().map(str::to_string))
                .collect(),
        ));
    }
}

#[cfg(not(unix))]
pub fn read_xattrs(_path: &Path) -> Result<Vec<PayloadXattr>, String> {
    Ok(Vec::new())
}

#[cfg(not(unix))]
pub fn capture_source_xattrs(_path: &Path) -> Result<Vec<PayloadXattr>, String> {
    Ok(Vec::new())
}

/// Set every declared xattr on `path` (before its fsync). A failure is fatal:
/// an apply that silently drops a capability or ACL would land a different
/// system than the one that was signed.
#[cfg(unix)]
fn write_xattrs(path: &Path, xattrs: &[PayloadXattr]) -> Result<(), String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    if xattrs.is_empty() {
        return Ok(());
    }
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| format!("Path {} contains a NUL byte", path.display()))?;
    for xattr in xattrs {
        let c_name = CString::new(xattr.name.as_str())
            .map_err(|_| format!("xattr name '{}' contains a NUL byte", xattr.name))?;
        let value = xattr_value_bytes(xattr)?;
        let rc = unsafe {
            libc::setxattr(
                c_path.as_ptr(),
                c_name.as_ptr(),
                value.as_ptr() as *const libc::c_void,
                value.len(),
                0,
            )
        };
        if rc != 0 {
            return Err(format!(
                "Could not set xattr '{}' on {}: {} (required by the payload; refusing to continue)",
                xattr.name,
                path.display(),
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn write_xattrs(path: &Path, xattrs: &[PayloadXattr]) -> Result<(), String> {
    if xattrs.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Payload requires {} xattr(s) on {}, but xattrs are not supported on this platform",
        xattrs.len(),
        path.display()
    ))
}

/// Confirm the on-disk xattr set is exactly the declared one. A filesystem
/// that reports no xattr support returns an empty set from `read_xattrs`; a
/// payload with xattrs cannot have staged successfully there anyway.
fn verify_xattrs(path: &Path, expected: &[PayloadXattr]) -> Result<(), String> {
    let actual = read_xattrs(path)?;
    if actual == expected {
        return Ok(());
    }
    Err(format!(
        "xattr re-verification failed on {}: expected {} attribute(s), found {}",
        path.display(),
        expected.len(),
        actual.len()
    ))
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

fn stage_one_file(
    src: &Path,
    dest: &Path,
    mode: u32,
    uid: u32,
    gid: u32,
    xattrs: &[PayloadXattr],
) -> Result<(), String> {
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

    // Xattrs go on after the mode/owner (a chown can drop capabilities) and
    // before the fsync, so the attribute is durable with the data. A failure is
    // fatal: silently dropping a capability or ACL would land a different
    // system than the signed one.
    write_xattrs(dest, xattrs)?;
    verify_xattrs(dest, xattrs)?;

    writer
        .sync_all()
        .map_err(|e| format!("Could not fsync {}: {e}", dest.display()))?;
    crash_point(CrashPoint::AfterFileFsync);
    Ok(())
}

#[cfg(unix)]
fn set_path_mode(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("Could not set mode on {}: {e}", path.display()))
}

#[cfg(not(unix))]
fn set_path_mode(path: &Path, mode: u32) -> Result<(), String> {
    let _ = (path, mode);
    Ok(())
}

/// Apply a directory's owner without requiring root when it already matches.
fn set_path_owner(path: &Path, uid: u32, gid: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path)
            .map_err(|e| format!("Could not stat {}: {e}", path.display()))?;
        if meta.uid() != uid || meta.gid() != gid {
            std::os::unix::fs::chown(path, Some(uid), Some(gid)).map_err(|e| {
                format!(
                    "Could not set owner {uid}:{gid} on {}: {e} (apply must run as root to change ownership)",
                    path.display()
                )
            })?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = (uid, gid, path);
        Ok(())
    }
}

/// Stage every manifest file into the inactive slot and write the journal.
/// The previously committed tree in that slot is untouched.
///
/// Order matters for v3 metadata: directories are created first (permissive
/// enough to write into), then every file, then directory xattrs and modes are
/// applied child-before-parent. A default ACL on a directory is therefore set
/// after its children exist, so it cannot silently rewrite them, and a
/// restrictive mode never blocks staging.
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

    // Parents before children: validate_payload_manifest guarantees every
    // directory on the path is declared, and sorting by path bytes puts a
    // parent before its descendants.
    let mut directories: Vec<&PayloadDirectory> = manifest.directories.iter().collect();
    directories.sort_unstable_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    for directory in &directories {
        let dest = staging.join(&directory.path);
        std::fs::create_dir_all(&dest)
            .map_err(|e| format!("Could not create directory {}: {e}", dest.display()))?;
        set_path_owner(&dest, directory.uid, directory.gid)?;
    }

    for file in &manifest.files {
        let src = checked_source_path(&payload_dir.join(PAYLOAD_FILES_DIR), &file.path)?;
        let dest = staging.join(&file.path);
        let parent = dest
            .parent()
            .ok_or_else(|| format!("{} has no parent directory", dest.display()))?;
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
        stage_one_file(&src, &dest, file.mode, file.uid, file.gid, &file.xattrs)?;
    }

    // Directory metadata last, deepest first: a restrictive parent mode can
    // never prevent fixing a child.
    let mut deepest_first: Vec<&PayloadDirectory> = manifest.directories.iter().collect();
    deepest_first.sort_unstable_by(|a, b| {
        b.path
            .matches('/')
            .count()
            .cmp(&a.path.matches('/').count())
            .then_with(|| b.path.as_bytes().cmp(a.path.as_bytes()))
    });
    for directory in deepest_first {
        let dest = staging.join(&directory.path);
        write_xattrs(&dest, &directory.xattrs)?;
        verify_xattrs(&dest, &directory.xattrs)?;
        set_path_mode(&dest, directory.mode)?;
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

    // Boot-digest binding (ADR-0046 slice 2): the committed tree must
    // hash (boot-manifest algorithm) to the digest the signed
    // manifest records, when it records one. The computed digest is
    // stored in slot metadata either way, so rollback re-verifies
    // the exact digest nilinit will check at boot.
    let computed_boot_digest = boot_content_digest(&final_tree)?;
    if let Some(expected) = &manifest.boot_content_digest {
        if expected != &computed_boot_digest {
            return Err(format!(
                "Payload boot content digest mismatch: signed manifest records {expected}, staged tree hashes to {computed_boot_digest}"
            ));
        }
    }

    let meta = SlotMeta {
        version: manifest.version.clone(),
        image_sha256: tree_digest.to_string(),
        target_device: manifest.target_device.clone(),
        rollback_index: manifest.rollback_index,
        format: "payload".into(),
        tree: format!("{TREES_DIR}/{tree_id}"),
        payload_format_version: manifest.format_version,
        boot_content_digest: Some(computed_boot_digest),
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
    // Boot-digest binding (ADR-0046 slice 2): a slot applied since the
    // binding landed must still hash to the boot digest recorded at
    // commit. Legacy slots without one keep the tree-digest check above.
    if let Some(expected) = &meta.boot_content_digest {
        let actual = boot_content_digest(&tree)
            .map_err(|e| format!("Slot {slot} payload tree boot digest unreadable: {e}"))?;
        if &actual != expected {
            return Err(format!(
                "Slot {slot} payload tree boot digest does not match its recorded digest; refusing to use it"
            ));
        }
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

    /// Build a payload directory and a matching v3 manifest. Directory entries
    /// are synthesized for every parent (0o755, the fixture's owner) because
    /// v3 requires every directory in the tree to be declared.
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
                xattrs: Vec::new(),
            });
        }
        let directories = declared_parent_directories(files, owner_uid, owner_gid);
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
            directories,
            signature_hex: None,
            public_key_hex: None,
            boot_content_digest: None,
        };
        sign_payload(&mut manifest, signer);
        write_manifest(dir, &manifest);
        manifest
    }

    fn declared_parent_directories(
        files: &[(&str, &[u8], u32)],
        uid: u32,
        gid: u32,
    ) -> Vec<PayloadDirectory> {
        let mut dirs: Vec<String> = Vec::new();
        for (path, _, _) in files {
            let components: Vec<&str> = path.split('/').collect();
            let mut prefix = String::new();
            for component in &components[..components.len() - 1] {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(component);
                if !dirs.contains(&prefix) {
                    dirs.push(prefix.clone());
                }
            }
        }
        dirs.sort();
        dirs.into_iter()
            .map(|path| PayloadDirectory {
                path,
                mode: 0o755,
                uid,
                gid,
                xattrs: Vec::new(),
            })
            .collect()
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

    #[test]
    fn boot_content_digest_matches_the_boot_manifest_algorithm() {
        let dir = std::env::temp_dir().join(format!("nilupd_bootdigest_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("etc/nilos")).unwrap();
        std::fs::create_dir_all(dir.join("proc")).unwrap();
        std::fs::write(dir.join("etc/os-release"), b"abc").unwrap();
        std::fs::write(dir.join("etc/nilos/boot-manifest.json"), b"{}").unwrap();
        std::fs::write(dir.join("proc/junk"), b"ignored").unwrap();

        // Sorted relpaths; excluded topdir and boot-manifest files skipped.
        let lines = format!(
            "D etc\nD etc/nilos\nF etc/os-release 3 {}\n",
            compute_sha256(b"abc")
        );
        let digest = boot_content_digest(&dir).unwrap();
        assert_eq!(digest, compute_sha256(lines.as_bytes()));
        assert_eq!(boot_content_digest(&dir).unwrap(), digest);
        std::fs::write(dir.join("etc/os-release"), b"abd").unwrap();
        assert_ne!(boot_content_digest(&dir).unwrap(), digest);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cpio_boot_digest_matches_the_tree_digest() {
        // Archive walk and live-tree walk must agree: the digest
        // nilupd computes from cpio entries is the digest nilinit
        // computes from the unpacked tree.
        let dir = std::env::temp_dir().join(format!("nilupd_cpio_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("etc/nilos")).unwrap();
        std::fs::create_dir_all(dir.join("usr/bin")).unwrap();
        std::fs::create_dir_all(dir.join("proc")).unwrap();
        std::fs::write(dir.join("etc/os-release"), b"abc").unwrap();
        std::fs::write(dir.join("etc/nilos/boot-manifest.json"), b"{}").unwrap();
        std::fs::write(dir.join("usr/bin/tool"), b"binary").unwrap();
        std::fs::write(dir.join("proc/junk"), b"ignored").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("tool", dir.join("usr/bin/link")).unwrap();
        let tree_digest = boot_content_digest(&dir).unwrap();

        let mut entries: Vec<(&str, u32, &[u8])> = vec![
            ("dev", 0o040755, b""),
            ("dev/console", 0o020600, b""),
            ("etc", 0o040755, b""),
            ("etc/nilos", 0o040755, b""),
            ("etc/nilos/boot-manifest.json", 0o100644, b"{}"),
            ("etc/os-release", 0o100644, b"abc"),
            ("proc", 0o040755, b""),
            ("proc/junk", 0o100644, b"ignored"),
            ("usr", 0o040755, b""),
            ("usr/bin", 0o040755, b""),
            ("usr/bin/tool", 0o100755, b"binary"),
        ];
        #[cfg(unix)]
        entries.push(("usr/bin/link", 0o120777, b"tool"));
        let archive = build_test_cpio(&entries);
        assert_eq!(boot_digest_of_cpio(&archive).unwrap(), tree_digest);

        use std::io::Write as _;
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(&archive).unwrap();
        let gz = enc.finish().unwrap();
        assert_eq!(boot_digest_of_cpio_gz(&gz).unwrap(), tree_digest);

        assert!(boot_digest_of_cpio(b"not a cpio archive").is_err());
        assert!(boot_digest_of_cpio_gz(b"not gzip").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_refuses_a_signed_boot_digest_that_disagrees_with_the_tree() {
        let fx = fixture("bootdigest-mismatch");
        let payload = fx.root.join("payload");
        let mut manifest = make_payload(
            &payload,
            &fx.signer,
            "B",
            &compute_sha256(&fx.initial),
            1,
            SAMPLE_FILES,
        );
        manifest.boot_content_digest = Some("0".repeat(64));
        sign_payload(&mut manifest, &fx.signer);
        write_manifest(&payload, &manifest);

        let err = apply(&payload, &fx.install, &fx.keys).unwrap_err();
        assert!(
            err.contains("boot content digest mismatch"),
            "unexpected error: {err}"
        );
        assert_eq!(active(&fx), "A");
    }

    #[test]
    fn correct_boot_digest_is_recorded_and_rollback_reverifies_it() {
        let fx = fixture("bootdigest-recorded");
        let payload = fx.root.join("payload");
        let mut manifest = make_payload(
            &payload,
            &fx.signer,
            "B",
            &compute_sha256(&fx.initial),
            1,
            SAMPLE_FILES,
        );
        // The staged tree is files/ copied to its root, so the digest
        // over files/ pre-apply equals the digest over the tree.
        let expected = boot_content_digest(&payload.join(PAYLOAD_FILES_DIR)).unwrap();
        manifest.boot_content_digest = Some(expected.clone());
        sign_payload(&mut manifest, &fx.signer);
        write_manifest(&payload, &manifest);
        apply_ok(&fx, &payload);

        let meta = read_slot_meta(&fx.install, "B").unwrap();
        assert_eq!(meta.boot_content_digest.as_deref(), Some(expected.as_str()));

        // Roll back to A, then diverge B's recorded boot digest: the
        // rollback must refuse even though the tree itself is intact.
        rollback(&fx.install).unwrap();
        assert_eq!(active(&fx), "A");
        let mut meta = read_slot_meta(&fx.install, "B").unwrap();
        meta.boot_content_digest = Some("f".repeat(64));
        write_file_atomic(
            &slot_meta_path(&fx.install, "B"),
            &serde_json::to_vec(&meta).unwrap(),
        )
        .unwrap();
        let err = rollback(&fx.install).unwrap_err();
        assert!(
            err.contains("boot digest does not match"),
            "unexpected error: {err}"
        );
        assert_eq!(active(&fx), "A");
    }

    #[test]
    fn malformed_boot_content_digest_fails_validation() {
        let fx = fixture("bootdigest-malformed");
        let payload = fx.root.join("payload");
        let mut manifest = make_payload(
            &payload,
            &fx.signer,
            "B",
            &compute_sha256(&fx.initial),
            1,
            SAMPLE_FILES,
        );
        manifest.boot_content_digest = Some("xyz".to_string());
        let err = validate_payload(&manifest).unwrap_err();
        assert!(
            err.contains("boot content digest"),
            "unexpected error: {err}"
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
                    xattrs: Vec::new(),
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
                    xattrs: Vec::new(),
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
                    xattrs: Vec::new(),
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
                    xattrs: Vec::new(),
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
                        xattrs: Vec::new(),
                    },
                    PayloadFile {
                        path: "etc/os-release".into(),
                        size: 1,
                        sha256: compute_sha256(b"x"),
                        mode: 0o644,
                        uid: 0,
                        gid: 0,
                        xattrs: Vec::new(),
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
                        xattrs: Vec::new(),
                    },
                    PayloadFile {
                        path: "etc/os-release".into(),
                        size: 1,
                        sha256: compute_sha256(b"x"),
                        mode: 0o644,
                        uid: 0,
                        gid: 0,
                        xattrs: Vec::new(),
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
                        xattrs: Vec::new(),
                    },
                    PayloadFile {
                        path: "etc/os-release".into(),
                        size: 1,
                        sha256: compute_sha256(b"x"),
                        mode: 0o644,
                        uid: 0,
                        gid: 0,
                        xattrs: Vec::new(),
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
                directories: Vec::new(),
                signature_hex: None,
                public_key_hex: None,
                boot_content_digest: None,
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
                xattrs: Vec::new(),
            }],
            directories: Vec::new(),
            signature_hex: None,
            public_key_hex: None,
            boot_content_digest: None,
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
                xattrs: Vec::new(),
            }],
            directories: Vec::new(),
            signature_hex: None,
            public_key_hex: None,
            boot_content_digest: None,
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
                xattrs: Vec::new(),
            }],
            directories: Vec::new(),
            signature_hex: None,
            public_key_hex: None,
            boot_content_digest: None,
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

    // ── v3: directories and extended metadata ───────────────────────────────

    fn digest_only_manifest(
        format_version: u32,
        files: Vec<PayloadFile>,
        directories: Vec<PayloadDirectory>,
    ) -> PayloadManifest {
        PayloadManifest {
            format: PAYLOAD_FORMAT.into(),
            format_version,
            name: "digest-v3".into(),
            version: "1".into(),
            target_slot: "B".into(),
            current_image_sha256: String::new(),
            target_device: String::new(),
            rollback_index: 1,
            files,
            directories,
            signature_hex: None,
            public_key_hex: None,
            boot_content_digest: None,
        }
    }

    fn digest_file(path: &str) -> PayloadFile {
        PayloadFile {
            path: path.into(),
            size: 3,
            sha256: compute_sha256(b"abc"),
            mode: 0o644,
            uid: 0,
            gid: 0,
            xattrs: Vec::new(),
        }
    }

    fn digest_dir(path: &str) -> PayloadDirectory {
        PayloadDirectory {
            path: path.into(),
            mode: 0o755,
            uid: 0,
            gid: 0,
            xattrs: Vec::new(),
        }
    }

    #[test]
    fn v3_digest_covers_directory_metadata_and_xattrs() {
        let file_xattr = PayloadXattr {
            name: "user.flag".into(),
            value: "01".into(),
        };
        let dir_xattr = PayloadXattr {
            name: "user.dir".into(),
            value: "02".into(),
        };
        let mut file = digest_file("etc/os-release");
        file.xattrs = vec![file_xattr];
        let mut directory = digest_dir("etc");
        directory.xattrs = vec![dir_xattr];
        let mut manifest = digest_only_manifest(3, vec![file], vec![directory]);
        let base = manifest_tree_digest(&manifest).unwrap();

        manifest.directories[0].mode = 0o750;
        assert_ne!(
            base,
            manifest_tree_digest(&manifest).unwrap(),
            "v3 digest must cover a directory mode"
        );
        manifest.directories[0].mode = 0o755;

        manifest.directories[0].xattrs[0].value = "ff".into();
        assert_ne!(
            base,
            manifest_tree_digest(&manifest).unwrap(),
            "v3 digest must cover a directory xattr"
        );
        manifest.directories[0].xattrs[0].value = "02".into();

        manifest.files[0].xattrs[0].value = "ff".into();
        assert_ne!(
            base,
            manifest_tree_digest(&manifest).unwrap(),
            "v3 digest must cover a file xattr"
        );
        manifest.files[0].xattrs[0].value = "01".into();
        assert_eq!(base, manifest_tree_digest(&manifest).unwrap());

        // The xattr list is a set: order must not change the digest.
        manifest.files[0].xattrs = vec![
            PayloadXattr {
                name: "user.z".into(),
                value: "03".into(),
            },
            PayloadXattr {
                name: "user.a".into(),
                value: "04".into(),
            },
        ];
        let ordered = manifest_tree_digest(&manifest).unwrap();
        manifest.files[0].xattrs.reverse();
        assert_eq!(
            ordered,
            manifest_tree_digest(&manifest).unwrap(),
            "xattr order must not change the digest"
        );
        manifest.files[0].xattrs.clear();

        // v2 keeps its old columns: directories and xattrs are invisible to it.
        let mut v2 = manifest.clone();
        v2.format_version = 2;
        let v2_with_metadata = manifest_tree_digest(&v2).unwrap();
        v2.directories.clear();
        v2.files[0].xattrs.clear();
        assert_eq!(
            v2_with_metadata,
            manifest_tree_digest(&v2).unwrap(),
            "v2 digests must keep their old meaning"
        );

        // v1 likewise, and a v3 digest is never equal to a v2 one.
        let mut v1 = manifest.clone();
        v1.format_version = 1;
        let v1_digest = manifest_tree_digest(&v1).unwrap();
        v1.directories.clear();
        v1.files[0].xattrs.clear();
        assert_eq!(v1_digest, manifest_tree_digest(&v1).unwrap());
        assert_ne!(base, v2_with_metadata, "v3 must not collide with v2");
    }

    fn manifest_with_xattr(name: &str, value: &str) -> PayloadManifest {
        let mut file = digest_file("tool");
        file.xattrs = vec![PayloadXattr {
            name: name.into(),
            value: value.into(),
        }];
        digest_only_manifest(3, vec![file], Vec::new())
    }

    #[test]
    fn v3_rejects_unsupported_xattr_names_and_bounds() {
        for name in [
            "trusted.overlay.origin",
            "security.selinux",
            "user",
            "user.",
            "user.bad/name",
            "user.bad name",
            "system.posix_acl_other",
            "",
        ] {
            let err = validate_payload(&manifest_with_xattr(name, "00"))
                .expect_err(&format!("xattr name '{name}' must be rejected"));
            assert!(
                err.contains("xattr"),
                "name '{name}': unexpected error: {err}"
            );
        }

        // Upper-case hex would not round-trip through the on-disk lower-case
        // encoding used by the digest.
        assert!(validate_payload(&manifest_with_xattr("user.test", "AB")).is_err());
        // Odd length is not a byte string.
        assert!(validate_payload(&manifest_with_xattr("user.test", "abc")).is_err());

        // Duplicate names in one entry.
        let mut manifest = manifest_with_xattr("user.test", "00");
        manifest.files[0].xattrs.push(PayloadXattr {
            name: "user.test".into(),
            value: "01".into(),
        });
        assert!(validate_payload(&manifest)
            .unwrap_err()
            .contains("more than once"));

        // Value size is bounded (hex length is two characters per byte).
        let mut manifest = manifest_with_xattr("user.test", "00");
        manifest.files[0].xattrs[0].value = "0".repeat((MAX_XATTR_VALUE_BYTES + 1) * 2);
        assert!(validate_payload(&manifest).unwrap_err().contains("larger"));

        // ...and the count is bounded.
        let mut manifest = manifest_with_xattr("user.test", "00");
        manifest.files[0].xattrs = (0..MAX_XATTRS_PER_ENTRY + 1)
            .map(|i| PayloadXattr {
                name: format!("user.n{i}"),
                value: "00".into(),
            })
            .collect();
        assert!(validate_payload(&manifest).unwrap_err().contains("limit"));

        // v1/v2 cannot carry v3 metadata: that would apply data the old digest
        // does not cover.
        let manifest = manifest_with_xattr("user.test", "00");
        for version in [1, 2] {
            let mut old = manifest.clone();
            old.format_version = version;
            assert!(validate_payload(&old)
                .unwrap_err()
                .contains("v3 is required"));
            let mut dirs_only = digest_only_manifest(version, vec![digest_file("tool")], vec![]);
            dirs_only.directories = vec![digest_dir("etc")];
            assert!(validate_payload(&dirs_only)
                .unwrap_err()
                .contains("v3 is required"));
        }
    }

    #[test]
    fn v3_requires_declared_directories_and_rejects_collisions() {
        // Every parent must be declared, otherwise the staged tree would gain
        // a directory the signed digest does not name.
        let missing = digest_only_manifest(3, vec![digest_file("etc/os-release")], Vec::new());
        let err = validate_payload(&missing).unwrap_err();
        assert!(
            err.contains("requires a directory entry for 'etc'"),
            "unexpected error: {err}"
        );

        let ok = digest_only_manifest(
            3,
            vec![digest_file("etc/os-release")],
            vec![digest_dir("etc")],
        );
        validate_payload(&ok).unwrap();

        // Duplicate directory entries.
        let duplicate = digest_only_manifest(
            3,
            vec![digest_file("etc/os-release")],
            vec![digest_dir("etc"), digest_dir("etc")],
        );
        assert!(validate_payload(&duplicate).is_err());

        // The same path as a file and a directory.
        let collision = digest_only_manifest(3, vec![digest_file("etc")], vec![digest_dir("etc")]);
        assert!(validate_payload(&collision)
            .unwrap_err()
            .contains("both a file and a directory"));

        // A file can never be an ancestor directory of a listed directory.
        let ancestor =
            digest_only_manifest(3, vec![digest_file("etc")], vec![digest_dir("etc/sub")]);
        assert!(validate_payload(&ancestor)
            .unwrap_err()
            .contains("both a file and a directory"));

        // A directory that nothing can traverse is rejected for the same
        // reason a file without owner-read is: the updater re-hashes the tree.
        let mut untraversable = digest_only_manifest(
            3,
            vec![digest_file("etc/os-release")],
            vec![digest_dir("etc")],
        );
        untraversable.directories[0].mode = 0o400;
        assert!(validate_payload(&untraversable)
            .unwrap_err()
            .contains("0o500"));

        // Directory paths obey the file path rules.
        let traversal = digest_only_manifest(
            3,
            vec![digest_file("etc/os-release")],
            vec![digest_dir("../etc")],
        );
        assert!(validate_payload(&traversal)
            .unwrap_err()
            .contains("traversal"));
    }

    /// Probe whether this filesystem accepts `user.*` xattrs. Containers and
    /// some kernel/filesystem pairs refuse them; a test that cannot set one
    /// reports the skip instead of pretending to have checked it.
    #[cfg(unix)]
    fn user_xattrs_supported(root: &Path) -> bool {
        let probe = root.join(".xattr-probe");
        std::fs::write(&probe, b"probe").unwrap();
        let result = write_xattrs(
            &probe,
            &[PayloadXattr {
                name: "user.test".into(),
                value: nilpkg::hex::encode(b"ok"),
            }],
        );
        let _ = std::fs::remove_file(&probe);
        match result {
            Ok(()) => true,
            Err(error) => {
                eprintln!(
                    "[nilupd-test] skipping xattr round-trip: filesystem refused user.* ({error})"
                );
                false
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn v3_apply_preserves_directory_mode_and_user_xattrs() {
        let fx = fixture("xattr-apply");
        if !user_xattrs_supported(&fx.root) {
            return;
        }

        let payload = fx.root.join("payload");
        let mut manifest = make_payload(
            &payload,
            &fx.signer,
            "B",
            &compute_sha256(&fx.initial),
            1,
            &[("etc/os-release", b"NAME=OnuronOS\n", 0o640)],
        );
        let dir_xattr = PayloadXattr {
            name: "user.test".into(),
            value: nilpkg::hex::encode(b"directory-value"),
        };
        let file_xattr = PayloadXattr {
            name: "user.test".into(),
            value: nilpkg::hex::encode(b"file-value"),
        };
        manifest.directories[0].mode = 0o750;
        manifest.directories[0].xattrs = vec![dir_xattr.clone()];
        manifest.files[0].xattrs = vec![file_xattr.clone()];
        sign_payload(&mut manifest, &fx.signer);
        write_manifest(&payload, &manifest);

        let expected_digest = manifest_tree_digest(&manifest).unwrap();
        apply_ok(&fx, &payload);
        assert_eq!(active(&fx), "B");

        let meta = read_slot_meta(&fx.install, "B").unwrap();
        assert_eq!(meta.payload_format_version, 3);
        assert_eq!(meta.image_sha256, expected_digest);
        let tree = slot_dir(&fx.install, "B").join(&meta.tree);

        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(tree.join("etc"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o750, "directory mode must be applied");
        let file_mode = std::fs::metadata(tree.join("etc/os-release"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o640, "file mode must still be applied");

        assert!(
            read_xattrs(&tree.join("etc")).unwrap().contains(&dir_xattr),
            "directory xattr did not survive the apply"
        );
        assert!(
            read_xattrs(&tree.join("etc/os-release"))
                .unwrap()
                .contains(&file_xattr),
            "file xattr did not survive the apply"
        );

        // A post-commit xattr change is detected by the v3 tree digest.
        write_xattrs(
            &tree.join("etc"),
            &[PayloadXattr {
                name: "user.test".into(),
                value: nilpkg::hex::encode(b"changed"),
            }],
        )
        .unwrap();
        assert!(
            verify_slot_tree(&fx.install, "B").is_err(),
            "a changed directory xattr must invalidate the slot digest"
        );
    }

    #[cfg(unix)]
    #[test]
    fn apply_fails_when_a_required_xattr_is_refused() {
        let fx = fixture("xattr-refused");
        let payload = fx.root.join("payload");
        let mut manifest = make_payload(
            &payload,
            &fx.signer,
            "B",
            &compute_sha256(&fx.initial),
            1,
            &[("etc/os-release", b"NAME=OnuronOS\n", 0o644)],
        );
        // A one-byte capability value is never a valid v2/v3 capability: the
        // kernel refuses it with EINVAL (or EPERM without CAP_SETFCAP). The
        // apply must surface that rather than land a binary without its
        // declared capability.
        manifest.files[0].xattrs = vec![PayloadXattr {
            name: CAPABILITY_XATTR.into(),
            value: "00".into(),
        }];
        sign_payload(&mut manifest, &fx.signer);
        write_manifest(&payload, &manifest);

        let err = apply(&payload, &fx.install, &fx.keys).unwrap_err();
        assert!(err.contains(CAPABILITY_XATTR), "unexpected error: {err}");
        assert!(
            err.contains("Could not set xattr"),
            "the apply must fail on the xattr write, not later: {err}"
        );
        assert_eq!(active(&fx), "A", "a refused xattr must not flip the slot");
    }

    #[test]
    fn v3_pack_manifest_without_xattrs_still_verifies_as_v3() {
        // A v3 manifest whose files carry no xattrs and whose directories are
        // empty is valid; the digest just has an empty `directories` list and
        // still differs from v2.
        let manifest = digest_only_manifest(3, vec![digest_file("tool")], Vec::new());
        validate_payload(&manifest).unwrap();
        let mut v2 = manifest.clone();
        v2.format_version = 2;
        assert_ne!(
            manifest_tree_digest(&manifest).unwrap(),
            manifest_tree_digest(&v2).unwrap()
        );
    }

    #[test]
    fn v2_canonical_signature_bytes_do_not_gain_v3_fields() {
        // An already-signed v2 manifest is a JSON document with no `xattrs` or
        // `directories` keys. Re-serializing it must reproduce those bytes
        // exactly, or every v2 signature would fail after this change.
        let json = format!(
            r#"{{"format":"{PAYLOAD_FORMAT}","format_version":2,"name":"legacy","version":"2.0.0","target_slot":"B","current_image_sha256":"","target_device":"","rollback_index":3,"files":[{{"path":"etc/os-release","size":3,"sha256":"{}","mode":420,"uid":0,"gid":0}}]}}"#,
            compute_sha256(b"abc")
        );
        let manifest: PayloadManifest = serde_json::from_str(&json).unwrap();
        assert!(manifest.files[0].xattrs.is_empty());
        assert!(manifest.directories.is_empty());
        let canonical = String::from_utf8(manifest.canonical_bytes().unwrap()).unwrap();
        assert_eq!(
            canonical, json,
            "a v2 manifest's signed bytes must not change"
        );
    }

    #[test]
    fn v3_manifest_serializes_directories_and_xattrs() {
        let mut file = digest_file("etc/os-release");
        file.xattrs = vec![PayloadXattr {
            name: "user.flag".into(),
            value: "01".into(),
        }];
        let mut directory = digest_dir("etc");
        directory.xattrs = vec![PayloadXattr {
            name: "user.dir".into(),
            value: "02".into(),
        }];
        let manifest = digest_only_manifest(3, vec![file], vec![directory]);
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let parsed: PayloadManifest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed, manifest);
        assert_eq!(parsed.directories[0].mode, 0o755);
    }
}
