// pkg/nilpkg/src/keymgmt.rs — Publisher key management and private-key encryption.
//
// `keygen` writes the private key encrypted with a passphrase-derived key
// instead of in cleartext. `trust` and `revoke` manage the trust store.
//
// `enc4$` is the current format:
//
//   enc4$chacha20poly1305$m=<kib>,t=<n>,p=<n>$<salt_hex>$<nonce_hex>$<ciphertext_hex>
//
// `ciphertext` is the AEAD output and therefore includes the 16-byte Poly1305
// tag. The 32-byte ChaCha20-Poly1305 key is derived with Argon2id (m=19456 KiB,
// t=2, p=1 by default; the parameters are encoded in the record and
// range-checked *before* derivation). A fresh 16-byte salt and a fresh 12-byte
// nonce are drawn from the OS RNG for every encryption.
//
// The AEAD associated data is the exact ASCII prefix of the record up to (not
// including) the ciphertext:
//
//   enc4$chacha20poly1305$m=<kib>,t=<n>,p=<n>$<salt_hex>$<nonce_hex>
//
// so KDF parameters, salt and nonce are covered by the tag, not merely parsed.
// A hostile record cannot relabel those fields and still produce a valid
// plaintext. Every hex field is canonical lowercase and is re-parsed from the
// record text that was bound as AAD.
//
// `enc3$` (a hand-rolled HMAC-SHA256 counter keystream plus a separate
// HMAC-SHA256 tag over Argon2id-derived keys), `enc2$` (PBKDF2-HMAC-SHA256,
// 100,000 rounds, 16-byte salt) and the older `enc1$` format remain *readable*
// so existing publisher keys keep working. They are decrypt-only: nothing
// migrates automatically. `nilpkg keys rotate` is the explicit rewrite path; it
// re-encrypts to `enc4$`, verifies that each new record decrypts to the same
// key before replacing the old one, and rotates nothing if any key fails.
//
// ADR-0036 owns these decisions (and the residual risks: no TEE, PIN/passphrase
// entropy is the real limit).

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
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
/// MAC key (legacy `enc3$` only).
const V3_OUTPUT_LEN: usize = 64;
/// ChaCha20-Poly1305 nonce length (`enc4$`).
const V4_NONCE_LEN: usize = 12;
/// Poly1305 tag length, appended to the ciphertext by the AEAD (`enc4$`).
const V4_TAG_LEN: usize = 16;
/// ASCII header of an `enc4$` record before the ciphertext field.
const V4_PREFIX: &str = "enc4$chacha20poly1305$";

/// Argon2id parameters encoded into every `enc3$`/`enc4$` record.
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

    /// Derive the single 32-byte ChaCha20-Poly1305 key used by `enc4$`.
    fn derive_aead_key(self, passphrase: &str, salt: &[u8]) -> Option<[u8; KEY_LEN]> {
        let params = Params::new(self.m_kib, self.t_cost, self.p_cost, Some(KEY_LEN)).ok()?;
        let mut out = [0u8; KEY_LEN];
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(passphrase.as_bytes(), salt, &mut out)
            .ok()?;
        Some(out)
    }
}

/// Why a private-key record could not be opened.
///
/// The variants deliberately distinguish "this build does not understand the
/// record" and "the record is structurally invalid / out of bounds" from
/// "authentication failed". The latter is the only variant a wrong passphrase
/// and a tampered-but-well-formed `enc4$` record share: an AEAD cannot tell them
/// apart, and pretending otherwise would leak information about the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// First `$` field is not a record type this build knows.
    UnknownFormat(String),
    /// `enc4$` with an algorithm this build does not implement.
    UnsupportedAlgorithm(String),
    /// A field is missing, empty, non-canonical, or the wrong length.
    Malformed(&'static str),
    /// Argon2id parameters outside the accepted bounds (checked before
    /// derivation, so a hostile record cannot request a huge allocation).
    OutOfRangeParameters(String),
    /// The KDF itself failed (allocation failure, unsupported parameters).
    KdfFailure,
    /// AEAD authentication failed: wrong passphrase or a tampered record.
    AuthenticationFailed,
    /// A legacy `enc1$`/`enc2$`/`enc3$` record failed structural validation or
    /// authentication. Never returns a partial plaintext.
    LegacyRejected,
}

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KeyError::UnknownFormat(tag) => write!(f, "unknown key-record format {tag:?}"),
            KeyError::UnsupportedAlgorithm(alg) => {
                write!(
                    f,
                    "unsupported enc4 algorithm {alg:?} (expected chacha20poly1305)"
                )
            }
            KeyError::Malformed(what) => write!(f, "malformed key record: {what}"),
            KeyError::OutOfRangeParameters(params) => {
                write!(f, "Argon2id parameters out of range: {params:?}")
            }
            KeyError::KdfFailure => write!(f, "Argon2id key derivation failed"),
            KeyError::AuthenticationFailed => {
                write!(
                    f,
                    "authentication failed (wrong passphrase or tampered record)"
                )
            }
            KeyError::LegacyRejected => {
                write!(f, "legacy key record is malformed or failed authentication")
            }
        }
    }
}

