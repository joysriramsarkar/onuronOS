# ADR-0021: Signed Multi-File Update Payload

## Status

Accepted (system update layer; `services/nilupd`). Extends the single-image
A/B update path; does not replace it.

## Context

F2 shipped a signed *single-image* update: one `image` file plus a signed
`update.json`, staged with nilpkg's durable-write helpers, journaled, and made
active with an atomic slot-pointer rename. Two gaps were documented and left
open:

- a multi-file update payload (a real system update is a tree, not one file);
- a power-cut test at *every* transaction boundary (only crash-after-staging and
  boot-try exhaustion were covered).

This ADR records the payload format and transaction it adds, the crash-point
harness that validates it, and what remains unproven.

## Decision

### Payload layout

```
<update-dir>/
  payload.json               signed root manifest
  files/<relative-path>      exactly the files listed by the manifest
```

`payload.json` is versioned:

```json
{
  "format": "onuron-update-payload",
  "format_version": 1,
  "name": "onuron-system",
  "version": "2.0.0",
  "target_slot": "B",
  "current_image_sha256": "…",
  "target_device": "qemu-x86_64",
  "rollback_index": 3,
  "files": [
    {"path": "system/bin/nilinit", "size": 1234, "sha256": "…", "mode": 493}
  ],
  "signature_hex": "…",
  "public_key_hex": "…"
}
```

- `mode` is the permission bits (`0o000`–`0o777`). Setuid/setgid/sticky bits
  are rejected. A file must include owner-read (`0o400`) so the staged copy can
  be re-hashed by a non-root updater.
- The manifest is canonicalized by clearing `signature_hex`/`public_key_hex`
  and serializing, exactly like `UpdateManifest`. It is signed with Ed25519 and
  verified through the **same** nilpkg trust store and revocation check
  (`trusted/`, `revoked/`). There is no second key store, key format, or
  signature scheme.
- `current_image_sha256` and `rollback_index` keep the existing replay and
  anti-downgrade guards. For a payload slot the "running digest" is the
  file-list digest defined below.

### Validation before staging

Rejected before any installation write:

- wrong `format` / unsupported `format_version`;
- unknown target slot, or a target that is not the inactive slot;
- a running digest that does not match `current_image_sha256`;
- `rollback_index` below the running index, or a device-profile mismatch;
- unsigned manifest, bad signature, untrusted publisher, revoked publisher;
- empty file list, more than 4096 files, any file over 2 GiB, more than 4 GiB
  total, an invalid digest or mode;
- absolute paths, `..`/`.` components, empty components, backslashes, `:`,
  NUL bytes, paths over 1024 bytes;
- duplicate paths (case-insensitive, because the target filesystem may be), and
  a path that is both a file and a directory prefix of another path;
- a file that is missing, a different size, a different SHA-256, or is reached
  through a symlinked source component;
- an update directory containing both `update.json` and `payload.json`.

The `files/` directory itself must be a real directory, not a symlink, and every
source component is resolved with `symlink_metadata`, so a payload cannot read
outside its own tree.

### Tree digest

`tree_sha256` is SHA-256 over the canonical JSON of the sorted
`{path, size, sha256}` list. `mode` is deliberately **excluded** so the digest
is identical on Unix and Windows; modes are applied but not part of rollback
verification. For a payload slot, `SlotMeta.image_sha256` and
`RunningState.image_sha256` carry this digest. The next update must name it in
`current_image_sha256`.

### Transaction

1. Verify the manifest signature/trust, then every file's size and digest.
2. Stage every file under `slots/<target>/.root.staging/`.
3. `fsync` every staged file, then every directory (`sync_tree`), then the slot
   directory.
4. Re-hash every staged file and the whole staged tree against the signed
   manifest. This also closes the verify-then-copy race.
5. Write and fsync `pending.json` (kind `payload`, target tree id, digest).
6. Rename the complete staging tree to `slots/<target>/trees/<id>` and fsync
   the `trees/` and slot directories.
7. Read the tree back from its final location and verify the digest.
8. Write and fsync `meta.json` (`format: "payload"`, `tree`, digest, version,
   device, rollback index).
9. Atomically rewrite the `active` pointer, update the simulated boot-control
   state and `running.json`.
10. Remove `pending.json` (the commit record) and prune unreferenced trees.

The active pointer never names a tree that was not fully staged, fsynced and
read back. The previous slot is untouched throughout. Trees get a fresh id per
attempt, so a retry cannot collide with an existing tree directory.

### Recovery and rollback

`recover_pending` branches on the journal's `format` field. For payload
journals:

- flip not done → staging, unreferenced trees and the journal are discarded;
  the previous slot stays active;
- flip done → the new tree is re-hashed; if it matches, `running.json` and the
  simulated boot control are repaired;
- flip done but the new tree is incomplete → fall back to `from_slot` if *that*
  slot verifies. If neither slot verifies, recovery returns an error and keeps
  the journal rather than guessing.

`rollback` re-verifies the target slot before flipping: an image slot against
its recorded image digest, a payload slot by re-hashing the whole tree. An
interrupted payload tree can therefore never be made active by rollback. The
legacy image journal and image rollback path are unchanged and remain covered
by their existing tests.

