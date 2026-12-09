# ADR-0027: Argon2id for the PIN, Wrapped Key and Private-Key KDFs

## Status

Accepted (security fix from external review; revisitable — see "Revisit triggers")

## Context

Three password-derived paths used fast, non-memory-hard KDFs:

- `shell/src/pin.rs` stored the lock-screen PIN as
  `v1$<iterations>$<salt_hex>$<hash_hex>`, where the hash was
  `SHA-256(salt || pin)` and then `iterations - 1` more SHA-256 rounds
  (100,000). That is cheap on GPUs and does not raise the memory cost of an
  offline guess.
- `services/nilkeyd` derived the key-encryption key (KEK) with
  PBKDF2-HMAC-SHA256 (100,000 iterations) before mixing it with the device
  secret.
- `pkg/nilpkg/src/keymgmt.rs` wrapped the Ed25519 private key with
  PBKDF2-HMAC-SHA256 (100,000 iterations) in `enc2$` records.

A 4–8 digit device PIN has few possible values. Raising the per-guess cost is
the only lever available without a secure element.

## Decision

### 1. Argon2id with explicit, record-encoded parameters

All three paths use Argon2id (RFC 9106, version 0x13) from the RustCrypto
`argon2 = "0.5"` crate. The device profile is the OWASP "memory-constrained"
setting:

- `m = 19456 KiB` (19 MiB), `t = 2`, `p = 1`
- 16-byte random salt
- 32-byte tag for the PIN record; 64 bytes for `nilpkg`, split into a 32-byte
  encryption key and a 32-byte MAC key

The parameters are a single `Argon2idParams` type per crate, with the default
as a `const`. New records are always written with that default; there is no API
that lets a caller pass weaker parameters. Records carry the parameters so a
future change does not strand old data.

Verification bounds (checked **before** deriving, so a hostile record cannot
cause an unbounded allocation or runtime): `m` 8192–262144 KiB, `t` 1–32,
`p` 1–8, `m * t <= 1_000_000`, and `m >= 8 * p` (an Argon2 requirement).
Malformed or out-of-range parameter strings are rejected as invalid records.

### 2. PIN records: v2, with an explicit migration signal

Current record:

```
v2$argon2id$m=19456,t=2,p=1$<salt_hex>$<hash_hex>
```

`check_pin` still verifies:

- `v1$<iterations>$<salt_hex>$<hash_hex>` (iterated SHA-256),
- legacy plaintext digit files.

Both return `CheckResult::VerifiedNeedsMigration`, never a silent `Verified`.
`needs_rehash(stored)` exposes the same decision without a PIN. The shell and
the lockscreen rewrite the file with `create_record` (owner-only `0600`) after
a successful legacy unlock. A v2 record with valid but non-default parameters
is accepted and also asks for a rehash. A wrong, empty, malformed or
out-of-range record is `Rejected`.

### 3. `nilkeyd`: KDF version in the wrapped-key record

`KeyRecord` gains two optional fields (`format_version` stays 1; the JSON shape
is backward compatible):

```json
{
  "format_version": 1,
  "kdf": "argon2id",
  "kdf_params": "m=19456,t=2,p=1",
  "kdf_iterations": 0,
  "kdf_salt": "...",
  "nonce": "...",
  "ciphertext": "...",
  "device_secret_fingerprint": "..."
}
```

- A missing `kdf` deserializes to `pbkdf2-sha256`; such records use
  `kdf_iterations` exactly as before and still unwrap.
- New records use Argon2id with `kdf_iterations = 0`. A reader from before this
  change refuses a 0-iteration record with `InvalidFormat` instead of deriving
  a PBKDF2 key it cannot open.
- `unwrap_master_key` is pure (`&KeyRecord` in, key out) and never writes. The
  migration lives in the callers that own the path:
  `unwrap_to_file` and the CLI's in-memory unlock both call
  `migrate_record_if_needed` after a successful unwrap. The master key is
  re-wrapped, not replaced; a failed rewrite is reported on stderr and does not
  revoke a valid unlock.
