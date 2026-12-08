# ADR-0025 — Payload Format v3: Directories and Extended Metadata

- **Status:** Accepted
- **Date:** 2026-12-08
- **Owning layer:** `services/nilupd` (update apply), `tools/nilup` (publisher)
- **Supersedes:** none; extends ADR-0021 (multi-file payload) and ADR-0024
  (format v2: mode/ownership)

## Context

ADR-0021 shipped a signed file list and ADR-0024 added mode/uid/gid to the tree
digest. Four gaps remained, all stated in those ADRs:

1. Directory metadata was never carried or applied. `create_dir_all` produced
   every parent with the updater's umask, so a payload could not ship `0750`
   directories, a specific directory owner, or a default ACL.
2. xattrs were not represented, so file capabilities and POSIX ACLs could not be
   preserved even though a system update frequently needs them.
3. The digest did not cover anything a directory carried, so a post-commit
   directory mode change was invisible to rollback verification.
4. `nilup payload-pack` could not express any of it.

v1 and v2 payloads must keep verifying with the digest rules they were signed
under, and an existing v2 signature must keep verifying byte-for-byte.

## Decision

### Schema

`PAYLOAD_FORMAT_VERSION` is **3**. The manifest gains a `directories` list (v3
only) and each file gains an `xattrs` list:

```json
{
  "format": "onuron-update-payload",
  "format_version": 3,
  "files": [
    {"path": "usr/bin/tool", "size": 3, "sha256": "…", "mode": 493,
     "uid": 0, "gid": 0,
     "xattrs": [{"name": "security.capability", "value": "01a0…"}]}
  ],
  "directories": [
    {"path": "usr", "mode": 493, "uid": 0, "gid": 0,
     "xattrs": [{"name": "user.layout", "value": "6d…"}]}
  ]
}
```

- `PayloadXattr { name, value }`: `value` is the raw bytes in **lower-case
  hex**. POSIX ACLs (`system.posix_acl_access`, `system.posix_acl_default`) and
  file capabilities (`security.capability`) use this exact encoding — there is
  no second metadata type and no parallel parser.
- `PayloadDirectory { path, mode, uid, gid, xattrs }`. `path` follows the same
  rules as a file path (relative, `/` separators, no `.`/`..`, no `:`, no NUL,
  ≤ 1024 bytes).
- Both new lists are `#[serde(skip_serializing_if = "Vec::is_empty")]`. A v2
  manifest has neither key, so its **canonical signature bytes are unchanged**
  (pinned by `v2_canonical_signature_bytes_do_not_gain_v3_fields`). v1/v2
  manifests may not carry xattrs or directory entries: applying metadata the old
  digest does not cover would widen what an old signature means, so validation
  rejects it with "v3 is required".

### Digest

The v3 digest is SHA-256 over canonical JSON of an **object**:

```
{"files":[{path,size,sha256,mode,uid,gid,xattrs:[{name,value}]}…],
 "directories":[{path,mode,uid,gid,xattrs:[{name,value}]}…]}
```

Files and directories are sorted by path bytes, xattrs by name bytes, so the
digest is independent of JSON order. Because it is an object rather than the
v1/v2 bare array, a v3 digest can never collide with a v2 one gratuitously. The
digest function branches on `format_version`:

- **v1:** `[{path,size,sha256}]` — exactly the old rule.
- **v2:** `[{path,size,sha256,mode,uid,gid}]` — exactly the old rule.
- **v3:** the object above.

The tree digest (`digest_tree`) enumerates the staged tree and feeds the same
function, so rollback/recovery re-hash v3 slots with v3 rules (the slot records
`payload_format_version`).

### Validation (v3)

- Every **non-root directory in the tree must have an entry in `directories`**,
  including every parent of every file and directory. Without that invariant the
  on-disk tree would contain directories the signed digest does not name. Pack
  emits them automatically; a hand-written manifest is rejected with the exact
  missing path.
- Path rules are the file rules. Duplicate paths are case-insensitive.
- A path may not be both a file and a directory, and no file may be an ancestor
  directory of a listed directory (`file "etc"` + `dir "etc/sub"` is rejected).
- Directory mode must be `0o000–0o777` and include owner-read **and**
  owner-search (`0o500`), because the updater re-hashes the staged tree; the
  same reason a file must keep `0o400`.
- xattr names are a closed set: `user.*`, `security.capability`,
  `system.posix_acl_access`, `system.posix_acl_default`. Everything else —
  including `trusted.*` and `security.selinux` — is rejected. Names must be
  ASCII, non-empty, ≤ 255 bytes, and free of `/`, NUL, whitespace and control
  characters. Duplicate names in one entry are rejected.
- Values must be lower-case hex (so the manifest and the on-disk read-back
  encode identically), ≤ 64 KiB, at most 32 attributes per entry, and at most
  4096 directories per manifest.

### Apply order

For v3, metadata ordering is part of the contract:

1. create every declared directory, parents first, and set its owner;
2. write every file (content, mode, owner), then its xattrs, then fsync;
3. apply **directory** xattrs and modes **child-before-parent**, after all
   children exist;
4. fsync the whole tree and the slot, then re-hash.

Two consequences are deliberate:

- A restrictive directory mode cannot block staging or the re-hash.
- A `system.posix_acl_default` cannot silently rewrite children: it is set
  after they are created.

