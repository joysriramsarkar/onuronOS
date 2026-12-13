// services/nilkeyd/src/fscrypt.rs — Best-effort Linux fscrypt v2 policy binding
// and lock-time key eviction.
//
// Applying a policy uses `FS_IOC_ADD_ENCRYPTION_KEY` /
// `FS_IOC_SET_ENCRYPTION_POLICY`. Evicting the key on an explicit lock uses
// `FS_IOC_REMOVE_ENCRYPTION_KEY` and verifies the result with
// `FS_IOC_GET_ENCRYPTION_KEY_STATUS`; `FILES_BUSY` / `OTHER_USERS` are reported
// as "still resident", never as "locked". Both paths are deliberately
// best-effort: on kernels or filesystems without fscrypt the caller gets a
// typed result with a human-readable reason instead of a panic, so nilkeyd
// never bricks a boot and can fall back to key-wrapping-only protection.
//
// Maturity: FUNCTIONAL PROTOTYPE. The ioctl structs match the Linux UAPI
// (`include/uapi/linux/fscrypt.h`); end-to-end behaviour on a real ext4/f2fs
// image is exercised by the Linux gate, not on a Windows dev host.
//
// Note: setting an fscrypt policy encrypts *newly created* files in the
// directory; it does not retroactively encrypt existing files, and the kernel
// rejects a policy on a non-empty directory (ENOTEMPTY). Apply it before the
// target is populated (at OOBE/unlock on a fresh device).

use sha2::{Digest, Sha256};

/// Raw fscrypt v2 key size required by AES-256-XTS + AES-256-CTS-CBC.
pub const FSCRYPT_MAX_KEY_SIZE: usize = 64;

/// fscrypt v2 key identifier length.
pub const FSCRYPT_KEY_IDENTIFIER_SIZE: usize = 16;

/// v1 descriptor size (kept for completeness / callers).
pub const FS_KEY_DESCRIPTOR_SIZE: usize = 8;

// fscrypt v2 constants from include/uapi/linux/fscrypt.h.
pub const FSCRYPT_POLICY_V2: u8 = 2;
/// `fscrypt_policy_v1.version` is 0 in the UAPI (the "1" is not in the struct).
pub const FSCRYPT_POLICY_V1: u8 = 0;
pub const FSCRYPT_MODE_AES_256_XTS: u8 = 1;
pub const FSCRYPT_MODE_AES_256_CTS: u8 = 4;
pub const FSCRYPT_KEY_SPEC_TYPE_DESCRIPTOR: u32 = 1;
pub const FSCRYPT_KEY_SPEC_TYPE_IDENTIFIER: u32 = 2;

// `removal_status_flags` from FS_IOC_REMOVE_ENCRYPTION_KEY.
pub const FSCRYPT_KEY_REMOVAL_STATUS_FLAG_FILES_BUSY: u32 = 0x0000_0001;
pub const FSCRYPT_KEY_REMOVAL_STATUS_FLAG_OTHER_USERS: u32 = 0x0000_0002;

// `status` from FS_IOC_GET_ENCRYPTION_KEY_STATUS.
pub const FSCRYPT_KEY_STATUS_ABSENT: u32 = 1;
pub const FSCRYPT_KEY_STATUS_PRESENT: u32 = 2;
pub const FSCRYPT_KEY_STATUS_INCOMPLETELY_REMOVED: u32 = 3;

/// Outcome of attempting to apply an fscrypt policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FscryptResult {
    /// True only when both the key was installed and the policy was set.
    pub applied: bool,
    /// Human-readable explanation, especially when `applied` is false.
    pub detail: String,
    /// The 16-byte v2 key identifier as lowercase hex, when the kernel
    /// returned one.
    pub key_identifier_hex: Option<String>,
}

impl FscryptResult {
    pub fn unsupported(detail: impl Into<String>) -> Self {
        FscryptResult {
            applied: false,
            detail: detail.into(),
            key_identifier_hex: None,
        }
    }

    pub fn applied(detail: impl Into<String>, id: [u8; FSCRYPT_KEY_IDENTIFIER_SIZE]) -> Self {
        FscryptResult {
            applied: true,
            detail: detail.into(),
            key_identifier_hex: Some(hex(&id)),
        }
    }
}

/// What applying a policy should do given the directory's current policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyAction {
    /// No policy yet: add the key and set our v2 policy.
    Set,
    /// Already encrypted with the very same master key: idempotent success.
    AlreadyApplied,
    /// Encrypted with a different key: do not pretend the data is readable.
    Conflict,
    /// A v1/unknown policy: fscrypt v2 is required, do not silently "succeed".
    LegacyUnsupported,
}

/// Kernel-visible presence of a v2 key, from
/// `FS_IOC_GET_ENCRYPTION_KEY_STATUS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPresence {
    /// `FSCRYPT_KEY_STATUS_ABSENT`: no key in the kernel, data is locked.
    Absent,
    /// `FSCRYPT_KEY_STATUS_PRESENT`: resident, data is readable.
    Present,
    /// `FSCRYPT_KEY_STATUS_INCOMPLETELY_REMOVED`: a previous removal could not
    /// evict every inode; the key is still resident.
    IncompletelyRemoved,
}

/// What a lock operation should do given the key's presence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvictAction {
    /// The key is not in the kernel: idempotent success, no change.
    AlreadyLocked,
    /// Try `FS_IOC_REMOVE_ENCRYPTION_KEY` (and re-verify afterwards).
    Remove,
}

/// High-level outcome of trying to evict a directory's key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvictStatus {
    /// This call removed the key; the directory's data is now unreadable.
    Evicted,
    /// The key was already absent (locked, or never unlocked this boot).
    AlreadyLocked,
    /// No fscrypt v2 policy (or no fscrypt support): there is no key to evict.
    NotEncrypted,
    /// The key is still resident because files or other keyring users hold it.
    /// Data is **not** locked; the caller must report this honestly.
    StillResident,
    /// The operation could not be performed (permissions, ioctl error, v1
    /// policy, ...). Nothing is claimed about the data being locked.
    Failed,
}

/// Result of [`lock_fscrypt_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvictResult {
    pub status: EvictStatus,
    /// True only when this call actually removed a resident key.
    pub changed: bool,
    /// True when `FS_IOC_GET_ENCRYPTION_KEY_STATUS` confirmed the key is gone
    /// (false when the kernel lacks the status ioctl or it errored).
    pub verified: bool,
    /// The kernel reported `FSCRYPT_KEY_REMOVAL_STATUS_FLAG_FILES_BUSY`.
    pub files_busy: bool,
    /// Keyring users the kernel reported for the key (usually 1, 0 when gone).
    pub user_count: u32,
    /// The directory's 16-byte v2 key identifier as lowercase hex, if any.
    pub key_identifier_hex: Option<String>,
    /// Human-readable explanation, safe to print.
    pub detail: String,
}

impl EvictResult {
    fn new(status: EvictStatus, detail: impl Into<String>) -> Self {
        EvictResult {
            status,
            changed: false,
            verified: false,
            files_busy: false,
            user_count: 0,
            key_identifier_hex: None,
            detail: detail.into(),
        }
    }

