// shell/src/pin.rs — Device PIN storage and verification.
//
// The lockscreen PIN was previously written to disk in plaintext and compared
// with `==`. It then moved to a salted, iterated SHA-256 record. That scheme is
// not memory-hard, so it is cheap to attack on GPUs; new records use Argon2id
// with explicit, record-encoded parameters.
//
// Record formats:
//   v2$argon2id$m=19456,t=2,p=1$<salt_hex>$<hash_hex>   (current)
//   v1$<iterations>$<salt_hex>$<hash_hex>               (legacy, verify only)
//   <4-8 digit PIN>                                     (pre-hash plaintext)
//
// `check_pin` reports `VerifiedNeedsMigration` for both legacy formats so the
// caller rewrites the record. `needs_rehash` is the same decision without a
// PIN, for callers that already hold an unlocked session.
//
// Writes are atomic and durable (temp file + fsync + rename + directory
// fsync), and the failed-attempt count is persisted next to the record so a
// process restart does not clear the lock-out. See [`BackoffState`].
//
// There is no TEE and no hardware-backed secret here: the PIN record sits on
// the same disk an attacker can read. Argon2id raises the per-guess cost; it
// does not make an offline attack impossible.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use argon2::{Algorithm, Argon2, Params, Version};
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const PIN_MIN_LEN: usize = 4;
pub const PIN_MAX_LEN: usize = 8;
pub const PIN_SALT_LEN: usize = 16;
/// Legacy `v1` records are accepted up to this iteration count and no more.
const V1_MAX_ITERATIONS: u32 = 10_000_000;

/// Argon2id parameters encoded into every `v2` PIN record.
///
/// The defaults are the OWASP "memory-constrained device" profile. They live
/// in this one type and `create_record` always uses [`Argon2idParams::DEFAULT`];
/// there is no API that lets a caller pass weaker parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Argon2idParams {
    m_kib: u32,
    t_cost: u32,
    p_cost: u32,
}

impl Argon2idParams {
    /// m = 19456 KiB (19 MiB), t = 2, p = 1 — OWASP Argon2id minimum profile.
    pub const DEFAULT: Self = Self {
        m_kib: 19_456,
        t_cost: 2,
        p_cost: 1,
    };

    // Verification bounds. A hostile record must not be able to make the
    // device allocate gigabytes or spin for minutes, so anything outside
    // these bounds is rejected before a single block is derived.
    const M_MIN_KIB: u32 = 8 * 1024;
    const M_MAX_KIB: u32 = 256 * 1024;
    const T_MIN: u32 = 1;
    const T_MAX: u32 = 32;
    const P_MIN: u32 = 1;
    const P_MAX: u32 = 8;
    /// `m_kib * t_cost` ceiling, derived work per PIN attempt.
    const MAX_WORK: u64 = 1_000_000;

    /// Build a parameter set from a record, rejecting out-of-range values.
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

    fn context(self) -> Option<Argon2<'static>> {
        let params = Params::new(self.m_kib, self.t_cost, self.p_cost, Some(32)).ok()?;
        Some(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
    }

    /// Derive a 32-byte PIN hash. Returns `None` only if the crate rejects the
    /// parameters, which the bounds check above already rules out.
    fn hash(self, pin: &str, salt: &[u8]) -> Option<[u8; 32]> {
        let mut out = [0u8; 32];
        self.context()?
            .hash_password_into(pin.as_bytes(), salt, &mut out)
            .ok()?;
        Some(out)
    }
}

#[derive(Debug, PartialEq)]
pub enum CheckResult {
    /// The candidate matched the current (v2/Argon2id, default-parameter)
    /// record.
    Verified,
    /// The candidate matched, but the stored record is legacy plaintext, a v1
    /// SHA-256 record, or a v2 record with non-default parameters. The caller
    /// must rewrite the file with `create_record(candidate)`.
    VerifiedNeedsMigration,
    Rejected,
}

/// A PIN is 4–8 ASCII digits. Length alone is not security, but it is the
/// device's documented policy and is enforced here as well as in the UI.
pub fn valid_pin(pin: &str) -> bool {
    (PIN_MIN_LEN..=PIN_MAX_LEN).contains(&pin.len())
        && !pin.is_empty()
        && pin.bytes().all(|b| b.is_ascii_digit())
}

