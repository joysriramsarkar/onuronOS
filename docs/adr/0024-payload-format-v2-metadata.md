# ADR-0024 — Payload Format v2: Mode and Ownership in the Tree Digest

- **Status:** Accepted
- **Date:** 2026-12-08
- **Owning layer:** `services/nilupd` (update apply), `tools/nilup` (publisher)
- **Supersedes:** none; extends ADR-0021 (multi-file update payload)

## Context

ADR-0021's payload digest covered `path`, `size` and `sha256` only. `mode` was
deliberately excluded so the digest was identical on Unix and Windows, and
ownership was not represented at all. Two problems followed:

1. A mode change after signing (for example flipping a service binary to
   `04755`) did not change the tree digest, so rollback/read-back verification
   could not detect it.
2. Apply set the mode but never the owner. A payload that needs a specific
   uid/gid (system files owned by root, app data owned by an app uid) silently
   landed with the updater's owner.

Windows has no uid/gid, and existing v1 payloads must keep verifying.

## Decision

1. `PAYLOAD_FORMAT_VERSION` is **2**. A v2 `PayloadFile` adds `uid` and `gid`
   (serde default `0`) and its digest covers `path`, `size`, `sha256`, `mode`,
   `uid`, `gid`.
2. v1 manifests are still accepted and keep their old digest (path/size/sha256),
   so existing signed payloads do not break.
3. Apply always sets the mode. On Unix it also sets the owner when the staged
   file's uid/gid differ from the manifest; if that `chown` fails (apply not
   running as root, or the filesystem refuses), the apply fails instead of
   silently keeping the wrong owner.
4. `SlotMeta` records `payload_format_version` so rollback re-hashes a slot with
   the digest rules it was written with (default 1 for old slots).
5. `nilup payload-pack` reads mode/uid/gid from the source tree on Unix and
   writes them into the v2 manifest; Windows writes `0:0` and `0644`/source mode.

## Consequences

- A post-signature mode or owner change is now detected by the tree digest.
- A non-root apply of a payload that changes ownership fails loudly; the
  documented apply path is root (supervised update daemon).
- **Still not preserved:** xattrs, file capabilities, POSIX ACLs, SELinux labels,
  directory modes, symlinks/hardlinks/devices (rejected). Those remain a
  follow-up; adding them will need another format bump because they change what
  the digest covers.
- v1 and v2 payloads can coexist; the manifest's `format_version` selects the
  digest and metadata rules.
- Tests: v2 digest changes with mode/uid; v1 digest does not; apply round-trip
  preserves mode and (as root) owner; `nilup payload-pack` round-trips through
  `verify_payload`.
