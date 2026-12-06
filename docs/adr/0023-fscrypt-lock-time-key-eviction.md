# ADR-0023: fscrypt Keys Are Evicted at Explicit Lock

## Status

Accepted (storage boundary; revisitable — see "Revisit triggers")

## Context

ADR-0019 moved fscrypt v2 policy application from boot to PIN unlock and listed
the remaining C4 gap plainly: the derived key is added at unlock and stays in
the kernel keyring until reboot, so a phone that is *locked* still has the
user-data key resident in RAM. Any process that can reach the mount (or a
root-level dump) can read the files while the lock screen is showing.

`nilkeyd` already builds the fscrypt UAPI structures and has the PIN-derived
key. What was missing:

- a way to remove the key without a PIN (the device is locked; there is no
  credential to re-derive from),
- honest handling of the kernel's "files are still busy" outcome,
- a shell hook so the explicit lock action actually locks the data.

## Decision

### 1. Evict with `FS_IOC_REMOVE_ENCRYPTION_KEY`, verify with
`FS_IOC_GET_ENCRYPTION_KEY_STATUS`

`nilkeyd fscrypt lock [--dir <path>]` reads each target directory's policy with
`FS_IOC_GET_ENCRYPTION_POLICY_EX`, takes the 16-byte v2 identifier, and calls
`FS_IOC_REMOVE_ENCRYPTION_KEY` with `FSCRYPT_KEY_SPEC_TYPE_IDENTIFIER`. It then
re-reads the key's presence with `FS_IOC_GET_ENCRYPTION_KEY_STATUS`.

No PIN or master key is needed: the identifier comes from the directory's own
policy, and locking must work while the device is locked. If another keyring
user still claims the key (`FSCRYPT_KEY_REMOVAL_STATUS_FLAG_OTHER_USERS`), the
call is retried with `..._ALL_USERS` (same `CAP_SYS_ADMIN` requirement).

`KEYCTL_INVALIDATE` was rejected: it requires locating the keyring entry the
kernel created (a `fscrypt-provisioning` key whose description/ownership is
kernel-internal), and invalidating an entry is not the fscrypt lifecycle the
kernel documents for this. The remove ioctl is the supported operation and has
a per-key status call to verify it.

### 2. `FILES_BUSY` means "not locked", not "evicted with a warning"

The ioctl can return 0 while keeping the key because inodes are still open. The
result type exposes four states:

- `Evicted` — key gone, `GET_KEY_STATUS` says `ABSENT`;
- `AlreadyLocked` — key was already absent (`ENOKEY` or `ABSENT`), no change;
- `NotEncrypted` — no v2 policy / no fscrypt support, no key to evict;
- `StillResident` — `FILES_BUSY`/`OTHER_USERS`/`EBUSY`, or a 0 return with the
  key still present. Data is **not** locked.

`StillResident` makes the CLI exit 1 and prints the reason. The kernel reports
`FILES_BUSY` as a flag, not a count; the CLI also does a best-effort
`/proc/<pid>/fd` scan and labels the number it finds as such, rather than
inventing a file count.

### 3. Issue the ioctls from the filesystem mount root

The probe found this the hard way: calling `FS_IOC_REMOVE_ENCRYPTION_KEY` from
a descriptor on the *target directory* makes the kernel report `FILES_BUSY`,
because that open directory inode itself uses the key (the console said
`1 inode(s) still busy ... including ino 13`). `nilkeyd` therefore reads the
policy from the target, closes that descriptor, resolves the filesystem mount
point from `/proc/self/mountinfo`, and issues the key ioctls from the mount
root (same superblock ⇒ same fscrypt keyring, normally unencrypted). If
mountinfo is unavailable it falls back to the target directory and reports
`FILES_BUSY` honestly instead of pretending to have locked.

### 4. A full lock also removes the tmpfs master-key copy

`nilshell` unwraps the master key to `/run/nilos/master.key` at unlock
(mode 0600, tmpfs). Evicting the kernel key while that copy remains would let
root re-add the key with no PIN. After a lock of the **default** target list,
`nilkeyd fscrypt lock` overwrites and unlinks that file (idempotent: absent is
fine). With a custom `--dir` subset the file is left alone (and the command
prints that it was left in place when the file exists), because other
directories' keys may still be resident and `status` would otherwise claim the
device is locked.

