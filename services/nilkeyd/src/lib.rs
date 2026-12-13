// services/nilkeyd/src/lib.rs — Encryption-at-rest logic for nilkeyd
//
// Key hierarchy
// -------------
//   device secret : 32 random bytes stored next to the wrapped record at
//                   /data/nilos/device.secret (mode 0o400) when no TPM is
//                   available. It survives a reboot, but it is on the same disk
//                   as the record, so it is not a second factor against disk
//                   theft — the PIN is.
//   KEK           : Argon2id(PIN, salt, params) mixed with the device secret
//                   via SHA-256 domain separation. Records written before the
//                   Argon2id change carry `"kdf": "pbkdf2-sha256"` (or omit the
//                   field entirely, which defaults to PBKDF2) and still
//                   unwrap; they are rewritten on the next successful unlock.
//   master key    : 32 random bytes, generated once and stored only *wrapped*
//                   (AES-256-GCM under the KEK) in the key record file.
//
// A wrong PIN cannot decrypt the record. Changing the PIN re-wraps the same
// master key, so previously encrypted data keeps working without re-encryption.
//
// Recovery: losing the device secret makes /data unrecoverable. Back up the
// device secret and the key record together; there is no other recovery path.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use argon2::{Algorithm, Argon2, Params, Version};
use nilprotocol::{Frame, MessageType};
use ring::aead;
use ring::pbkdf2;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub mod durable;
pub mod fscrypt;
pub use durable::write_file_atomic;
pub use fscrypt::{
    apply_fscrypt_policy, count_open_handles_under, decide_eviction, decide_policy,
    interpret_removal, lock_fscrypt_dir, EvictAction, EvictResult, EvictStatus, FscryptResult,
    KeyPresence, PolicyAction, RemovalAttempt, RemovalError,
};

/// Directories whose *new* files are encrypted when the user unlocks.
///
/// Deliberately excluded: `/data/system`, `/data/nilos` and `/data/config`
/// (boot/unlock metadata that must be readable before the PIN exists) and
/// `/data/app` (installed code, not user data).
pub const FSCRYPT_TARGET_DIRS: &[&str] = &[
    "/data/user",
    "/data/data",
    "/data/notes",
    "/data/sms",
    "/data/contacts",
    "/data/calls",
    "/data/media",
    "/data/dcim",
    "/data/music",
    "/data/vpn",
];

/// The default unlock-time encryption targets.
pub fn default_fscrypt_dirs() -> Vec<std::path::PathBuf> {
    FSCRYPT_TARGET_DIRS
        .iter()
        .map(std::path::PathBuf::from)
        .collect()
}

/// Master/KEK length in bytes.
pub const KEY_LEN: usize = 32;
/// Iteration count for legacy `pbkdf2-sha256` records. New records use
/// Argon2id; this constant only documents what older records contain.
pub const PBKDF2_ITERATIONS: u32 = 100_000;
/// KDF identifiers stored in the wrapped-key record.
pub const KDF_PBKDF2_SHA256: &str = "pbkdf2-sha256";
pub const KDF_ARGON2ID: &str = "argon2id";
/// Current key-record format version.
///
/// The JSON shape is backward compatible (the `kdf`/`kdf_params` fields are
/// optional), so the format version stays 1; the KDF version is the `kdf`
/// field. A reader that predates Argon2id sees `kdf_iterations == 0` on new
/// records and refuses them with `InvalidFormat` instead of deriving a wrong
/// key.
pub const RECORD_FORMAT_VERSION: u32 = 1;

const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;
const FINGERPRINT_LEN: usize = 8;
const PBKDF2_MAX_ITERATIONS: u32 = 10_000_000;

/// Argon2id parameters for wrapped-key derivation. The defaults are the OWASP
/// "memory-constrained device" profile and are the only parameters new records
/// are written with. Records are parsed back through the same bounds check so
/// a hostile JSON file cannot request an unbounded allocation or runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Argon2idParams {
    m_kib: u32,
    t_cost: u32,
    p_cost: u32,
}

impl Argon2idParams {
    pub const DEFAULT: Self = Self {
        m_kib: 19_456,
        t_cost: 2,
        p_cost: 1,
    };

    const M_MIN_KIB: u32 = 8 * 1024;
    const M_MAX_KIB: u32 = 256 * 1024;
    const T_MIN: u32 = 1;
    const T_MAX: u32 = 32;
    const P_MIN: u32 = 1;
    const P_MAX: u32 = 8;
    const MAX_WORK: u64 = 1_000_000;

    /// Parse a `m=<kib>,t=<n>,p=<n>` field with the full bounds check
    /// (ranges plus the aggregate-work cap). Pure and derivation-free:
    /// a hostile record fails here, before any Argon2id run. This is
    /// the `nilkeyd_records` fuzz target's entry point.
    pub fn parse(field: &str) -> Option<Self> {
        let mut m = None;
        let mut t = None;
        let mut p = None;
        for part in field.split(',') {
            let (key, value) = part.split_once('=')?;
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let value: u32 = value.parse().ok()?;
            match key {
                "m" if m.is_none() => m = Some(value),
                "t" if t.is_none() => t = Some(value),
                "p" if p.is_none() => p = Some(value),
                _ => return None,
            }
        }
        let (m, t, p) = (m?, t?, p?);
        if !(Self::M_MIN_KIB..=Self::M_MAX_KIB).contains(&m)
            || !(Self::T_MIN..=Self::T_MAX).contains(&t)
            || !(Self::P_MIN..=Self::P_MAX).contains(&p)
            || u64::from(m) * u64::from(t) > Self::MAX_WORK
            || m < 8 * p
        {
            return None;
        }
        Some(Self {
            m_kib: m,
            t_cost: t,
            p_cost: p,
        })
    }

    fn encode(self) -> String {
        format!("m={},t={},p={}", self.m_kib, self.t_cost, self.p_cost)
    }

    fn derive(self, pin: &str, salt: &[u8], out: &mut [u8; KEY_LEN]) -> Result<(), ()> {
        let params =
            Params::new(self.m_kib, self.t_cost, self.p_cost, Some(KEY_LEN)).map_err(|_| ())?;
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(pin.as_bytes(), salt, out)
            .map_err(|_| ())
    }
}

/// Which KDF (and parameters) a record was written with. Public so
/// the derivation-free validation surface (`validate_record`) can be
/// fuzzed from outside the crate; naming a KDF grants no derivation
/// capability (that still needs the PIN and the device secret).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kdf {
    Pbkdf2Sha256 { iterations: u32 },
    Argon2id(Argon2idParams),
}

impl Kdf {
    fn current() -> Self {
        Kdf::Argon2id(Argon2idParams::DEFAULT)
    }

    fn name(self) -> &'static str {
        match self {
            Kdf::Pbkdf2Sha256 { .. } => KDF_PBKDF2_SHA256,
            Kdf::Argon2id(_) => KDF_ARGON2ID,
        }
    }

    fn params(self) -> String {
        match self {
            Kdf::Pbkdf2Sha256 { .. } => String::new(),
            Kdf::Argon2id(params) => params.encode(),
        }
    }

    fn iterations(self) -> u32 {
        match self {
            Kdf::Pbkdf2Sha256 { iterations } => iterations,
            // Argon2 id intensity is carried in `kdf_params`; 0 tells an older
            // reader that this is not a PBKDF2 record.
            Kdf::Argon2id(_) => 0,
        }
    }
}