impl std::error::Error for KeyError {}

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

/// Decode *canonical lowercase* hex (`0-9a-f`, even length, non-empty).
///
/// `enc4$` binds the record's own header text as AEAD associated data, so the
/// hex spelling is part of what was authenticated. Accepting an uppercase
/// spelling would mean two different record strings claim the same bytes; we
/// reject anything that is not exactly what [`hex_encode`] writes.
fn hex_decode_canonical(s: &str) -> Option<Vec<u8>> {
    if s.is_empty() || !s.is_ascii() || !s.len().is_multiple_of(2) {
        return None;
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    hex_decode(s)
}

/// Encrypt a private key with a passphrase. Returns
/// `enc4$chacha20poly1305$m=<kib>,t=<n>,p=<n>$<salt_hex>$<nonce_hex>$<ciphertext_hex>`
/// (the ciphertext includes the 16-byte Poly1305 tag).
///
/// `Err` is only returned if the KDF or the AEAD itself fails; callers must not
/// write an empty/placeholder record in that case.
pub fn encrypt_private_key(private_key: &[u8], passphrase: &str) -> Result<String, String> {
    // Refuse to write a record that `decrypt_private_key` would always reject:
    // a 48-byte `enc4$` ciphertext encodes exactly a 32-byte plaintext.
    if private_key.len() != KEY_LEN {
        return Err(format!(
            "private key is {} bytes; expected {KEY_LEN}",
            private_key.len()
        ));
    }
    let mut salt = [0u8; SALT_LEN];
    OsRng.fill_bytes(&mut salt);
    let mut nonce_bytes = [0u8; V4_NONCE_LEN];
    OsRng.fill_bytes(&mut nonce_bytes);

    let params = Argon2idParams::DEFAULT;
    let derived = params
        .derive_aead_key(passphrase, &salt)
        .ok_or_else(|| "Argon2id key derivation failed".to_string())?;
    let cipher = ChaCha20Poly1305::new_from_slice(&derived)
        .map_err(|_| "ChaCha20-Poly1305 rejected the derived key".to_string())?;

    // The header is built once and used both as record text and as AAD, so the
    // bytes that are authenticated are exactly the bytes that are written.
    let header = format!(
        "{V4_PREFIX}{}${}${}",
        params.encode(),
        hex_encode(&salt),
        hex_encode(&nonce_bytes)
    );
    let ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: private_key,
                aad: header.as_bytes(),
            },
        )
        .map_err(|_| "ChaCha20-Poly1305 encryption failed".to_string())?;
    Ok(format!("{header}${}", hex_encode(&ciphertext)))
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