    /// True only when the data really is unreadable: the key was evicted by
    /// this call or was already absent.
    pub fn locked(&self) -> bool {
        matches!(
            self.status,
            EvictStatus::Evicted | EvictStatus::AlreadyLocked
        )
    }

    /// A directory with no fscrypt v2 policy: nothing is encrypted, so there is
    /// no resident key to evict. This is not a lock failure.
    pub fn not_encrypted(detail: impl Into<String>) -> Self {
        Self::new(EvictStatus::NotEncrypted, detail)
    }

    /// The operation could not be performed. Never implies the data is locked.
    pub fn failed(detail: impl Into<String>) -> Self {
        Self::new(EvictStatus::Failed, detail)
    }
}

/// Why a kernel removal attempt failed, normalised so the decision logic is
/// testable on any platform (errno values differ per target).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalError {
    /// `ENOKEY`: the key is not in the kernel (already locked).
    KeyNotFound,
    /// `EBUSY`: a file still holds the key.
    Busy,
    /// `EACCES` / `EPERM`: the caller lacks `CAP_SYS_ADMIN`.
    PermissionDenied,
    /// `ENOTTY` / `EOPNOTSUPP`: this kernel/filesystem has no key removal.
    Unsupported,
    /// Any other errno.
    Other(i32),
}

/// Evidence from the kernel after a `FS_IOC_REMOVE_ENCRYPTION_KEY` attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemovalAttempt {
    /// The ioctl returned 0. `flags` is `removal_status_flags`, `user_count`
    /// comes from `FS_IOC_GET_ENCRYPTION_KEY_STATUS`, and `status_after` is the
    /// presence the status ioctl reported afterwards (`None` = unavailable).
    Ok {
        flags: u32,
        user_count: u32,
        status_after: Option<KeyPresence>,
    },
    /// The ioctl failed with a normalised error.
    Err(RemovalError),
}

/// Decide what a lock request should do. Pure so the state machine is testable
/// without a real ext4 `-O encrypt` filesystem.
pub fn decide_eviction(presence: KeyPresence) -> EvictAction {
    match presence {
        KeyPresence::Absent => EvictAction::AlreadyLocked,
        KeyPresence::Present | KeyPresence::IncompletelyRemoved => EvictAction::Remove,
    }
}

/// Turn kernel evidence into a reported result. Pure, so the EBUSY /
/// OTHER_USERS / partial-removal cases are unit-tested off Linux.
///
/// A successful ioctl is not enough: the kernel can return 0 while it keeps
/// the key because files are still open (or another user still claims it).
/// Those cases must never be reported as "locked".
pub fn interpret_removal(dir: &str, before: KeyPresence, attempt: RemovalAttempt) -> EvictResult {
    if decide_eviction(before) == EvictAction::AlreadyLocked {
        let mut r = EvictResult::new(
            EvictStatus::AlreadyLocked,
            format!("{}: already locked (key not in the kernel)", dir),
        );
        r.verified = true;
        return r;
    }

    match attempt {
        RemovalAttempt::Err(RemovalError::KeyNotFound) => {
            let mut r = EvictResult::new(
                EvictStatus::AlreadyLocked,
                format!("{}: already locked (key not in the kernel)", dir),
            );
            r.verified = true;
            r
        }
        RemovalAttempt::Err(RemovalError::Busy) => {
            let mut r = EvictResult::new(
                EvictStatus::StillResident,
                format!(
                    "{}: key still resident: the kernel returned EBUSY (open files); data is NOT locked",
                    dir
                ),
            );
            r.files_busy = true;
            r
        }
        RemovalAttempt::Err(RemovalError::PermissionDenied) => EvictResult::failed(format!(
            "{}: cannot evict key: requires root/CAP_SYS_ADMIN",
            dir
        )),
        RemovalAttempt::Err(RemovalError::Unsupported) => EvictResult::failed(format!(
            "{}: cannot evict key: this kernel/filesystem has no key removal ioctl",
            dir
        )),
        RemovalAttempt::Err(RemovalError::Other(errno)) => {
            EvictResult::failed(format!("{}: key removal failed with errno {}", dir, errno))
        }
        RemovalAttempt::Ok {
            flags,
            user_count,
            status_after,
        } => {
            let files_busy = flags & FSCRYPT_KEY_REMOVAL_STATUS_FLAG_FILES_BUSY != 0;
            let other_users = flags & FSCRYPT_KEY_REMOVAL_STATUS_FLAG_OTHER_USERS != 0;
            if files_busy || other_users {
                let mut r = EvictResult::new(
                    EvictStatus::StillResident,
                    if other_users && !files_busy {
                        format!(
                            "{}: key still resident: {} keyring user(s) still claim it (OTHER_USERS); data is NOT locked",
                            dir, user_count
                        )
                    } else {
                        format!(
                            "{}: key still resident: open files are still using it (FILES_BUSY, {} keyring user(s)); data is NOT locked",
                            dir, user_count
                        )
                    },
                );
                r.files_busy = files_busy;
                r.user_count = user_count;
                return r;
            }
            match status_after {
                Some(KeyPresence::Absent) => {
                    let mut r = EvictResult::new(
                        EvictStatus::Evicted,
                        format!("{}: LOCKED (key evicted)", dir),
                    );
                    r.changed = true;
                    r.verified = true;
                    r
                }
                Some(KeyPresence::Present) | Some(KeyPresence::IncompletelyRemoved) => {
                    // The ioctl said 0 but the key is still there. Report the
                    // resident state, not the intention.
                    EvictResult::new(
                        EvictStatus::StillResident,
                        format!(
                            "{}: kernel reported removal but the key is still present; data is NOT locked",
                            dir
                        ),
                    )
                }
                None => {
                    let mut r = EvictResult::new(
                        EvictStatus::Evicted,
                        format!(
                            "{}: LOCKED (key removal reported; this kernel cannot confirm absence)",
                            dir
                        ),
                    );
                    r.changed = true;
                    r
                }
            }
        }
    }
}

/// Decide what to do with an existing policy. `None` means the directory is not
/// encrypted (`FS_IOC_GET_ENCRYPTION_POLICY_EX` returned `ENODATA`).
///
/// This is pure so the conflict/legacy decisions are testable off Linux.
pub fn decide_policy(
    existing: Option<(u8, [u8; FSCRYPT_KEY_IDENTIFIER_SIZE])>,
    wanted: &[u8; FSCRYPT_KEY_IDENTIFIER_SIZE],
) -> PolicyAction {
    match existing {
        None => PolicyAction::Set,
        Some((FSCRYPT_POLICY_V2, id)) if &id == wanted => PolicyAction::AlreadyApplied,
        Some((FSCRYPT_POLICY_V2, _)) => PolicyAction::Conflict,
        Some(_) => PolicyAction::LegacyUnsupported,
    }
}