fn default_kdf() -> String {
    KDF_PBKDF2_SHA256.to_string()
}

/// On-disk wrapped-key record. All binary fields are lowercase hex.
///
/// `kdf` and `kdf_params` are optional for compatibility with records written
/// before Argon2id. A missing `kdf` means `pbkdf2-sha256`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct KeyRecord {
    pub format_version: u32,
    pub device_secret_fingerprint: String,
    pub kdf_salt: String,
    pub kdf_iterations: u32,
    #[serde(default = "default_kdf")]
    pub kdf: String,
    #[serde(default)]
    pub kdf_params: String,
    pub nonce: String,
    pub ciphertext: String,
}

/// Key unlock status payload for IPC queries.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct KeyStatusInfo {
    pub unlocked: bool,
    pub record_present: bool,
    pub master_key_present: bool,
    pub device_secret_fingerprint: Option<String>,
}

/// Handle framed IPC requests for key management queries.
pub fn handle_ipc_request(frame: &Frame, record_path: &Path, master_path: &Path) -> Frame {
    let msg_type = MessageType::from(frame.message_type);
    match msg_type {
        MessageType::Ping => Frame::new(MessageType::Pong, frame.request_id, b"pong".to_vec()),
        MessageType::ServiceStatusRequest => {
            let unlocked = is_unlocked(record_path, master_path);
            let payload = nilprotocol::ServiceStatusPayload {
                service_name: "nilkeyd".to_string(),
                is_ready: true,
                is_simulated: false,
                backend_name: "fscrypt-aes256gcm".to_string(),
                uptime_secs: 0,
                request_count: 1,
                last_error: if unlocked {
                    None
                } else {
                    Some("locked".to_string())
                },
            };
            Frame::with_json(
                MessageType::ServiceStatusResponse,
                frame.request_id,
                &payload,
            )
            .unwrap_or_else(|_| {
                Frame::new(
                    MessageType::ErrorResponse,
                    frame.request_id,
                    b"encode error".to_vec(),
                )
            })
        }
        MessageType::KeyGetStatus => {
            let unlocked = is_unlocked(record_path, master_path);
            let fp = read_record(record_path)
                .ok()
                .map(|r| r.device_secret_fingerprint);
            let info = KeyStatusInfo {
                unlocked,
                record_present: record_path.exists(),
                master_key_present: master_path.exists(),
                device_secret_fingerprint: fp,
            };
            let json = serde_json::to_vec(&info).unwrap_or_default();
            Frame::new(MessageType::KeyStatusInfo, frame.request_id, json)
        }
        _ => Frame::new(
            MessageType::ErrorResponse,
            frame.request_id,
            b"unsupported message type".to_vec(),
        ),
    }
}

/// An AES-256-GCM encrypted data blob (nonce prepended by convention).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EncryptedBlob {
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

/// A freshly unwrapped master key. Kept opaque so callers do not accidentally
/// log it.
#[derive(Clone, PartialEq, Eq)]
pub struct MasterKey(pub [u8; KEY_LEN]);

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MasterKey([redacted])")
    }
}

/// Errors from unwrapping / decrypting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnwrapError {
    /// No device secret file (or a record is present without one).
    MissingDeviceSecret,
    /// Device secret does not match the fingerprint stored in the record.
    DeviceSecretMismatch,
    /// AEAD authentication failed: wrong PIN or tampered record.
    DecryptionFailed,
    /// The record is malformed or has an unsupported version.
    InvalidFormat(String),
    Io(String),
}

impl std::fmt::Display for UnwrapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UnwrapError::MissingDeviceSecret => write!(f, "device secret is missing"),
            UnwrapError::DeviceSecretMismatch => {
                write!(f, "device secret does not match key record")
            }
            UnwrapError::DecryptionFailed => {
                write!(f, "authentication failed (wrong PIN or tampered record)")
            }
            UnwrapError::InvalidFormat(m) => write!(f, "invalid key record: {}", m),
            UnwrapError::Io(m) => write!(f, "i/o error: {}", m),
        }
    }
}

impl std::error::Error for UnwrapError {}

impl From<std::io::Error> for UnwrapError {
    fn from(e: std::io::Error) -> Self {
        UnwrapError::Io(e.to_string())
    }
}

/// Errors from initializing a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitError {
    /// A record already exists and `force` was not set.
    RecordExists(PathBuf),
    Io(String),
}

impl std::fmt::Display for InitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InitError::RecordExists(p) => write!(f, "key record already exists at {}", p.display()),
            InitError::Io(m) => write!(f, "i/o error: {}", m),
        }
    }
}

impl std::error::Error for InitError {}

impl From<std::io::Error> for InitError {
    fn from(e: std::io::Error) -> Self {
        InitError::Io(e.to_string())
    }
}

pub fn default_device_secret_path() -> PathBuf {
    #[cfg(unix)]
    {
        // Must survive a reboot next to the wrapped record. `/metadata` is a
        // tmpfs in the current image: a secret created there could not unwrap
        // the persistent record on the next boot. This is a plain 0400 file
        // (not a TEE); the PIN is still the credential that gates unwrapping.
        PathBuf::from("/data/nilos/device.secret")
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join("onuron-device.secret")
    }
}

pub fn default_record_path() -> PathBuf {
    #[cfg(unix)]
    {
        PathBuf::from("/data/nilos/enc_key.json")
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join("onuron-enc_key.json")
    }
}

pub fn default_master_key_path() -> PathBuf {
    #[cfg(unix)]
    {
        PathBuf::from("/run/nilos/master.key")
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join("onuron-master.key")
    }
}

pub fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