- `rewrap_record` always writes a fresh salt and the current KDF.
- The KEK mix keeps the frozen `nilkeyd/kek/v1` label for PBKDF2 records and
  uses `nilkeyd/kek/argon2id/v1` for Argon2id, so existing records remain
  decryptable and the two KDFs are domain-separated.

### 4. `nilpkg`: `enc3$` (superseded by `enc4$`)

```
enc3$argon2id$m=19456,t=2,p=1$<salt_hex>$<tag_hex>$<ciphertext_hex>
```

The MAC covers the parameter string, salt and ciphertext. `enc2$` and `enc1$`
still decrypt; unknown versions, malformed fields and out-of-range parameters
are rejected. `nilpkg build --key` now recognises `enc1$`, `enc2$` and `enc3$`
(previously only `enc1$`, so an `enc2$` key produced by `keygen` was treated as
hex and failed).

`enc3$` is now **read-only**. `nilpkg keygen` and `nilpkg keys rotate` write
`enc4$` (a ChaCha20-Poly1305 AEAD with the record header bound as associated
data); `enc3$`, `enc2$` and `enc1$` still decrypt but are only rewritten by an
explicit `nilpkg keys rotate`. ADR-0036 owns that decision.

### 5. Failed-attempt backoff

`shell::pin::retry_delay(failed_attempts)` is a pure policy: 0 s and 0 s for
the first two failures, then 30 s, 5 min, and a 30 min cap. The lockscreen
refuses attempts before the delay has elapsed. The state is persisted (see
"Rotation and durability" below); the schedule bounds online guessing only and
does not change the offline cost.

## Consequences

- The PIN, wrapped master key and private key are no longer protected by a
  GPU-friendly KDF. Argon2id makes each guess cost ~19 MiB of memory work.
- There is **no TEE and no hardware-backed secret**. The PIN record, key record
  and device secret are ordinary files on `/data`; anyone who copies them can
  attack them offline. A 4–8 digit PIN still has at most 10^8 candidate values,
  so this is a cost increase, not a guarantee.
- No real-device timing has been measured. The tests run in a debug build; the
  production cost on the reference hardware is unverified.
- The first unlock after an upgrade pays for both the old and the new KDF
  (verify + rewrite). This is one-time and happens only after a correct PIN.
- The backoff state is persisted to `/data/nilos/pin_backoff.json`; see
  "Rotation and durability". Only `apps/lockscreen` and the console
  `nilshell` write it; the simulator keeps its own PIN state.
- Migration is wired to unlock-time paths. A record that is never unlocked
  with a correct PIN stays in its old format.
- `write_record` is atomic and durable (temp file, fsync, rename, directory
  fsync), and the migrated record is decrypted and compared with the in-memory
  master key before it is written; see "Rotation and durability".
- Argon2id records are not readable by pre-Argon2id builds. That is deliberate:
  refusing is better than deriving a wrong key, and a downgrade cannot silently
  succeed.
- `argon2` is used as a library; no network dependency is added at runtime.

## Alternatives considered

- **Keep PBKDF2 with more iterations.** Still not memory-hard; a GPU can run
  many guesses in parallel with little memory pressure.
- **scrypt.** Memory-hard, but Argon2id is the RFC 9106 recommendation and the
  chosen Rust implementation is maintained in the same RustCrypto family as
  the existing hash dependencies.
- **PHC string in the PIN file.** The existing record is a simple
  dollar-separated format with a `v1`/`v2` tag. Extending it keeps the parser
  auditable and explicitly separates the algorithm and parameter fields; using
  `password-hash`'s PHC parser would add a dependency for little gain.