### 5. Shell wiring: explicit lock only

`nilshell` calls `nilkeyd fscrypt lock` on the explicit lock action (Home
`l`/`lock`). If eviction fails, the lock screen prints the reason ("key still
resident … data NOT locked") instead of implying the data is protected.

The shell deliberately does **not** evict on screen-off: there is no screen-off
event in the product shell, and evicting while apps still hold files would
either fail with `FILES_BUSY` or break a running app mid-session. There is also
no suspend hook in the product shell today; when one is added it should lock the
same way *after* apps have been frozen/stopped. That is recorded here as a
follow-up, not a current behaviour.

## Validation

`build/fscrypt-probe.py` boots the pinned Alpine kernel (fscrypt v2 enabled)
with a real ext4 `-O encrypt` virtio disk and runs the actual musl `nilkeyd`:

```
PROBE: kernel fscrypt ADD_KEY OK
PROBE: nilkeyd init -> exit 0
PROBE: nilkeyd fscrypt -> exit 0
PROBE: different key refused (no false success)
PROBE: LOCKED without key (expected)
PROBE: wrong PIN refused, data still locked
PROBE: UNLOCKED and read the encrypted file
PROBE: nilkeyd fscrypt lock /data/user -> exit 1      # a file is still open
PROBE: lock while a file is open reports the key is still resident
PROBE: nilkeyd fscrypt lock /data/user -> exit 0
PROBE: LOCKED (key evicted); read denied (No such file or directory)
PROBE: nilkeyd fscrypt lock /data/user -> exit 0      # idempotent
PROBE: lock is idempotent (already locked, no change)
PROBE: nilkeyd fscrypt -> exit 1                      # wrong PIN after eviction
PROBE: wrong PIN refused after eviction
PROBE: nilkeyd fscrypt -> exit 0
PROBE: UNLOCKED after eviction and read the file
PROBE: READY fscrypt v2 eviction/idempotence/unlock verified
```

A second disk runs the two-boot phase with the default `/data/nilos` paths and
now also locks the default target list after the reboot unlock, then re-unlocks:

```
PROBE: LOCKED after reboot (expected)
PROBE: nilkeyd fscrypt (defaults) -> exit 0
PROBE: nilkeyd fscrypt lock (defaults) -> exit 0
PROBE: LOCKED (key evicted) after default-path lock
PROBE: nilkeyd fscrypt (defaults) -> exit 0
PROBE: READY fscrypt reboot-verify phase (PIN + persistent secret, lock + unlock)
```

The harness only prints `[PASS]` when those lock lines are present, so a key
that stayed resident cannot be mistaken for a passing run.

A note the probe made visible: on ext4 a lookup of an encrypted name without
the key fails with `ENOENT` (the directory reads as empty because the filenames
themselves are encrypted), not `ENOKEY`. The probe accepts
`ENOENT`/`ENOKEY`/`EACCES` as "read denied"; the subsequent re-unlock proves the
file was hidden, not deleted.

## Consequences and limitations

- **Files open at lock time block eviction.** The kernel keeps the whole key,
  not just the handles, so the command reports failure. The shell surfaces it.
  This is honest, not a partially locked state.
- **Not a TEE.** A compromised kernel/root can read the key from RAM before the
  lock or re-derive it from `/data/nilos/device.secret` + a captured PIN. Key
  eviction defends against "device is locked, data should not be readable"; it
  is not protection against a rooted OS.
- **v1 policies are refused.** The lock path only understands
  `FSCRYPT_POLICY_V2`; a v1/unknown policy is reported as a failure instead of
  guessing which key to remove. `nilkeyd` never creates v1 policies.
- **No suspend integration yet.** Only the explicit lock action is wired; see
  Decision 5.
- **Existing plaintext and per-UID homes are unchanged.** ADR-0019's limits
  (new files only, `/data/user/<uid>` migration missing, some legacy `/data`
  paths unencrypted) still apply.
- **No physical device** has run this; the proof is the pinned QEMU kernel and
  the musl binary.

## Revisit triggers

- A suspend/resume implementation exists that can stop apps before lock.
- Per-app homes (`/data/user/<uid>`) make the target list the real app storage.
- A TEE/StrongBox-backed device secret replaces the 0400 file.
- A migration tool for existing plaintext changes when policies can be applied.