pub fn hex_decode(hex: &str) -> Result<Vec<u8>, UnwrapError> {
    if !hex.len().is_multiple_of(2) {
        return Err(UnwrapError::InvalidFormat("odd-length hex".into()));
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let bytes = hex.as_bytes();
    for pair in bytes.chunks(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(c: u8) -> Result<u8, UnwrapError> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => Err(UnwrapError::InvalidFormat("non-hex character".into())),
    }
}

/// Best-effort wiping of sensitive buffers.
fn zeroize(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: writing through a valid mutable reference.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// SHA-256 fingerprint of the device secret, first 8 bytes hex.
pub fn device_secret_fingerprint(secret: &[u8]) -> String {
    let digest = Sha256::digest(secret);
    hex_encode(&digest[..FINGERPRINT_LEN])
}

/// Read the device secret, creating a fresh random one (mode 0o400 on Unix) if
/// absent. Never logs the bytes.
pub fn load_or_create_device_secret(path: &Path) -> std::io::Result<Vec<u8>> {
    if path.exists() {
        let bytes = std::fs::read(path)?;
        #[cfg(unix)]
        {
            if let Ok(meta) = std::fs::metadata(path) {
                let mode = meta.permissions().mode() & 0o777;
                if mode != 0o400 {
                    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o400));
                }
            }
        }
        return Ok(bytes);
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let mut secret = vec![0u8; KEY_LEN];
    use ring::rand::{SecureRandom, SystemRandom};
    SystemRandom::new()
        .fill(&mut secret)
        .map_err(|_| std::io::Error::other("system RNG failed"))?;
    // A truncated device secret can never unwrap the record, so its creation
    // is atomic and durable too. Created 0400: it is never re-opened for write.
    write_file_atomic(path, &secret, 0o400).map_err(std::io::Error::other)?;
    Ok(secret)
}

/// Read an existing device secret without creating one.
pub fn load_device_secret(path: &Path) -> Result<Vec<u8>, UnwrapError> {
    if !path.exists() {
        return Err(UnwrapError::MissingDeviceSecret);
    }
    let bytes = std::fs::read(path).map_err(UnwrapError::from)?;
    if bytes.len() != KEY_LEN {
        return Err(UnwrapError::InvalidFormat(
            "device secret has wrong length".into(),
        ));
    }
    Ok(bytes)
}

/// Derive the KEK from the PIN, KDF parameters, and device secret.
fn derive_kek(
    pin: &str,
    kdf: Kdf,
    salt: &[u8],
    device_secret: &[u8],
) -> Result<[u8; KEY_LEN], UnwrapError> {
    let mut pin_component = [0u8; KEY_LEN];
    match kdf {
        Kdf::Pbkdf2Sha256 { iterations } => {
            pbkdf2::derive(
                pbkdf2::PBKDF2_HMAC_SHA256,
                std::num::NonZeroU32::new(iterations)
                    .unwrap_or(std::num::NonZeroU32::new(1).unwrap()),
                salt,
                pin.as_bytes(),
                &mut pin_component,
            );
        }
        Kdf::Argon2id(params) => {
            params
                .derive(pin, salt, &mut pin_component)
                .map_err(|_| UnwrapError::InvalidFormat("argon2id derivation failed".into()))?;
        }
    }

    // Domain-separated mix with the device secret. The PBKDF2 label is frozen:
    // changing it would make every existing record undecryptable. Argon2id
    // gets its own label because it is a different KDF.
    let mut hasher = Sha256::new();
    match kdf {
        Kdf::Pbkdf2Sha256 { .. } => hasher.update(b"nilkeyd/kek/v1"),
        Kdf::Argon2id(_) => hasher.update(b"nilkeyd/kek/argon2id/v1"),
    }
    hasher.update(pin_component);
    hasher.update(device_secret);
    let digest = hasher.finalize();

    let mut kek = [0u8; KEY_LEN];
    kek.copy_from_slice(&digest[..KEY_LEN]);
    zeroize(&mut pin_component);
    Ok(kek)
}

/// Decoded fields of a key record, including the KDF it names.
/// Produced only by `validate_record` (pure, derivation-free), which
/// is why the fields are public: callers and the fuzz target inspect
/// the validated shape without reaching the unwrap path.
#[derive(Debug, Clone)]
pub struct ValidatedRecord {
    pub salt: Vec<u8>,
    pub nonce: Vec<u8>,
    pub ciphertext: Vec<u8>,
    pub kdf: Kdf,
}

fn parse_kdf(record: &KeyRecord) -> Result<Kdf, UnwrapError> {
    match record.kdf.as_str() {
        // Records written before this field existed deserialize to this value.
        KDF_PBKDF2_SHA256 => {
            if record.kdf_iterations == 0 || record.kdf_iterations > PBKDF2_MAX_ITERATIONS {
                return Err(UnwrapError::InvalidFormat(
                    "PBKDF2 iteration count out of range".into(),
                ));
            }
            if !record.kdf_params.is_empty() {
                return Err(UnwrapError::InvalidFormat(
                    "unexpected kdf_params on a PBKDF2 record".into(),
                ));
            }
            Ok(Kdf::Pbkdf2Sha256 {
                iterations: record.kdf_iterations,
            })
        }
        KDF_ARGON2ID => {
            let params = Argon2idParams::parse(&record.kdf_params)
                .ok_or_else(|| UnwrapError::InvalidFormat("bad Argon2id parameters".into()))?;
            Ok(Kdf::Argon2id(params))
        }
        other => Err(UnwrapError::InvalidFormat(format!(
            "unsupported kdf '{other}'"
        ))),
    }
}

/// Validate a decoded key record: format version, fingerprint, KDF
/// name/parameters (bounds-checked), and the hex/length shape of
/// salt, nonce and ciphertext. Pure and derivation-free by design —
/// no PIN, no device secret, no Argon2id run — so a hostile record
/// is rejected here fast, and so the `nilkeyd_records` fuzz target
/// can exercise it directly.
pub fn validate_record(record: &KeyRecord) -> Result<ValidatedRecord, UnwrapError> {
    if record.format_version != RECORD_FORMAT_VERSION {
        return Err(UnwrapError::InvalidFormat(format!(
            "unsupported version {}",
            record.format_version
        )));
    }
    if record.device_secret_fingerprint.len() != FINGERPRINT_LEN * 2
        || hex_decode(&record.device_secret_fingerprint).is_err()
    {
        return Err(UnwrapError::InvalidFormat("bad device fingerprint".into()));
    }
    let kdf = parse_kdf(record)?;
    let salt = hex_decode(&record.kdf_salt)?;
    if salt.len() < SALT_LEN {
        return Err(UnwrapError::InvalidFormat("kdf salt too short".into()));
    }
    let nonce = hex_decode(&record.nonce)?;
    if nonce.len() != NONCE_LEN {
        return Err(UnwrapError::InvalidFormat("bad nonce length".into()));
    }
    let ciphertext = hex_decode(&record.ciphertext)?;
    if ciphertext.len() < TAG_LEN {
        return Err(UnwrapError::InvalidFormat("ciphertext too short".into()));
    }
    Ok(ValidatedRecord {
        salt,
        nonce,
        ciphertext,
        kdf,
    })
}

/// True when the record was not written with the current KDF and parameters.
pub fn needs_rehash(record: &KeyRecord) -> bool {
    record.kdf != KDF_ARGON2ID
        || Argon2idParams::parse(&record.kdf_params) != Some(Argon2idParams::DEFAULT)
}

fn wrap_master_key(
    master: &[u8; KEY_LEN],
    kek: &[u8; KEY_LEN],
) -> Result<(Vec<u8>, Vec<u8>), UnwrapError> {
    let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, kek)
        .map_err(|_| UnwrapError::InvalidFormat("bad KEK length".into()))?;
    let sealing_key = aead::LessSafeKey::new(unbound);

    let mut nonce = [0u8; NONCE_LEN];
    use ring::rand::{SecureRandom, SystemRandom};
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| UnwrapError::Io("system RNG failed".into()))?;

    let mut in_out = master.to_vec();
    let tag = sealing_key
        .seal_in_place_separate_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::empty(),
            &mut in_out,
        )
        .map_err(|_| UnwrapError::InvalidFormat("seal failed".into()))?;
    in_out.extend_from_slice(tag.as_ref());
    Ok((nonce.to_vec(), in_out))
}

fn build_record(
    master: &[u8; KEY_LEN],
    pin: &str,
    device_secret: &[u8],
    salt: &[u8],
    kdf: Kdf,
) -> Result<KeyRecord, UnwrapError> {
    let mut kek = derive_kek(pin, kdf, salt, device_secret)?;
    let (nonce, ciphertext) = wrap_master_key(master, &kek)?;
    zeroize(&mut kek);
    Ok(KeyRecord {
        format_version: RECORD_FORMAT_VERSION,
        device_secret_fingerprint: device_secret_fingerprint(device_secret),
        kdf_salt: hex_encode(salt),
        kdf_iterations: kdf.iterations(),
        kdf: kdf.name().to_string(),
        kdf_params: kdf.params(),
        nonce: hex_encode(&nonce),
        ciphertext: hex_encode(&ciphertext),
    })
}

