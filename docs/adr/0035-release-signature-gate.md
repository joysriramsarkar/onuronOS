# ADR-0035: Release Signature Gate and a Test-Only Trust Anchor

## Status

Accepted (verification gate, payload verification path, and test fixture).
The real release-key ceremony is explicitly **not** part of this decision and
has not happened.

## Context

`build/check-release.py` already verified a release directory's checksums,
manifest and artifact sizes, and it could invoke `nilup`/`nilupd` on a supplied
`--update-dir`. But the signature step was effectively optional in practice:

- neither verifier had a checked-in trust anchor, so a test run had nothing to
  trust;
- `nilup verify` only understood the single-image layout (`update.json` +
  `image`), not the multi-file payload (`payload.json` + `files/`) that
  `nilup payload-pack` produces;
- there was no end-to-end test showing that a *signed* payload verifies while a
  tampered or untrusted one is rejected;
- a signature `[SKIP]` could look like a normal pass unless the caller
  remembered `--require-signature`, and the failure text did not distinguish
  "unsigned", "bad signature" and "no trust store".

The release key itself is an offline/HSM-held human concern. Committing one
would be a security defect, not a convenience.

## Decision

### 1. One verifier for both update layouts

`nilup verify <dir> --key-dir <dir>` now calls `nilupd::verify_any`, so the same
explicit trust store and the same Ed25519 envelope check either a signed image
or a multi-file payload. Payload verification additionally re-hashes every
listed file. `nilupd apply` and `nilupd apply-payload` accept optional
`--install-root`/`--key-dir` paths; their defaults remain
`get_install_root()` and the system trust store. The daemon's product path is
unchanged.

### 2. `--require-signature` is a real gate

- Exit `0` is `RESULT: PASS`; exit `1` is `RESULT: FAIL`; `argparse` keeps
  exit `2` for usage errors.
- A `[SKIP]` is never reported as a pass when `--require-signature` is set.
  The skip is rendered as `[FAIL] signed update verification (required)` and
  the process exits `1`.
- The failure detail names the category: `unsigned`, `bad signature`,
  `untrusted publisher`, `no trust store`, `no verifier tooling`, or a generic
  `verification failed` with the CLI's last line.
- The tool still does not decide trust from `update.json`. `nilup`/`nilupd`
  decide; `check-release.py` only labels their verdict and enforces that a
  verdict was actually obtained.

### 3. A deliberately public test anchor

`build/tests/fixtures/release/` contains
`TEST-ONLY-NOT-A-RELEASE-KEY`: a seed derived as
`SHA-256("OnuronOS TEST-ONLY-NOT-A-RELEASE-KEY v1")`, its public key, and the
same public key in the `nilpkg` trust-store layout. Its filename, README and
seed comment all state that it is not a release key.

No default points at it. Tests pass the fixture trust store explicitly with
`--key-dir`; `nilup`/`nilupd` defaults remain `/etc/onuron/keys`, and the
release pipeline does not reference the fixture.

### 4. End-to-end proof instead of a code review claim

`build/test_release_signing.py` builds the real tools and asserts:

- a payload packed and signed with the test key verifies against the fixture
  store;
- a one-byte file change, a changed manifest, an unsigned manifest and a
  different signing key are rejected with named reasons;
- a truncated manifest, an unknown slot, a payload targeting the active slot
  and a stale `current_image_sha256` are rejected through the existing
  validation/apply paths;
- `check-release.py --require-signature` fails for absent signature, missing
  tooling and missing trust store, passes with the fixture store, and rejects a
  bad signature.

## Consequences and limits

- The test key is public by construction. It must never be provisioned on a
  device; doing so would let anyone who can read this repository sign an update
  the device accepts.
- **No release key exists in this repository.** Generating one offline, keeping
  it in an HSM or equivalent, recording key provenance, and provisioning the
  device trust store are human processes. This ADR does not perform or simulate
  them.
- CI exercises the gate only with the test anchor. A green test run proves the
  verifier logic and gate wiring, not that a release is authorized.
- The gate checks publisher trust and payload integrity; it does not prove
  measured boot, authorization policy, or that the trust store itself was
  provisioned honestly.