`setxattr` failure is fatal. A payload that requires a capability or ACL the
filesystem/kernel refuses (`EPERM`, `EOPNOTSUPP`, `EINVAL`, `ENOSPC`, …) fails
the apply rather than landing a binary without it. Every applied xattr is read
back and compared before the file is fsynced; the staged tree digest then
re-checks the whole set. On read, a filesystem that reports `ENOTSUP`/`ENOSYS`
yields an empty xattr set — a payload that declares xattrs already failed at
`setxattr` there, and a payload with none compares equal. Nothing is silently
dropped: that is the documented "skip".

### Publisher

`nilup payload-pack` always emits v3 and calls `validate_payload` **before
signing**, so it cannot produce a payload the device would reject. It records:

- every directory's mode, uid, gid and xattrs;
- `user.*` on files and directories, always;
- `security.capability` and `system.posix_acl_*` only when the packer can read
  them (a privileged packer captures more; an unprivileged one omits them
  rather than inventing a value);
- symlinks, devices and FIFOs are still rejected.

## What is covered

- File and directory **modes and owners** (v2 behaviour kept for files).
- Directory creation with correct metadata instead of `create_dir_all` defaults.
- `user.*`, file capabilities and POSIX ACL **bytes**, digested and applied.
- A post-commit change to a covered file or directory xattr/mode/owner is
  detected by slot re-verification and by rollback.
- Apply fails honestly when a required attribute is refused.

## What is still not covered

- **SELinux labels.** A label is a `security.selinux` xattr, so it fits the
  encoding, but it is policy-specific: writing one without a matching policy
  fails, and a fresh file is labelled by the filesystem regardless. The schema
  therefore rejects `security.selinux` today. Carrying labels needs a decision
  about which policy a payload targets and what apply does when the label is
  refused; that is a separate ADR, not a silent extension.
- **ACL semantics.** The ACL bytes are preserved, but an access ACL and the
  mode bits are coupled by the kernel: `setxattr(system.posix_acl_access)`
  rewrites the group bits and `chmod` rewrites the ACL mask. A payload whose ACL
  disagrees with its declared mode will be rejected by the staged read-back
  rather than "fixed". Pack-generated payloads are consistent by construction
  because both come from the same source inode.
- **Capability value rewriting.** The kernel validates and may rewrite a
  `security.capability` value (for example its root id). A value that is
  rewritten on write fails the read-back; the payload must carry the encoding
  the target namespace accepts.
- **Hardlinks.** Still rejected/not represented: each path is an independent
  file, so hardlink identity and its disk-space savings are lost.
- **Non-root apply.** Setting uid/gid or `security.capability` needs root
  (or `CAP_CHOWN`/`CAP_SETFCAP`). As in v2, a mismatch fails loudly instead of
  keeping the updater's owner.
- **Install filesystems that inject metadata.** A default ACL on the slot tree
  (or on the install root) makes every new file inherit a
  `system.posix_acl_access` the manifest does not name, so the staged read-back
  fails. That is detected, not silently dropped, but such a layout is not
  supported. Filesystem-managed `security.selinux`/`security.ima` attributes are
  ignored by design and do not interfere.
- **Windows.** There are no modes, owners or xattrs; a manifest that declares
  xattrs fails on a non-Unix apply. The product target is Linux.
- **Not run on a device or in QEMU.** All v3 tests run on the development host's
  filesystem. No real SELinux policy, capability-consuming binary, or hardware
  image has been updated with a v3 payload.
- **Pre-existing v1 signature caveat.** v1 manifests produced before ADR-0024
  had no `uid`/`gid` fields; re-serializing them for signature verification adds
  zero defaults, so those specific signatures do not verify with today's parser.
  This predates v3 (ADR-0024 introduced the fields) and is unchanged here: v1
  **digests** still keep their old meaning, which is what the format version
  selects.

## Validation

Host tests (`cargo test -p nilupd -p nilup`):

- `v3_digest_covers_directory_metadata_and_xattrs` — a directory mode, a
  directory xattr and a file xattr each change the v3 digest; xattr order does
  not; v2/v1 digests ignore the new fields; a v3 digest differs from v2.
- `v1_digest_keeps_the_legacy_meaning`, `v2_digest_covers_mode_and_owner` —
  unchanged, still green.
- `v2_canonical_signature_bytes_do_not_gain_v3_fields` — an old v2 manifest
  re-serializes to the exact bytes that were signed.
- `v3_requires_declared_directories_and_rejects_collisions`,
  `v3_rejects_unsupported_xattr_names_and_bounds` — schema limits.
- `v3_apply_preserves_directory_mode_and_user_xattrs` — apply creates `0750`,
  keeps `user.test` on the file and the directory, and a later directory-xattr
  change invalidates the slot digest. **This test skips (and prints why) on a
  filesystem that refuses `user.*`; it did run here** (WSL2 kernel
  `6.6.114.1`, tmpfs `/tmp`, which accepts user xattrs — the skip path was not
  exercised by this run).
- `apply_fails_when_a_required_xattr_is_refused` — a malformed
  `security.capability` fails the apply and does not flip the slot.
- `test_payload_pack_v3_roundtrip_apply` — pack → verify → apply, then read the
  applied tree: directory mode `0750`, file contents, and (when supported)
  source-captured `user.test` on both file and directory.
- The existing 36 nilupd tests (single-image, fetch, rollback, rejection paths,
  ten-point power-cut matrix) stay green; the payload fixtures now declare the
  directories v3 requires.

## Revisit triggers

- SELinux labels must be carried (needs the policy/namespace decision).
- Hardlink or sparse-file identity must be preserved.
- Any change to what the v3 digest covers is another `format_version` bump; an
  old updater must reject it rather than mis-verify.