fn random_salt() -> Result<[u8; SALT_LEN], UnwrapError> {
    let mut salt = [0u8; SALT_LEN];
    use ring::rand::{SecureRandom, SystemRandom};
    SystemRandom::new()
        .fill(&mut salt)
        .map_err(|_| UnwrapError::Io("system RNG failed".into()))?;
    Ok(salt)
}

/// Rewrite a legacy record under the current Argon2id parameters.
///
/// `unwrap_master_key` is intentionally pure (it takes a `&KeyRecord` and
/// cannot write), so migration belongs to the callers that own the path.
/// Returns `Ok(false)` when the record is already current.
///
/// The master key is re-wrapped; it never leaves process memory in cleartext
/// and is never logged.
pub fn migrate_record_if_needed(
    record_path: &Path,
    record: &KeyRecord,
    pin: &str,
    device_secret: &[u8],
    master: &[u8; KEY_LEN],
) -> Result<bool, UnwrapError> {
    if !needs_rehash(record) {
        return Ok(false);
    }
    let salt = random_salt()?;
    let upgraded = build_record(master, pin, device_secret, &salt, Kdf::current())?;
    // Prove the new record opens to the same master key before replacing the
    // old one. Otherwise a bad salt/parameter combination would destroy the
    // only wrapped copy of the key.
    if unwrap_master_key(&upgraded, pin, device_secret)? != *master {
        return Err(UnwrapError::InvalidFormat(
            "migrated record failed to verify".into(),
        ));
    }
    write_record(record_path, &upgraded)?;
    Ok(true)
}

/// Unwrap the master key. Returns `Err` (never panics) on a wrong PIN, a
/// tampered record, or a missing/mismatched device secret.
pub fn unwrap_master_key(
    record: &KeyRecord,
    pin: &str,
    device_secret: &[u8],
) -> Result<[u8; KEY_LEN], UnwrapError> {
    let ValidatedRecord {
        salt,
        nonce,
        mut ciphertext,
        kdf,
    } = validate_record(record)?;

    if device_secret_fingerprint(device_secret) != record.device_secret_fingerprint {
        return Err(UnwrapError::DeviceSecretMismatch);
    }

    let mut kek = derive_kek(pin, kdf, &salt, device_secret)?;
    let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, &kek)
        .map_err(|_| UnwrapError::InvalidFormat("bad KEK length".into()))?;
    zeroize(&mut kek);
    let opening_key = aead::LessSafeKey::new(unbound);

    let nonce_arr: [u8; NONCE_LEN] = nonce
        .as_slice()
        .try_into()
        .map_err(|_| UnwrapError::InvalidFormat("bad nonce length".into()))?;
    let plaintext = opening_key
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce_arr),
            aead::Aad::empty(),
            &mut ciphertext,
        )
        .map_err(|_| UnwrapError::DecryptionFailed)?;

    if plaintext.len() != KEY_LEN {
        return Err(UnwrapError::InvalidFormat(
            "unexpected master key length".into(),
        ));
    }
    let mut master = [0u8; KEY_LEN];
    master.copy_from_slice(plaintext);
    Ok(master)
}

pub fn read_record(path: &Path) -> Result<KeyRecord, UnwrapError> {
    let content = std::fs::read_to_string(path).map_err(UnwrapError::from)?;
    serde_json::from_str(&content).map_err(|e| UnwrapError::InvalidFormat(e.to_string()))
}

pub fn write_record(path: &Path, record: &KeyRecord) -> Result<(), UnwrapError> {
    let content = serde_json::to_string_pretty(record)
        .map_err(|e| UnwrapError::InvalidFormat(e.to_string()))?;
    // Atomic + durable: a power cut during an initial write, a migration or a
    // re-wrap must leave either the old complete record or the new complete
    // record, never a truncated one. The file is created with 0600 from the
    // start, so there is no window in which it is world-readable.
    durable::write_file_atomic(path, content.as_bytes(), 0o600).map_err(UnwrapError::Io)
}

/// Create the device secret (if absent) plus a fresh wrapped master key.
pub fn init_record(
    record_path: &Path,
    device_secret_path: &Path,
    pin: &str,
    force: bool,
) -> Result<KeyRecord, InitError> {
    if record_path.exists() && !force {
        return Err(InitError::RecordExists(record_path.to_path_buf()));
    }
    let device_secret = load_or_create_device_secret(device_secret_path)?;

    let mut master = [0u8; KEY_LEN];
    use ring::rand::{SecureRandom, SystemRandom};
    SystemRandom::new()
        .fill(&mut master)
        .map_err(|_| InitError::Io("system RNG failed".into()))?;
    let mut salt = [0u8; SALT_LEN];
    SystemRandom::new()
        .fill(&mut salt)
        .map_err(|_| InitError::Io("system RNG failed".into()))?;

    let record = build_record(&master, pin, &device_secret, &salt, Kdf::current())
        .map_err(|e| InitError::Io(e.to_string()))?;
    zeroize(&mut master);
    write_record(record_path, &record).map_err(|e| InitError::Io(e.to_string()))?;
    Ok(record)
}

/// Unwrap the master key and write it to `out_path` (mode 0o600 on Unix).
/// Never prints the key unless `--print-key` was explicitly requested.
pub fn unwrap_to_file(
    record_path: &Path,
    device_secret_path: &Path,
    pin: &str,
    out_path: &Path,
    print_key: bool,
) -> Result<(), UnwrapError> {
    let record = read_record(record_path)?;
    let device_secret = load_device_secret(device_secret_path)?;
    let master = unwrap_master_key(&record, pin, &device_secret)?;

    // The master key file is a second copy of the only secret; write it
    // atomically so a power cut cannot leave a short key that silently fails
    // to decrypt user data.
    write_file_atomic(out_path, &master, 0o600).map_err(UnwrapError::Io)?;

    // The record may predate Argon2id. Upgrade it now that the PIN is known;
    // failure to rewrite does not revoke a successful unlock, but it is
    // reported instead of leaving a weak record quietly in place.
    match migrate_record_if_needed(record_path, &record, pin, &device_secret, &master) {
        Ok(true) => eprintln!("[nilkeyd] key record upgraded to Argon2id"),
        Ok(false) => {}
        Err(e) => {
            eprintln!("[nilkeyd] WARNING: unlocked, but the key record was not upgraded: {e}")
        }
    }

    if print_key {
        println!(
            "WARNING: --print-key is for debugging only; exposing the master key compromises all encrypted data."
        );
        println!("master key: {}", hex_encode(&master));
    }
    Ok(())
}

/// Remove the unwrapped master key after an explicit lock.
///
/// Evicting the kernel key is what makes the data unreadable; this removes the
/// second copy that lives in tmpfs (`/run/nilos/master.key`) so a locked device
/// does not keep the key material around. The PIN re-derives it on the next
/// unlock, so nothing is lost. Returns `Ok(false)` when the file was already
/// absent (idempotent lock).
pub fn scrub_master_key_file(path: &Path) -> std::io::Result<bool> {
    let mut bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    // Overwrite before unlinking as a cheap defence against the buffer being
    // recovered from a ram-backed file after removal.
    zeroize(&mut bytes);
    let _ = std::fs::write(path, &bytes);
    std::fs::remove_file(path)?;
    Ok(true)
}