- **Migration inside `unwrap_master_key`.** It takes an immutable record and
  returns only a key; writing there would make a pure cryptographic function
  perform I/O and would run on every caller, including tests and read-only
  media. The explicit `migrate_record_if_needed` split is testable and keeps
  the pure function honest.

## Verification

- `cargo test -p nilshell -p nilkeyd -p nilpkg` (and `-p nilsim`) cover v1 and
  plaintext migration, wrong/empty/malformed records, parameter bounds, a
  RFC 9106 Argon2id known-answer vector, old PBKDF2 `nilkeyd` records, old
  `enc2$` private keys, tampered ciphertext/tags, and `enc3$` round-trips.
- The follow-up tests are listed in "Rotation and durability".
- `build/fscrypt-probe.py` exercises the real `nilkeyd` binary but is not
  changed by this ADR; it still needs a kernel with `CONFIG_FS_ENCRYPTION`.

## Rotation and durability

The first version of this ADR left three items open; this section closes the
implementation gap and states what remains unproven.

### 1. Every key-material write is atomic and durable

A record truncated by a power cut is not a weak record, it is an unrecoverable
key. `nilkeyd`, `nilshell::pin` and `nilpkg` now write key material through one
sequence:

1. create a temp file in the **same** directory (rename must not cross a
   filesystem) with `O_CREAT|O_EXCL` and a name of the form
   `.<name>.tmp.<pid>.<counter>`, created with the final mode — `0600` for the
   wrapped-key record, the PIN record and private keys, `0400` for the device
   secret;
2. write the whole payload and `fsync` the file;
3. `rename` over the destination — a reader observes the old complete file or
   the new complete file, never a mix;
4. `fsync` the directory so the rename itself is durable.

Any failure removes the temp file and leaves the destination untouched. A
failed directory fsync is reported as an error even though the rename landed:
"not durable" is not success. The helper exists in
`services/nilkeyd/src/durable.rs` and `pkg/nilpkg/src/durable.rs` (the latter
gained a mode-aware variant and an exclusive temp name; package and update
callers keep their previous default mode). It covers the initial wrap,
migration, re-wrap, the unwrapped master key file, the device secret, the PIN
record, the backoff file and `write_encrypted_key`.

Before a **good** record is replaced, the replacement is proven: migration and
re-wrap decrypt the new record and compare it with the in-memory master key
first; rotation does the same for private keys.

### 2. Failed-attempt backoff is persisted

State file: `/data/nilos/pin_backoff.json`, owner-only `0600`, in the same
directory as the PIN record (and therefore not an fscrypt target):

```json
{ "version": 1, "failed_attempts": 3, "last_failure_unix": 1700000000 }
```

- `last_failure_unix` is wall-clock seconds because the state must survive a
  reboot; a monotonic clock cannot.
- The remaining wait is `retry_delay(failed_attempts) - (now - last_failure)`
  with the existing schedule and the existing 30-minute cap. The cap is not
  extended by this change.
- A successful unlock writes `failed_attempts = 0`.
- **Fail safe, not fail open.** A missing, unreadable, unparsable,
  wrong-version or negative-timestamp file is treated as
  `FAIL_SAFE_ATTEMPTS = 3` with no failure timestamp. That is never zero, so
  deleting or truncating the file cannot reset the brake, and it is not the
  cap and carries no timestamp, so a corrupt file cannot brick the device
  either: the next attempt is accepted, but a wrong PIN then costs 5 minutes
  and the one after that 30 minutes.
- **A backwards clock clamps.** `now < last_failure` yields the full delay
  instead of "already waited"; `last_failure_unix <= 0` means "no timed
  failure", so the fail-safe counter alone does not block the first attempt.
- The shell writes a cleared state whenever it creates, changes or migrates the
  PIN and after every successful unlock (console or lock screen), so a fresh
  device starts with a file rather than relying on the missing-file path.
- This is a brake on **online** guessing at the lock screen. It does not change
  the offline cost of the record and it is not a permanent lockout: the delay
  always expires.

