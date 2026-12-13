#![no_main]

use libfuzzer_sys::fuzz_target;
use std::path::PathBuf;
use std::sync::OnceLock;

/// The signed multi-file update manifest must never panic the
/// updater on arbitrary bytes: `verify_payload_manifest_bytes`
/// is the remote-fetch entry point — size cap, JSON schema,
/// path/mode/xattr validation, canonical re-serialization, then
/// the signature/trust check — and it all runs before any file is
/// downloaded or staged. Fuzzed against an empty key directory
/// (no trust store), so schema-valid mutants proceed through
/// canonicalization and are rejected at the trust check; the
/// parse/validate/canonicalize surface is what gets covered.
fuzz_target!(|data: &[u8]| {
    // MAX_PAYLOAD_MANIFEST_BYTES (4 MiB) is enforced inside the
    // entry point; cap here so libFuzzer does not burn runs
    // generating oversized blobs just to hit it.
    if data.len() > 4 * 1024 * 1024 {
        return;
    }
    static KEY_DIR: OnceLock<PathBuf> = OnceLock::new();
    let key_dir = KEY_DIR.get_or_init(|| {
        let dir = std::env::temp_dir().join("onuron-fuzz-nilupd-keys");
        let _ = std::fs::create_dir_all(&dir);
        dir
    });
    let _ = nilupd::payload::verify_payload_manifest_bytes(data, key_dir);
});