/// Re-wrap the master key under a new PIN. The master key bytes are unchanged.
pub fn rewrap_record(
    record_path: &Path,
    device_secret_path: &Path,
    old_pin: &str,
    new_pin: &str,
) -> Result<MasterKey, UnwrapError> {
    let record = read_record(record_path)?;
    let device_secret = load_device_secret(device_secret_path)?;
    let master = unwrap_master_key(&record, old_pin, &device_secret)?;

    // A re-wrap is a fresh record: new salt, current KDF, regardless of what
    // the old record used.
    let salt = random_salt()?;
    let new_record = build_record(&master, new_pin, &device_secret, &salt, Kdf::current())?;
    // Prove the replacement opens before it overwrites the only good record.
    if unwrap_master_key(&new_record, new_pin, &device_secret)? != master {
        return Err(UnwrapError::InvalidFormat(
            "rewrapped record failed to verify".into(),
        ));
    }
    write_record(record_path, &new_record)?;
    Ok(MasterKey(master))
}

pub fn load_master_from_file(path: &Path) -> std::io::Result<[u8; KEY_LEN]> {
    let bytes = std::fs::read(path)?;
    if bytes.len() != KEY_LEN {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "master key has wrong length",
        ));
    }
    let mut master = [0u8; KEY_LEN];
    master.copy_from_slice(&bytes);
    Ok(master)
}

/// Encrypt an arbitrary data blob under the master key.
pub fn encrypt_data(
    master: &[u8; KEY_LEN],
    plaintext: &[u8],
) -> Result<EncryptedBlob, UnwrapError> {
    let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, master)
        .map_err(|_| UnwrapError::InvalidFormat("bad master key".into()))?;
    let sealing_key = aead::LessSafeKey::new(unbound);

    let mut nonce = [0u8; NONCE_LEN];
    use ring::rand::{SecureRandom, SystemRandom};
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| UnwrapError::Io("system RNG failed".into()))?;

    let mut in_out = plaintext.to_vec();
    let tag = sealing_key
        .seal_in_place_separate_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::empty(),
            &mut in_out,
        )
        .map_err(|_| UnwrapError::InvalidFormat("seal failed".into()))?;
    in_out.extend_from_slice(tag.as_ref());
    Ok(EncryptedBlob {
        nonce: nonce.to_vec(),
        ciphertext: in_out,
    })
}

/// Decrypt a blob produced by [`encrypt_data`].
pub fn decrypt_data(master: &[u8; KEY_LEN], blob: &EncryptedBlob) -> Result<Vec<u8>, UnwrapError> {
    if blob.nonce.len() != NONCE_LEN || blob.ciphertext.len() < TAG_LEN {
        return Err(UnwrapError::InvalidFormat("bad blob".into()));
    }
    let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, master)
        .map_err(|_| UnwrapError::InvalidFormat("bad master key".into()))?;
    let opening_key = aead::LessSafeKey::new(unbound);
    let nonce_arr: [u8; NONCE_LEN] = blob
        .nonce
        .as_slice()
        .try_into()
        .map_err(|_| UnwrapError::InvalidFormat("bad nonce".into()))?;
    let mut in_out = blob.ciphertext.clone();
    let plaintext = opening_key
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce_arr),
            aead::Aad::empty(),
            &mut in_out,
        )
        .map_err(|_| UnwrapError::DecryptionFailed)?;
    Ok(plaintext.to_vec())
}