/// Extract the 8-byte master-key descriptor from a raw v1 policy buffer
/// (`fscrypt_policy_v1`: version/contents/filenames/flags, then descriptor
/// at offset 4). Returns `None` for non-v1 buffers. Pure so the v1 lock
/// path's parsing is testable off Linux.
pub fn v1_descriptor(policy: &[u8; 24]) -> Option<[u8; FS_KEY_DESCRIPTOR_SIZE]> {
    if policy[0] != FSCRYPT_POLICY_V1 {
        return None;
    }
    let mut descriptor = [0u8; FS_KEY_DESCRIPTOR_SIZE];
    descriptor.copy_from_slice(&policy[4..4 + FS_KEY_DESCRIPTOR_SIZE]);
    if descriptor.iter().all(|b| *b == 0) {
        return None;
    }
    Some(descriptor)
}

/// Parse a raw `FS_IOC_GET_ENCRYPTION_POLICY_EX` union buffer the pure
/// way: the version byte at offset 0 and the v2 master-key identifier
/// at offset 8 (`fscrypt_policy_v2` layout). The ioctl path
/// (`linux::get_policy`) and the `nilkeyd_records` fuzz target share
/// this helper so the offsets have exactly one definition.
pub fn parse_policy_v2_identifier(policy: &[u8; 24]) -> (u8, [u8; FSCRYPT_KEY_IDENTIFIER_SIZE]) {
    let mut id = [0u8; FSCRYPT_KEY_IDENTIFIER_SIZE];
    id.copy_from_slice(&policy[8..8 + FSCRYPT_KEY_IDENTIFIER_SIZE]);
    (policy[0], id)
}

/// Migration stance for a directory about to receive a policy (P1-3.3):
/// fscrypt encrypts new files only, and the kernel rejects SET_POLICY on a
/// non-empty directory, so a populated plaintext directory needs a factory
/// reset (the documented stance in ADR-0019) or an explicit migration --
/// never a silent "encrypted" claim over readable plaintext.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationAssessment {
    /// No policy yet and no files: safe to apply.
    Empty,
    /// No policy, but plaintext files already exist.
    PlaintextFiles(usize),
    /// A policy already exists (nothing to migrate).
    Encrypted,
}

/// Pure decision behind [`assess_migration`].
pub fn decide_migration(has_policy: bool, file_count: usize) -> MigrationAssessment {
    if has_policy {
        MigrationAssessment::Encrypted
    } else if file_count > 0 {
        MigrationAssessment::PlaintextFiles(file_count)
    } else {
        MigrationAssessment::Empty
    }
}

/// Count regular files under `dir` (bounded walk) and assess migration.
/// Best-effort: unreadable subdirectories are skipped, so the count is a
/// lower bound -- enough to refuse a populated directory, never presented
/// as an exact inventory.
#[cfg(target_os = "linux")]
pub fn assess_migration(dir: &std::path::Path, has_policy: bool) -> MigrationAssessment {
    if has_policy {
        return MigrationAssessment::Encrypted;
    }
    decide_migration(false, count_regular_files(dir))
}

#[cfg(target_os = "linux")]
fn count_regular_files(dir: &std::path::Path) -> usize {
    const LIMIT: usize = 100_000;
    let mut count = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            if count >= LIMIT {
                return count;
            }
            let path = entry.path();
            match std::fs::metadata(&path) {
                Ok(md) if md.is_dir() => stack.push(path),
                Ok(md) if md.is_file() => count += 1,
                _ => {}
            }
        }
    }
    count
}

