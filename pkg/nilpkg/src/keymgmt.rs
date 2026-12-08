// pkg/nilpkg/src/keymgmt.rs — Publisher key management and private-key encryption.
//
// `keygen` writes the private key encrypted with a passphrase-derived key
// instead of in cleartext. `trust` and `revoke` manage the trust store.
//
// `enc3$` uses Argon2id (m=19456 KiB, t=2, p=1 by default; parameters are
// encoded in the record) to derive independent encryption and MAC keys. It
// encrypts with an HMAC-SHA256 counter keystream and authenticates
// `(params || salt || ciphertext)` with a full 32-byte HMAC-SHA256 tag
// (Encrypt-then-MAC, constant-time verification).
//
// `enc2$` (PBKDF2-HMAC-SHA256, 100,000 rounds, 16-byte salt) and the older
// `enc1$` format remain readable so existing publisher keys keep working.
// `nilpkg keys rotate` re-encrypts every private key in the keystore as
// `enc3$`, verifies each new record before it replaces the old one, and does
// not rotate a single key if any of them fails to decrypt.

use argon2::{Algorithm, Argon2, Params, Version};
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const SALT_LEN: usize = 16;
const KEY_LEN: usize = 32;
const V1_KDF_ROUNDS: u32 = 10_000;
const V1_TAG_LEN: usize = 4;
const V2_KDF_ROUNDS: u32 = 100_000;
const V2_TAG_LEN: usize = 32;
const V3_TAG_LEN: usize = 32;
/// Argon2id output that is split into a 32-byte encryption key and a 32-byte
/// MAC key.
const V3_OUTPUT_LEN: usize = 64;