/// Legacy v1 derivation: SHA-256(salt || pin), then N-1 SHA-256 rounds.
fn hash_pin_v1(pin: &str, salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(salt);
    digest.update(pin.as_bytes());
    let mut out: [u8; 32] = digest.finalize().into();
    for _ in 1..iterations.max(1) {
        out = Sha256::digest(out).into();
    }
    out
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

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Create a new `v2$argon2id$…` record with a fresh 16-byte salt. The plaintext
/// PIN never appears in the output.
pub fn create_record(pin: &str) -> Result<String, String> {
    if !valid_pin(pin) {
        return Err("PIN must be 4–8 ASCII digits".into());
    }
    let params = Argon2idParams::DEFAULT;
    let mut salt = [0u8; PIN_SALT_LEN];
    OsRng.fill_bytes(&mut salt);
    let hash = params
        .hash(pin, &salt)
        .ok_or_else(|| "Argon2id parameter error".to_string())?;
    Ok(format!(
        "v2$argon2id${}${}${}",
        params.encode(),
        hex_encode(&salt),
        hex_encode(&hash)
    ))
}

/// Check a candidate PIN against the stored file content.
pub fn check_pin(stored: &str, candidate: &str) -> CheckResult {
    let stored = stored.trim();
    let candidate = candidate.trim();
    if stored.is_empty() || candidate.is_empty() {
        return CheckResult::Rejected;
    }
    let parts: Vec<&str> = stored.split('$').collect();
    match parts.as_slice() {
        ["v1", iter, salt_hex, hash_hex] => {
            let iterations: u32 = match iter.parse() {
                Ok(n) if (1..=V1_MAX_ITERATIONS).contains(&n) => n,
                _ => return CheckResult::Rejected,
            };
            let (Some(salt), Some(expected)) = (hex_decode(salt_hex), hex_decode(hash_hex)) else {
                return CheckResult::Rejected;
            };
            if salt.len() != PIN_SALT_LEN || expected.len() != 32 {
                return CheckResult::Rejected;
            }
            let actual = hash_pin_v1(candidate, &salt, iterations);
            if constant_time_eq(&actual, &expected) {
                // v1 is not memory-hard; never leave it in place silently.
                CheckResult::VerifiedNeedsMigration
            } else {
                CheckResult::Rejected
            }
        }
        ["v2", "argon2id", param_field, salt_hex, hash_hex] => {
            let Some(params) = Argon2idParams::parse(param_field) else {
                return CheckResult::Rejected;
            };
            let (Some(salt), Some(expected)) = (hex_decode(salt_hex), hex_decode(hash_hex)) else {
                return CheckResult::Rejected;
            };
            if salt.len() != PIN_SALT_LEN || expected.len() != 32 {
                return CheckResult::Rejected;
            }
            let Some(actual) = params.hash(candidate, &salt) else {
                return CheckResult::Rejected;
            };
            if !constant_time_eq(&actual, &expected) {
                return CheckResult::Rejected;
            }
            if params == Argon2idParams::DEFAULT {
                CheckResult::Verified
            } else {
                // Valid but not the current policy: rewrite on next success.
                CheckResult::VerifiedNeedsMigration
            }
        }
        // Legacy plaintext file: accept once so the device is not bricked,
        // but force the caller to re-hash immediately.
        _ if valid_pin(stored) && constant_time_eq(stored.as_bytes(), candidate.as_bytes()) => {
            CheckResult::VerifiedNeedsMigration
        }
        _ => CheckResult::Rejected,
    }
}

/// True when a stored record is not the current v2/Argon2id/default-parameter
/// format. Callers that already verified a PIN should rewrite the file.
///
/// Malformed content returns `true`: it cannot have verified, and a caller
/// must never treat an unparsable record as current.
pub fn needs_rehash(stored: &str) -> bool {
    let parts: Vec<&str> = stored.trim().split('$').collect();
    match parts.as_slice() {
        ["v2", "argon2id", param_field, salt_hex, hash_hex] => {
            let (Some(salt), Some(expected)) = (hex_decode(salt_hex), hex_decode(hash_hex)) else {
                return true;
            };
            Argon2idParams::parse(param_field) != Some(Argon2idParams::DEFAULT)
                || salt.len() != PIN_SALT_LEN
                || expected.len() != 32
        }
        _ => true,
    }
}

/// Delay before the next PIN attempt after `failed_attempts` consecutive
/// failures: none for the first two, then 30 s, 5 min, and a 30 min cap.
///
/// This is a pure policy value. It bounds online guessing against the lock
/// screen only; it does not change the offline cost of the stored record.
pub const RETRY_DELAYS_SECS: [u64; 5] = [0, 0, 30, 5 * 60, 30 * 60];

/// Consecutive failures -> wait duration (see [`RETRY_DELAYS_SECS`]).
pub fn retry_delay(failed_attempts: u32) -> Duration {
    let index = failed_attempts.saturating_sub(1) as usize;
    Duration::from_secs(RETRY_DELAYS_SECS[index.min(RETRY_DELAYS_SECS.len() - 1)])
}

/// Where the lock-screen backoff state lives. Same directory as the PIN record
/// and the key record: readable before unlock, never a fscrypt target.
pub const BACKOFF_FILE: &str = "/data/nilos/pin_backoff.json";
/// Version of the on-disk backoff record.
pub const BACKOFF_VERSION: u32 = 1;
/// Attempts assumed when the state file is missing or unparsable.
///
/// Fail-safe, never zero: deleting or truncating the file must not clear the
/// brake. Three attempts is the first level with a non-zero delay (30 s), so
/// the state is not the cap (a corrupt file cannot brick the device) but the
/// next recorded failure costs 5 minutes and the one after that 30 minutes.
pub const FAIL_SAFE_ATTEMPTS: u32 = 3;

/// Persistent failed-attempt state for the lock screen.
///
/// `last_failure_unix` is wall-clock seconds: it must survive a reboot, which a
/// monotonic clock cannot. A clock that moved backwards is clamped by
/// [`backoff_remaining`] instead of unlocking early.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackoffState {
    pub version: u32,
    pub failed_attempts: u32,
    pub last_failure_unix: i64,
}