### 3. `nilpkg keys rotate`

`nilpkg keys rotate [--dir <keystore>]` (default `get_key_dir()`,
`/etc/onuron/keys` on device), reusing the existing `read_passphrase` prompt:

1. every file whose first `$`-field is `enc1`, `enc2`, `enc3` or `enc4` is a
   candidate;
2. a structurally sound `enc4$chacha20poly1305$m=19456,t=2,p=1$…` record is
   skipped (idempotent); a malformed `enc*` record aborts the run instead of
   being silently skipped. `enc3$` is always rewritten even with the default
   parameters, because the construction itself is what ADR-0036 replaces;
3. each candidate is decrypted with the passphrase, re-encrypted with
   `encrypt_private_key` (`enc4$`, current Argon2id parameters), and the new
   record is decrypted again and compared with the identical plaintext — for
   **all** keys, before any file is written;
4. only then is each file replaced through the atomic writer (`0600`).

A wrong passphrase, a corrupt key or a failed verification rotates nothing and
names the failing file. A failure during step 4 is reported together with how
many keys were already rotated; each of those was verified and remains valid,
so a partial commit never produces a broken key — and the command exits
non-zero rather than claiming success. An empty keystore is an error, not a
no-op.

### Tests added by this revision

- `services/nilkeyd`: repeated record writes always leave a complete parseable
  record, a concurrent reader never observes a torn record, a failed replace
  keeps the old record and leaves no temp file (both a directory-collision case
  and a read-only directory), a failed migration preserves the legacy record,
  and the record/device-secret/master-key modes stay `0600`/`0400`/`0600`.
- `pkg/nilpkg`: `nilpkg::durable` mode and cleanup tests; rotation rotates
  `enc2$` and the new record still decrypts, a wrong passphrase rotates
  nothing, a corrupt key aborts the whole batch, a second rotation is a
  byte-identical no-op, a malformed `enc3$` is an error, and a rotated file
  stays `0600`.
- `nilshell::pin`: repeated PIN writes remain verifiable, the file is `0600`,
  a failed write preserves the previous record and cleans the temp file, the
  counter survives a simulated restart, a success resets it, a corrupt/missing
  file fails safe without bricking, a backwards clock does not unlock early,
  and the delay is capped after thousands of failures.
- `apps/lockscreen`: the counter survives a restart and is still enforced
  across it, a success clears the persisted file, and a corrupt state file
  neither reads as zero failures nor locks the screen out.

### What is still unproven

- **No real power cut on hardware.** The tests rewrite files repeatedly
  (including a concurrent reader that must never see a torn record) and force
  rename failures, but the host page cache is not actually lost. A QEMU
  power-cut harness for key records does not exist (the `nilupd` one covers
  update slots, not `/data/nilos`).
- The backoff is wall-clock based: a user who can move the RTC **forwards** can
  shorten a wait. Moving it backwards is clamped; resisting a forward jump
  would need a trusted or monotonic boot clock.
- Rotation assumes one passphrase for the whole keystore, which is what
  `keygen` writes. Keys with different passphrases must be rotated one
  directory at a time.
- The simulator (`nilsim`) keeps its own PIN state and does not use the
  persisted backoff; only `apps/lockscreen` and the console shell do.

## Revisit triggers

- A real device shows the Argon2id cost is too high for the unlock latency
  budget, or the device cannot afford 19 MiB during unlock.
- A secure element / TEE becomes available; the device secret and KDF inputs
  should move there.
- The persisted backoff needs to resist a forward clock jump or a local
  attacker with write access to `/data/nilos` (that needs a trusted clock or a
  TEE-backed counter, neither of which exists).
- A memory-hard KDF upgrade (e.g. higher `m`) is chosen; the record already
  carries parameters, so verification can keep accepting older ones while
  `needs_rehash` asks for the new default.