/// True when the wrapped key record and a same-boot unwrapped master key exist.
pub fn is_unlocked(record_path: &Path, master_path: &Path) -> bool {
    record_path.exists() && master_path.exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    const TEST_ITERS: u32 = 1_000;
    /// Fast PBKDF2 write path for tests that are not about Argon2id cost.
    fn test_pbkdf2() -> Kdf {
        Kdf::Pbkdf2Sha256 {
            iterations: TEST_ITERS,
        }
    }
    /// Argon2id at the smallest accepted parameters, for speed in tests that
    /// exercise the record plumbing rather than the production cost.
    fn test_argon2() -> Kdf {
        Kdf::Argon2id(Argon2idParams::parse("m=8192,t=1,p=1").unwrap())
    }

    fn setup(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
        (
            dir.join("enc_key.json"),
            dir.join("device.secret"),
            dir.join("master.key"),
        )
    }

    fn fast_record(record_path: &Path, secret_path: &Path, pin: &str) -> KeyRecord {
        record_with_kdf(record_path, secret_path, pin, test_pbkdf2())
    }

    fn record_with_kdf(record_path: &Path, secret_path: &Path, pin: &str, kdf: Kdf) -> KeyRecord {
        let secret = load_or_create_device_secret(secret_path).unwrap();
        let master = [7u8; KEY_LEN];
        let salt = [3u8; SALT_LEN];
        let record = build_record(&master, pin, &secret, &salt, kdf).unwrap();
        write_record(record_path, &record).unwrap();
        record
    }

    #[test]
    fn init_unwrap_encrypt_decrypt_roundtrip() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, master_path) = setup(dir.path());
        init_record(&record_path, &secret_path, "1234", false).unwrap();
        unwrap_to_file(&record_path, &secret_path, "1234", &master_path, false).unwrap();
        let master = load_master_from_file(&master_path).unwrap();
        let blob = encrypt_data(&master, b"hello world").unwrap();
        assert_eq!(decrypt_data(&master, &blob).unwrap(), b"hello world");
    }

    #[test]
    fn init_refuses_overwrite_without_force() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        init_record(&record_path, &secret_path, "1234", false).unwrap();
        let err = init_record(&record_path, &secret_path, "9999", false).unwrap_err();
        assert!(matches!(err, InitError::RecordExists(_)));
        init_record(&record_path, &secret_path, "9999", true).unwrap();
    }

    #[test]
    fn device_secret_is_stable_across_reinit() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        init_record(&record_path, &secret_path, "1234", false).unwrap();
        let first = std::fs::read(&secret_path).unwrap();
        init_record(&record_path, &secret_path, "1234", true).unwrap();
        let second = std::fs::read(&secret_path).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn wrong_pin_rejected_at_unwrap() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, master_path) = setup(dir.path());
        fast_record(&record_path, &secret_path, "1234");
        let err =
            unwrap_to_file(&record_path, &secret_path, "0000", &master_path, false).unwrap_err();
        assert_eq!(err, UnwrapError::DecryptionFailed);
        assert!(!master_path.exists());
    }

    #[test]
    fn wrong_pin_cannot_decrypt_blob() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let record = fast_record(&record_path, &secret_path, "1234");
        let secret = std::fs::read(&secret_path).unwrap();
        let master_ok = unwrap_master_key(&record, "1234", &secret).unwrap();
        let blob = encrypt_data(&master_ok, b"top secret").unwrap();

        let err = unwrap_master_key(&record, "0000", &secret).unwrap_err();
        assert_eq!(err, UnwrapError::DecryptionFailed);
        // A different master key must also fail to decrypt the blob.
        let other = [42u8; KEY_LEN];
        assert_eq!(
            decrypt_data(&other, &blob).unwrap_err(),
            UnwrapError::DecryptionFailed
        );
        assert_eq!(decrypt_data(&master_ok, &blob).unwrap(), b"top secret");
    }

    #[test]
    fn missing_device_secret_rejected() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        fast_record(&record_path, &secret_path, "1234");
        std::fs::remove_file(&secret_path).unwrap();
        let err = unwrap_to_file(
            &record_path,
            &secret_path,
            "1234",
            &dir.path().join("m"),
            false,
        )
        .unwrap_err();
        assert_eq!(err, UnwrapError::MissingDeviceSecret);
    }

    #[test]
    fn swapped_device_secret_fingerprint_rejected() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let record = fast_record(&record_path, &secret_path, "1234");
        let other_secret = vec![9u8; KEY_LEN];
        let err = unwrap_master_key(&record, "1234", &other_secret).unwrap_err();
        assert_eq!(err, UnwrapError::DeviceSecretMismatch);
    }

    #[test]
    fn rewrap_preserves_master_and_blobs_still_decrypt() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let record = fast_record(&record_path, &secret_path, "1234");
        let secret = std::fs::read(&secret_path).unwrap();
        let master_before = unwrap_master_key(&record, "1234", &secret).unwrap();
        let blob = encrypt_data(&master_before, b"persistent").unwrap();

        let returned = rewrap_record(&record_path, &secret_path, "1234", "5678").unwrap();
        assert_eq!(returned.0, master_before);

        let reloaded = read_record(&record_path).unwrap();
        assert!(unwrap_master_key(&reloaded, "1234", &secret).is_err());
        let master_after = unwrap_master_key(&reloaded, "5678", &secret).unwrap();
        assert_eq!(master_after, master_before);
        assert_eq!(decrypt_data(&master_after, &blob).unwrap(), b"persistent");
    }

    #[test]
    fn init_writes_an_argon2id_record_with_default_parameters() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let record = init_record(&record_path, &secret_path, "1234", false).unwrap();
        assert_eq!(record.kdf, KDF_ARGON2ID);
        assert_eq!(record.kdf_params, Argon2idParams::DEFAULT.encode());
        // Old records carried a positive iteration count; 0 keeps an older
        // reader from deriving a PBKDF2 key it would then fail to open.
        assert_eq!(record.kdf_iterations, 0);
        assert!(!needs_rehash(&record));
        let secret = std::fs::read(&secret_path).unwrap();
        assert_ne!(
            unwrap_master_key(&record, "1234", &secret).unwrap(),
            [0u8; KEY_LEN]
        );
    }

    #[test]
    fn legacy_pbkdf2_record_unwraps_and_stays_until_an_explicit_migration() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let record = fast_record(&record_path, &secret_path, "1234");
        assert_eq!(record.kdf, KDF_PBKDF2_SHA256);
        assert!(needs_rehash(&record));

        let secret = std::fs::read(&secret_path).unwrap();
        let master = unwrap_master_key(&record, "1234", &secret).unwrap();

        // `unwrap_master_key` is pure: it must not rewrite the file.
        let on_disk = read_record(&record_path).unwrap();
        assert_eq!(on_disk.kdf, KDF_PBKDF2_SHA256);

        assert!(migrate_record_if_needed(&record_path, &record, "1234", &secret, &master).unwrap());
        let migrated = read_record(&record_path).unwrap();
        assert_eq!(migrated.kdf, KDF_ARGON2ID);
        assert_eq!(migrated.kdf_params, Argon2idParams::DEFAULT.encode());
        assert!(!needs_rehash(&migrated));
        // Rewriting must preserve the master key, not replace it.
        assert_eq!(
            unwrap_master_key(&migrated, "1234", &secret).unwrap(),
            master
        );
        // Idempotent: a current record is not rewritten again.
        assert!(
            !migrate_record_if_needed(&record_path, &migrated, "1234", &secret, &master).unwrap()
        );
    }

    #[test]
    fn unwrap_to_file_migrates_a_legacy_record() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, master_path) = setup(dir.path());
        fast_record(&record_path, &secret_path, "1234");
        unwrap_to_file(&record_path, &secret_path, "1234", &master_path, false).unwrap();
        let migrated = read_record(&record_path).unwrap();
        assert_eq!(migrated.kdf, KDF_ARGON2ID);
        assert!(!needs_rehash(&migrated));
        assert!(master_path.exists());
    }

    #[test]
    fn rewrap_from_pbkdf2_uses_argon2id_and_new_pin() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let record = fast_record(&record_path, &secret_path, "1234");
        let secret = std::fs::read(&secret_path).unwrap();
        let master_before = unwrap_master_key(&record, "1234", &secret).unwrap();

        let returned = rewrap_record(&record_path, &secret_path, "1234", "5678").unwrap();
        assert_eq!(returned.0, master_before);
        let reloaded = read_record(&record_path).unwrap();
        assert_eq!(reloaded.kdf, KDF_ARGON2ID);
        assert!(unwrap_master_key(&reloaded, "1234", &secret).is_err());
        assert_eq!(
            unwrap_master_key(&reloaded, "5678", &secret).unwrap(),
            master_before
        );
    }

    #[test]
    fn argon2id_record_roundtrips_and_rejects_wrong_pin_and_tampering() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let mut record =
            record_with_kdf(&record_path, secret_path.as_path(), "1234", test_argon2());
        let secret = std::fs::read(&secret_path).unwrap();
        assert_eq!(record.kdf, KDF_ARGON2ID);
        let master = unwrap_master_key(&record, "1234", &secret).unwrap();
        assert_eq!(master, [7u8; KEY_LEN]);
        assert_eq!(
            unwrap_master_key(&record, "0000", &secret).unwrap_err(),
            UnwrapError::DecryptionFailed
        );

        let mut chars: Vec<char> = record.ciphertext.chars().collect();
        chars[0] = if chars[0] == 'a' { 'b' } else { 'a' };
        record.ciphertext = chars.into_iter().collect();
        assert_eq!(
            unwrap_master_key(&record, "1234", &secret).unwrap_err(),
            UnwrapError::DecryptionFailed
        );
    }

    #[test]
    fn absurd_or_malformed_kdf_parameters_are_rejected_fast() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let good = fast_record(&record_path, &secret_path, "1234");
        let secret = std::fs::read(&secret_path).unwrap();
        for params in [
            "",
            "m=nope,t=2,p=1",
            "m=4294967295,t=2,p=1",
            "m=19456,t=4294967295,p=1",
            "m=262144,t=32,p=1",
            "m=1,t=2,p=1",
            "m=19456,t=2,p=0",
        ] {
            let mut record = good.clone();
            record.kdf = KDF_ARGON2ID.to_string();
            record.kdf_params = params.to_string();
            let err = unwrap_master_key(&record, "1234", &secret).unwrap_err();
            assert!(
                matches!(err, UnwrapError::InvalidFormat(_)),
                "params {params:?} -> {err:?}"
            );
        }
        let mut unknown = good;
        unknown.kdf = "scrypt".to_string();
        assert!(matches!(
            unwrap_master_key(&unknown, "1234", &secret).unwrap_err(),
            UnwrapError::InvalidFormat(_)
        ));
    }

    #[test]
    fn a_record_without_a_kdf_field_defaults_to_pbkdf2() {
        // This is the exact JSON shape written before Argon2id existed.
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let record = fast_record(&record_path, &secret_path, "1234");
        let mut json = serde_json::to_value(&record).unwrap();
        let object = json.as_object_mut().unwrap();
        object.remove("kdf");
        object.remove("kdf_params");
        std::fs::write(&record_path, serde_json::to_string(&json).unwrap()).unwrap();

        let reloaded = read_record(&record_path).unwrap();
        assert_eq!(reloaded.kdf, KDF_PBKDF2_SHA256);
        assert_eq!(reloaded.kdf_params, "");
        let secret = std::fs::read(&secret_path).unwrap();
        assert_eq!(
            unwrap_master_key(&reloaded, "1234", &secret).unwrap(),
            [7u8; KEY_LEN]
        );
    }

    #[test]
    fn tampered_ciphertext_rejected() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let mut record = fast_record(&record_path, &secret_path, "1234");
        // Flip a hex digit inside the ciphertext only, keeping the JSON valid.
        let mut chars: Vec<char> = record.ciphertext.chars().collect();
        chars[0] = if chars[0] == 'a' { 'b' } else { 'a' };
        record.ciphertext = chars.into_iter().collect();
        let err =
            unwrap_master_key(&record, "1234", &std::fs::read(&secret_path).unwrap()).unwrap_err();
        assert_eq!(err, UnwrapError::DecryptionFailed);
    }

    #[test]
    fn bad_version_record_handled() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let mut record = fast_record(&record_path, &secret_path, "1234");
        record.format_version = 99;
        let err =
            unwrap_master_key(&record, "1234", &std::fs::read(&secret_path).unwrap()).unwrap_err();
        assert!(matches!(err, UnwrapError::InvalidFormat(_)));
    }

    #[test]
    fn bad_salt_record_handled() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let mut record = fast_record(&record_path, &secret_path, "1234");
        record.kdf_salt = "zzzz".to_string();
        let err =
            unwrap_master_key(&record, "1234", &std::fs::read(&secret_path).unwrap()).unwrap_err();
        assert!(matches!(err, UnwrapError::InvalidFormat(_)));

        record.kdf_salt = "00".to_string(); // valid hex but too short
        let err =
            unwrap_master_key(&record, "1234", &std::fs::read(&secret_path).unwrap()).unwrap_err();
        assert!(matches!(err, UnwrapError::InvalidFormat(_)));
    }

    #[test]
    fn bad_json_record_handled() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        fast_record(&record_path, &secret_path, "1234");
        std::fs::write(&record_path, b"{ not json").unwrap();
        let err = read_record(&record_path).unwrap_err();
        assert!(matches!(err, UnwrapError::InvalidFormat(_)));
    }

    #[test]
    fn is_unlocked_tracks_files() {
        let dir = tempdir().unwrap();
        let (record_path, _, master_path) = setup(dir.path());
        assert!(!is_unlocked(&record_path, &master_path));
        std::fs::write(&record_path, "{}").unwrap();
        assert!(!is_unlocked(&record_path, &master_path));
        std::fs::write(&master_path, [0u8; KEY_LEN]).unwrap();
        assert!(is_unlocked(&record_path, &master_path));
    }

    #[test]
    fn hex_roundtrip() {
        let bytes = [0x00u8, 0x0f, 0xa5, 0xff];
        assert_eq!(hex_encode(&bytes), "000fa5ff");
        assert_eq!(hex_decode("000fa5ff").unwrap(), bytes);
        assert_eq!(hex_decode("00FA").unwrap(), vec![0x00, 0xfa]);
        assert!(hex_decode("0").is_err());
        assert!(hex_decode("gg").is_err());
    }

    #[test]
    fn fscrypt_derive_key_is_deterministic_and_sized() {
        let master = [1u8; KEY_LEN];
        let a = fscrypt::derive_fscrypt_key(&master);
        let b = fscrypt::derive_fscrypt_key(&master);
        assert_eq!(a, b);
        assert_eq!(a.len(), fscrypt::FSCRYPT_MAX_KEY_SIZE);
    }

    #[test]
    fn fscrypt_result_is_typed_never_panics() {
        let dir = tempdir().unwrap();
        let result = apply_fscrypt_policy(dir.path(), &[0u8; KEY_LEN]);
        // Either the filesystem applied it, or we got a non-empty reason; the
        // call must never panic.
        assert!(result.applied || !result.detail.is_empty());
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn fscrypt_unsupported_on_non_linux() {
        let dir = tempdir().unwrap();
        let result = apply_fscrypt_policy(dir.path(), &[0u8; KEY_LEN]);
        assert!(!result.applied, "fscrypt must be unsupported off Linux");
        assert!(
            result.detail.contains("unsupported") || result.detail.contains("not applied"),
            "unexpected reason: {}",
            result.detail
        );
    }

    #[cfg(unix)]
    #[test]
    fn record_and_device_secret_permissions() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, master_path) = setup(dir.path());
        init_record(&record_path, &secret_path, "1234", false).unwrap();
        unwrap_to_file(&record_path, &secret_path, "1234", &master_path, false).unwrap();

        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&secret_path), 0o400);
        assert_eq!(mode(&record_path), 0o600);
        assert_eq!(mode(&master_path), 0o600);
    }

    /// Names of leftover temp files in a directory.
    fn temp_files(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp."))
            .collect()
    }

    #[test]
    fn committed_fuzz_seeds_validate_without_derivation() {
        // Pins the nilkeyd_records fuzz seeds: both records must pass
        // the derivation-free validation (and the params seed must
        // parse), so the fuzzer starts from valid-shaped inputs and
        // a future bounds change cannot silently invalidate them.
        let corpus = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fuzz/corpus/nilkeyd_records");
        for seed in ["seed-001", "seed-002"] {
            let text = std::fs::read_to_string(corpus.join(seed)).expect("seed must exist in-tree");
            let record: KeyRecord = serde_json::from_str(&text).expect("seed must parse");
            assert!(validate_record(&record).is_ok(), "{seed} must validate");
        }
        let params =
            std::fs::read_to_string(corpus.join("seed-003")).expect("params seed must exist");
        assert!(Argon2idParams::parse(params.trim()).is_some());
    }

    #[test]
    fn repeated_record_writes_always_leave_a_complete_parseable_record() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let secret = load_or_create_device_secret(&secret_path).unwrap();

        // Two records that each unwrap, written alternately. A reader must see
        // a complete record every time: never a truncated one.
        let master_a = [0x11u8; KEY_LEN];
        let master_b = [0x22u8; KEY_LEN];
        let record_a =
            build_record(&master_a, "1234", &secret, &[0x01; SALT_LEN], test_pbkdf2()).unwrap();
        let record_b =
            build_record(&master_b, "1234", &secret, &[0x02; SALT_LEN], test_pbkdf2()).unwrap();

        for i in 0..100 {
            let record = if i % 2 == 0 { &record_a } else { &record_b };
            write_record(&record_path, record).unwrap();
            let parsed = read_record(&record_path).unwrap();
            assert!(
                parsed == record_a || parsed == record_b,
                "iteration {i} read a record that was never written whole"
            );
            // ...and it still decrypts to one of the two master keys.
            let master = unwrap_master_key(&parsed, "1234", &secret).unwrap();
            assert!(master == master_a || master == master_b);
        }
        assert!(
            temp_files(dir.path()).is_empty(),
            "{:?}",
            temp_files(dir.path())
        );
    }

    #[test]
    fn a_concurrent_reader_never_sees_a_torn_record() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let secret = load_or_create_device_secret(&secret_path).unwrap();
        let record_a = build_record(
            &[0x11u8; KEY_LEN],
            "1234",
            &secret,
            &[0x01; SALT_LEN],
            test_pbkdf2(),
        )
        .unwrap();
        let record_b = build_record(
            &[0x22u8; KEY_LEN],
            "1234",
            &secret,
            &[0x02; SALT_LEN],
            test_pbkdf2(),
        )
        .unwrap();
        write_record(&record_path, &record_a).unwrap();

        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let expected_a = record_a.clone();
        let expected_b = record_b.clone();
        let reader = {
            let path = record_path.clone();
            let done = std::sync::Arc::clone(&done);
            std::thread::spawn(move || {
                let mut reads = 0usize;
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    let parsed = read_record(&path).expect("record must always be parseable");
                    assert!(parsed == expected_a || parsed == expected_b);
                    reads += 1;
                }
                reads
            })
        };

        for i in 0..150 {
            write_record(&record_path, if i % 2 == 0 { &record_b } else { &record_a }).unwrap();
        }
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(reader.join().unwrap() > 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_record_write_keeps_the_old_record_and_cleans_the_temp_file() {
        use std::os::unix::fs::PermissionsExt;
        // Root bypasses directory permissions; the durable-module test covers
        // the failed-rename path deterministically for that case.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let record = fast_record(&record_path, &secret_path, "1234");
        let before = std::fs::read(&record_path).unwrap();

        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = write_record(&record_path, &record);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

        assert!(result.is_err(), "writing into a read-only dir must fail");
        assert_eq!(std::fs::read(&record_path).unwrap(), before);
        assert!(
            temp_files(dir.path()).is_empty(),
            "{:?}",
            temp_files(dir.path())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_migration_does_not_destroy_the_legacy_record() {
        use std::os::unix::fs::PermissionsExt;
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempdir().unwrap();
        let (record_path, secret_path, _) = setup(dir.path());
        let record = fast_record(&record_path, &secret_path, "1234");
        let secret = std::fs::read(&secret_path).unwrap();
        let master = unwrap_master_key(&record, "1234", &secret).unwrap();
        let before = std::fs::read(&record_path).unwrap();

        // The new record is built and verified first; only the replace fails.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = migrate_record_if_needed(&record_path, &record, "1234", &secret, &master);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

        assert!(result.is_err(), "migration must report the failed write");
        assert_eq!(std::fs::read(&record_path).unwrap(), before);
        let on_disk = read_record(&record_path).unwrap();
        assert_eq!(on_disk.kdf, KDF_PBKDF2_SHA256);
        assert_eq!(
            unwrap_master_key(&on_disk, "1234", &secret).unwrap(),
            master
        );
        assert!(
            temp_files(dir.path()).is_empty(),
            "{:?}",
            temp_files(dir.path())
        );
    }

    #[test]
    fn scrub_master_key_file_is_idempotent() {
        let dir = tempdir().unwrap();
        let (_, _, master_path) = setup(dir.path());
        std::fs::write(&master_path, [9u8; KEY_LEN]).unwrap();
        assert!(scrub_master_key_file(&master_path).unwrap());
        assert!(!master_path.exists());
        // Locking an already-locked device reports "no change", not an error.
        assert!(!scrub_master_key_file(&master_path).unwrap());
    }

    #[test]
    fn lock_after_unlock_leaves_the_record_and_secret_intact() {
        // Locking evicts the kernel key and the tmpfs master key; the wrapped
        // record and device secret must stay so the PIN can unlock again.
        let dir = tempdir().unwrap();
        let (record_path, secret_path, master_path) = setup(dir.path());
        init_record(&record_path, &secret_path, "1234", false).unwrap();
        unwrap_to_file(&record_path, &secret_path, "1234", &master_path, false).unwrap();
        assert!(is_unlocked(&record_path, &master_path));

        assert!(scrub_master_key_file(&master_path).unwrap());
        assert!(!is_unlocked(&record_path, &master_path));
        assert!(record_path.exists());
        assert!(secret_path.exists());

        // Re-unlocking re-derives the same master key from PIN + secret.
        let before = read_record(&record_path).unwrap();
        unwrap_to_file(&record_path, &secret_path, "1234", &master_path, false).unwrap();
        let after = read_record(&record_path).unwrap();
        assert_eq!(before, after);
        assert_eq!(
            load_master_from_file(&master_path).unwrap(),
            unwrap_master_key(&after, "1234", &std::fs::read(&secret_path).unwrap()).unwrap()
        );
    }

    #[test]
    fn lock_result_helpers_never_claim_locked_for_failures() {
        let failed = EvictResult::failed("boom");
        assert!(!failed.locked());
        assert_eq!(failed.status, EvictStatus::Failed);
        let plain = EvictResult::not_encrypted("not encrypted");
        assert!(!plain.locked());
        assert_eq!(plain.status, EvictStatus::NotEncrypted);
    }

    #[test]
    fn test_keyd_ipc_status() {
        let dir = tempdir().unwrap();
        let (record_path, secret_path, master_path) = setup(dir.path());
        init_record(&record_path, &secret_path, "1234", false).unwrap();

        // 1. Ping
        let ping_frame = Frame::new(MessageType::Ping, 1, vec![]);
        let pong_frame = handle_ipc_request(&ping_frame, &record_path, &master_path);
        assert_eq!(pong_frame.message_type, u16::from(MessageType::Pong));
        assert_eq!(pong_frame.payload, b"pong");

        // 2. Status when locked
        let stat_req = Frame::new(MessageType::KeyGetStatus, 2, vec![]);
        let stat_resp = handle_ipc_request(&stat_req, &record_path, &master_path);
        assert_eq!(
            stat_resp.message_type,
            u16::from(MessageType::KeyStatusInfo)
        );
        let info: KeyStatusInfo = serde_json::from_slice(&stat_resp.payload).unwrap();
        assert!(!info.unlocked);
        assert!(info.record_present);
        assert!(!info.master_key_present);
        assert!(info.device_secret_fingerprint.is_some());

        // 3. Unlock and verify status
        unwrap_to_file(&record_path, &secret_path, "1234", &master_path, false).unwrap();
        let stat_resp2 = handle_ipc_request(&stat_req, &record_path, &master_path);
        let info2: KeyStatusInfo = serde_json::from_slice(&stat_resp2.payload).unwrap();
        assert!(info2.unlocked);
        assert!(info2.master_key_present);

        // 4. ServiceStatusRequest
        let svc_req = Frame::new(MessageType::ServiceStatusRequest, 3, vec![]);
        let svc_resp = handle_ipc_request(&svc_req, &record_path, &master_path);
        assert_eq!(
            svc_resp.message_type,
            u16::from(MessageType::ServiceStatusResponse)
        );
        let svc_info: nilprotocol::ServiceStatusPayload = svc_resp.parse_json().unwrap();
        assert_eq!(svc_info.service_name, "nilkeyd");
        assert!(svc_info.is_ready);
    }

    #[test]
    fn default_device_secret_is_on_persistent_data() {
        let path = default_device_secret_path();
        if cfg!(unix) {
            assert_eq!(path, PathBuf::from("/data/nilos/device.secret"));
            assert!(
                path.starts_with("/data"),
                "the device secret must survive a reboot; /metadata is tmpfs"
            );
        }
    }

    #[test]
    fn default_fscrypt_targets_are_user_data_not_boot_metadata() {
        let dirs = default_fscrypt_dirs();
        let has = |p: &str| dirs.iter().any(|d| d == Path::new(p));
        assert!(has("/data/user"), "per-user home must be a target");
        assert!(has("/data/data"), "app-private data must be a target");
        assert!(has("/data/notes"));
        assert!(
            !has("/data/system"),
            "boot counter/policy must stay readable"
        );
        assert!(!has("/data/nilos"), "PIN/key record cannot require the PIN");
        assert!(!has("/data/config"));
        assert!(!has("/data/app"), "installed code is not user data");
    }
}