/// Argon2id parameters encoded into every `enc3$` record.
///
/// The defaults are the OWASP "memory-constrained device" profile. The bounds
/// are enforced before deriving, so a tampered record cannot make `keygen`
/// allocate gigabytes or spin indefinitely.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

    fn parse(field: &str) -> Option<Self> {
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

    fn derive(self, passphrase: &str, salt: &[u8]) -> Option<[u8; V3_OUTPUT_LEN]> {
        let params = Params::new(self.m_kib, self.t_cost, self.p_cost, Some(V3_OUTPUT_LEN)).ok()?;
        let mut out = [0u8; V3_OUTPUT_LEN];
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(passphrase.as_bytes(), salt, &mut out)
            .ok()?;
        Some(out)
    }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], rounds: u32, out: &mut [u8]) {
    let mut block_idx = 1u32;
    let mut offset = 0usize;
    while offset < out.len() {
        let mut init_data = Vec::with_capacity(salt.len() + 4);
        init_data.extend_from_slice(salt);
        init_data.extend_from_slice(&block_idx.to_be_bytes());
        let mut u = hmac_sha256(password, &init_data);
        let mut t = u;
        for _ in 1..rounds {
            u = hmac_sha256(password, &u);
            for (ti, ui) in t.iter_mut().zip(u.iter()) {
                *ti ^= *ui;
            }
        }
        let take = (out.len() - offset).min(32);
        out[offset..offset + take].copy_from_slice(&t[..take]);
        offset += take;
        block_idx += 1;
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn derive_v2_keys(passphrase: &str, salt: &[u8]) -> ([u8; KEY_LEN], [u8; KEY_LEN]) {
    let mut derived = [0u8; 64];
    pbkdf2_hmac_sha256(passphrase.as_bytes(), salt, V2_KDF_ROUNDS, &mut derived);
    let mut enc_key = [0u8; KEY_LEN];
    let mut mac_key = [0u8; KEY_LEN];
    enc_key.copy_from_slice(&derived[..KEY_LEN]);
    mac_key.copy_from_slice(&derived[KEY_LEN..]);
    (enc_key, mac_key)
}

fn v2_stream_xor(enc_key: &[u8; KEY_LEN], salt: &[u8], input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    for (counter, chunk) in input.chunks(32).enumerate() {
        let mut label = Vec::with_capacity(20 + salt.len() + 4);
        label.extend_from_slice(b"nilpkg-key-stream-v2");
        label.extend_from_slice(salt);
        label.extend_from_slice(&(counter as u32).to_be_bytes());
        let pad = hmac_sha256(enc_key, &label);
        for (b, k) in chunk.iter().zip(pad.iter()) {
            out.push(b ^ k);
        }
    }
    out
}

fn v2_mac(mac_key: &[u8; KEY_LEN], salt: &[u8], ciphertext: &[u8]) -> [u8; V2_TAG_LEN] {
    let mut msg = Vec::with_capacity(4 + salt.len() + ciphertext.len());
    msg.extend_from_slice(b"enc2");
    msg.extend_from_slice(salt);
    msg.extend_from_slice(ciphertext);
    hmac_sha256(mac_key, &msg)
}

fn derive_v3_keys(
    passphrase: &str,
    salt: &[u8],
    params: Argon2idParams,
) -> Option<([u8; KEY_LEN], [u8; KEY_LEN])> {
    let derived = params.derive(passphrase, salt)?;
    let mut enc_key = [0u8; KEY_LEN];
    let mut mac_key = [0u8; KEY_LEN];
    enc_key.copy_from_slice(&derived[..KEY_LEN]);
    mac_key.copy_from_slice(&derived[KEY_LEN..]);
    Some((enc_key, mac_key))
}

fn v3_stream_xor(enc_key: &[u8; KEY_LEN], params: &str, salt: &[u8], input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    for (counter, chunk) in input.chunks(32).enumerate() {
        let mut label = Vec::with_capacity(24 + params.len() + salt.len() + 4);
        label.extend_from_slice(b"nilpkg-key-stream-v3");
        label.extend_from_slice(params.as_bytes());
        label.extend_from_slice(salt);
        label.extend_from_slice(&(counter as u32).to_be_bytes());
        let pad = hmac_sha256(enc_key, &label);
        for (b, k) in chunk.iter().zip(pad.iter()) {
            out.push(b ^ k);
        }
    }
    out
}

fn v3_mac(
    mac_key: &[u8; KEY_LEN],
    params: &str,
    salt: &[u8],
    ciphertext: &[u8],
) -> [u8; V3_TAG_LEN] {
    let mut msg = Vec::with_capacity(4 + params.len() + salt.len() + ciphertext.len());
    msg.extend_from_slice(b"enc3");
    msg.extend_from_slice(params.as_bytes());
    msg.extend_from_slice(salt);
    msg.extend_from_slice(ciphertext);
    hmac_sha256(mac_key, &msg)
}

fn derive_key_v1(passphrase: &str, salt: &[u8]) -> [u8; KEY_LEN] {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(passphrase.as_bytes());
    let mut key: [u8; KEY_LEN] = hasher.finalize().into();
    for _ in 1..V1_KDF_ROUNDS {
        key = Sha256::digest(key).into();
    }
    key
}

/// Authentication tag for a legacy `enc1$` plaintext key.
fn auth_tag_v1(plaintext: &[u8]) -> [u8; V1_TAG_LEN] {
    let digest = Sha256::digest(plaintext);
    let mut tag = [0u8; V1_TAG_LEN];
    tag.copy_from_slice(&digest[..V1_TAG_LEN]);
    tag
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.is_ascii() || !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Encrypt a private key with a passphrase. Returns
/// `enc3$argon2id$<params>$<salt_hex>$<tag_hex>$<ciphertext_hex>`.
///
/// `Err` is only returned if the KDF itself fails; callers must not write an
/// empty/placeholder record in that case.
pub fn encrypt_private_key(private_key: &[u8], passphrase: &str) -> Result<String, String> {
    let mut salt = [0u8; SALT_LEN];
    OsRng.fill_bytes(&mut salt);
    let params = Argon2idParams::DEFAULT;
    let encoded = params.encode();
    let (enc_key, mac_key) = derive_v3_keys(passphrase, &salt, params)
        .ok_or_else(|| "Argon2id key derivation failed".to_string())?;
    let ciphertext = v3_stream_xor(&enc_key, &encoded, &salt, private_key);
    let tag = v3_mac(&mac_key, &encoded, &salt, &ciphertext);
    Ok(format!(
        "enc3$argon2id${}${}${}${}",
        encoded,
        hex_encode(&salt),
        hex_encode(&tag),
        hex_encode(&ciphertext)
    ))
}

/// Legacy `enc2$` writer, kept so the compatibility test can construct a real
/// record without hand-rolling the KDF.
#[cfg(test)]
fn encrypt_v2(private_key: &[u8], passphrase: &str, salt: [u8; SALT_LEN]) -> String {
    let (enc_key, mac_key) = derive_v2_keys(passphrase, &salt);
    let ciphertext = v2_stream_xor(&enc_key, &salt, private_key);
    let tag = v2_mac(&mac_key, &salt, &ciphertext);
    format!(
        "enc2${}${}${}",
        hex_encode(&salt),
        hex_encode(&tag),
        hex_encode(&ciphertext)
    )
}

fn decrypt_v1(salt_hex: &str, tag_hex: &str, ct_hex: &str, passphrase: &str) -> Option<Vec<u8>> {
    let salt = hex_decode(salt_hex)?;
    let expected_tag = hex_decode(tag_hex)?;
    let ciphertext = hex_decode(ct_hex)?;
    if salt.len() != SALT_LEN || expected_tag.len() != V1_TAG_LEN {
        return None;
    }
    let key = derive_key_v1(passphrase, &salt);
    let plaintext: Vec<u8> = ciphertext
        .iter()
        .enumerate()
        .map(|(i, b)| b ^ key[i % KEY_LEN])
        .collect();
    // Ed25519 private keys are exactly 32 bytes.
    if plaintext.len() != KEY_LEN {
        return None;
    }
    let actual_tag = auth_tag_v1(&plaintext);
    if !ct_eq(&actual_tag, &expected_tag) {
        return None;
    }
    Some(plaintext)
}

fn decrypt_v2(salt_hex: &str, tag_hex: &str, ct_hex: &str, passphrase: &str) -> Option<Vec<u8>> {
    let salt = hex_decode(salt_hex)?;
    let expected_tag = hex_decode(tag_hex)?;
    let ciphertext = hex_decode(ct_hex)?;
    if salt.len() != SALT_LEN || expected_tag.len() != V2_TAG_LEN || ciphertext.len() != KEY_LEN {
        return None;
    }
    let (enc_key, mac_key) = derive_v2_keys(passphrase, &salt);
    let actual_tag = v2_mac(&mac_key, &salt, &ciphertext);
    if !ct_eq(&actual_tag, &expected_tag) {
        return None;
    }
    let plaintext = v2_stream_xor(&enc_key, &salt, &ciphertext);
    if plaintext.len() != KEY_LEN {
        return None;
    }
    Some(plaintext)
}

fn decrypt_v3(
    param_field: &str,
    salt_hex: &str,
    tag_hex: &str,
    ct_hex: &str,
    passphrase: &str,
) -> Option<Vec<u8>> {
    // Validate the parameters before deriving: a hostile record must not be
    // able to request a huge allocation or an unbounded runtime.
    let params = Argon2idParams::parse(param_field)?;
    let salt = hex_decode(salt_hex)?;
    let expected_tag = hex_decode(tag_hex)?;
    let ciphertext = hex_decode(ct_hex)?;
    if salt.len() != SALT_LEN || expected_tag.len() != V3_TAG_LEN || ciphertext.len() != KEY_LEN {
        return None;
    }
    let (enc_key, mac_key) = derive_v3_keys(passphrase, &salt, params)?;
    let actual_tag = v3_mac(&mac_key, param_field, &salt, &ciphertext);
    if !ct_eq(&actual_tag, &expected_tag) {
        return None;
    }
    let plaintext = v3_stream_xor(&enc_key, param_field, &salt, &ciphertext);
    if plaintext.len() != KEY_LEN {
        return None;
    }
    Some(plaintext)
}

/// Decrypt a private key (`enc3$`, `enc2$`, or legacy `enc1$`). Returns None if
/// the format/parameters are wrong, the passphrase is incorrect, or the
/// ciphertext/tag was tampered with.
pub fn decrypt_private_key(record: &str, passphrase: &str) -> Option<Vec<u8>> {
    let parts: Vec<&str> = record.split('$').collect();
    match parts.as_slice() {
        ["enc1", salt_hex, tag_hex, ct_hex] => decrypt_v1(salt_hex, tag_hex, ct_hex, passphrase),
        ["enc2", salt_hex, tag_hex, ct_hex] => decrypt_v2(salt_hex, tag_hex, ct_hex, passphrase),
        ["enc3", "argon2id", params, salt_hex, tag_hex, ct_hex] => {
            decrypt_v3(params, salt_hex, tag_hex, ct_hex, passphrase)
        }
        _ => None,
    }
}

/// Write an encrypted private key file atomically, durably and owner-only.
///
/// A truncating write can leave a half-written record after a power cut, which
/// is an unrecoverable publisher key. The temp file is created `0600` in the
/// same directory, fsynced, renamed over the destination and the directory is
/// fsynced; a failure leaves the previous record in place.
pub fn write_encrypted_key(path: &Path, record: &str) -> Result<(), String> {
    crate::durable::write_file_atomic_mode(path, record.as_bytes(), 0o600)
        .map_err(|e| format!("Could not write private key: {e}"))
}

/// One private key re-encrypted by [`rotate_private_keys`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RotatedKey {
    pub path: PathBuf,
    /// Record version before the rotation (`enc1` or `enc2`).
    pub from: String,
    /// Record version after the rotation (always `enc3`).
    pub to: String,
}

/// Outcome of a rotation run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RotationReport {
    /// Keys that were re-encrypted and atomically replaced.
    pub rotated: Vec<RotatedKey>,
    /// Keys already in `enc3` with the current parameters (left untouched).
    pub skipped: Vec<PathBuf>,
}

/// True when a file's content claims to be an encrypted private key.
fn is_encrypted_record(text: &str) -> bool {
    matches!(
        text.split('$').next(),
        Some("enc1") | Some("enc2") | Some("enc3")
    )
}

/// Whether an encrypted record must be rewritten under the current `enc3$`
/// policy. `Err` means the record is malformed, so the batch must abort rather
/// than silently skip a key that can no longer be read.
fn record_needs_rotation(record: &str) -> Result<bool, String> {
    let fields: Vec<&str> = record.trim().split('$').collect();
    match fields.as_slice() {
        ["enc1", _, _, _] | ["enc2", _, _, _] => Ok(true),
        ["enc3", "argon2id", params, salt_hex, tag_hex, ct_hex] => {
            let salt = hex_decode(salt_hex).filter(|v| v.len() == SALT_LEN);
            let tag = hex_decode(tag_hex).filter(|v| v.len() == V3_TAG_LEN);
            let ct = hex_decode(ct_hex).filter(|v| v.len() == KEY_LEN);
            if salt.is_none() || tag.is_none() || ct.is_none() {
                return Err("malformed enc3 record (bad salt, tag or ciphertext)".into());
            }
            let params = Argon2idParams::parse(params)
                .ok_or_else(|| "bad Argon2id parameters in an enc3 record".to_string())?;
            Ok(params != Argon2idParams::DEFAULT)
        }
        ["enc1", ..] | ["enc2", ..] | ["enc3", ..] => Err("malformed encrypted key record".into()),
        _ => Err("not an encrypted key record".into()),
    }
}

/// Re-encrypt every private key in `dir` under the current `enc3$` format.
///
/// Two phases: first decrypt and re-encrypt *every* candidate in memory and
/// prove the new record decrypts to identical plaintext, then replace the
/// files one at a time with an atomic write. A wrong passphrase, a corrupt key
/// or a failed verification therefore rotates nothing. A failure during the
/// commit phase is reported with the number of keys already replaced; each of
/// those was verified and remains valid, so there is never a broken key, only
/// a partially completed batch.
///
/// Idempotent: an `enc3$argon2id$m=19456,t=2,p=1$…` record is left alone.
pub fn rotate_private_keys(dir: &Path, passphrase: &str) -> Result<RotationReport, String> {
    if passphrase.is_empty() {
        return Err("Passphrase cannot be empty".into());
    }
    if !dir.is_dir() {
        return Err(format!(
            "Keystore directory {} does not exist or is not a directory",
            dir.display()
        ));
    }

    let mut candidates: Vec<(PathBuf, String)> = Vec::new();
    let entries =
        fs::read_dir(dir).map_err(|e| format!("Could not read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("Could not read {}: {e}", dir.display()))?;
        let path = entry.path();
        if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            continue;
        }
        // Non-UTF-8 files are not key records; they are not candidates.
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let text = text.trim().to_string();
        if is_encrypted_record(&text) {
            candidates.push((path, text));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    if candidates.is_empty() {
        // Succeeding on the wrong directory would be a fake success.
        return Err(format!(
            "No encrypted private keys found in {}",
            dir.display()
        ));
    }

    // Phase 1 — decrypt, re-encrypt and verify everything; write nothing.
    let mut pending: Vec<(PathBuf, String, String)> = Vec::new();
    let mut skipped: Vec<PathBuf> = Vec::new();
    for (path, record) in candidates {
        match record_needs_rotation(&record) {
            Ok(false) => {
                skipped.push(path);
                continue;
            }
            Ok(true) => {}
            Err(e) => {
                return Err(format!("{}: {e}; no key was rotated", path.display()));
            }
        }
        let from = record.split('$').next().unwrap_or("unknown").to_string();
        let plaintext = decrypt_private_key(&record, passphrase).ok_or_else(|| {
            format!(
                "{}: could not decrypt the {from} record (wrong passphrase or a \
                 corrupt key); no key was rotated",
                path.display()
            )
        })?;
        if plaintext.len() != KEY_LEN {
            return Err(format!(
                "{}: decrypted key is {} bytes, expected {KEY_LEN}; no key was rotated",
                path.display(),
                plaintext.len()
            ));
        }
        let new_record = encrypt_private_key(&plaintext, passphrase)?;
        let verified = decrypt_private_key(&new_record, passphrase).ok_or_else(|| {
            format!(
                "{}: the re-encrypted record did not verify; no key was rotated",
                path.display()
            )
        })?;
        if verified != plaintext {
            return Err(format!(
                "{}: the re-encrypted record decrypts to different plaintext; \
                 no key was rotated",
                path.display()
            ));
        }
        pending.push((path, from, new_record));
    }

    // Phase 2 — commit, one atomic replace at a time.
    let total = pending.len();
    let mut report = RotationReport {
        rotated: Vec::new(),
        skipped,
    };
    for (index, (path, from, new_record)) in pending.into_iter().enumerate() {
        if let Err(e) = write_encrypted_key(&path, &new_record) {
            return Err(format!(
                "{}: {e}; {index} of {total} key(s) were rotated before the failure \
                 (each was verified, so they remain usable) and the rest are unchanged",
                path.display()
            ));
        }
        report.rotated.push(RotatedKey {
            path,
            from,
            to: "enc3".to_string(),
        });
    }
    Ok(report)
}

/// Read a passphrase from the terminal without echoing it.
/// Falls back to stdin if /dev/tty is unavailable.
pub fn read_passphrase(prompt: &str) -> Result<String, String> {
    print!("{prompt}");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let tty = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty");
        if let Ok(tty) = tty {
            let fd = tty.as_raw_fd();
            let mut termios: libc::termios = unsafe { std::mem::zeroed() };
            if unsafe { libc::tcgetattr(fd, &mut termios) } == 0 {
                let original = termios;
                termios.c_lflag &= !libc::ECHO;
                unsafe { libc::tcsetattr(fd, libc::TCSANOW, &termios) };
                let mut line = String::new();
                let result = std::io::stdin().read_line(&mut line);
                unsafe { libc::tcsetattr(fd, libc::TCSANOW, &original) };
                println!();
                result.map_err(|e| e.to_string())?;
                return Ok(line.trim().to_string());
            }
        }
    }
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypt_decrypt_roundtrip() {
        let private_key = [0x42u8; 32];
        let unlock = "test-unlock-material";
        let record = encrypt_private_key(&private_key, unlock).unwrap();
        assert!(record.starts_with("enc3$argon2id$m=19456,t=2,p=1$"));
        assert!(
            !record.contains("4242"),
            "plaintext must not appear in record"
        );
        let decrypted = decrypt_private_key(&record, unlock).unwrap();
        assert_eq!(decrypted, private_key);
    }

    #[test]
    fn enc2_records_still_decrypt() {
        let private_key = [0x91u8; 32];
        let unlock = "test-unlock-material";
        let record = encrypt_v2(&private_key, unlock, [0x24u8; SALT_LEN]);
        assert!(record.starts_with("enc2$"));
        assert_eq!(decrypt_private_key(&record, unlock).unwrap(), private_key);
        assert!(decrypt_private_key(&record, "wrong").is_none());
    }

    #[test]
    fn enc3_rejects_out_of_range_parameters_fast() {
        let salt = hex_encode(&[0x11u8; SALT_LEN]);
        let tag = hex_encode(&[0x22u8; V3_TAG_LEN]);
        let ct = hex_encode(&[0x33u8; KEY_LEN]);
        for params in [
            "",
            "m=nope,t=2,p=1",
            "m=4294967295,t=2,p=1",
            "m=19456,t=4294967295,p=1",
            "m=19456,t=2,p=4294967295",
            "m=262144,t=32,p=1",
            "m=1,t=2,p=1",
            "m=19456,t=2,p=0",
            "m=19456,t=2,p=1,extra=1",
        ] {
            let record = format!("enc3$argon2id${params}${salt}${tag}${ct}");
            assert!(
                decrypt_private_key(&record, "pass").is_none(),
                "accepted params {params:?}"
            );
        }
        // An unknown KDF name is rejected, never treated as enc3.
        let record = format!("enc3$scrypt$m=19456,t=2,p=1${salt}${tag}${ct}");
        assert!(decrypt_private_key(&record, "pass").is_none());
    }

    #[test]
    fn legacy_v1_record_still_decrypts() {
        let private_key = [0x55u8; 32];
        let unlock = "test-unlock-material";
        let salt = [0x12u8; SALT_LEN];
        let key = derive_key_v1(unlock, &salt);
        let tag = auth_tag_v1(&private_key);
        let ct: Vec<u8> = private_key
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ key[i % KEY_LEN])
            .collect();
        let record = format!(
            "enc1${}${}${}",
            hex_encode(&salt),
            hex_encode(&tag),
            hex_encode(&ct)
        );
        assert_eq!(decrypt_private_key(&record, unlock).unwrap(), private_key);
    }

    #[test]
    fn tampered_tag_is_rejected() {
        let private_key = [0x77u8; 32];
        let record = encrypt_private_key(&private_key, "test-unlock-material").unwrap();
        let mut parts: Vec<String> = record.split('$').map(|s| s.to_string()).collect();
        // enc3$argon2id$params$salt$tag$ciphertext
        let tag_index = 4;
        let mut tag_chars: Vec<char> = parts[tag_index].chars().collect();
        tag_chars[0] = if tag_chars[0] == '0' { '1' } else { '0' };
        parts[tag_index] = tag_chars.into_iter().collect();
        let tampered = parts.join("$");
        assert!(decrypt_private_key(&tampered, "pass").is_none());
    }

    #[test]
    fn rfc4231_and_rfc6070_vectors_match() {
        // RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            hex_encode(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // RFC 6070 / PBKDF2-HMAC-SHA256 vector (password="password", salt="salt", c=1, dkLen=32)
        let mut dk = [0u8; 32];
        pbkdf2_hmac_sha256(b"password", b"salt", 1, &mut dk);
        assert_eq!(
            hex_encode(&dk),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
    }

    #[test]
    fn wrong_passphrase_is_rejected() {
        let private_key = [0xABu8; 32];
        let record = encrypt_private_key(&private_key, "right").unwrap();
        assert!(decrypt_private_key(&record, "wrong").is_none());
    }

    #[test]
    fn tampered_record_is_rejected() {
        let private_key = [0xCDu8; 32];
        let record = encrypt_private_key(&private_key, "pass").unwrap();
        // Flip a character in the ciphertext.
        let mut chars: Vec<char> = record.chars().collect();
        let last = chars.len() - 1;
        chars[last] = if chars[last] == 'a' { 'b' } else { 'a' };
        let tampered: String = chars.into_iter().collect();
        assert!(decrypt_private_key(&tampered, "pass").is_none());
    }

    #[test]
    fn invalid_formats_are_rejected() {
        for bad in [
            "",
            "enc1",
            "enc1$a$b$c",
            "enc2$aa$bb",
            "enc1$zz$bb",
            "enc3$argon2id$m=19456,t=2,p=1$a$b",
            "enc3$argon2id$m=19456,t=2,p=1$a$b$c$d",
            "enc4$argon2id$m=19456,t=2,p=1$a$b$c",
        ] {
            assert!(
                decrypt_private_key(bad, "pass").is_none(),
                "accepted {bad:?}"
            );
        }
    }

    #[test]
    fn salts_are_unique() {
        let key = [0x11u8; 32];
        let a = encrypt_private_key(&key, "same").unwrap();
        let b = encrypt_private_key(&key, "same").unwrap();
        assert_ne!(a, b, "each encryption must use a fresh salt");
    }

    // ── Key rotation (enc2$/enc1$ -> enc3$) ────────────────────────────────

    fn temp_keystore(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nilpkg-rotate-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rotation_upgrades_enc2_and_the_new_record_decrypts() {
        let dir = temp_keystore("upgrade");
        let key = [0x5au8; KEY_LEN];
        let path = dir.join("developer.sec");
        fs::write(&path, encrypt_v2(&key, "pass", [0x11u8; SALT_LEN])).unwrap();

        let report = rotate_private_keys(&dir, "pass").unwrap();
        assert_eq!(report.rotated.len(), 1);
        assert_eq!(report.rotated[0].path, path);
        assert_eq!(report.rotated[0].from, "enc2");
        assert_eq!(report.rotated[0].to, "enc3");
        assert!(report.skipped.is_empty());

        let rotated = fs::read_to_string(&path).unwrap();
        assert!(rotated.starts_with("enc3$argon2id$m=19456,t=2,p=1$"));
        assert_eq!(decrypt_private_key(&rotated, "pass").unwrap(), key);
        assert!(decrypt_private_key(&rotated, "wrong").is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wrong_passphrase_rotates_nothing() {
        let dir = temp_keystore("wrong-pass");
        let key = [0x22u8; KEY_LEN];
        let a = dir.join("a.sec");
        let b = dir.join("b.sec");
        fs::write(&a, encrypt_v2(&key, "right", [0x01u8; SALT_LEN])).unwrap();
        fs::write(&b, encrypt_v2(&key, "right", [0x02u8; SALT_LEN])).unwrap();
        let before_a = fs::read(&a).unwrap();
        let before_b = fs::read(&b).unwrap();

        let err = rotate_private_keys(&dir, "wrong").unwrap_err();
        assert!(err.contains("could not decrypt"), "{err}");
        assert_eq!(fs::read(&a).unwrap(), before_a, "a was modified");
        assert_eq!(fs::read(&b).unwrap(), before_b, "b was modified");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_key_aborts_the_whole_batch() {
        let dir = temp_keystore("corrupt");
        let key = [0x33u8; KEY_LEN];
        let good = dir.join("good.sec");
        let corrupt = dir.join("corrupt.sec");
        fs::write(&good, encrypt_v2(&key, "pass", [0x03u8; SALT_LEN])).unwrap();
        fs::write(&corrupt, "enc2$00112233$4455667788$99aabbcc").unwrap();
        let before_good = fs::read(&good).unwrap();

        let err = rotate_private_keys(&dir, "pass").unwrap_err();
        assert!(
            err.contains("corrupt.sec"),
            "the failing file must be named: {err}"
        );
        assert!(
            err.contains("no key was rotated"),
            "a partial rotation must not be reported as success: {err}"
        );
        assert_eq!(
            fs::read(&good).unwrap(),
            before_good,
            "the healthy key must not be rotated when another key fails"
        );
        // Neither file gained an enc3 record or a temp file.
        for path in [&good, &corrupt] {
            let text = fs::read_to_string(path).unwrap();
            assert!(!text.starts_with("enc3"), "{} was rotated", path.display());
        }
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_second_rotation_is_idempotent() {
        let dir = temp_keystore("idempotent");
        let key = [0x44u8; KEY_LEN];
        let path = dir.join("developer.sec");
        fs::write(&path, encrypt_v2(&key, "pass", [0x04u8; SALT_LEN])).unwrap();

        let first = rotate_private_keys(&dir, "pass").unwrap();
        assert_eq!(first.rotated.len(), 1);
        let after_first = fs::read(&path).unwrap();

        let second = rotate_private_keys(&dir, "pass").unwrap();
        assert!(second.rotated.is_empty(), "rotated a current record again");
        assert_eq!(second.skipped, vec![path.clone()]);
        assert_eq!(
            fs::read(&path).unwrap(),
            after_first,
            "an already-current record must be left byte-identical"
        );
        assert_eq!(
            decrypt_private_key(&fs::read_to_string(&path).unwrap(), "pass").unwrap(),
            key
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_malformed_enc3_record_is_an_error_not_a_silent_skip() {
        let dir = temp_keystore("malformed-enc3");
        let path = dir.join("broken.sec");
        fs::write(&path, "enc3$argon2id$m=19456,t=2,p=1$zz$zz$zz").unwrap();
        let err = rotate_private_keys(&dir, "pass").unwrap_err();
        assert!(err.contains("broken.sec"), "{err}");
        assert!(err.contains("malformed"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_keystore_without_encrypted_keys_is_an_error() {
        let dir = temp_keystore("empty");
        fs::write(dir.join("developer.pub"), "00".repeat(32)).unwrap();
        let err = rotate_private_keys(&dir, "pass").unwrap_err();
        assert!(err.contains("No encrypted private keys"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn rotated_key_file_stays_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_keystore("mode");
        let path = dir.join("developer.sec");
        fs::write(
            &path,
            encrypt_v2(&[0x66u8; KEY_LEN], "pass", [0x06u8; SALT_LEN]),
        )
        .unwrap();
        rotate_private_keys(&dir, "pass").unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _ = fs::remove_dir_all(&dir);
    }
}