impl Default for BackoffState {
    fn default() -> Self {
        Self::cleared()
    }
}

impl BackoffState {
    /// No failures: the state written after a successful unlock.
    pub fn cleared() -> Self {
        Self {
            version: BACKOFF_VERSION,
            failed_attempts: 0,
            last_failure_unix: 0,
        }
    }

    /// The state used when the file is missing, unreadable or corrupt.
    pub fn fail_safe() -> Self {
        Self {
            version: BACKOFF_VERSION,
            failed_attempts: FAIL_SAFE_ATTEMPTS,
            // No timestamp: the fail-safe counter must not block the very next
            // attempt (that would misreport a fresh device as locked out), it
            // only makes the *next* failure expensive.
            last_failure_unix: 0,
        }
    }

    /// Record one more failure at `now_unix`, ratcheting a fail-safe state up.
    pub fn record_failure(&mut self, now_unix: i64) {
        self.version = BACKOFF_VERSION;
        self.failed_attempts = self.failed_attempts.saturating_add(1);
        self.last_failure_unix = now_unix;
    }
}

/// Wall-clock seconds since the Unix epoch (0 if the clock is before it).
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Read the backoff state. Missing, unreadable, wrong-version or unparsable
/// files return [`BackoffState::fail_safe`] — never a zero counter.
pub fn load_backoff(path: &str) -> BackoffState {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => return BackoffState::fail_safe(),
    };
    let state: BackoffState = match serde_json::from_str(&text) {
        Ok(state) => state,
        Err(_) => return BackoffState::fail_safe(),
    };
    // A future version may mean something else; a negative timestamp means the
    // file was tampered with. Both fail safe rather than being reinterpreted.
    if state.version != BACKOFF_VERSION || state.last_failure_unix < 0 {
        return BackoffState::fail_safe();
    }
    // An absurd counter is kept (it only means "the cap"), never normalised
    // back to a small number.
    state
}

/// Persist the backoff state, owner-only (`0600`), atomically and durably.
pub fn save_backoff(path: &str, state: &BackoffState) -> Result<(), String> {
    let json =
        serde_json::to_string(state).map_err(|e| format!("Could not encode backoff state: {e}"))?;
    nilpkg::durable::write_file_atomic_mode(Path::new(path), json.as_bytes(), 0o600)
}

