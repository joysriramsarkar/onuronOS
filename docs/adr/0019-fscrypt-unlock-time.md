# ADR-0019: fscrypt v2 Applies at PIN Unlock, Not at Boot

## Status
Accepted (storage boundary; revisitable — see "Revisit triggers")

## Context

C4 asked for `/data` encryption with a key derived from the user PIN plus a
device-bound secret. The tree already had:

- `services/nilkeyd`: a wrapped-master-key record (Argon2/AES-256-GCM), a
  device secret, `init`/`unwrap`/`rewrap`, and a `fscrypt` subcommand that
  builds the v2 UAPI structs;
- `nilinit/src/fscrypt.rs`: a boot-time `GET_KEY <descriptor>` request to the
  nilkeyd socket, expected to return the raw key blob;
- `nilshell`: a PIN unlock path that unwrapped the master key to
  `/run/nilos/master.key` and a PIN-change path that re-wrapped the record.

The boot-time handoff could never work, for four independent reasons:

1. **No PIN exists at boot.** The key is derived from the PIN; nilinit has no
   credential to derive it from.
2. **The daemon deliberately refuses to emit the key.** nilkeyd answers
   `GET_KEY` with `KEY_FP <fingerprint>`; the comment at that branch explains
   that the unwrapped master key must not cross the socket. nilinit parsed the
   second token as a hex key, so even a successful call could not work.
3. **Ordering.** nilinit called the handoff before the service supervisor
   started nilkeyd, so the socket did not exist yet; the failure was logged as
   "deferred" and never retried.
4. **Wrong target and unsafe semantics.** The code opened `/data` itself and
   attempted `FS_IOC_SET_ENCRYPTION_POLICY` on the filesystem root, which is
   neither empty-by-design nor readable before unlock. It also treated any
   `EEXIST` as success, so a directory encrypted with a *different* key would be
   reported as encrypted and readable when it is not.

Separately, the first real QEMU run of the UAPI path found a concrete ioctl
encoding trap: `FS_IOC_SET_ENCRYPTION_POLICY` is encoded against the 12-byte
`struct fscrypt_policy_v1` even when a v2 policy is passed. Encoding it with
`sizeof(fscrypt_policy_v2)` returns `ENOTTY`, which looks like "filesystem does
not support fscrypt" rather than a bug in the caller.

The pinned Alpine QEMU kernel *does* support fscrypt v2 (it registers the
`.fscrypt` and `fscrypt-provisioning` key types), so this is implementable and
verifiable now.

## Decision

**Boot leaves user data locked; the unlock event applies the fscrypt policy.**

1. `nilinit` mounts `/data`, logs that user-data directories stay locked until
   PIN unlock, and does not claim encryption. Boot metadata
   (`/data/system`, `/data/nilos`, `/data/config`) stays readable so the unlock
   path can run at all. The dead boot-time key request module is deleted.
2. On OOBE PIN creation and on every successful lockscreen PIN verification,
   `nilshell` runs `nilkeyd fscrypt`. nilkeyd unwraps the master key from the
   record + device secret + PIN, adds the derived fscrypt key, and sets the v2
   policy. The raw key never crosses the socket.
3. Default targets are user-data directories (`/data/user`, `/data/data`,
   `/data/notes`, `/data/sms`, `/data/contacts`, `/data/calls`, `/data/media`,
   `/data/dcim`, `/data/music`, `/data/vpn`). `/data/app` (code) and the boot
   metadata dirs are excluded. `--dir` is repeatable for explicit targets.
4. Before setting a policy, nilkeyd reads the directory's policy with
   `FS_IOC_GET_ENCRYPTION_POLICY_EX`:
   - not encrypted → add key + set policy;
   - encrypted with **this** key identifier → idempotent success (a reboot
     re-adds the key, the policy already matches);
   - encrypted with a **different** identifier → failure, never success;
   - v1/unknown policy → failure (v2 required).
   `EEXIST` also re-reads and verifies instead of assuming our key won.
5. The target list is a pure function with a test that keeps boot metadata and
   installed code out.

## Validation

`build/fscrypt-probe.py` (+ `build/fscrypt-probe.c`) boots the pinned Alpine
kernel with a real ext4 `-O encrypt` virtio disk and runs the **actual**
`nilkeyd` musl binary as a guest command:

- `init` with PIN 1234 creates the wrapped record;
- `fscrypt` applies the policy; a file is written;
- unmount/remount drops the keyring; the file must be unreadable;
- a wrong PIN must fail and leave it locked;
- the correct PIN re-adds the key and the file reads back exactly;
- a second apply while unlocked must report "already uses this fscrypt v2 key";
- an independent record with a different master key must be refused.

The conflict case is load-bearing: with the old "any EEXIST is success"
behaviour the harness fails with `a different key was reported as applied`.

A second, two-boot phase uses the **default** paths (the same ones `nilshell`
uses): boot 1 creates the record/secret and policy on `/data` and writes a file;
boot 2 remounts the same disk, confirms the file is locked, and unlocks with the
same PIN. This caught a real defect: the default device secret lived under
`/metadata`, which is a tmpfs in the current image, so every reboot generated a
different secret and the persistent record could never be unwrapped. The
default is now `/data/nilos/device.secret` (0400); with the old path the
reboot-verify phase fails with `default-path unlock after reboot (device secret
lost?)`.

## Consequences and limitations

- **New files only.** fscrypt encrypts files created after a policy is set. A
  device that already has plaintext in a target directory cannot be retrofitted
  by this path; the kernel rejects a policy on a non-empty directory. A factory
  reset (or a separate migration) is required. The harness starts from a fresh
  filesystem and proves that path only.
- **Not every `/data` path is encrypted.** Apps and the shell still write to
  some legacy top-level dirs; the target list is the current user-data set, not
  a guarantee that every byte on `/data` is encrypted. Running apps are not
  migrated to per-UID `/data/user/<uid>` homes yet.
- **No TEE.** The device secret is a file at `/data/nilos/device.secret`
  (`0400`), not a hardware key. It survives a reboot (the harness proves that),
  but it is on the same disk as the wrapped record, so it is not a second factor
  against disk theft. A compromised OS can read it.
- **Key lifetime.** The master key is unwrapped to `/run/nilos/master.key`
  (`0600`, tmpfs) and removed on reboot. Explicit eviction on lock/screen-off
  is not implemented yet.
- **No physical device** has run this; the proof is the pinned QEMU kernel.

## Revisit triggers

- A per-UID home migration (`/data/user/<uid>`) makes the target list the
  actual app storage.
- A TEE/StrongBox-backed device secret replaces the file.
- A lock-time key eviction path (`FS_IOC_REMOVE_ENCRYPTION_KEY`) and a
  plaintext migration tool are added.