### Crash-point harness

`services/nilupd/src/crash.rs` defines named points. The trigger is compiled
only under `#[cfg(test)]`; release builds contain the same enum and call sites
but `crash_point` is an empty inline function. There is no environment variable,
config file, or IPC command that can arm a crash. Tests arm one point on the
test thread; the apply path panics there, and unwinding skips the `?`-error
cleanup paths (which an abrupt power loss would also skip).

Points covered:

1. `AfterFetch` — payload on disk, installation untouched.
2. `AfterManifestSignature` — signature/trust verified, no file staged.
3. `MidFileWrite` — a staged file is partially written.
4. `AfterFileFsync` — a staged file is written and fsynced (per file).
5. `AfterSlotDirFsync` — all files and directories fsynced.
6. `AfterJournalWrite` — journal written and fsynced.
7. `BeforeTreeRename` — staged tree complete, not yet renamed.
8. `AfterTreeRename` — tree rename durable, pointer not moved.
9. `AfterActiveFlip` — pointer moved, journal still present.
10. `AfterJournalCommit` — journal gone, old tree pruned, transaction complete.

For every point the test asserts: recovery leaves the journal cleared and the
staging tree gone; the active slot is complete; `running.json` and simulated
boot control agree with the active slot; the active digest is exactly the old
digest or exactly the new digest (never a mix); and a subsequent apply and
rollback still work. A separate case corrupts the new tree after the flip and
proves recovery falls back to the old complete slot.

## Validation

`cargo test -p nilupd --all-targets` — 32 tests pass, including the existing
single-image, fetch, boot-control and rollback tests.

New tests:

- `payload_applies_every_file_and_flips_the_slot`
- `apply_any_dispatches_the_payload_layout`
- `payload_rollback_restores_the_previous_payload_and_is_reversible`
- `rollback_refuses_a_payload_slot_with_a_corrupted_tree`
- `unsigned_payload_is_rejected`
- `payload_tampered_after_signing_has_a_bad_signature`
- `wrong_publisher_is_rejected`
- `revoked_publisher_is_rejected`
- `tampered_and_truncated_and_missing_files_are_rejected`
- `path_traversal_absolute_and_duplicate_paths_are_rejected`
- `symlinked_payload_file_is_rejected` (Unix)
- `unsupported_format_version_is_rejected`
- `unsafe_file_modes_are_rejected`
- `wrong_slot_replay_and_rollback_indices_are_rejected`
- `ambiguous_or_missing_manifests_are_refused`
- `power_cut_at_every_payload_boundary_recovers_to_a_complete_slot`
- `recovery_falls_back_if_the_active_payload_tree_is_incomplete`

CLI: `nilupd verify` / `nilupd apply` auto-detect the layout;
`nilupd verify-payload` / `nilupd apply-payload` address a payload explicitly.
`nilupd status` reports the active slot's digest kind (`image` / `payload`).

## Limits

- **Not run on a device or QEMU.** All tests use a temporary install root on the
  development host. The simulated boot control is not a bootloader, and this is
  not a measured-boot or TPM chain.
- **The crash harness simulates an abrupt stop, not a real power cut.** A panic
  after the corresponding `fsync` leaves the same *durable* state, but the host
  does not lose its page cache. Data that was never fsynced only exists under
  `.root.staging` or a `.tmp.` journal file, and recovery discards both. No
  actual power-loss test has been run.
- **Remote payload fetch is not implemented.** `nilupd fetch` still retrieves
  the single-image update. A payload must be delivered to a local directory;
  `AfterFetch` represents the state at the first apply instruction.
- **No publisher packaging command yet.** Tests assemble `payload.json` and
  `files/` directly. `tools/nilup` still signs single-image updates only.
- **Regular files only.** Ownership, group, xattrs, capabilities, ACLs and
  SELinux labels are not carried or applied. Directory modes are not set.
  Symlinks, hardlink intent, devices and FIFOs are rejected.
- **Tree digest excludes mode**, so a post-commit mode change is not detected
  by rollback. Modes are applied on Unix and ignored on Windows.
- **Windows directory fsync is a no-op** (inherited from `nilpkg::durable`);
  the product target is Linux.
- **No resume.** An interrupted staging tree is discarded and the whole payload
  is staged again. There is no delta/patch/compression format.
- **Single writer.** Apply/rollback take nilpkg's package lock, but the daemon's
  startup `recover_pending` call is not itself lock-scoped (pre-existing
  behavior). Concurrent applies against one install root are not supported.
- **Digest scheme is versioned.** Changing the file-list digest algorithm is a
  `format_version` change; an old updater must reject the new manifest rather
  than mis-verify it.
- **Payload size limits:** 4096 files, 2 GiB per file, 4 GiB total, 4 MiB
  manifest. Values are constants in `payload.rs`.

## Revisit triggers

- Payloads must be fetched over HTTPS by `nilupd` itself.
- A device bootloader replaces `SimulatedBootControl`; boot control and the
  active pointer must be updated in a way the bootloader agrees with.
- Delta updates or resumable staging are required.
- File metadata (ownership, SELinux labels, capabilities) must be preserved;
  then the manifest schema and digest need a new `format_version`.