/// Decrypt an `enc4$` record (ChaCha20-Poly1305, AEAD).
///
/// `header` is the exact ASCII prefix of the record that was bound as AEAD
/// associated data (everything before the final `$<ciphertext_hex>`).
fn decrypt_v4(
    header: &str,
    param_field: &str,
    salt_hex: &str,
    nonce_hex: &str,
    ct_hex: &str,
    passphrase: &str,
) -> Result<Vec<u8>, KeyError> {
    // Bounds are checked before deriving: Argon2id allocates `m_kib`, so a
    // hostile record must not be able to ask for gigabytes or a long spin.
    let params = Argon2idParams::parse(param_field)
        .ok_or_else(|| KeyError::OutOfRangeParameters(param_field.to_string()))?;
    // The record must spell its parameters exactly as `encode` writes them.
    // Otherwise an accepted-but-different spelling would have to be bound as a
    // different AAD string than the writer used.
    if params.encode() != param_field {
        return Err(KeyError::Malformed(
            "Argon2id parameters are not in canonical `m=..,t=..,p=..` form",
        ));
    }

    let salt = hex_decode_canonical(salt_hex)
        .ok_or(KeyError::Malformed("salt is not canonical lowercase hex"))?;
    let nonce_bytes = hex_decode_canonical(nonce_hex)
        .ok_or(KeyError::Malformed("nonce is not canonical lowercase hex"))?;
    let ciphertext = hex_decode_canonical(ct_hex).ok_or(KeyError::Malformed(
        "ciphertext is not canonical lowercase hex",
    ))?;

    if salt.len() != SALT_LEN {
        return Err(KeyError::Malformed("salt is not 16 bytes"));
    }
    if nonce_bytes.len() != V4_NONCE_LEN {
        return Err(KeyError::Malformed("nonce is not 12 bytes"));
    }
    // Ed25519 private keys are exactly 32 bytes, and the AEAD output is the
    // plaintext plus a 16-byte tag. An exact length check rejects truncation
    // before the KDF runs.
    if ciphertext.len() != KEY_LEN + V4_TAG_LEN {
        return Err(KeyError::Malformed(
            "ciphertext is not 32 bytes of key plus a 16-byte tag",
        ));
    }

    let derived = params
        .derive_aead_key(passphrase, &salt)
        .ok_or(KeyError::KdfFailure)?;
    let cipher = ChaCha20Poly1305::new_from_slice(&derived).map_err(|_| KeyError::KdfFailure)?;
    let plaintext = cipher
        .decrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: &ciphertext,
                aad: header.as_bytes(),
            },
        )
        .map_err(|_| KeyError::AuthenticationFailed)?;
    if plaintext.len() != KEY_LEN {
        return Err(KeyError::Malformed("decrypted key is not 32 bytes"));
    }
    Ok(plaintext)
}

/// Decrypt a private key.
///
/// Current format: `enc4$` (ChaCha20-Poly1305 with the header bound as AAD).
/// Legacy formats still open, decrypt-only: `enc3$` (Argon2id + hand-rolled
/// HMAC-SHA256 stream/tag), `enc2$` (PBKDF2-HMAC-SHA256) and `enc1$`.
///
/// Every failure returns `Err`; there is no partial plaintext and no panic on
/// hostile input. `KeyError::AuthenticationFailed` is the only ambiguity, and
/// only between "wrong passphrase" and "tampered ciphertext/tag/header", because
/// an AEAD cannot distinguish those.
pub fn decrypt_private_key(record: &str, passphrase: &str) -> Result<Vec<u8>, KeyError> {
    // `keys rotate` already trims; accept a trailing newline from a hand-edited
    // key file too. The trim never changes bytes bound as AAD, which are all
    // before the final field.
    let record = record.trim();
    let fields: Vec<&str> = record.split('$').collect();
    match fields.as_slice() {
        ["enc1", salt_hex, tag_hex, ct_hex] => {
            decrypt_v1(salt_hex, tag_hex, ct_hex, passphrase).ok_or(KeyError::LegacyRejected)
        }
        ["enc2", salt_hex, tag_hex, ct_hex] => {
            decrypt_v2(salt_hex, tag_hex, ct_hex, passphrase).ok_or(KeyError::LegacyRejected)
        }
        ["enc3", "argon2id", params, salt_hex, tag_hex, ct_hex] => {
            decrypt_v3(params, salt_hex, tag_hex, ct_hex, passphrase)
                .ok_or(KeyError::LegacyRejected)
        }
        ["enc4", "chacha20poly1305", params, salt_hex, nonce_hex, ct_hex] => {
            // Use the record's own bytes as AAD rather than re-formatting the
            // fields: the exact ASCII prefix is what the writer authenticated.
            let header = &record[..record.len() - ct_hex.len() - 1];
            decrypt_v4(header, params, salt_hex, nonce_hex, ct_hex, passphrase)
        }
        ["enc4", "chacha20poly1305", ..] => Err(KeyError::Malformed(
            "enc4 record is not enc4$chacha20poly1305$<params>$<salt>$<nonce>$<ciphertext>",
        )),
        ["enc4", algorithm, ..] => Err(KeyError::UnsupportedAlgorithm((*algorithm).to_string())),
        ["enc4"] => Err(KeyError::Malformed("enc4 record has no algorithm field")),
        ["enc3", ..] => Err(KeyError::Malformed(
            "enc3 record is not enc3$argon2id$<params>$<salt>$<tag>$<ciphertext>",
        )),
        ["enc1", ..] | ["enc2", ..] => Err(KeyError::Malformed(
            "legacy record is not enc1$<salt>$<tag>$<ciphertext> or enc2$<salt>$<tag>$<ciphertext>",
        )),
        _ => Err(KeyError::UnknownFormat(
            record.split('$').next().unwrap_or("").to_string(),
        )),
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
    /// Record version before the rotation (`enc1`, `enc2` or `enc3`).
    pub from: String,
    /// Record version after the rotation (always `enc4`).
    pub to: String,
}

/// Outcome of a rotation run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RotationReport {
    /// Keys that were re-encrypted and atomically replaced.
    pub rotated: Vec<RotatedKey>,
    /// Keys already in `enc4` with the current parameters (left untouched).
    pub skipped: Vec<PathBuf>,
}

