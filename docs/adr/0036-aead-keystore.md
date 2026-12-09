# ADR-0036: A Standard AEAD for Publisher Private Keys at Rest (`enc4$`)

## Status

Accepted (new `enc4$` writer, AEAD read path, legacy read-only compatibility,
rotation support). The construction is a standard RustCrypto AEAD; it has **not**
received an independent cryptographic review, and no TEE is involved.

## Context

`pkg/nilpkg/src/keymgmt.rs` protected the Ed25519 publisher signing key with a
hand-rolled construction:

- Argon2id (record-encoded `m/t/p`) derived 64 bytes, split into an encryption
  key and a MAC key;
- the ciphertext was the plaintext XORed with an HMAC-SHA256 keystream indexed by
  a 32-bit big-endian counter;
- a separate full-width HMAC-SHA256 tag covered `"enc3" || params || salt ||
  ciphertext` (encrypt-then-MAC), compared in constant time.

There is no known exploit in that construction, but a bespoke
encrypt-then-MAC where the keystream, MAC input layout and domain separation are
all project-defined is unnecessary risk for the one secret that authenticates
every package a publisher ships. Every aspect of it (counter width, label
strings, ordering, MAC truncation) has to be re-argued whenever someone touches
it, and the only evidence that it is wired correctly is our own tests.

The obvious replacement is a standard, audited AEAD with a stable test-vector
suite. ChaCha20-Poly1305 (RFC 8439) is a good fit here: it is constant-time in
software (AES is not, without hardware acceleration, and the reference target
has no guarantee of AES instructions on every core), it is already specified in
the RustCrypto ecosystem the project uses for Argon2id and Ed25519, and its
security proof is well studied.

## Decision

### 1. Format

`encrypt_private_key` now writes:

```
enc4$chacha20poly1305$m=<kib>,t=<n>,p=<n>$<salt_hex>$<nonce_hex>$<ciphertext_hex>
```

- `<ciphertext_hex>` is the AEAD output, i.e. the encrypted key **followed by
  the 16-byte Poly1305 tag**. A 32-byte Ed25519 key therefore produces a 48-byte
  ciphertext field (96 hex characters).
- `<salt_hex>` is 16 fresh random bytes and `<nonce_hex>` is 12 fresh random
  bytes, both from the OS RNG (`rand::rngs::OsRng`), per encryption.
- `<params>` is the same canonical `m=..,t=..,p=..` encoding `enc3$` used.
- All hex fields are canonical lowercase (`0-9a-f`). Uppercase, odd-length,
  empty or non-hex fields are rejected.

### 2. KDF

Argon2id with the existing parsed/validated parameters, deriving a single
32-byte key (not two). Every path — encryption and decryption — applies the
existing bounds before deriving:

| parameter | bounds |
| --- | --- |
| `m` | 8192 – 262144 KiB |
| `t` | 1 – 32 |
| `p` | 1 – 8 |
| work | `m * t <= 1_000_000` |
| minimum | `m >= 8 * p` |

A hostile record such as `m=999999999` is rejected by the parser before Argon2
allocates anything; a test asserts the whole batch of hostile parameter strings
returns in well under two seconds.

The parameter text must also be *canonical*: `Argon2idParams::parse(field)` must
re-encode to exactly `field`. Leading zeros (`m=019456`) are a different record
and are refused with a `Malformed` error rather than silently normalised.

### 3. AAD binds the header

The AEAD associated data is the exact ASCII prefix of the record, up to but not
including the final `$<ciphertext_hex>`:

```
enc4$chacha20poly1305$m=<kib>,t=<n>,p=<n>$<salt_hex>$<nonce_hex>
```

So the KDF parameters, the salt and the nonce are *authenticated*, not merely
parsed. An attacker cannot take a valid record and relabel it with different
parameters or a different salt/nonce and have it open: the tag covers those
bytes. The decryption path does not re-format the fields; it slices the record's
own bytes so the AAD is byte-identical to what the writer authenticated.

