#![no_main]

use libfuzzer_sys::fuzz_target;

/// The shell PIN-record parser must never panic on arbitrary bytes,
/// and a hostile record must fail the parameter bounds fast: the
/// stored record is read from disk at unlock, and `check_pin` runs
/// its KDF only after shape, salt/hash length and Argon2id/PBKDF2
/// parameter bounds all pass. `needs_rehash`/`valid_pin` are pure
/// parses. Note valid-shape mutants do reach a real derivation
/// (bounded by those same checks), so exec counts run lower than
/// the pure-parse targets — that is the surface working as intended.
fuzz_target!(|data: &[u8]| {
    if data.len() > 4096 {
        return;
    }
    let Ok(stored) = std::str::from_utf8(data) else {
        return;
    };
    let _ = nilshell::pin::needs_rehash(stored);
    let _ = nilshell::pin::valid_pin(stored);
    let _ = nilshell::pin::check_pin(stored, "1234");
});