/// True when a file's content claims to be an encrypted private key.
fn is_encrypted_record(text: &str) -> bool {
    matches!(
        text.split('$').next(),
        Some("enc1") | Some("enc2") | Some("enc3") | Some("enc4")
    )
}

/// Whether an encrypted record must be rewritten under the current `enc4$`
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
            Argon2idParams::parse(params)
                .ok_or_else(|| "bad Argon2id parameters in an enc3 record".to_string())?;
            // `enc3` is always rewritten, even with the default parameters: the
            // hand-rolled construction itself is what `enc4` replaces.
            Ok(true)
        }
        ["enc4", "chacha20poly1305", params, salt_hex, nonce_hex, ct_hex] => {
            let salt = hex_decode_canonical(salt_hex).filter(|v| v.len() == SALT_LEN);
            let nonce = hex_decode_canonical(nonce_hex).filter(|v| v.len() == V4_NONCE_LEN);
            let ct = hex_decode_canonical(ct_hex).filter(|v| v.len() == KEY_LEN + V4_TAG_LEN);
            if salt.is_none() || nonce.is_none() || ct.is_none() {
                return Err("malformed enc4 record (bad salt, nonce or ciphertext)".into());
            }
            let parsed = Argon2idParams::parse(params)
                .ok_or_else(|| "bad Argon2id parameters in an enc4 record".to_string())?;
            if parsed.encode() != *params {
                return Err("non-canonical Argon2id parameters in an enc4 record".into());
            }
            Ok(parsed != Argon2idParams::DEFAULT)
        }
        ["enc1", ..] | ["enc2", ..] | ["enc3", ..] | ["enc4", ..] => {
            Err("malformed encrypted key record".into())
        }
        _ => Err("not an encrypted key record".into()),
    }
}

