# Release Verification

Two stdlib-only tools make a release reviewable without trusting a label:

| Tool | Question it answers |
|---|---|
| `build/gen-sbom.py` | *What is inside this build?* — a deterministic CycloneDX 1.5 software bill of materials derived from `Cargo.lock`. |
| `build/check-release.py` | *Do the packaged bytes match the release metadata?* — digests, sizes, required artifacts and (optionally) a signed update directory. |

Neither tool is wired into a workflow by itself; the integrator owns CI. Run
them locally or add them to the release job.

## SBOM generation

```
python3 build/gen-sbom.py                       # writes out/sbom.cdx.json
python3 build/gen-sbom.py --output /tmp/sbom.cdx.json
python3 build/gen-sbom.py --check               # CI drift gate
python3 build/gen-sbom.py --version 1.0.0       # override the OS version
```

`--lockfile PATH` reads a different `Cargo.lock` (used by the tests). The
default output is `out/sbom.cdx.json` relative to the repository root; `out/`
is already ignored by git, so committing the SBOM means writing it elsewhere
or attaching it to a release.

### What is in it

* `metadata.component`: an `operating-system` named **OnuronOS**.
* `components`: one `library` per `[[package]]` in the lockfile, with
  `name`, `version`, `purl` (`pkg:cargo/<name>@<version>`) and a `SHA-256`
  hash when the lockfile recorded a `checksum` (workspace-local crates have
  none, so they carry no `hashes` entry).

Components are sorted by `(name, version)`; JSON is emitted with sorted keys,
a fixed two-space indent and a trailing newline. The document deliberately has
no `timestamp` and no random `serialNumber`, so two runs on the same lockfile
are **byte-identical**. `--check` regenerates in memory and compares; it exits
non-zero when the file is missing or differs, printing `[FAIL] SBOM drift` or
`[FAIL] SBOM is missing`.

### Input validation

A lockfile is rejected (exit 2) rather than turned into a misleading BOM when:

* the TOML does not parse;
* `version` is not 3 or 4;
* there are no `[[package]]` entries;
* a package has no `name`/`version`;
* a `checksum` is not 64 hex characters;
* the same `(name, version)` appears twice.

### Limitations (on purpose)

* **No license resolution.** `Cargo.lock` carries no license metadata. The tool
  does not guess licenses from crate names; resolving them needs either
  `cargo metadata`/registry data or vendored crate sources, which is a separate
  decision.
* **Flat component list.** No CycloneDX `dependencies` graph or `bom-ref` links
  beyond each component's purl; the lockfile's edge list is not emitted.
* **Rust only.** System libraries, the kernel, and non-Rust tooling are not
  represented; they belong to a future image-level SBOM.
* **The OS version comes from source.** `pkg/nilpkg/src/lib.rs`
  (`CURRENT_OS_VERSION`) is read when present, `--version` overrides it, and the
  literal string `unknown` is used when neither is available. It is never
  invented.
* purl names/versions are not percent-encoded. Cargo's name grammar (ASCII
  alphanumeric, `-`, `_`) and normal semver are already purl-safe; a version
  with exotic build metadata would need encoding added.

## Release directory verification

```
python3 build/check-release.py out/qemu-x86_64
python3 build/check-release.py out/qemu-x86_64 --require nilos.img
python3 build/check-release.py out/qemu-x86_64 \
    --update-dir /tmp/update --key-dir /etc/onuron/keys --require-signature
```

Exit status is `0` when no check failed and `1` when any check failed (the
summary line is `RESULT: PASS` / `RESULT: FAIL`). `argparse` exits `2` on a
usage error; the full table is below.

### What is checked

1. **Required artifacts exist**: `checksums.txt`, `manifest.json`, and every
   path passed with `--require`.
2. **`checksums.txt` parses**: `sha256sum` format, 64-hex digests, no duplicate
   entries, no absolute/`..`/backslash paths, at least one entry. A malformed
   line fails the run — an unparseable checksum list is not a partial pass.
3. **Every entry matches a real file**: the file exists inside the directory
   and its SHA-256 equals the recorded digest. (The file format carries no
   size; sizes are checked from `manifest.json`, below.)
4. **`manifest.json` parses** as a JSON object and is not marked
   `"non_release": true`. That flag is written by
   `mkinitramfs --allow-host-binaries-for-tests`; such a tree is a test build,
   not a release.
5. **Manifest artifacts agree with the bytes**: for `kernel` and `initramfs`,
   the named file exists, its SHA-256 equals `sha256`, its byte size equals
   `size_bytes` (when present), and the file is also covered by
   `checksums.txt`.
6. **Untracked top-level files** (present in the directory but absent from both
   metadata files) produce a `[WARN]`, not a failure — a release directory may
   carry an SBOM or notes. `checksums.txt`/`manifest.json` themselves are not
   reported.
7. **Signed update directory** (optional): see below.

### Signature step and skip semantics

If `--update-dir` is supplied, the tool runs the real verifier:

* `nilup verify <dir> --key-dir <dir>` when a `nilup` binary and `--key-dir`
  are both available (this is the trust store the CLI requires);
* otherwise `nilupd verify <dir>` when `nilupd` is available and no
  `--key-dir` was given (it uses the system trust store, `/etc/onuron/keys`);
* binaries are found at `--nilup`/`--nilupd`, then `target/debug`, then
  `target/release`, then `PATH`.