/// Remaining wait before the next attempt is accepted.
///
/// A successful unlock writes [`BackoffState::cleared`], so a legitimately
/// cleared state never waits. `now_unix` earlier than the recorded failure (a
/// clock set back, a timezone-less RTC) yields the full delay for the recorded
/// count: moving the clock backwards must not shorten the wait.
pub fn backoff_remaining(state: &BackoffState, now_unix: i64) -> Duration {
    if state.failed_attempts == 0 {
        return Duration::ZERO;
    }
    let delay = retry_delay(state.failed_attempts).as_secs();
    if delay == 0 || state.last_failure_unix <= 0 {
        return Duration::ZERO;
    }
    let elapsed = now_unix.saturating_sub(state.last_failure_unix);
    if elapsed < 0 {
        return Duration::from_secs(delay);
    }
    let elapsed = elapsed as u64;
    if elapsed >= delay {
        Duration::ZERO
    } else {
        Duration::from_secs(delay - elapsed)
    }
}

/// Write the PIN record atomically, durably and owner-only.
///
/// A plain truncating write leaves a window in which a power cut destroys the
/// only PIN record. The temp file is created `0600` in the same directory,
/// fsynced, renamed over the destination and the directory is fsynced; a
/// failure leaves the previous record untouched and no temp file behind.
pub fn write_pin_file(path: &str, record: &str) -> Result<(), String> {
    nilpkg::durable::write_file_atomic_mode(Path::new(path), record.as_bytes(), 0o600)
        .map_err(|e| format!("Could not write PIN file: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_v1_record(pin: &str, iterations: u32, salt: [u8; PIN_SALT_LEN]) -> String {
        let hash = hash_pin_v1(pin, &salt, iterations);
        format!(
            "v1${}${}${}",
            iterations,
            hex_encode(&salt),
            hex_encode(&hash)
        )
    }

    #[test]
    fn valid_pin_enforces_digit_policy() {
        assert!(valid_pin("1234"));
        assert!(valid_pin("12345678"));
        assert!(!valid_pin("123"));
        assert!(!valid_pin("123456789"));
        assert!(!valid_pin("12a4"));
        assert!(!valid_pin(""));
        assert!(!valid_pin(" 1234"));
    }

    #[test]
    fn create_and_verify_roundtrip() {
        let record = create_record("4826").unwrap();
        assert!(
            !record.split('$').any(|part| part == "4826"),
            "plaintext PIN must not appear as a field in the record"
        );
        assert!(record.starts_with("v2$argon2id$m=19456,t=2,p=1$"));
        assert!(!needs_rehash(&record));
        assert_eq!(check_pin(&record, "4826"), CheckResult::Verified);
        assert_eq!(check_pin(&record, "4827"), CheckResult::Rejected);
        assert_eq!(check_pin(&record, ""), CheckResult::Rejected);
    }

    #[test]
    fn salts_are_unique_so_records_differ() {
        let a = create_record("1111").unwrap();
        let b = create_record("1111").unwrap();
        assert_ne!(a, b);
        assert_eq!(check_pin(&a, "1111"), CheckResult::Verified);
        assert_eq!(check_pin(&b, "1111"), CheckResult::Verified);
    }

    #[test]
    fn v1_record_verifies_and_reports_migration_then_rewrite_is_v2() {
        let record = legacy_v1_record("2468", 1_000, [0x5au8; PIN_SALT_LEN]);
        assert!(needs_rehash(&record));
        assert_eq!(
            check_pin(&record, "2468"),
            CheckResult::VerifiedNeedsMigration
        );
        assert_eq!(check_pin(&record, "1357"), CheckResult::Rejected);

        let migrated = create_record("2468").unwrap();
        assert!(migrated.starts_with("v2$argon2id$"));
        assert_eq!(check_pin(&migrated, "2468"), CheckResult::Verified);
        assert!(!needs_rehash(&migrated));
    }

    #[test]
    fn tampered_records_are_rejected() {
        let record = create_record("9999").unwrap();
        let mut parts: Vec<String> = record.split('$').map(|s| s.to_string()).collect();
        // Flip a salt character (index 3 is the salt for the v2 layout).
        let salt_index = 3;
        let mut salt: Vec<char> = parts[salt_index].chars().collect();
        salt[0] = if salt[0] == 'a' { 'b' } else { 'a' };
        parts[salt_index] = String::from_iter(salt);
        let tampered = parts.join("$");
        assert_eq!(check_pin(&tampered, "9999"), CheckResult::Rejected);
        // Garbage is rejected, never panics.
        for bad in [
            "",
            "v1",
            "v1$x$y$z$extra",
            "v1$abc$00$00",
            "v1$0$00$00",
            "v2$argon2id$m=19456,t=2,p=1$00$00",
            "v2$argon2i$m=19456,t=2,p=1$00112233445566778899aabbccddeeff$00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
            "v2$argon2id$m=x,t=2,p=1$00$00",
        ] {
            assert_eq!(
                check_pin(bad, "9999"),
                CheckResult::Rejected,
                "accepted {bad:?}"
            );
        }
    }

    #[test]
    fn absurd_argon2_parameters_are_rejected_fast() {
        let salt = "00112233445566778899aabbccddeeff";
        let hash = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
        for params in [
            "m=4294967295,t=2,p=1",
            "m=19456,t=4294967295,p=1",
            "m=19456,t=2,p=4294967295",
            "m=1,t=2,p=1",
            "m=262145,t=2,p=1",
            "m=262144,t=32,p=1",
            "m=19456,t=2,p=0",
            "m=19456,t=0,p=1",
            "m=19456,t=2,p=1,m=19456",
            "m=19456,t=2",
        ] {
            let record = format!("v2$argon2id${params}${salt}${hash}");
            assert_eq!(
                check_pin(&record, "1234"),
                CheckResult::Rejected,
                "accepted params {params:?}"
            );
        }
    }

    #[test]
    fn non_default_but_valid_params_verify_and_request_rehash() {
        let params = "m=8192,t=1,p=1";
        let salt = [0x11u8; PIN_SALT_LEN];
        let parsed = Argon2idParams::parse(params).unwrap();
        let hash = parsed.hash("1234", &salt).unwrap();
        let record = format!(
            "v2$argon2id${params}${}${}",
            hex_encode(&salt),
            hex_encode(&hash)
        );
        assert!(needs_rehash(&record));
        assert_eq!(
            check_pin(&record, "1234"),
            CheckResult::VerifiedNeedsMigration
        );
    }

    #[test]
    fn rfc9106_argon2id_test_vector() {
        // RFC 9106 §5.3, Argon2id v19: m=32 KiB, t=3, p=4, 32-byte tag,
        // password = 32 x 0x01, salt = 16 x 0x02, secret = 8 x 0x03,
        // associated data = 12 x 0x04.
        let params = argon2::ParamsBuilder::new()
            .m_cost(32)
            .t_cost(3)
            .p_cost(4)
            .output_len(32)
            .data(argon2::AssociatedData::new(&[0x04u8; 12]).unwrap())
            .build()
            .unwrap();
        // The RFC's "Secret" is Argon2's K input; RustCrypto takes it through
        // `new_with_secret`, not through the PHC `keyid` serialization field.
        let ctx =
            Argon2::new_with_secret(&[0x03u8; 8], Algorithm::Argon2id, Version::V0x13, params)
                .unwrap();
        let mut tag = [0u8; 32];
        ctx.hash_password_into(&[0x01u8; 32], &[0x02u8; 16], &mut tag)
            .unwrap();
        assert_eq!(
            hex_encode(&tag),
            "0d640df58d78766c08c037a34a8b53c9d01ef0452d75b65eb52520e96b01e659"
        );
    }

    #[test]
    fn needs_rehash_flags_every_legacy_shape() {
        let v2 = create_record("1234").unwrap();
        assert!(!needs_rehash(&v2));
        assert!(needs_rehash("1234"));
        assert!(needs_rehash(&legacy_v1_record(
            "1234",
            10,
            [0u8; PIN_SALT_LEN]
        )));
        assert!(needs_rehash(""));
        assert!(needs_rehash("v2$argon2id$m=nope$00$00"));
    }

    #[test]
    fn retry_delay_is_small_early_and_capped() {
        assert_eq!(retry_delay(0), Duration::ZERO);
        assert_eq!(retry_delay(1), Duration::ZERO);
        assert_eq!(retry_delay(2), Duration::ZERO);
        assert_eq!(retry_delay(3), Duration::from_secs(30));
        assert_eq!(retry_delay(4), Duration::from_secs(5 * 60));
        assert_eq!(retry_delay(5), Duration::from_secs(30 * 60));
        assert_eq!(retry_delay(u32::MAX), Duration::from_secs(30 * 60));
    }

    #[test]
    fn legacy_plaintext_file_migrates_on_next_unlock() {
        assert!(needs_rehash("1234"));
        assert_eq!(
            check_pin("1234", "1234"),
            CheckResult::VerifiedNeedsMigration
        );
        assert_eq!(check_pin("1234", "0000"), CheckResult::Rejected);
        // The migrated record verifies normally.
        let migrated = create_record("1234").unwrap();
        assert_eq!(check_pin(&migrated, "1234"), CheckResult::Verified);
    }

    #[test]
    fn invalid_pins_cannot_create_records() {
        for bad in ["", "123", "123456789", "abcd", "12 4"] {
            assert!(create_record(bad).is_err(), "created record for {bad:?}");
        }
    }

    // ── Durable PIN record writes ──────────────────────────────────────────

    fn temp_path(name: &str) -> String {
        let dir =
            std::env::temp_dir().join(format!("nilshell-pin-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("pin_hash").to_string_lossy().into_owned()
    }

    fn cleanup(path: &str) {
        if let Some(parent) = std::path::Path::new(path).parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }

    fn temp_leftovers(path: &str) -> Vec<String> {
        let parent = std::path::Path::new(path).parent().unwrap();
        std::fs::read_dir(parent)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp."))
            .collect()
    }

    /// Permission-based negative tests are meaningless as root. `nilshell`
    /// does not depend on libc, so read the uid from procfs instead of pulling
    /// in a dependency for one assertion.
    fn running_as_root() -> bool {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find_map(|line| line.strip_prefix("Uid:"))
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|uid| uid.parse::<u32>().ok())
            })
            .map(|uid| uid == 0)
            .unwrap_or(false)
    }

    #[test]
    fn repeated_pin_writes_always_leave_a_verifiable_record() {
        let path = temp_path("rewrite");
        let a = create_record("1111").unwrap();
        let b = create_record("2222").unwrap();
        for i in 0..40 {
            let record = if i % 2 == 0 { &a } else { &b };
            write_pin_file(&path, record).unwrap();
            let stored = std::fs::read_to_string(&path).unwrap();
            assert!(
                stored == a || stored == b,
                "iteration {i} read a partial record"
            );
            // The stored record verifies and never needs a rehash.
            let pin = if stored == a { "1111" } else { "2222" };
            assert_eq!(check_pin(&stored, pin), CheckResult::Verified);
        }
        assert!(
            temp_leftovers(&path).is_empty(),
            "{:?}",
            temp_leftovers(&path)
        );
        cleanup(&path);
    }

    #[cfg(unix)]
    #[test]
    fn pin_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_path("mode");
        write_pin_file(&path, &create_record("1234").unwrap()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        cleanup(&path);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_pin_write_keeps_the_previous_record_and_no_temp_file() {
        use std::os::unix::fs::PermissionsExt;
        if running_as_root() {
            return;
        }
        let path = temp_path("failed");
        let original = create_record("1234").unwrap();
        write_pin_file(&path, &original).unwrap();

        let dir = std::path::Path::new(&path).parent().unwrap().to_path_buf();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let result = write_pin_file(&path, &create_record("9999").unwrap());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

        assert!(result.is_err(), "a read-only directory must fail");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(
            temp_leftovers(&path).is_empty(),
            "{:?}",
            temp_leftovers(&path)
        );
        cleanup(&path);
    }

    // ── Persistent backoff ─────────────────────────────────────────────────

    #[test]
    fn backoff_survives_a_simulated_restart() {
        let path = temp_path("restart");
        let now = 1_700_000_000i64;
        let mut state = load_backoff(&path);
        // A fresh (missing) file is fail-safe, not zero, and does not block.
        assert_eq!(state.failed_attempts, FAIL_SAFE_ATTEMPTS);
        assert_eq!(backoff_remaining(&state, now), Duration::ZERO);

        state.record_failure(now);
        state.record_failure(now);
        save_backoff(&path, &state).unwrap();

        // A new process reads the same counters back.
        let reloaded = load_backoff(&path);
        assert_eq!(reloaded, state);
        assert_eq!(reloaded.failed_attempts, FAIL_SAFE_ATTEMPTS + 2);
        let delay = retry_delay(reloaded.failed_attempts);
        assert_eq!(delay, Duration::from_secs(30 * 60), "capped delay");
        assert_eq!(backoff_remaining(&reloaded, now), delay);
        assert_eq!(
            backoff_remaining(&reloaded, now + 60),
            delay - Duration::from_secs(60)
        );
        assert_eq!(backoff_remaining(&reloaded, now + 3600), Duration::ZERO);
        cleanup(&path);
    }

    #[test]
    fn a_successful_unlock_resets_the_persisted_counter() {
        let path = temp_path("reset");
        let now = 1_700_000_100i64;
        let mut state = BackoffState::cleared();
        for _ in 0..4 {
            state.record_failure(now);
        }
        save_backoff(&path, &state).unwrap();
        assert!(backoff_remaining(&load_backoff(&path), now) > Duration::ZERO);

        // What the lock screen does after a correct PIN.
        state = BackoffState::cleared();
        save_backoff(&path, &state).unwrap();
        let reloaded = load_backoff(&path);
        assert_eq!(reloaded.failed_attempts, 0);
        assert_eq!(backoff_remaining(&reloaded, now), Duration::ZERO);
        cleanup(&path);
    }

    #[test]
    fn a_corrupt_or_missing_backoff_file_fails_safe_but_does_not_brick() {
        let path = temp_path("corrupt");
        for content in [
            "",
            "not json",
            "{\"version\":1,\"failed_attempts\":",
            "null",
        ] {
            std::fs::write(&path, content).unwrap();
            let state = load_backoff(&path);
            assert!(
                state.failed_attempts >= FAIL_SAFE_ATTEMPTS,
                "corrupt state {content:?} read as {} attempts",
                state.failed_attempts
            );
            // Not bricked: no timestamp means the next attempt is accepted.
            assert_eq!(backoff_remaining(&state, 1_700_000_000), Duration::ZERO);
            // ...and the next failure is expensive, not free.
            let mut next = state;
            next.record_failure(1_700_000_000);
            assert!(backoff_remaining(&next, 1_700_000_000) >= Duration::from_secs(5 * 60));
        }

        // A future version is not silently reinterpreted as the current one.
        std::fs::write(
            &path,
            "{\"version\":99,\"failed_attempts\":0,\"last_failure_unix\":0}",
        )
        .unwrap();
        assert_eq!(load_backoff(&path).failed_attempts, FAIL_SAFE_ATTEMPTS);

        // A negative timestamp is tampering, not "a very old failure".
        std::fs::write(
            &path,
            "{\"version\":1,\"failed_attempts\":1,\"last_failure_unix\":-5}",
        )
        .unwrap();
        assert_eq!(load_backoff(&path).failed_attempts, FAIL_SAFE_ATTEMPTS);

        // A missing file is the same fail-safe state.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(load_backoff(&path).failed_attempts, FAIL_SAFE_ATTEMPTS);
        cleanup(&path);
    }

    #[test]
    fn a_clock_moved_backwards_does_not_unlock_early() {
        let mut state = BackoffState::cleared();
        let failed_at = 1_700_000_000i64;
        state.record_failure(failed_at);
        state.record_failure(failed_at);
        state.record_failure(failed_at);
        let delay = retry_delay(state.failed_attempts);
        assert_eq!(delay, Duration::from_secs(30));

        // Clock set back an hour: the full delay remains, not "already waited".
        assert_eq!(backoff_remaining(&state, failed_at - 3600), delay);
        assert_eq!(backoff_remaining(&state, failed_at - 1), delay);
        // Exactly at the failure, then partway, then after the delay.
        assert_eq!(backoff_remaining(&state, failed_at), delay);
        assert_eq!(
            backoff_remaining(&state, failed_at + 10),
            delay - Duration::from_secs(10)
        );
        assert_eq!(backoff_remaining(&state, failed_at + 30), Duration::ZERO);
        assert_eq!(
            backoff_remaining(&state, failed_at + 10_000),
            Duration::ZERO
        );
    }

    #[test]
    fn backoff_delay_is_capped_even_after_thousands_of_failures() {
        let mut state = BackoffState::cleared();
        for _ in 0..5_000 {
            state.record_failure(1_000);
        }
        assert_eq!(
            backoff_remaining(&state, 1_000),
            Duration::from_secs(30 * 60)
        );
        // The cap also holds for a tampered, absurd counter.
        let hostile = BackoffState {
            version: BACKOFF_VERSION,
            failed_attempts: u32::MAX,
            last_failure_unix: 1_000,
        };
        assert_eq!(
            backoff_remaining(&hostile, 1_000),
            Duration::from_secs(30 * 60)
        );
    }

    #[cfg(unix)]
    #[test]
    fn backoff_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let path = temp_path("backoff-mode");
        save_backoff(&path, &BackoffState::cleared()).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        cleanup(&path);
    }
}