/// Re-encrypt every private key in `dir` under the current `enc4$` format.
///
/// Two phases: first decrypt and re-encrypt *every* candidate in memory and
/// prove the new record decrypts to identical plaintext, then replace the
/// files one at a time with an atomic write. A wrong passphrase, a corrupt key
/// or a failed verification therefore rotates nothing. A failure during the
/// commit phase is reported with the number of keys already replaced; each of
/// those was verified and remains valid, so there is never a broken key, only
/// a partially completed batch.
///
/// This is the only migration path: legacy records decrypt in place forever and
/// are never rewritten by a read.
///
/// Idempotent: an `enc4$chacha20poly1305$m=19456,t=2,p=1$…` record is left
/// alone.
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
        let plaintext = decrypt_private_key(&record, passphrase).map_err(|e| {
            format!(
                "{}: could not decrypt the {from} record ({e}); no key was rotated",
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
        let verified = decrypt_private_key(&new_record, passphrase).map_err(|e| {
            format!(
                "{}: the re-encrypted enc4 record did not verify ({e}); no key was rotated",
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
            to: "enc4".to_string(),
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

    /// The 32 bytes the fixtures encrypt. This is deliberately **not** key
    /// material: it is readable text, so no committed test vector can be
    /// mistaken for (or reused as) a publisher private key.
    const FIXTURE_PLAINTEXT: [u8; KEY_LEN] = *b"NOT-A-KEY onuronOS fixture bytes";
    const FIXTURE_PASSPHRASE: &str = "fixture-passphrase";

    // Fixed legacy records produced by the writer *before* `enc4$` existed
    // (captured from the `enc3$` encryptor and `encrypt_v2` in commit
    // 99eb2b2). They pin the read-only compatibility path: if a refactor
    // changes how salt/tag/ciphertext are interpreted, these stop opening.
    const LEGACY_ENC2: &str = "enc2$24242424242424242424242424242424$21aa2cb2b9144df3bf91da0c5c8ad88a485116d45e5e4b372c9530d8a7d5d75b$f820baf5d124669a261ea91409f163c0570905e6d62aba6d8451d29c8b2e3d5a";
    const LEGACY_ENC3: &str = "enc3$argon2id$m=19456,t=2,p=1$5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c5c$624d72d4729e449f144bc2e33dc2ae265757c6a16dc48d0889613fe8b965c97e$8816e2c8b054587bf71041692d6203dbe3e9c5fe1c0d316aa10d95b95db1bee5";

    fn enc4_parts(record: &str) -> Vec<String> {
        record.split('$').map(str::to_string).collect()
    }

    fn rebuild(parts: &[String]) -> String {
        parts.join("$")
    }

    /// Flip exactly one bit of a hex field.
    fn flip_bit(field_hex: &str, bit: usize) -> String {
        let mut bytes = hex_decode(field_hex).expect("field is valid hex");
        bytes[bit / 8] ^= 1 << (bit % 8);
        hex_encode(&bytes)
    }

    // ── Primitive known-answer test ────────────────────────────────────────

    #[test]
    fn chacha20poly1305_matches_rfc8439_aead_vector() {
        // RFC 8439 §2.8.2, AEAD_CHACHA20_POLY1305. This is the only test that
        // would notice a wrong primitive, a wrong nonce layout, or the AAD and
        // ciphertext being fed to Poly1305 in the wrong order.
        let plaintext = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
        let aad: [u8; 12] = [
            0x50, 0x51, 0x52, 0x53, 0xc0, 0xc1, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7,
        ];
        let key: [u8; 32] = core::array::from_fn(|i| 0x80 + i as u8);
        let nonce: [u8; V4_NONCE_LEN] = [
            0x07, 0x00, 0x00, 0x00, 0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47,
        ];
        let expected_ciphertext = "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d63dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b3692ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc3ff4def08e4b7a9de576d26586cec64b6116";
        let expected_tag = "1ae10b594f09e26a7e902ecbd0600691";

        let cipher = ChaCha20Poly1305::new_from_slice(&key).unwrap();
        let sealed = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .unwrap();
        let tag_start = sealed.len() - V4_TAG_LEN;
        assert_eq!(hex_encode(&sealed[..tag_start]), expected_ciphertext);
        assert_eq!(hex_encode(&sealed[tag_start..]), expected_tag);

        let opened = cipher
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &sealed,
                    aad: &aad,
                },
            )
            .unwrap();
        assert_eq!(opened, plaintext);
    }

    #[test]
    fn aad_binds_the_header_bytes_not_just_the_key() {
        // Same key, same nonce, same ciphertext; only the header passed as AAD
        // changes. The tag must reject. `decrypt_v4` relies on exactly this
        // property to authenticate `m/t/p`, the salt and the nonce instead of
        // merely parsing them.
        let key = [0x11u8; 32];
        let nonce = [0x22u8; V4_NONCE_LEN];
        let salt_hex = "5c".repeat(SALT_LEN);
        let nonce_hex = "ab".repeat(V4_NONCE_LEN);
        let header_a = format!("{V4_PREFIX}m=19456,t=2,p=1${salt_hex}${nonce_hex}");
        let header_b = format!("{V4_PREFIX}m=19457,t=2,p=1${salt_hex}${nonce_hex}");

        let cipher = ChaCha20Poly1305::new_from_slice(&key).unwrap();
        let sealed = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &FIXTURE_PLAINTEXT,
                    aad: header_a.as_bytes(),
                },
            )
            .unwrap();

        assert!(
            cipher
                .decrypt(
                    Nonce::from_slice(&nonce),
                    Payload {
                        msg: &sealed,
                        aad: header_b.as_bytes(),
                    },
                )
                .is_err(),
            "a rewritten header must not authenticate"
        );
        assert_eq!(
            cipher
                .decrypt(
                    Nonce::from_slice(&nonce),
                    Payload {
                        msg: &sealed,
                        aad: header_a.as_bytes(),
                    },
                )
                .unwrap(),
            FIXTURE_PLAINTEXT
        );
    }

    // ── Legacy fixtures (read-only compatibility) ──────────────────────────

    #[test]
    fn legacy_enc2_fixture_still_decrypts() {
        assert_eq!(
            decrypt_private_key(LEGACY_ENC2, FIXTURE_PASSPHRASE).unwrap(),
            FIXTURE_PLAINTEXT
        );
        assert_eq!(
            decrypt_private_key(LEGACY_ENC2, "wrong").unwrap_err(),
            KeyError::LegacyRejected
        );
    }

    #[test]
    fn legacy_enc3_fixture_still_decrypts() {
        assert_eq!(
            decrypt_private_key(LEGACY_ENC3, FIXTURE_PASSPHRASE).unwrap(),
            FIXTURE_PLAINTEXT
        );
        assert_eq!(
            decrypt_private_key(LEGACY_ENC3, "wrong").unwrap_err(),
            KeyError::LegacyRejected
        );
    }

    #[test]
    fn tampered_legacy_tag_is_rejected() {
        // enc3$argon2id$params$salt$tag$ciphertext
        let mut parts: Vec<String> = LEGACY_ENC3.split('$').map(str::to_string).collect();
        parts[4] = flip_bit(&parts[4], 0);
        assert_eq!(
            decrypt_private_key(&rebuild(&parts), FIXTURE_PASSPHRASE).unwrap_err(),
            KeyError::LegacyRejected
        );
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
    fn enc2_records_still_decrypt() {
        let private_key = [0x91u8; 32];
        let unlock = "test-unlock-material";
        let record = encrypt_v2(&private_key, unlock, [0x24u8; SALT_LEN]);
        assert!(record.starts_with("enc2$"));
        assert_eq!(decrypt_private_key(&record, unlock).unwrap(), private_key);
        assert!(decrypt_private_key(&record, "wrong").is_err());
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
                decrypt_private_key(&record, "pass").is_err(),
                "accepted params {params:?}"
            );
        }
        // An unknown KDF name is rejected, never treated as enc3.
        let record = format!("enc3$scrypt$m=19456,t=2,p=1${salt}${tag}${ct}");
        assert!(decrypt_private_key(&record, "pass").is_err());
    }

    // ── enc4$ (ChaCha20-Poly1305) ──────────────────────────────────────────

    #[test]
    fn enc4_roundtrip_uses_the_documented_format() {
        let private_key = [0x42u8; 32];
        let unlock = "test-unlock-material";
        let record = encrypt_private_key(&private_key, unlock).unwrap();
        assert!(
            record.starts_with("enc4$chacha20poly1305$m=19456,t=2,p=1$"),
            "{record}"
        );
        let parts = enc4_parts(&record);
        assert_eq!(parts.len(), 6, "unexpected field count: {record}");
        assert_eq!(hex_decode(&parts[3]).unwrap().len(), SALT_LEN);
        assert_eq!(hex_decode(&parts[4]).unwrap().len(), V4_NONCE_LEN);
        assert_eq!(
            hex_decode(&parts[5]).unwrap().len(),
            KEY_LEN + V4_TAG_LEN,
            "ciphertext must include the 16-byte tag"
        );
        assert_eq!(decrypt_private_key(&record, unlock).unwrap(), private_key);
    }

    #[test]
    fn encrypt_refuses_a_plaintext_that_is_not_a_32_byte_key() {
        // A record that `decrypt_private_key` would always reject must never be
        // written; the ciphertext length encodes exactly 32 bytes.
        let err = encrypt_private_key(&[0u8; KEY_LEN - 1], "pass").unwrap_err();
        assert!(err.contains("expected 32"), "{err}");
    }

    #[test]
    fn enc4_uses_a_fresh_salt_and_nonce() {
        let key = [0x11u8; 32];
        let a = encrypt_private_key(&key, "same").unwrap();
        let b = encrypt_private_key(&key, "same").unwrap();
        assert_ne!(a, b, "each encryption must use a fresh salt and nonce");
        let (pa, pb) = (enc4_parts(&a), enc4_parts(&b));
        assert_ne!(pa[3], pb[3], "salt was reused");
        assert_ne!(pa[4], pb[4], "nonce was reused");
        assert_eq!(decrypt_private_key(&a, "same").unwrap(), key);
        assert_eq!(decrypt_private_key(&b, "same").unwrap(), key);
    }

    #[test]
    fn enc4_wrong_passphrase_is_rejected() {
        let private_key = [0xABu8; 32];
        let record = encrypt_private_key(&private_key, "right").unwrap();
        assert_eq!(
            decrypt_private_key(&record, "wrong").unwrap_err(),
            KeyError::AuthenticationFailed
        );
    }

    #[test]
    fn every_enc4_field_is_authenticated() {
        let record = encrypt_private_key(&FIXTURE_PLAINTEXT, "pass").unwrap();
        let parts = enc4_parts(&record);
        assert_eq!(parts.len(), 6);

        // One bit in the ciphertext body.
        let mut p = parts.clone();
        p[5] = flip_bit(&p[5], 0);
        assert_eq!(
            decrypt_private_key(&rebuild(&p), "pass").unwrap_err(),
            KeyError::AuthenticationFailed,
            "ciphertext tamper was not caught"
        );

        // One bit in the Poly1305 tag (last 16 bytes of the ciphertext field).
        let mut p = parts.clone();
        p[5] = flip_bit(&p[5], KEY_LEN * 8);
        assert_eq!(
            decrypt_private_key(&rebuild(&p), "pass").unwrap_err(),
            KeyError::AuthenticationFailed,
            "tag tamper was not caught"
        );

        // One bit in the salt.
        let mut p = parts.clone();
        p[3] = flip_bit(&p[3], 0);
        assert_eq!(
            decrypt_private_key(&rebuild(&p), "pass").unwrap_err(),
            KeyError::AuthenticationFailed,
            "salt tamper was not caught"
        );

        // One bit in the nonce.
        let mut p = parts.clone();
        p[4] = flip_bit(&p[4], 0);
        assert_eq!(
            decrypt_private_key(&rebuild(&p), "pass").unwrap_err(),
            KeyError::AuthenticationFailed,
            "nonce tamper was not caught"
        );

        // In-range parameter replacements. These still parse and still run the
        // KDF, so the rejection must come from authentication: the parameter
        // text is part of the AAD (and the derived key differs too). A tamper
        // caught only by "refused to parse" would return a Malformed error.
        for (from, to) in [("m=19456", "m=19457"), ("t=2", "t=3"), ("p=1", "p=2")] {
            let mut p = parts.clone();
            assert!(p[2].contains(from), "{:?} does not contain {from}", p[2]);
            p[2] = p[2].replace(from, to);
            assert_eq!(
                decrypt_private_key(&rebuild(&p), "pass").unwrap_err(),
                KeyError::AuthenticationFailed,
                "parameter tamper {from} -> {to} was not caught by authentication"
            );
        }

        // The untouched record still opens.
        assert_eq!(
            decrypt_private_key(&record, "pass").unwrap(),
            FIXTURE_PLAINTEXT
        );
    }

    #[test]
    fn hostile_enc4_parameters_fail_fast() {
        let salt = "5c".repeat(SALT_LEN);
        let nonce = "ab".repeat(V4_NONCE_LEN);
        let ct = "00".repeat(KEY_LEN + V4_TAG_LEN);
        let start = std::time::Instant::now();
        for params in [
            "m=999999999,t=2,p=1",
            "m=4294967295,t=2,p=1",
            "m=19456,t=4294967295,p=1",
            "m=19456,t=2,p=4294967295",
            "m=262144,t=32,p=1", // m*t > 1_000_000
            "m=1,t=2,p=1",
            "m=19456,t=0,p=1",
            "m=19456,t=2,p=0",
            "m=19456,t=2,p=1,extra=1",
            "m=nope,t=2,p=1",
            "",
        ] {
            let record = format!("{V4_PREFIX}{params}${salt}${nonce}${ct}");
            assert!(
                matches!(
                    decrypt_private_key(&record, "pass"),
                    Err(KeyError::OutOfRangeParameters(_))
                ),
                "accepted hostile params {params:?}"
            );
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "hostile parameters must be rejected before the KDF runs (took {:?})",
            start.elapsed()
        );
    }

    #[test]
    fn enc4_rejects_unknown_algorithm_and_bad_fields() {
        let salt = "5c".repeat(SALT_LEN);
        let nonce = "ab".repeat(V4_NONCE_LEN);
        let ct = "00".repeat(KEY_LEN + V4_TAG_LEN);
        let params = "m=19456,t=2,p=1";

        // Wrong algorithm name (a different header, so a different AAD too).
        let bad = format!("enc4$chacha20${params}${salt}${nonce}${ct}");
        assert!(matches!(
            decrypt_private_key(&bad, "pass"),
            Err(KeyError::UnsupportedAlgorithm(a)) if a == "chacha20"
        ));

        // Uppercase hex is not canonical: the AAD binds the exact spelling.
        let bad = format!("{V4_PREFIX}{params}${}${nonce}${ct}", salt.to_uppercase());
        assert!(matches!(
            decrypt_private_key(&bad, "pass"),
            Err(KeyError::Malformed(_))
        ));

        // Non-hex field.
        let bad = format!("{V4_PREFIX}{params}$zz${nonce}${ct}");
        assert!(matches!(
            decrypt_private_key(&bad, "pass"),
            Err(KeyError::Malformed(_))
        ));

        // Non-canonical (leading-zero) parameters.
        let bad = format!("{V4_PREFIX}m=019456,t=2,p=1${salt}${nonce}${ct}");
        assert!(matches!(
            decrypt_private_key(&bad, "pass"),
            Err(KeyError::Malformed(_))
        ));

        // Truncated ciphertext: the tag is removed.
        let bad = format!("{V4_PREFIX}{params}${salt}${nonce}${}", &ct[..ct.len() - 2]);
        assert!(matches!(
            decrypt_private_key(&bad, "pass"),
            Err(KeyError::Malformed(_))
        ));

        // Short nonce.
        let bad = format!(
            "{V4_PREFIX}{params}${salt}${}${ct}",
            &nonce[..nonce.len() - 2]
        );
        assert!(matches!(
            decrypt_private_key(&bad, "pass"),
            Err(KeyError::Malformed(_))
        ));

        // Truncated record: the ciphertext field is missing entirely.
        let bad = format!("{V4_PREFIX}{params}${salt}${nonce}");
        assert!(matches!(
            decrypt_private_key(&bad, "pass"),
            Err(KeyError::Malformed(_))
        ));

        // Algorithm field missing entirely.
        assert!(matches!(
            decrypt_private_key("enc4", "pass"),
            Err(KeyError::Malformed(_))
        ));
    }

    #[test]
    fn the_encrypted_record_never_contains_the_plaintext() {
        let record = encrypt_private_key(&FIXTURE_PLAINTEXT, "pass").unwrap();
        let plaintext_hex = hex_encode(&FIXTURE_PLAINTEXT);
        assert!(
            !record.to_lowercase().contains(&plaintext_hex),
            "hex-encoded plaintext appears in the record"
        );
        assert!(
            !record.contains(core::str::from_utf8(&FIXTURE_PLAINTEXT).unwrap()),
            "plaintext appears verbatim in the record"
        );
        let parts = enc4_parts(&record);
        let ct = hex_decode(&parts[5]).unwrap();
        assert_eq!(ct.len(), KEY_LEN + V4_TAG_LEN);
        assert_ne!(&ct[..KEY_LEN], &FIXTURE_PLAINTEXT[..]);
        assert!(
            !ct.windows(KEY_LEN).any(|w| w == &FIXTURE_PLAINTEXT[..]),
            "the ciphertext contains the plaintext"
        );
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
            "enc4$chacha20poly1305$m=19456,t=2,p=1$a$b$c",
            "enc5$chacha20poly1305$m=19456,t=2,p=1$a$b$c",
        ] {
            assert!(
                decrypt_private_key(bad, "pass").is_err(),
                "accepted {bad:?}"
            );
        }
    }

    // ── Key rotation (enc1$/enc2$/enc3$ -> enc4$) ──────────────────────────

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
        assert_eq!(report.rotated[0].to, "enc4");
        assert!(report.skipped.is_empty());

        let rotated = fs::read_to_string(&path).unwrap();
        assert!(rotated.starts_with("enc4$chacha20poly1305$m=19456,t=2,p=1$"));
        assert_eq!(decrypt_private_key(&rotated, "pass").unwrap(), key);
        assert!(decrypt_private_key(&rotated, "wrong").is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_rewrites_the_enc3_fixture_to_enc4() {
        let dir = temp_keystore("enc3-fixture");
        let path = dir.join("legacy.sec");
        fs::write(&path, LEGACY_ENC3).unwrap();

        let report = rotate_private_keys(&dir, FIXTURE_PASSPHRASE).unwrap();
        assert_eq!(report.rotated.len(), 1);
        assert_eq!(report.rotated[0].from, "enc3");
        assert_eq!(report.rotated[0].to, "enc4");

        let rotated = fs::read_to_string(&path).unwrap();
        assert!(rotated.starts_with("enc4$chacha20poly1305$"));
        // The rotation verifies this itself, but assert it here too: the key a
        // publisher signs with must be byte-identical after the rewrite.
        assert_eq!(
            decrypt_private_key(&rotated, FIXTURE_PASSPHRASE).unwrap(),
            FIXTURE_PLAINTEXT
        );
        assert!(decrypt_private_key(&rotated, "wrong").is_err());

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
        // Neither file gained a current record or a temp file.
        for path in [&good, &corrupt] {
            let text = fs::read_to_string(path).unwrap();
            assert!(
                !text.starts_with("enc3") && !text.starts_with("enc4"),
                "{} was rotated",
                path.display()
            );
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
        assert!(String::from_utf8_lossy(&after_first).starts_with("enc4$"));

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
    fn a_malformed_enc4_record_is_an_error_not_a_silent_skip() {
        let dir = temp_keystore("malformed-enc4");
        let path = dir.join("broken.sec");
        fs::write(&path, "enc4$chacha20poly1305$m=19456,t=2,p=1$zz$zz$zz").unwrap();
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