`nilup verify` auto-detects the update layout: a single signed image
(`update.json` + `image`) or a multi-file payload (`payload.json` + `files/`).
Both use the same Ed25519 envelope and the same explicit trust store; the
multi-file path also re-hashes every listed file.

A successful verification prints `[ OK ] signed update verification`; a
rejection prints `[FAIL]` with a named reason:

| Reason | Meaning |
|---|---|
| `unsigned:` | the manifest has no `signature_hex`/`public_key_hex`, or no `--update-dir` was supplied |
| `bad signature:` | the Ed25519 signature does not verify over the canonical manifest |
| `untrusted publisher:` | the signature verifies with the key in the manifest, but that key is not in the trust store (or is revoked) |
| `no trust store:` | `nilup` was given no readable `--key-dir`, or only `nilupd` is available and the system store is absent |
| `no verifier tooling:` | neither a usable `nilup` nor `nilupd` could be found |
| `verification failed:` | any other non-zero CLI exit, with the CLI's last line |

These labels describe the verifier's own verdict; `check-release.py` never
inspects `update.json` to decide trust.

The step prints `[SKIP]` — **never a pass** — when there is no `--update-dir`,
no verification binary, or `nilup` without a trust store. `--require-signature`
turns any of those skips into `[FAIL] signed update verification (required)`
and exit status `1`, which is what a release gate should use. In particular, a
missing `--update-dir` is reported as `unsigned:`, a missing trust store as
`no trust store:`, and a missing binary as `no verifier tooling:`; none of
them can turn into `RESULT: PASS`.

### Exit codes

| Code | Meaning |
|---|---|
| `0` | `RESULT: PASS` — every check passed (skips are allowed without `--require-signature`) |
| `1` | `RESULT: FAIL` — at least one check failed, including a required signature that could not be checked |
| `2` | usage error from `argparse` (missing `release_dir`, unknown flag) |

### The test-only trust anchor

`build/tests/fixtures/release/` holds a deterministically derived Ed25519
keypair named `TEST-ONLY-NOT-A-RELEASE-KEY`:

* no private key file is committed — `build/test_release_signing.py` derives the
  32-byte seed at runtime as `SHA-256("OnuronOS TEST-ONLY-NOT-A-RELEASE-KEY v1")`;
* `TEST-ONLY-NOT-A-RELEASE-KEY.pub` is the matching public key;
* `trust-store/trusted/TEST-ONLY-NOT-A-RELEASE-KEY.pub` is the same key in the
  `nilpkg` trust-store layout.

No default points at this fixture. `nilup`/`nilupd` still use
`/etc/onuron/keys` unless an explicit `--key-dir` is supplied, and the release
pipeline never references the fixture. It exists so
`build/test_release_signing.py` can prove, end to end, that a signed payload
verifies while tampered, unsigned, untrusted, truncated, wrong-slot and
stale-base payloads are rejected. Because the seed is in git, provisioning it
on a device would let anyone sign an accepted update.

**No release key exists in this repository.** The real key ceremony (offline
generation, HSM or equivalent custody, a signed key-provenance record, and
human provisioning of the device trust store) is a human process and is not
performed or simulated by these tools. Until that ceremony happens, a release
gate can only be exercised with the test anchor; it must not be treated as
evidence that a release is signed by a trusted publisher.

### Limitations

* Packaging integrity only. It does not boot the image, prove it is
  reproducible (`build/check-reproducible.py`), measure the boot chain, or
  check TPM/verified boot — that is not implemented.
* `checksums.txt` has no size column, so sizes are cross-checked only for
  artifacts the manifest describes.
* The signature step needs a locally built `nilup` (or `nilupd`) and a populated
  trust store; CI must build the workspace and provision the trusted publisher
  keys before `--require-signature` can pass. The checked-in fixture is only a
  test trust store.
* The gate proves that *some* key in the supplied trust store signed the
  update. It does not prove that the trust store was provisioned correctly, that
  the key was held offline, or that the release was authorized by a human.
* Extra files are a warning, not an error; pass each expected payload with
  `--require` to make its presence mandatory.

## Tests

```
python3 -m unittest build.test_sbom build.test_check_release build.test_release_signing
```

`test_sbom.py` covers purl/checksum output, sorting, v3/v4 parsing, malformed
lockfiles, determinism across two runs, `--check` drift/missing output, and the
OS-version fallback. `test_check_release.py` covers a good fixture, tampered
and missing files, an extra checksum entry, manifest digest/size mismatch,
`non_release`, unsafe checksum paths, missing required artifacts, and the
signature step: skip with no update directory or no binary, `--require-signature`
failing that skip, a fake CLI being invoked with the expected arguments, and a
non-zero CLI exit failing the release.

`test_release_signing.py` is the end-to-end proof. It builds `nilup` and
`nilupd` itself (cargo is present in CI; a host without cargo and without built
binaries skips with a clear reason). It packs and signs a payload with the
`TEST-ONLY-NOT-A-RELEASE-KEY` seed, verifies it against the fixture trust store,
then asserts rejection for: a one-byte payload change, a changed manifest, an
unsigned manifest, a different signing key, a truncated manifest, an unknown
slot, a payload targeting the active slot, and a stale base digest. It also
drives `check-release.py --require-signature` through the absent-signature,
missing-tooling and missing-trust-store cases and proves the test trust store
is the only configuration that reaches `RESULT: PASS`.
