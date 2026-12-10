# ADR-0048 — TEE-backed device secret design (design only; file-backed secret remains)

- **Status:** accepted (design); implementation NOT RUN (plan P1-3.4 design half)
- **Date:** 2026-12-10
- **Owning layer:** `services/nilkeyd` (fscrypt key lifecycle) + NilHAL boundary.
- **Builds on:** ADR-0019 (fscrypt unlock-time), ADR-0023 (lock eviction),
  ADR-0027 (Argon2id), ADR-0036 (`enc4$` AEAD records).

## Context

The user-data master key is wrapped by a KEK derived from the PIN plus a
device secret stored as a plain `0400` file (`/data/nilos/device.secret`).
Anyone with the file and the PIN (≤10^8 candidates, no TEE) can unwrap
offline at Argon2id cost. That is documented today; this ADR designs the
hardware-backed replacement without claiming it exists.

## Design

1. **Key hierarchy stays shaped the same.** PIN → Argon2id KEK (unchanged
   parameters in the record) → unwrap key-encryption-key blob → master key →
   fscrypt v2 policy at unlock. The TEE inserts *below* the PIN wrap:
   the device secret becomes a non-exportable TEE key (StrongBox on
   Android-hosted targets / a TrustZone mnemonic service behind NilHAL on
   native targets) that unwraps a second layer of the master-key blob.
   Offline attack then needs the TEE, not just the file.
2. **NilHAL owns the seam.** A new `keystore` capability in NilHAL:
   `generate_key(alias)`, `sign_or_unwrap(alias, blob) -> blob` semantics
   mirroring Android Keystore's non-exportable keys. `nilkeyd` records gain
   a `tee_alias` field (absent = file-backed, today's behaviour); records
   remain readable by older builds via the existing versioned-record path.
3. **Migration is explicit.** Existing file-backed records keep working
   (fallback retained permanently as the recovery path, never silently
   downgraded). Re-wrap to TEE happens at next successful unlock when the
   HAL reports a keystore, proving the new blob unwraps before writing —
   the same prove-then-write rule as `migrate_record_if_needed`.
4. **Failure honesty.** No TEE/HAL ⇒ file-backed path with the existing
   loud documentation. TEE present but refusing ⇒ unlock fails closed with
   the typed error; never falls back to plaintext or skips the layer.

## Non-goals

- No TEE attestation claims, no StrongBox performance numbers, no device
  support claim until a unit with a HAL keystore backend exists and logs it.
- The PIN remains low-entropy by design (it is a convenience lock, not the
  encryption root); the TEE raises offline-attack cost, it does not make a
  4-digit PIN strong.

## Validation path (when implemented)

- nilkeyd crate tests: TEE-record round-trip with a fake HAL, fallback
  record still unwraps, prove-before-write on migration.
- `build/fscrypt-probe.py` extension on a TEE-capable target only.
- Until then: file-backed secret (0400) is the shipped mechanism, and every
  doc says so.