#[cfg(not(target_os = "linux"))]
pub fn assess_migration(_dir: &std::path::Path, has_policy: bool) -> MigrationAssessment {
    if has_policy {
        MigrationAssessment::Encrypted
    } else {
        MigrationAssessment::Empty
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

/// Derive the 64-byte fscrypt v2 raw key material from the 32-byte master key
/// using SHA-256 with domain separation. Deterministic and one-way.
pub fn derive_fscrypt_key(master: &[u8]) -> [u8; FSCRYPT_MAX_KEY_SIZE] {
    let mut out = [0u8; FSCRYPT_MAX_KEY_SIZE];
    let mut counter: u8 = 0;
    for chunk in out.chunks_mut(32) {
        let mut hasher = Sha256::new();
        hasher.update(b"nilkeyd/fscrypt/v2");
        hasher.update([counter]);
        hasher.update(master);
        let digest = hasher.finalize();
        chunk.copy_from_slice(&digest[..chunk.len()]);
        counter = counter.wrapping_add(1);
    }
    out
}

/// Apply a v2 policy to `dir`, installing the derived key first.
///
/// Never panics. On a platform or filesystem without fscrypt support it
/// returns `applied: false` with a reason.
pub fn apply_fscrypt_policy(dir: &std::path::Path, master: &[u8]) -> FscryptResult {
    #[cfg(target_os = "linux")]
    {
        linux::apply(dir, master)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (dir, master);
        FscryptResult::unsupported("fscrypt is Linux-only; policy not applied on this platform")
    }
}

/// Evict the fscrypt v2 key a directory uses, so its contents become
/// unreadable without the PIN. Reads the key identifier from the directory's
/// own policy (`FS_IOC_GET_ENCRYPTION_POLICY_EX`), so no PIN or master key is
/// needed: locking must work while the device is locked.
///
/// The key is removed with `FS_IOC_REMOVE_ENCRYPTION_KEY` and the result is
/// re-checked with `FS_IOC_GET_ENCRYPTION_KEY_STATUS`. `FILES_BUSY` /
/// `OTHER_USERS` produce [`EvictStatus::StillResident`] — never a false
/// "locked".
///
/// Never panics. On a platform or filesystem without fscrypt it reports
/// [`EvictStatus::NotEncrypted`] for "there is no key here" and
/// [`EvictStatus::Failed`] for "could not determine/remove".
pub fn lock_fscrypt_dir(dir: &std::path::Path) -> EvictResult {
    #[cfg(target_os = "linux")]
    {
        linux::lock(dir)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = dir;
        EvictResult::failed("fscrypt key eviction is Linux-only; nothing was evicted")
    }
}

/// Best-effort count of open file descriptors under `dir`, scanned from
/// `/proc/<pid>/fd` on Linux. The kernel's removal ioctl reports
/// `FILES_BUSY` as a flag, not a count, so this is the only way to say how
/// many handles are visible. It is deliberately labelled best-effort: another
/// mount namespace, a hidden process, or a path alias can make it miss fds.
#[cfg(target_os = "linux")]
pub fn count_open_handles_under(dir: &std::path::Path) -> Option<usize> {
    // A directory's own fd resolves to the directory path, so a caller holding
    // the target open is counted too; that is honest for a busy report.
    let canonical = std::fs::canonicalize(dir).ok()?;
    let mut count = 0usize;
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let fds = match std::fs::read_dir(entry.path().join("fd")) {
            Ok(fds) => fds,
            Err(_) => continue,
        };
        for fd in fds.flatten() {
            if let Ok(target) = std::fs::read_link(fd.path()) {
                if target.starts_with(&canonical) {
                    count += 1;
                }
            }
        }
    }
    Some(count)
}

#[cfg(not(target_os = "linux"))]
pub fn count_open_handles_under(_dir: &std::path::Path) -> Option<usize> {
    None
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{
        derive_fscrypt_key, FscryptResult, RemovalAttempt, RemovalError,
        FSCRYPT_KEY_SPEC_TYPE_IDENTIFIER, FSCRYPT_MAX_KEY_SIZE,
    };
    use std::os::unix::io::AsRawFd;

    // _IOC direction bits.
    const IOC_READ: u32 = 2;
    const IOC_WRITE: u32 = 1;

    const fn ioc(dir: u32, nr: u32, size: usize) -> libc::c_ulong {
        (((dir as u64) << 30) | ((size as u64) << 16) | ((b'f' as u64) << 8) | nr as u64)
            as libc::c_ulong
    }

    /// `FS_IOC_SET_ENCRYPTION_POLICY` is encoded against `struct
    /// fscrypt_policy_v1` (12 bytes) by the kernel UAPI even when a v2 policy
    /// is passed.
    pub const FS_IOC_SET_ENCRYPTION_POLICY: libc::c_ulong = ioc(IOC_READ, 19, 12);
    /// `FS_IOC_ADD_ENCRYPTION_KEY` — size is `sizeof(struct fscrypt_add_key_arg)`.
    pub const FS_IOC_ADD_ENCRYPTION_KEY: libc::c_ulong = ioc(
        IOC_READ | IOC_WRITE,
        23,
        std::mem::size_of::<FscryptAddKeyArg>(),
    );
    /// `FS_IOC_GET_ENCRYPTION_POLICY_EX` is encoded against the 9-byte
    /// `{ __u64 policy_size; union { ... } }` header, not the 32-byte struct.
    pub const FS_IOC_GET_ENCRYPTION_POLICY_EX: libc::c_ulong = ioc(IOC_READ | IOC_WRITE, 22, 9);
    /// `FS_IOC_REMOVE_ENCRYPTION_KEY` — `sizeof(struct fscrypt_remove_key_arg)`.
    pub const FS_IOC_REMOVE_ENCRYPTION_KEY: libc::c_ulong = ioc(
        IOC_READ | IOC_WRITE,
        24,
        std::mem::size_of::<FscryptRemoveKeyArg>(),
    );
    /// `FS_IOC_REMOVE_ENCRYPTION_KEY_ALL_USERS` — same argument, removes the
    /// key even when another keyring user still claims it.
    pub const FS_IOC_REMOVE_ENCRYPTION_KEY_ALL_USERS: libc::c_ulong = ioc(
        IOC_READ | IOC_WRITE,
        25,
        std::mem::size_of::<FscryptRemoveKeyArg>(),
    );
    /// `FS_IOC_GET_ENCRYPTION_KEY_STATUS` — Linux 5.14+.
    pub const FS_IOC_GET_ENCRYPTION_KEY_STATUS: libc::c_ulong = ioc(
        IOC_READ | IOC_WRITE,
        26,
        std::mem::size_of::<FscryptGetKeyStatusArg>(),
    );

    /// Matches `struct fscrypt_key_specifier` (40 bytes: type, reserved,
    /// 32-byte union).
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct FscryptKeySpecifier {
        pub type_: u32,
        pub reserved: u32,
        pub union_bytes: [u8; 32],
    }

    /// Matches the fixed header of `struct fscrypt_add_key_arg` (80 bytes,
    /// before the trailing `raw[]`). `flags` is zero, i.e. raw (not
    /// hardware-wrapped) key material.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct FscryptAddKeyArg {
        pub key_spec: FscryptKeySpecifier,
        pub raw_size: u32,
        pub key_id: u32,
        pub flags: u32,
        pub reserved: [u32; 7],
    }

    /// Matches `struct fscrypt_policy_v2` (24 bytes).
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct FscryptPolicyV2 {
        pub version: u8,
        pub contents_encryption_mode: u8,
        pub filenames_encryption_mode: u8,
        pub flags: u8,
        pub log2_data_unit_size: u8,
        pub reserved: [u8; 3],
        pub master_key_identifier: [u8; super::FSCRYPT_KEY_IDENTIFIER_SIZE],
    }

    /// Matches `struct fscrypt_get_policy_ex_arg`: policy_size + the largest
    /// policy union member (v2, 24 bytes).
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct FscryptGetPolicyExArg {
        pub policy_size: u64,
        pub policy: [u8; 24],
    }

    /// Matches `struct fscrypt_remove_key_arg` (64 bytes).
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct FscryptRemoveKeyArg {
        pub key_spec: FscryptKeySpecifier,
        pub removal_status_flags: u32,
        pub reserved: [u32; 5],
    }

    /// Matches `struct fscrypt_get_key_status_arg` (128 bytes).
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct FscryptGetKeyStatusArg {
        pub key_spec: FscryptKeySpecifier,
        pub reserved: [u32; 6],
        pub status: u32,
        pub status_flags: u32,
        pub user_count: u32,
        pub out_reserved: [u32; 13],
    }

    const _: () = assert!(std::mem::size_of::<FscryptKeySpecifier>() == 40);
    const _: () = assert!(std::mem::size_of::<FscryptAddKeyArg>() == 80);
    const _: () = assert!(std::mem::size_of::<FscryptPolicyV2>() == 24);
    const _: () = assert!(std::mem::size_of::<FscryptGetPolicyExArg>() == 32);
    const _: () = assert!(std::mem::size_of::<FscryptRemoveKeyArg>() == 64);
    const _: () = assert!(std::mem::size_of::<FscryptGetKeyStatusArg>() == 128);

    /// Read the directory's current policy. `Ok(None)` means "not encrypted"
    /// (the kernel returns `ENODATA`). The version is at union offset 0 and the
    /// v2 identifier at union offset 8 (`fscrypt_policy_v2` layout).
    fn get_policy_raw(fd: std::os::unix::io::RawFd) -> std::io::Result<Option<[u8; 24]>> {
        let mut arg = FscryptGetPolicyExArg {
            policy_size: std::mem::size_of::<FscryptPolicyV2>() as u64,
            policy: [0u8; 24],
        };
        let ret = unsafe { libc::ioctl(fd, FS_IOC_GET_ENCRYPTION_POLICY_EX as _, &mut arg) };
        if ret < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ENODATA) {
                return Ok(None);
            }
            return Err(err);
        }
        Ok(Some(arg.policy))
    }

    fn get_policy(
        fd: std::os::unix::io::RawFd,
    ) -> std::io::Result<Option<(u8, [u8; super::FSCRYPT_KEY_IDENTIFIER_SIZE])>> {
        match get_policy_raw(fd)? {
            None => Ok(None),
            Some(policy) => Ok(Some(super::parse_policy_v2_identifier(&policy))),
        }
    }

    fn unsupported(op: &str, err: std::io::Error) -> FscryptResult {
        let reason = match err.raw_os_error() {
            Some(libc::ENOTTY) => {
                format!(
                    "{} unsupported: filesystem does not support fscrypt (ENOTTY)",
                    op
                )
            }
            Some(libc::EOPNOTSUPP) => {
                format!(
                    "{} unsupported: fscrypt not enabled on this filesystem (EOPNOTSUPP)",
                    op
                )
            }
            Some(libc::EINVAL) => format!("{} unsupported: invalid fscrypt configuration", op),
            Some(libc::ENOTEMPTY) => format!(
                "{} failed: directory is not empty; existing plaintext cannot be retroactively encrypted",
                op
            ),
            Some(libc::EPERM) => format!("{} unsupported: requires root/CAP_SYS_ADMIN", op),
            _ => format!("{} failed: {}", op, err),
        };
        FscryptResult::unsupported(reason)
    }

    pub(super) fn apply(dir: &std::path::Path, master: &[u8]) -> FscryptResult {
        let file = match std::fs::File::open(dir) {
            Ok(f) => f,
            Err(e) => {
                return FscryptResult::unsupported(format!("cannot open {}: {}", dir.display(), e))
            }
        };
        let fd = file.as_raw_fd();

        let raw_key = derive_fscrypt_key(master);
        let header = FscryptAddKeyArg {
            key_spec: FscryptKeySpecifier {
                type_: FSCRYPT_KEY_SPEC_TYPE_IDENTIFIER,
                reserved: 0,
                union_bytes: [0u8; 32],
            },
            raw_size: FSCRYPT_MAX_KEY_SIZE as u32,
            key_id: 0,
            flags: 0,
            reserved: [0u32; 7],
        };

        let header_size = std::mem::size_of::<FscryptAddKeyArg>();
        let mut buf = Vec::with_capacity(header_size + raw_key.len());
        // SAFETY: FscryptAddKeyArg is repr(C) and fully initialized; we copy its
        // exact size into the front of `buf` before appending the raw key.
        let header_bytes = unsafe {
            std::slice::from_raw_parts(&header as *const FscryptAddKeyArg as *const u8, header_size)
        };
        buf.extend_from_slice(header_bytes);
        buf.extend_from_slice(&raw_key);

        let ret = unsafe { libc::ioctl(fd, FS_IOC_ADD_ENCRYPTION_KEY as _, buf.as_mut_ptr()) };
        if ret < 0 {
            return unsupported("FS_IOC_ADD_ENCRYPTION_KEY", std::io::Error::last_os_error());
        }

        // The kernel writes the computed 16-byte identifier into the key spec's
        // union (offset 8 within the header).
        let mut identifier = [0u8; super::FSCRYPT_KEY_IDENTIFIER_SIZE];
        identifier.copy_from_slice(&buf[8..8 + super::FSCRYPT_KEY_IDENTIFIER_SIZE]);

        // Idempotence is not enough: an EEXIST must be distinguishable from
        // "already encrypted with *this* key". A different key means the data
        // is unreadable, and reporting success would be a lie.
        let existing = match get_policy(fd) {
            Ok(v) => v,
            Err(e) => return unsupported("FS_IOC_GET_ENCRYPTION_POLICY_EX", e),
        };
        match super::decide_policy(existing, &identifier) {
            super::PolicyAction::AlreadyApplied => {
                return FscryptResult::applied(
                    format!("{} already uses this fscrypt v2 key", dir.display()),
                    identifier,
                )
            }
            super::PolicyAction::Conflict => {
                return FscryptResult::unsupported(format!(
                    "{} is encrypted with a different key; refusing to report success",
                    dir.display()
                ))
            }
            super::PolicyAction::LegacyUnsupported => {
                return FscryptResult::unsupported(format!(
                    "{} uses a v1/unknown encryption policy; fscrypt v2 is required",
                    dir.display()
                ))
            }
            super::PolicyAction::Set => {
                // P1-3.3 stance: never silently set a policy over existing
                // plaintext (the kernel rejects it with ENOTEMPTY anyway).
                // Name the count so the user gets the honest instruction:
                // factory reset / explicit migration first (ADR-0019).
                if let super::MigrationAssessment::PlaintextFiles(n) =
                    super::assess_migration(dir, false)
                {
                    return FscryptResult::unsupported(format!(
                        "{} contains {} existing plaintext file(s); fscrypt encrypts new files only -- \
                         factory reset or migrate first (ADR-0019), not retroactive encryption",
                        dir.display(),
                        n
                    ));
                }
            }
        }

        let policy = FscryptPolicyV2 {
            version: super::FSCRYPT_POLICY_V2,
            contents_encryption_mode: super::FSCRYPT_MODE_AES_256_XTS,
            filenames_encryption_mode: super::FSCRYPT_MODE_AES_256_CTS,
            flags: 0,
            log2_data_unit_size: 0,
            reserved: [0u8; 3],
            master_key_identifier: identifier,
        };

        let ret = unsafe { libc::ioctl(fd, FS_IOC_SET_ENCRYPTION_POLICY as _, &policy) };
        if ret < 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::EEXIST) {
                // A concurrent writer won the race: verify what landed instead
                // of assuming it used our key.
                return match get_policy(fd) {
                    Ok(existing) => match super::decide_policy(existing, &identifier) {
                        super::PolicyAction::AlreadyApplied => FscryptResult::applied(
                            format!("{} already uses this fscrypt v2 key", dir.display()),
                            identifier,
                        ),
                        _ => FscryptResult::unsupported(format!(
                            "{} acquired a policy that does not match this key",
                            dir.display()
                        )),
                    },
                    Err(e) => unsupported("FS_IOC_GET_ENCRYPTION_POLICY_EX", e),
                };
            }
            return unsupported("FS_IOC_SET_ENCRYPTION_POLICY", err);
        }

        FscryptResult::applied(
            format!("applied fscrypt v2 AES-256-XTS policy to {}", dir.display()),
            identifier,
        )
    }

    fn spec_for_identifier(id: &[u8; super::FSCRYPT_KEY_IDENTIFIER_SIZE]) -> FscryptKeySpecifier {
        let mut spec = FscryptKeySpecifier {
            type_: super::FSCRYPT_KEY_SPEC_TYPE_IDENTIFIER,
            reserved: 0,
            union_bytes: [0u8; 32],
        };
        spec.union_bytes[..id.len()].copy_from_slice(id);
        spec
    }

    fn spec_for_descriptor(desc: &[u8; super::FS_KEY_DESCRIPTOR_SIZE]) -> FscryptKeySpecifier {
        let mut spec = FscryptKeySpecifier {
            type_: super::FSCRYPT_KEY_SPEC_TYPE_DESCRIPTOR,
            reserved: 0,
            union_bytes: [0u8; 32],
        };
        spec.union_bytes[..desc.len()].copy_from_slice(desc);
        spec
    }

    fn map_errno(err: &std::io::Error) -> RemovalError {
        match err.raw_os_error() {
            Some(libc::ENOKEY) => RemovalError::KeyNotFound,
            Some(libc::EBUSY) => RemovalError::Busy,
            Some(libc::EACCES) | Some(libc::EPERM) => RemovalError::PermissionDenied,
            Some(libc::ENOTTY) | Some(libc::EOPNOTSUPP) | Some(libc::ENOSYS) => {
                RemovalError::Unsupported
            }
            Some(other) => RemovalError::Other(other),
            None => RemovalError::Other(0),
        }
    }

    /// Read the key's presence with `FS_IOC_GET_ENCRYPTION_KEY_STATUS`.
    /// Returns `(presence, user_count)`.
    fn get_key_status(
        fd: std::os::unix::io::RawFd,
        spec: FscryptKeySpecifier,
    ) -> std::io::Result<(super::KeyPresence, u32)> {
        let mut arg = FscryptGetKeyStatusArg {
            key_spec: spec,
            reserved: [0u32; 6],
            status: 0,
            status_flags: 0,
            user_count: 0,
            out_reserved: [0u32; 13],
        };
        let ret = unsafe { libc::ioctl(fd, FS_IOC_GET_ENCRYPTION_KEY_STATUS as _, &mut arg) };
        if ret < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let presence = match arg.status {
            super::FSCRYPT_KEY_STATUS_ABSENT => super::KeyPresence::Absent,
            super::FSCRYPT_KEY_STATUS_PRESENT => super::KeyPresence::Present,
            super::FSCRYPT_KEY_STATUS_INCOMPLETELY_REMOVED => {
                super::KeyPresence::IncompletelyRemoved
            }
            other => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("unknown FS_IOC_GET_ENCRYPTION_KEY_STATUS code {}", other),
                ))
            }
        };
        Ok((presence, arg.user_count))
    }

    /// One `FS_IOC_REMOVE_ENCRYPTION_KEY` call (or an `_ALL_USERS` retry when
    /// another keyring user still claims the key).
    fn remove_key(fd: std::os::unix::io::RawFd, spec: FscryptKeySpecifier) -> RemovalAttempt {
        let mut arg = FscryptRemoveKeyArg {
            key_spec: spec,
            removal_status_flags: 0,
            reserved: [0u32; 5],
        };
        let ret = unsafe { libc::ioctl(fd, FS_IOC_REMOVE_ENCRYPTION_KEY as _, &mut arg) };
        if ret < 0 {
            return RemovalAttempt::Err(map_errno(&std::io::Error::last_os_error()));
        }
        let mut flags = arg.removal_status_flags;

        // The plain ioctl only drops *this* user's claim. On a phone the key is
        // added by root; if some other keyring user still claims it the key
        // stays resident, which would make a "locked" report a lie. Retry with
        // ALL_USERS (same CAP_SYS_ADMIN requirement) and re-read the flags.
        if flags & super::FSCRYPT_KEY_REMOVAL_STATUS_FLAG_OTHER_USERS != 0 {
            let mut all = FscryptRemoveKeyArg {
                key_spec: spec,
                removal_status_flags: 0,
                reserved: [0u32; 5],
            };
            let ret =
                unsafe { libc::ioctl(fd, FS_IOC_REMOVE_ENCRYPTION_KEY_ALL_USERS as _, &mut all) };
            if ret < 0 {
                return RemovalAttempt::Err(map_errno(&std::io::Error::last_os_error()));
            }
            flags |= all.removal_status_flags;
        }

        let (status_after, user_count) = match get_key_status(fd, spec) {
            Ok((presence, users)) => (Some(presence), users),
            // Older kernels (< 5.14) have REMOVE but not GET_KEY_STATUS. The
            // result is then reported as unverified rather than guessed.
            Err(_) => (None, 0),
        };
        RemovalAttempt::Ok {
            flags,
            user_count,
            status_after,
        }
    }

    /// Locate the mount root of the filesystem containing `dir` from
    /// `/proc/self/mountinfo`, so the removal ioctl can be issued from an
    /// inode that is not itself under the key being evicted.
    ///
    /// This matters: `FS_IOC_REMOVE_ENCRYPTION_KEY` reports `FILES_BUSY` if any
    /// inode using the key is still open — including the directory fd used to
    /// issue the ioctl. Issuing it from the (unencrypted) filesystem root
    /// avoids keeping the target directory busy ourselves.
    pub(super) fn mount_root(dir: &std::path::Path) -> Option<std::path::PathBuf> {
        let canonical = std::fs::canonicalize(dir).ok()?;
        let text = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
        let mut best: Option<(usize, std::path::PathBuf)> = None;
        for line in text.lines() {
            // Fields before the separator: id parent major:minor root
            // mountpoint options... Field 5 (index 4) is the mount point.
            let mount_point = match line.split_whitespace().nth(4) {
                Some(field) => field,
                None => continue,
            };
            let decoded = decode_mountinfo_escapes(mount_point.as_bytes());
            let path = std::path::PathBuf::from(decoded);
            if canonical.starts_with(&path) {
                let len = path.as_os_str().len();
                if best.as_ref().is_none_or(|(best_len, _)| len > *best_len) {
                    best = Some((len, path));
                }
            }
        }
        best.map(|(_, path)| path)
    }

    /// Decode the octal escapes (`\040` for a space, ...) mountinfo uses.
    pub(super) fn decode_mountinfo_escapes(raw: &[u8]) -> String {
        let mut out = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            if raw[i] == b'\\' && i + 3 < raw.len() {
                let digits = std::str::from_utf8(&raw[i + 1..i + 4]).ok();
                if let Some(value) = digits.and_then(|d| u8::from_str_radix(d, 8).ok()) {
                    out.push(value);
                    i += 4;
                    continue;
                }
            }
            out.push(raw[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    pub(super) fn lock(dir: &std::path::Path) -> super::EvictResult {
        let file = match std::fs::File::open(dir) {
            Ok(f) => f,
            Err(e) => {
                if e.raw_os_error() == Some(libc::ENOENT) {
                    return super::EvictResult::not_encrypted(format!(
                        "{}: does not exist (no key resident)",
                        dir.display()
                    ));
                }
                if e.raw_os_error() == Some(libc::ENOTTY)
                    || e.raw_os_error() == Some(libc::EOPNOTSUPP)
                {
                    return super::EvictResult::not_encrypted(format!(
                        "{}: filesystem has no fscrypt support (no key resident)",
                        dir.display()
                    ));
                }
                return super::EvictResult::failed(format!(
                    "{}: cannot open to evict its key: {}",
                    dir.display(),
                    e
                ));
            }
        };

        let existing = match get_policy_raw(file.as_raw_fd()) {
            Ok(v) => v,
            Err(e) => {
                return match e.raw_os_error() {
                    Some(libc::ENOTTY) | Some(libc::EOPNOTSUPP) => {
                        super::EvictResult::not_encrypted(format!(
                            "{}: filesystem has no fscrypt support (no key resident)",
                            dir.display()
                        ))
                    }
                    _ => super::EvictResult::failed(format!(
                        "{}: cannot read the encryption policy: {}",
                        dir.display(),
                        e
                    )),
                }
            }
        };
        let display = dir.display().to_string();
        // (key spec, hex label for the result). v1 policies name their key by
        // the 8-byte descriptor at offset 4 (P1-3.2: evict those too, instead
        // of refusing -- a v1 key left resident is still unlocked data).
        let (spec, id_hex) = match existing {
            None => {
                return super::EvictResult::not_encrypted(format!(
                    "{}: not encrypted; no key to evict",
                    display
                ))
            }
            Some(policy) if policy[0] == super::FSCRYPT_POLICY_V2 => {
                let mut id = [0u8; super::FSCRYPT_KEY_IDENTIFIER_SIZE];
                id.copy_from_slice(&policy[8..8 + super::FSCRYPT_KEY_IDENTIFIER_SIZE]);
                (spec_for_identifier(&id), super::hex(&id))
            }
            Some(policy) => match super::v1_descriptor(&policy) {
                Some(desc) => (spec_for_descriptor(&desc), super::hex(&desc)),
                None => {
                    return super::EvictResult::failed(format!(
                        "{}: policy version {} has no readable v1 descriptor or v2 identifier; refusing to guess which key to evict",
                        display, policy[0]
                    ))
                }
            },
        };
        // Drop the target directory's fd before removing: an inode using the
        // key that is still open makes the kernel keep the key (FILES_BUSY).
        drop(file);

        // Issue the key ioctls from the filesystem root. It is on the same
        // superblock (so the same fscrypt keyring) but normally not encrypted,
        // so we do not keep the target's key busy ourselves. If mountinfo is
        // unavailable, fall back to the directory and report FILES_BUSY
        // honestly rather than claiming a lock.
        let anchor_path = mount_root(dir).unwrap_or_else(|| dir.to_path_buf());
        let anchor = match std::fs::File::open(&anchor_path) {
            Ok(f) => f,
            Err(e) => {
                return super::EvictResult::failed(format!(
                    "{}: cannot open the filesystem mount point {}: {}",
                    display,
                    anchor_path.display(),
                    e
                ))
            }
        };
        let fd = anchor.as_raw_fd();

        let before = match get_key_status(fd, spec) {
            Ok((presence, _)) => presence,
            Err(e) => match e.raw_os_error() {
                // No status ioctl: still try the removal, but the result is
                // reported as unverified.
                Some(libc::ENOTTY) | Some(libc::EOPNOTSUPP) | Some(libc::ENOSYS) => {
                    super::KeyPresence::Present
                }
                _ => {
                    return super::EvictResult::failed(format!(
                        "{}: cannot query the key status before eviction: {}",
                        display, e
                    ))
                }
            },
        };

        let mut result = match super::decide_eviction(before) {
            super::EvictAction::AlreadyLocked => super::interpret_removal(
                &display,
                before,
                RemovalAttempt::Err(RemovalError::KeyNotFound),
            ),
            super::EvictAction::Remove => {
                super::interpret_removal(&display, before, remove_key(fd, spec))
            }
        };
        result.key_identifier_hex = Some(id_hex);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_descriptor_extracts_offset_4_and_rejects_other_versions() {
        let mut policy = [0u8; 24];
        // fscrypt_policy_v1: version(0) contents filenames flags descriptor[8]
        policy[0] = FSCRYPT_POLICY_V1;
        policy[4..12].copy_from_slice(&[0xde, 0xad, 1, 2, 3, 4, 5, 6]);
        assert_eq!(v1_descriptor(&policy), Some([0xde, 0xad, 1, 2, 3, 4, 5, 6]));
        policy[0] = FSCRYPT_POLICY_V2;
        assert_eq!(v1_descriptor(&policy), None);
        // Zero descriptor is not a usable key name.
        let mut empty = [0u8; 24];
        empty[0] = FSCRYPT_POLICY_V1;
        assert_eq!(v1_descriptor(&empty), None);
    }

    #[test]
    fn committed_policy_seed_parses_as_v2_with_its_identifier() {
        // The nilkeyd_records fuzz seed: version byte 2 at offset 0,
        // identifier 0x10..=0x1f at offset 8. Pins the shared offsets
        // so the seed and the parser cannot drift apart silently.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fuzz/corpus/nilkeyd_records/seed-004");
        let bytes = std::fs::read(&path).expect("policy seed must exist in-tree");
        assert_eq!(bytes.len(), 24);
        let mut policy = [0u8; 24];
        policy.copy_from_slice(&bytes);
        let (version, id) = parse_policy_v2_identifier(&policy);
        assert_eq!(version, FSCRYPT_POLICY_V2);
        assert_eq!(
            id,
            [
                0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d,
                0x1e, 0x1f
            ]
        );
        assert_eq!(v1_descriptor(&policy), None);
    }

    #[test]
    fn migration_assessment_distinguishes_empty_plaintext_and_encrypted() {
        assert_eq!(decide_migration(true, 5), MigrationAssessment::Encrypted);
        assert_eq!(decide_migration(false, 0), MigrationAssessment::Empty);
        assert_eq!(
            decide_migration(false, 3),
            MigrationAssessment::PlaintextFiles(3)
        );
    }

    #[test]
    fn derive_key_is_64_bytes_and_deterministic() {
        let master = [7u8; 32];
        let a = derive_fscrypt_key(&master);
        let b = derive_fscrypt_key(&master);
        assert_eq!(a, b);
        assert_eq!(a.len(), FSCRYPT_MAX_KEY_SIZE);
        assert_ne!(&a[..32], &master[..]);
        assert_ne!(derive_fscrypt_key(&[8u8; 32]), a);
    }

    #[test]
    fn apply_policy_is_fallible_not_panicking() {
        let missing = std::path::Path::new("/definitely/not/a/real/directory/onuron");
        let result = apply_fscrypt_policy(missing, &[0u8; 32]);
        assert!(!result.applied);
        assert!(!result.detail.is_empty());
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn non_linux_reports_platform() {
        let dir = std::env::temp_dir();
        let result = apply_fscrypt_policy(&dir, &[0u8; 32]);
        assert!(!result.applied);
        assert!(result.detail.contains("Linux-only"), "{}", result.detail);
    }

    #[test]
    fn deciding_on_an_existing_policy_never_confuses_keys() {
        let wanted = [0x11u8; FSCRYPT_KEY_IDENTIFIER_SIZE];
        assert_eq!(decide_policy(None, &wanted), PolicyAction::Set);

        let same = [0x11u8; FSCRYPT_KEY_IDENTIFIER_SIZE];
        assert_eq!(
            decide_policy(Some((FSCRYPT_POLICY_V2, same)), &wanted),
            PolicyAction::AlreadyApplied
        );

        let different = [0x22u8; FSCRYPT_KEY_IDENTIFIER_SIZE];
        assert_eq!(
            decide_policy(Some((FSCRYPT_POLICY_V2, different)), &wanted),
            PolicyAction::Conflict
        );

        // Real fscrypt_policy_v1::version is 0, not 1.
        assert_eq!(
            decide_policy(Some((0, [0u8; FSCRYPT_KEY_IDENTIFIER_SIZE])), &wanted),
            PolicyAction::LegacyUnsupported
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn kernel_struct_sizes_match() {
        assert_eq!(std::mem::size_of::<linux::FscryptKeySpecifier>(), 40);
        assert_eq!(std::mem::size_of::<linux::FscryptAddKeyArg>(), 80);
        assert_eq!(std::mem::size_of::<linux::FscryptPolicyV2>(), 24);
        assert_eq!(std::mem::size_of::<linux::FscryptGetPolicyExArg>(), 32);
        assert_eq!(std::mem::size_of::<linux::FscryptRemoveKeyArg>(), 64);
        assert_eq!(std::mem::size_of::<linux::FscryptGetKeyStatusArg>(), 128);
        assert_eq!(linux::FS_IOC_SET_ENCRYPTION_POLICY, 0x800C_6613);
        assert_eq!(linux::FS_IOC_ADD_ENCRYPTION_KEY, 0xC050_6617);
        // _IOWR('f', 22, __u8[9]) — size 9, not 32.
        assert_eq!(linux::FS_IOC_GET_ENCRYPTION_POLICY_EX, 0xC009_6616);
        // Removal is nr 24 / 25 (nr 20 is GET_ENCRYPTION_PWSALT); status nr 26.
        assert_eq!(linux::FS_IOC_REMOVE_ENCRYPTION_KEY, 0xC040_6618);
        assert_eq!(linux::FS_IOC_REMOVE_ENCRYPTION_KEY_ALL_USERS, 0xC040_6619);
        assert_eq!(linux::FS_IOC_GET_ENCRYPTION_KEY_STATUS, 0xC080_661A);
    }

    #[test]
    fn eviction_decision_is_idempotent_when_the_key_is_absent() {
        assert_eq!(
            decide_eviction(KeyPresence::Absent),
            EvictAction::AlreadyLocked
        );
        assert_eq!(decide_eviction(KeyPresence::Present), EvictAction::Remove);
        assert_eq!(
            decide_eviction(KeyPresence::IncompletelyRemoved),
            EvictAction::Remove
        );
    }

    #[test]
    fn an_absent_key_is_reported_locked_without_a_change() {
        let r = interpret_removal(
            "/data/user",
            KeyPresence::Absent,
            RemovalAttempt::Ok {
                flags: 0,
                user_count: 0,
                status_after: Some(KeyPresence::Absent),
            },
        );
        assert_eq!(r.status, EvictStatus::AlreadyLocked);
        assert!(r.locked());
        assert!(!r.changed);
        assert!(r.verified);
        assert!(r.detail.contains("already locked"), "{}", r.detail);
    }

    #[test]
    fn a_verified_removal_reports_locked_evicted() {
        let r = interpret_removal(
            "/data/user",
            KeyPresence::Present,
            RemovalAttempt::Ok {
                flags: 0,
                user_count: 0,
                status_after: Some(KeyPresence::Absent),
            },
        );
        assert_eq!(r.status, EvictStatus::Evicted);
        assert!(r.locked() && r.changed && r.verified);
        assert!(r.detail.contains("LOCKED (key evicted)"), "{}", r.detail);
    }

    #[test]
    fn files_busy_is_reported_as_resident_not_locked() {
        // Honesty gate: the ioctl returns 0 but the key is still present
        // because a file is open. This must never read as "locked".
        let r = interpret_removal(
            "/data/user",
            KeyPresence::Present,
            RemovalAttempt::Ok {
                flags: FSCRYPT_KEY_REMOVAL_STATUS_FLAG_FILES_BUSY,
                user_count: 1,
                status_after: Some(KeyPresence::Present),
            },
        );
        assert_eq!(r.status, EvictStatus::StillResident);
        assert!(!r.locked());
        assert!(!r.changed);
        assert!(r.files_busy);
        assert!(r.detail.contains("still resident"), "{}", r.detail);
        assert!(r.detail.contains("NOT locked"), "{}", r.detail);
    }

    #[test]
    fn other_users_is_reported_as_resident_not_locked() {
        let r = interpret_removal(
            "/data/user",
            KeyPresence::Present,
            RemovalAttempt::Ok {
                flags: FSCRYPT_KEY_REMOVAL_STATUS_FLAG_OTHER_USERS,
                user_count: 2,
                status_after: Some(KeyPresence::Present),
            },
        );
        assert_eq!(r.status, EvictStatus::StillResident);
        assert!(!r.locked());
        assert!(r.detail.contains("OTHER_USERS"), "{}", r.detail);
    }

    #[test]
    fn ebusy_errno_is_reported_as_resident() {
        let r = interpret_removal(
            "/data/user",
            KeyPresence::Present,
            RemovalAttempt::Err(RemovalError::Busy),
        );
        assert_eq!(r.status, EvictStatus::StillResident);
        assert!(r.files_busy);
        assert!(!r.locked());
    }

    #[test]
    fn a_zero_return_with_a_present_key_is_not_locked() {
        let r = interpret_removal(
            "/data/user",
            KeyPresence::Present,
            RemovalAttempt::Ok {
                flags: 0,
                user_count: 1,
                status_after: Some(KeyPresence::Present),
            },
        );
        assert_eq!(r.status, EvictStatus::StillResident);
        assert!(!r.locked());
        assert!(r.detail.contains("still present"), "{}", r.detail);
    }

    #[test]
    fn unverified_removal_is_still_locked_but_flagged_unverified() {
        let r = interpret_removal(
            "/data/user",
            KeyPresence::Present,
            RemovalAttempt::Ok {
                flags: 0,
                user_count: 0,
                status_after: None,
            },
        );
        assert_eq!(r.status, EvictStatus::Evicted);
        assert!(r.locked() && r.changed);
        assert!(!r.verified);
        assert!(r.detail.contains("cannot confirm"), "{}", r.detail);
    }

    #[test]
    fn enokey_after_a_race_is_already_locked() {
        let r = interpret_removal(
            "/data/user",
            KeyPresence::Present,
            RemovalAttempt::Err(RemovalError::KeyNotFound),
        );
        assert_eq!(r.status, EvictStatus::AlreadyLocked);
        assert!(r.locked() && r.verified && !r.changed);
    }

    #[test]
    fn permission_and_unknown_errors_never_claim_locked() {
        for err in [
            RemovalError::PermissionDenied,
            RemovalError::Unsupported,
            RemovalError::Other(libc::EIO),
        ] {
            let r = interpret_removal("/data/user", KeyPresence::Present, RemovalAttempt::Err(err));
            assert_eq!(r.status, EvictStatus::Failed, "{:?}", err);
            assert!(!r.locked());
            assert!(!r.detail.is_empty());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mountinfo_escapes_are_decoded() {
        assert_eq!(linux::decode_mountinfo_escapes(b"/data"), "/data");
        assert_eq!(
            linux::decode_mountinfo_escapes(b"/media/a\\040b\\134c"),
            "/media/a b\\c"
        );
        // A truncated escape is left as-is instead of being dropped.
        assert_eq!(linux::decode_mountinfo_escapes(b"/x\\04"), "/x\\04");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_mount_root_of_proc_is_proc() {
        // /proc is always a separate mount in the dev container and the guest;
        // lock uses this to issue key ioctls from an unencrypted inode.
        let root = linux::mount_root(std::path::Path::new("/proc/self")).unwrap();
        assert_eq!(root, std::path::PathBuf::from("/proc"));
    }

    #[test]
    fn locking_missing_or_unsupported_paths_never_panics() {
        let missing = std::path::Path::new("/definitely/not/a/real/directory/onuron");
        let r = lock_fscrypt_dir(missing);
        assert!(!r.locked());
        assert!(!r.detail.is_empty());
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn non_linux_lock_is_reported_as_failed() {
        let r = lock_fscrypt_dir(&std::env::temp_dir());
        assert_eq!(r.status, EvictStatus::Failed);
        assert!(r.detail.contains("Linux-only"), "{}", r.detail);
    }
}