`KeyError` distinguishes the failure modes (`Malformed`, `OutOfRangeParameters`,
`UnsupportedAlgorithm`, `AuthenticationFailed`, `KdfFailure`, `LegacyRejected`).
`AuthenticationFailed` is deliberately shared between "wrong passphrase" and
"tampered but well-formed record": an AEAD cannot separate them, and pretending
to would leak information about the key. `decrypt_private_key` returns
`Result<Vec<u8>, KeyError>` (previously `Option<Vec<u8>>`) so a caller cannot
mistake a failure for "empty key"; `nilpkg build --key` prints the reason and
`keys rotate` names the failing file.

### 4. Legacy formats stay readable, nothing auto-migrates

`decrypt_private_key` still opens:

- `enc3$` — Argon2id + hand-rolled HMAC-SHA256 stream/tag;
- `enc2$` — PBKDF2-HMAC-SHA256, 100 000 rounds;
- `enc1$` — iterated SHA-256 with a 4-byte tag.

Those decrypt paths are retained verbatim and are covered by **fixed fixture
records** captured from the pre-`enc4$` writer, so a refactor cannot quietly
change how they are interpreted.

There is **no automatic migration**. A read never rewrites a key file: silently
mutating a publisher's keystore during a build would be a surprising, hard-to-
audit side effect, and a partially migrated keystore is a worse failure mode
than an old record. Migration is the explicit `nilpkg keys rotate` command,
which re-encrypts every legacy record to `enc4$`, verifies that each new record
decrypts to the identical key before replacing anything, and reports a partial
batch honestly if a write fails mid-way. Running it again on a current keystore
is a byte-identical no-op.

### 5. Tests that would notice a wrong wiring

- RFC 8439 §2.8.2 known-answer test through the crate (encrypt and decrypt), so
  a wrong primitive, nonce layout or AAD/ciphertext ordering cannot pass.
- A direct AAD test: same key, same nonce, same ciphertext, different header —
  the tag must reject.
- `enc4$` round-trip, and fresh salt/nonce per encryption.
- Wrong passphrase rejected.
- One-bit tamper in ciphertext, tag, salt and nonce rejected; in-range tamper of
  `m`, `t`, `p` rejected with `AuthenticationFailed` (not a parse error), which
  is only reachable after the KDF ran.
- Hostile out-of-range parameters fail fast.
- Uppercase/non-hex/short/truncated fields rejected.
- The record never contains the plaintext key bytes.
- The `enc2$` and `enc3$` fixtures still decrypt; a tampered `enc3$` tag does not.
- `rotate_private_keys` rewrites `enc2$` and `enc3$` to `enc4$` and verifies the
  result.

## Consequences and limits

- **Positive.** The private key is protected by a standard AEAD instead of a
  project-specific construction. Header (parameters, salt, nonce) tampering is
  caught by the tag. Wrong or malformed records fail closed with a typed error
  and never return partial plaintext.
- **Dependency.** `nilpkg` now depends on `chacha20poly1305` 0.10.x (RustCrypto;
  `aead`, `cipher`, `poly1305`, and `chacha20` 0.9 are pulled in). The workspace
  already contained `chacha20` 0.10.2 transitively via `rand`; the two versions
  coexist. This is a normal, maintained RustCrypto crate.
- **Legacy code stays.** The `enc3$`/`enc2$`/`enc1$` decryptors are retained, so
  the hand-rolled construction is still *readable*. It is no longer written, and
  removing it would strand any existing publisher keystore. The fixtures pin it.
- **No independent review.** Passing the RFC vector and the tamper tests shows
  the wiring matches the specification; it is not a substitute for an external
  audit of this module or of the RustCrypto crate.
- **No TEE, weak secrets.** The key is only as strong as the passphrase. There
  is no hardware-backed secret and no secure element; Argon2id raises the cost
  of an offline guess but cannot make a low-entropy passphrase strong.
- **Nonce reuse.** Fresh 12-byte nonces from the OS RNG are used per encryption,
  under a fresh salt-derived key each time. A catastrophic RNG failure remains
  the theoretical risk of any randomized AEAD; there is no nonce counter to
  exhaust because the key is never reused across records.
- **Filenames still leak timing.** `write_encrypted_key` writes atomically
  (`0600`, temp + fsync + rename) as before; this ADR does not change at-rest
  metadata, file permissions or the lack of `mlock` on the in-memory key.
