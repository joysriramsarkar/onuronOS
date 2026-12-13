#![no_main]

use libfuzzer_sys::fuzz_target;

/// nilkeyd's record/policy parsers must never panic on arbitrary
/// bytes, and a hostile record must fail fast: KeyRecord JSON and
/// the fscrypt policy union buffer are read from disk/the kernel
/// before any PIN check, and the Argon2id parameter bounds are the
/// only thing between a crafted file and an unbounded derivation.
/// Every surface below is derivation-free by construction
/// (`validate_record` checks shape and bounds only; the policy
/// helpers are offset reads), so the fuzzer can run hot.
fuzz_target!(|data: &[u8]| {
    if data.len() > 64 * 1024 {
        return;
    }
    if let Ok(text) = std::str::from_utf8(data) {
        // KDF parameter field on its own (bounds-checked parse).
        let _ = nilkeyd::Argon2idParams::parse(text);
        // Full record: JSON schema, then shape/bounds validation.
        if let Ok(record) = serde_json::from_str::<nilkeyd::KeyRecord>(text) {
            let _ = nilkeyd::validate_record(&record);
        }
    }
    // Raw fscrypt policy union buffer (24 bytes).
    if data.len() == 24 {
        let mut policy = [0u8; 24];
        policy.copy_from_slice(data);
        let _ = nilkeyd::fscrypt::v1_descriptor(&policy);
        let _ = nilkeyd::fscrypt::parse_policy_v2_identifier(&policy);
    }
});
