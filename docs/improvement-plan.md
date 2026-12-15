# Onuron OS — Deep Improvement Plan

> **Status:** Living document. Last updated 2026-12-10 after the SELinux
> enforcing-boot, native-app-domain, and UI 3.0 passes, and the maintainer's
> re-sequencing of the remaining work (see §10).
>
> **Honest summary:** Onuron OS is a functional prototype with real
> cryptographic package verification (including HTTPS retrieval and safe
> extraction), a supervised init with a recovery path, a namespace sandbox with
> a permission model, peer-credential IPC authorization, fscrypt-based
> encryption at rest, signed A/B system updates, a deterministic initramfs
> build, a working UI shell (UI 3.0 tokens/glass in the simulator, ADR-0042), a
> **two-phase QEMU disk-persistence test**, and an **SELinux-enforcing QEMU
> boot**: all 33 supervised services in their own domains, nine activation
> sockets answering framed Ping/Pong, the confined shell reaching
> powerd/netd/nilbus/notifyd, and a signed `.nilax` app running as
> `nilos_app_t` with an isolated uid — zero AVC denials, gated in CI. The
> x86_64 Linux musl CI suite, the automated QEMU boot smoke test, and the
> x86_64 **and** aarch64 QEMU matrix are **GREEN IN CI**. Physical phone
> targets remain **PLANNED / NOT RUN**: no subsystem is hardware-validated.
> This plan orders the remaining work by risk and dependency so that each phase
> produces a verifiable improvement rather than a claim. Implemented, tested
> and hardware-validated are reported as three separate axes
> (`docs/maturity.toml`); they are never merged.


---

## 1. How to read this plan

Every item below has four fields:

| Field | Meaning |
|---|---|
| **Goal** | The observable behaviour that must exist when the item is done |
| **Why now** | The risk or dependency that makes this the correct next step |
| **Done when** | Concrete, testable acceptance criteria |
| **Risks** | What could go wrong and how to detect it early |

Work proceeds in phases. A phase is only complete when its "Done when"
criteria pass on the target platform, not just on a Windows dev host.

Every item is additionally tracked on three separate axes, mirroring
`docs/maturity.toml`:

- **Implemented** — the code exists, at a stated tier
  (production / functional-prototype / experimental / stub / not-implemented);
- **Tested** — `qemu` (a QEMU boot harness exercises it), `automated`
  (cargo/python tests under the item's evidence paths, including the
  `nilsim --selftest` walkthrough), or `not-run`;
- **Hardware validated** — `validated` only with a physical-device log;
  `qemu-only` and `not-validated` are the honest values everywhere today.

An item can be implemented and automated-tested while its integration is
simulated and its hardware is unvalidated. None of the three implies another.

---

## 2. Phase A — Make the current code trustworthy

The code that exists must be correct before more is built on top of it.

### A1. Linux-target CI must actually run

> **Status note (2026-12-14):** The rationale and acceptance list below are the
> original gate definition. The later baseline in `docs/development-plan.md`
> (§2, recorded 2026-12-09/10) and the immediate-action note in §10 below report
> x86_64 + aarch64 QEMU CI green, so the statement that the workflow "has not
> been observed passing" is historical and superseded. This workspace review
> did not rerun CI. The specific negative-control check (a deliberately failing
> test must make CI red) is not separately evidenced in the current status docs;
> confirm it before treating that sub-check as closed.

- **Goal:** Every push builds for `x86_64-unknown-linux-musl`, runs the full
  test suite, packages the initramfs, and boots it under QEMU.
- **Original rationale:** All verification at the time was on Windows. Linux-only code
  (`unshare`, `flock`, `chroot`, sysfs parsing, musl linking) had not yet
  executed. This rationale is superseded by the later QEMU CI evidence above.
- **Done when:**
  - The workflow is green on a clean runner.
  - `cargo test --workspace --all-targets` passes under the musl target.
  - `python3 build/qemu-smoke.py` reports `nilinit` boot completion.
  - A deliberately failing test turns the workflow red (proves the gate works).
- **Risks:** musl linking failures, missing `qemu-system-x86_64` in the
  runner image, kernel download flakiness. Mitigate by pinning the kernel
  URL and caching it.

### A2. Service crash/restart tests ✅ DONE

- **Goal:** Prove that `nilinit` restarts a crashing service with backoff and
  that a healthy service's backoff resets.
- **Why now:** The restart logic (`nilinit/src/supervisor.rs`) is pure and
  unit-tested, but the *integration* — a real child process dying and being
  respawned by PID 1 — is untested.
- **Done when:**
  - A test spawns a service that exits immediately, asserts it is restarted
    at least N times, and asserts the delay between restarts grows.
  - A test spawns a service that stays up past the 60 s healthy threshold and
    asserts the backoff counter resets.
  - A malformed `exec` line in `services.toml` produces a logged warning and
    does not panic PID 1.
- **Risks:** Timing-sensitive tests. Use injected clocks or generous margins
  rather than exact sleeps.
- **Status:** Implemented. The supervision loop was extracted into a testable
  `Supervisor` struct (`nilinit/src/supervisor.rs`) and covered by integration
  tests that spawn real child processes: crash/restart with backoff, no-respawn
  for `restart = "never"`, malformed exec handling, shutdown, and healthy-uptime
  backoff reset. All 8 tests pass.

### A3. Persistent-data validation

- **Goal:** Boot with a pre-populated `/data` image and assert that OOBE state,
  PIN hash, contacts, and SMS threads survive a reboot.
- **Why now:** `nilinit` mounts `/data` and falls back to tmpfs when no disk
  is present. Nothing verifies that data written in one boot is readable in
  the next.
- **Done when:**
  - A QEMU run writes state, shuts down, reboots from the same disk, and the
    shell reports the same user name, PIN acceptance, and SMS threads.
  - Corrupting the disk image produces a logged warning, not a silent tmpfs
    fallback that looks like success.
- **Risks:** ext4 tooling in the runner. Use `mkdisk.py` to build the image
  and `debugfs` or a small Rust reader to inspect it.
- **Status:** **Proven in CI.** `build/qemu-persistence-test.py` boots QEMU
  twice against the same real ext filesystem disk: the first boot writes a
  marker under `/data` and syncs, the second boot reads it back and asserts the
  bytes match exactly. The x86_64 **and** aarch64 QEMU jobs in
  `.github/workflows/linux-qemu.yml` are green with this test enabled. The
  older `build/persistent-data-test.py` + `build/mkdisk.py` harness remains as
  the on-host substrate. **The corrupt-image path is also proven:** a garbage
  disk now boots through `build/qemu-recovery-test.py` (phase "corrupt"), which
  fails the build unless nilinit logs the loud `CORRUPT DISK DETECTED` warning,
  refuses the silent "no persistent disk" fallback, still reaches
  `Onuron OS boot completed` on the emergency tmpfs, and observes zero IPC
  policy denials on the way up.

### A4. Recovery boot path

- **Goal:** A `recovery` kernel command line (or failed-boot counter) drops
  into a minimal recovery shell instead of the normal UI.
- **Why now:** There is currently no way to recover a device whose `/data` is
  corrupt or whose boot count is exceeded. `nilrecovery` exists as a binary
  but is not wired into the boot flow.
- **Done when:**
  - Booting with `onuron.recovery=1` starts `nilrecovery` instead of the
    normal shell.
  - Three consecutive failed boots (tracked via a counter file on `/data`)
    automatically enter recovery.
  - Recovery can reformat `/data` only after an explicit confirmation.
- **Risks:** A recovery path that is too easy to trigger bricks the device;
  too hard and it is useless. Require both a counter and an explicit flag.
- **Status:** Implemented. `nilinit/src/recovery.rs` holds the pure decision
  logic (`plan_boot`, `recovery_requested`, `parse_boot_count`) with 6 unit
  tests; `nilinit/src/main.rs` increments `/data/system/boot_count` at boot
  start, enters recovery at `MAX_FAILED_BOOTS = 3`, and clears the counter only
  after `nilinit` reports boot completion. `runtime/nilrt/src/bin/nilrecovery.rs`
  now runs a real menu whose factory-reset path requires typing `YES`, then
  unmounts and reformats a real block device (falling back to removing `/data`
  contents for tmpfs); it has unit tests. **Exercised under QEMU in CI:**
  `build/qemu-recovery-test.py` proves all triggers on live boots — the
  explicit `onuron.recovery=1` flag, the failed-boot counter (a real ext4 disk
  seeded with `/data/system/boot_count = 2`), a factory reset confirmed with
  `YES` (in-place wipe — see below), a post-reset boot that mounts the same
  disk normally (the recovery loop is broken and the disk is not bricked), and
  the corrupt-`/data` case. The harness also caught and fixed a shipping bug:
  `nilrecovery` was missing from the mkinitramfs bins list, so the recovery
  menu was unreachable on built images. **Honest limitation:** the image does
  not ship `mkfs.ext4`, so factory reset on a real block device remounts it
  and removes the contents in place, clearing the failed-boot counter; the
  reset is reported as failed when the device cannot be remounted, rather than
  silently leaving user data in place.

---

## 3. Phase B — Close the package-distribution gap

The local installer is solid. What remains is getting packages *onto* the
device safely.

### B1. Safe archive extraction ✅ DONE

- **Goal:** Accept a `.nilax` archive (tar or zip) and extract it into a
  staging directory without path traversal, symlink escapes, or zip bombs.
- **Why now:** `install <directory>` trusts a pre-extracted directory. Real
  distribution will use archives, and archive extraction is a historically
  bug-prone area (Zip Slip, symlink races).
- **Done when:**
  - `extract <archive> <dest>` rejects entries containing `..`, absolute
    paths, and symlinks pointing outside the destination.
  - A decompression bomb (highly compressible payload) is rejected via an
    uncompressed-size cap checked *during* extraction, not after.
  - Extraction is atomic: either the whole archive lands in staging or
    nothing does.
  - Tests include a malicious tar with `../../etc/passwd`, a symlink escape,
    and a zip bomb.
- **Risks:** Platform differences in tar/zip handling. Prefer a pure-Rust
  crate (`tar`, `zip`) over shelling out to system tools.
- **Status:** Implemented in `pkg/nilpkg/src/extract.rs`. Covers tar and zip,
  path traversal, absolute paths, symlinks, non-regular files, per-file and
  total size caps, and format auto-detection by magic bytes. 7 tests pass,
  including raw-byte malicious tar entries that bypass the tar crate's own
  validation.

### B2. Remote retrieval over HTTPS ✅ DONE

- **Goal:** `nilpkg fetch <url>` downloads a package over TLS, verifies the
  publisher signature, and installs it.
- **Why now:** Without retrieval, every package must be side-loaded, which is
  not a distribution channel.
- **Done when:**
  - TLS certificate validation is on by default with no override flag.
  - The downloaded archive's SHA-256 is checked against the manifest before
  extraction.
  - A failed download leaves no partial package on disk.
  - A test serves a local HTTPS fixture and asserts a tampered payload is
  rejected.
- **Risks:** Certificate pinning vs. CA trust. Start with the system trust
  store; add pinning later for the update channel.
- **Status:** Implemented in `pkg/nilpkg/src/lib.rs` (`fetch`/`install` over
  HTTPS) and exercised by the HTTPS fixture tests. TLS validation is on by
  default with no override; the downloaded archive's SHA-256 is checked against
  the signed manifest before extraction; a failed download leaves no partial
  package; tampered payloads and untrusted publishers are rejected. The local
  test uses a self-signed fixture served over loopback; CA pinning for the real
  update channel is still future work.

### B3. Publisher key management ✅ DONE

- **Goal:** `nilpkg trust <keyfile>` and `nilpkg revoke <keyfile>` manage the
  trust store, and `keygen` encrypts the private key at rest.
- **Why now:** Trust is currently a manual file copy into
  `/etc/onuron/keys/trusted/`. Private keys are written in cleartext.
- **Done when:**
  - `trust` verifies the file is a valid 32-byte Ed25519 public key before
    adding it.
  - `revoke` moves a key to `revoked/` and is immediately effective.
  - `keygen` prompts for a passphrase and encrypts the private key (e.g.
    age, or NaCl secretbox with a scrypt-derived key).
  - A test asserts an encrypted key cannot be used without the passphrase.
- **Risks:** Losing the only trusted key bricks all future installs. Keep a
  recovery mechanism (a factory key in the image) and document it.
- **Status:** Implemented in `pkg/nilpkg/src/keymgmt.rs`. `keygen` now prompts
  for a passphrase and writes an encrypted private key (`enc1$salt$tag$ciphertext`
  with a SHA-256-derived key and authentication tag). `trust` validates and adds
  a public key to `trusted/`; `revoke` moves it to `revoked/`. 5 tests pass,
  including wrong-passphrase and tamper detection.

---

## 4. Phase C — Security hardening

### C1. IPC authorization audit

- **Goal:** Every Unix socket the system opens (`/run/nilos/*.sock`,
  `/run/onuron/*.sock`) has an explicit authorization check.
- **Why now:** `nilbus`, `notifyd`, `nilimed`, `nilttsd`, and `nilandroidd`
  all open sockets. None currently verify that the caller is allowed to
  connect. A local unprivileged process could otherwise send notifications,
  inject text, or talk to the Android bridge.
- **Done when:**
  - Each socket records its peer's UID/GID (via `SO_PEERCRED` on Unix).
  - A policy file maps UID → allowed services.
  - Tests connect as an unprivileged user and assert denial.
- **Risks:** Breaking legitimate services. Run the audit on a live QEMU boot
  and fix denials found in practice.
- **Status:** Implemented in `runtime/nilsd/src/auth.rs` with a policy file at
  `etc/nilos/ipc-policy.toml`. Daemon sockets (`notifyd`, `nilimed`,
  `nilandroidd`, `nilkeyd`, `softbus`, the Android agent) record the peer UID
  via `SO_PEERCRED` and check it against the UID→service policy before serving;
  unknown peers/services are denied. The decision logic is unit-tested.
  **The live-boot acceptance step is wired into CI:** `build/qemu-recovery-test.py`
  scans the full-boot console output for `nilsd:auth] denied` lines and fails
  the build if any legitimate service is denied while the system boots to
  completion (phases "corrupt" and "reboot"). A denial observed there is a real
  policy finding to fix, not a harness error.
  **Reconciled 2026-12-10 (development-plan P0-1):** server-side authorization
  is complete for every socket in `etc/nilos/ipc-policy.toml` (24 services,
  including the nine converted daemons; `nilupd` root-only). Typed clients
  exist for power/net/auth/notify/audio/camera/bus/android; typed clients for
  the remaining daemons are still open (P0-1.4b). Socket activation covers
  nine services; the always-on daemons (`clipd`, `authd`, `nilsr`, `nilstore`,
  `dnsd`, `niltrace`, `backupd`, `mediad`, …) bind their own sockets and the
  activation decision is still open (P0-1.5). The app-facing gap is tracked
  separately as P0-1.6: a sandboxed app has no `/run` view and a per-app uid
  the policy does not list, so app→service IPC needs a broker (granted
  permission, per-app uid acceptance, socket visibility) plus matching
  SELinux `connectto` rules. **Update 2026-12-10:** the broker's first slice
  is implemented (ADR-0044 as amended, P0-1.6): `power.read`→powerd and `network.state`→netd read-only for broker peers (no wakelocks, no wifi scans), plus `notify.post`→notifyd where the daemon attributes the post from the grant file instead of trusting the client's claimed app, with launcher-issued
  per-uid grants enforced by nilsd at accept, boot-proven granted/denied
  with zero AVCs (`--require-app-ipc`). Further rows are per-service work.

### C2. Sandbox escape-resistance review

- **Goal:** An independent review of `runtime/nilrt/src/sandbox.rs` against
  known escape techniques.
- **Why now:** The sandbox has the right primitives (`unshare`, `chroot` +
  `chdir("/")`, `setgroups`, private mounts) but has never been attacked.
- **Done when:**
  - A review checks: CWD handling after `chroot`, `/proc` and `/sys` mounts
    inside the sandbox, `ptrace` access from outside, device-node access, and
  mount-propagation leaks.
  - Each finding has a test that fails before the fix and passes after.
- **Risks:** Some escapes require kernel features that cannot be disabled
  (e.g. `ptrace` of a sibling). Document these as accepted risks with
  mitigations rather than pretending they are fixed.
- **Status:** Implemented and **adversarially verified** (ADR-0018).
  `sandbox.rs` performs all privileged setup in the forked child's `pre_exec`:
  a fresh `procfs` after `CLONE_NEWPID`, a private `/tmp`, a hidden read-only
  `/sys`, and a private non-executable `/dev/shm`. The mount plan is pure and
  unit-tested (`plan_sandbox_mounts`, 6 tests). The new attack harness
  (`runtime/nilrt/src/bin/nilrt-sandbox-attack.rs` +
  `build/sandbox-attack-test.py`, run as root in CI; exit 77 without root)
  probes from inside a real sandbox: host PIDs invisible, `/sys` empty, no
  `/tmp` or `/dev/shm` host residue, old root unreachable at
  `/.nilrt-old-root`, uid/gid drop, NoNewPrivs, seccomp filter mode, read-only
  root, masked denied device, no host network without the permission, and a
  positive network-permission control. It found four real defects on first run:
  the old root was never detached (stale pre-pivot path + ignored `umount2`
  error, so the host root stayed reachable), `/dev/shm` was the host's, the
  x86_64 seccomp allowlist lacked `arch_prctl(ARCH_SET_FS)` (every dynamically
  linked strict app died with glibc "Cannot allocate TLS block"), and failed
  `/sys`/device masks or `PR_SET_NO_NEW_PRIVS` were not fatal. The first two and
  the masks were fail-open; the seccomp omission was a false denial. All four
  are fixed (three fail-closed, one allowlist addition); each was confirmed by
  temporarily restoring the defect and watching the harness fail. **Accepted risks, documented in the
  module header:** same-UID `ptrace` without a user namespace or LSM (mitigated
  by per-app UIDs / SELinux), device-node access without a devices cgroup
  (mitigated by the E2 masking plan), and kernel namespace bugs. The documented
  `CI=true` / `NILRT_ALLOW_INSECURE_DEV=1` dev fallback is unchanged; the
  harness proves that, without it, an unprivileged strict launch fails closed.

### C3. Verified boot and signed updates

- **Goal:** The boot chain verifies each stage's signature, and system
  updates are signed and applied atomically.
- **Why now:** There is no integrity protection below the userspace. A
  modified kernel or initramfs is accepted silently.
- **Done when:**
  - The kernel command line or a TPM-backed measure records the initramfs
  hash.
  - `nilupd` verifies an update signature against a trusted key before
  applying it.
  - An update that fails verification leaves the previous system bootable.
- **Risks:** This is the largest remaining item. Scope it to initramfs
  signing first; full measured boot is a follow-up.
- **Status:** Update-signing side implemented in `services/nilupd` (lib + CLI):
  a signed update image is verified (streamed SHA-256 + size + Ed25519 over the
  canonical manifest + trusted/revoked publisher) before anything is written,
  then applied to the inactive A/B slot with a durable journal + atomic pointer
  flip, and recoverable after an interrupted apply. Tests cover valid apply,
  tampered payload, untrusted publisher, a running-image-hash replay guard,
  crash recovery, and reversible rollback. **Not implemented:** a hardware-rooted
  measured boot / TPM attestation of the kernel or initramfs. The "running image
  hash" is a locally maintained marker, not a bootloader measurement; this is an
  update trust anchor, not verified boot. Documented as such in code and docs.

### C4. Encryption at rest

- **Goal:** `/data` is encrypted with a key derived from the device PIN plus
  a hardware-bound secret.
- **Why now:** The PIN is now hashed properly, but `/data` contents
  (contacts, SMS, app data) are plaintext on disk.
- **Done when:**
  - `nilkeyd` derives a fscrypt v2 policy key from the PIN hash and a
  per-device secret stored in a TPM or a file with `0o400` permissions.
  - A wrong PIN cannot decrypt `/data`.
  - Changing the PIN rewraps the key without re-encrypting everything.
- **Risks:** Losing the device secret makes data unrecoverable. Document the
  recovery procedure explicitly.
- **Status:** Implemented end to end and **verified in QEMU** (ADR-0019).
  `nilkeyd` derives the fscrypt v2 key material from the PIN-unwrapped master
  key and the device secret, builds the kernel UAPI structures, and applies a
  v2 policy to the user-data directories. The handoff is deliberately at **PIN
  unlock**, not boot: the key is PIN-derived, `/data` mounts with user dirs
  locked, and `nilshell` runs `nilkeyd fscrypt` after OOBE PIN creation or a
  successful lockscreen verification. The dead boot-time request in
  `nilinit/src/fscrypt.rs` (wrong protocol, no PIN, socket not yet bound) was
  removed; nilinit now states plainly that encryption is deferred.
  `FS_IOC_GET_ENCRYPTION_POLICY_EX` makes re-application idempotent and
  key-aware: the same identifier succeeds, a different key or a v1 policy fails
  instead of reporting false success. `build/fscrypt-probe.py` boots the pinned
  kernel with a real ext4 `-O encrypt` virtio disk and drives the actual
  `nilkeyd` binary through init → apply → write → unmount/remount → wrong-PIN
  refusal → correct-PIN unlock → idempotent re-apply → different-key refusal;
  a second two-boot phase uses the default `/data/nilos` paths and proves the
  same PIN unlocks the file after a real reboot. That phase caught the default
  device secret living on `/metadata` (tmpfs), which regenerated every boot and
  made the persistent record undecryptable; it now lives at
  `/data/nilos/device.secret` (0400). It exits 77 if the kernel/filesystem
  lacks fscrypt. The ioctl encoding trap (`SET_ENCRYPTION_POLICY` uses the
  12-byte v1 encoding even for a v2 policy) was found by this harness.
  **Limits, documented in ADR-0019:** new files
  only (existing plaintext needs a factory reset/migration); the master key is
  unwrapped to `/run/nilos/master.key` (0600 tmpfs); the device secret is a
  plain 0400 file, not a TEE; not every legacy `/data` path is migrated; no
  physical device has run it. **Lock-time eviction is now implemented**
  (ADR-0023): `nilkeyd fscrypt lock` issues `FS_IOC_REMOVE_ENCRYPTION_KEY` for
  each target's own policy identifier (no PIN or master key needed), verifies
  the result with `FS_IOC_GET_ENCRYPTION_KEY_STATUS`, and reports
  `FILES_BUSY`/`OTHER_USERS` as "still resident / data NOT locked" with a
  non-zero exit instead of a false success; `ENOKEY`/absent is idempotent
  success. The explicit lock action in `nilshell` calls it and prints a warning
  on the lock screen if eviction fails; a successful unlock clears the warning
  and re-derives the key. `build/fscrypt-probe.py` now proves
  unlock → write → busy-lock refused → lock → read denied → idempotent lock →
  wrong PIN refused → correct PIN unlocks, plus a default-path lock before the
  reboot phase. Two findings: REMOVE issued while holding the target dir's fd
  reports `FILES_BUSY` on the dir inode itself (the ioctls run from the
  filesystem mount root), and on ext4 a locked lookup fails with `ENOENT`
  (encrypted names are unresolvable) rather than `ENOKEY` — the probe accepts
  `ENOENT`/`ENOKEY`/`EACCES` and the re-unlock proves the file was hidden, not
  deleted. A full default-target lock also scrubs `/run/nilos/master.key`.
  **PIN and key wrapping (ADR-0027).** The device PIN moved from iterated
  SHA-256 to Argon2id (`v2$argon2id$m=19456,t=2,p=1$…`), `nilkeyd` records
  name their KDF so old PBKDF2 records still unwrap and migrate on the next
  successful unlock, and `nilpkg` writes `enc4$` (ChaCha20-Poly1305, header
  bound as AAD) while still decrypting `enc3$`/`enc2$` read-only. Parameters are
  bounds-checked before derivation and the RFC 9106 vector is a test, so this is
  not merely self-consistent. A 4–8 digit PIN is
  still at most 10^8 candidates and there is no TEE; Argon2id raises cost, it
  does not make the PIN strong. The backoff is process-local and only the
  lockscreen uses it.
  **Still not done:** TEE-backed secret, suspend/screen-off eviction (no
  product suspend hook; an app may hold files open), v1/unknown-policy
  eviction, and legacy plaintext migration.

### C5. SELinux enforcing boot and the native app domain

- **Goal:** The image labels itself, loads `policy.33`, switches to enforcing,
  runs every supervised service in its own domain, and runs an installed
  `.nilax` app confined in `nilos_app_t` — with zero AVCs.
- **Why now:** MAC is the layer that survives a compromised service; a policy
  that only compiles proves nothing.
- **Done when:**
  - The kernel contract probe is READY on a purpose-built kernel (the pinned
    Alpine kernel has no SELinux).
  - The QEMU boot reports 33/33 self-reported domains, nine Ping/Pong
    activation sockets, and the app line
    `APP: ctx=system_u:system_r:nilos_app_t` with an isolated uid.
  - A domain is observed (readiness marker), never assumed from source.
- **Risks:** `genfscon` does not relabel devtmpfs inodes created before load;
  `PR_SET_NO_NEW_PRIVS` needs the `nnp_nosuid_transition` capability or exec
  fails with EPERM and no AVC; PID 1's umask 077 must not make installed
  payloads unreadable to the app uid.
- **Status:** Implemented and **QEMU-proven** (ADR-0041, PR #61–#66;
  `build/qemu-selinux-test.py --require-zero-avc --require-domains
  --require-ipc --require-app`, CI gate `selinux-enforcing.yml`): 336 labels,
  `enforce=1`, 33 services active, zero AVC denials. Axes: Implemented =
  functional (policy + labeler + fail-closed nilinit boot order); Tested =
  `qemu`; Hardware validated = **no** (initramfs + `rootfstype=tmpfs` only).
  **Still open:** app→service IPC broker (P0-1.6), MCS/per-app categories
  (policy is `(mls false)`), offline labeling of a persistent device rootfs,
  per-service data types for `authd`/`crashd`/`logd`/`ntpd`, and removing the
  logged `onuron.selinux=off` bring-up opt-out from the release image.

---

## 5. Phase D — Hardware enablement

### D1. Named target board

- **Goal:** Pick one supported device (the OnePlus 6T per ADR-0007, or a QEMU virt machine) and
  make it the reference target.
- **Why now:** "Hardware support" is currently a collection of HAL traits
  with no device where they all work together.
- **Done when:**
  - The reference target boots to the lock screen.
  - Display, touch, and input work through the real HAL backends.
  - A hardware test matrix (display on/off, touch events, battery read,
    suspend/resume) runs in CI on QEMU and is documented for real hardware.
- **Risks:** Real hardware is unavailable in CI. Keep QEMU as the CI target
  and document manual steps for physical devices.
- **Status:** A reference target is now named in `docs/reference-board.md`:
  QEMU x86_64 as the primary CI target, QEMU aarch64 `-M virt` in the
  `aarch64-qemu` job, and the **OnePlus 6T (`fajita`, SDM845)** as the single
  physical candidate per ADR-0007 — explicit "candidate, not validated", with
  PinePhone references marked historical. The document records the real
  build/QEMU invocations from the repo and a hardware test matrix in which
  **no physical row is VALIDATED**. It states plainly that a trait or driver
  file existing is not evidence of hardware support.

### D2. Power and thermal management

- **Goal:** `powerd` and `thermald` act on real sysfs data and enforce
  safe behaviour on low battery and high temperature.
- **Why now:** Both daemons exist but have no tests against realistic data.
- **Done when:**
  - A battery below 5% triggers a warning and then a graceful shutdown.
  - A thermal zone above a threshold reduces performance and logs the event.
  - Tests feed synthetic sysfs trees and assert the daemon's response.
- **Risks:** Aggressive shutdown thresholds can brick a device that cannot
  charge. Make thresholds configurable and default conservatively.
- **Status:** Implemented as pure, unit-tested policy in `powerd` and
  `thermald` (14 tests total). `powerd` parses sysfs capacity/status, warns
  below 5%, and requests a graceful shutdown below a critical threshold while
  charging suppresses a power-off; `thermald` parses millidegree zones and
  requests throttling above a threshold, treating malformed/missing sensors as
  non-fatal. **Not yet done:** running against real hardware sysfs (QEMU has no
  battery) and the actual suspend/resume path (`/sys/power/state` is not yet
  written).

---

## 6. Phase E — Application platform

### E1. App lifecycle tests

- **Goal:** An app can be installed, launched, backgrounded, resumed, and
  uninstalled with its data surviving or being removed as documented.
- **Why now:** `nilrt-launch` and the sandbox exist, but no end-to-end test
  exercises the full lifecycle.
- **Done when:**
  - A test installs a package, launches it through the sandbox, writes data,
  kills the process, relaunches, and asserts the data persisted.
  - Uninstalling removes the app directory and its data.
  - A crash mid-launch leaves no staging residue.
- **Risks:** Lifecycle bugs that only appear under memory pressure. Add a
  test that launches with a reduced memory limit.
- **Status:** Implemented in `runtime/nilrt/src/lifecycle.rs` with an
  end-to-end integration test (`runtime/nilrt/tests/lifecycle.rs`): it installs
  a signed package via `nilpkg`, launches it through the sandbox, writes state,
  relaunches and observes persistence, then uninstalls and asserts the app dir
  and data are gone. A second test asserts an aborted launch and a failed
  install leave no staging residue. `LaunchSpec::memory_limit_bytes` applies
  `RLIMIT_AS` in the child; `runtime/nilrt/tests/memory_limit.rs` proves a 1 GiB
  reservation under a 256 MiB limit is reported as denied rather than killing
  the launcher. Background/resume is implemented through a dedicated
  `nilrt-sandbox-helper` process (ADR-0020): `lifecycle::launch_background`
  returns a `SandboxedChild`; the helper does the unshare/mount and reports the
  app pid over a pipe, so the supervisor's `/proc`/`/tmp`/`/sys` stay intact.
  `suspend`/`resume` send `SIGSTOP`/`SIGCONT` to the app's process group, and
  `kill`/`wait`/`Drop` reap the helper. `runtime/nilrt/tests/background.rs`
  proves the heartbeat stops while suspended, resumes, survives the kill, and
  that the parent still has its own `/proc`. It passes in the real namespace
  path (root) and the documented CI fallback. **Not yet done:** wiring
  background apps into the shell/recents UI, and a cgroup OOM-pressure test
  (the memory proof uses `RLIMIT_AS`).

### E2. Permission enforcement

- **Goal:** The sandbox denies access to resources the app's manifest does
  not list.
- **Why now:** The manifest has a `permissions` field and an allowlist, but
  nothing enforces it at runtime.
- **Done when:**
  - An app without `camera` cannot open `/dev/video0`.
  - An app without `storage.write` cannot write outside its data directory.
  - A test asserts each denied access.
- **Risks:** Over-blocking breaks legitimate apps. Ship with a permissive
  default and a strict mode, then tighten.
- **Status:** Implemented, with **two layers** (ADR-0022). `runtime/nilrt/src/permissions.rs`
  holds the pure policy (`check_app_permissions`, `AppPolicy::check_path`,
  `check_mediated_path`, `plan_restrictions`) with tests proving a camera-less
  app is denied `/dev/video0`, an app without `storage.write` is denied writes
  outside its data dir, and traversal (`<data>/../secret`) is not treated as
  app-private. `nilrt-launch` resolves *granted* (not merely requested)
  permissions from the broker and enables strict enforcement by default for
  installed apps; `sandbox.rs` still applies the mount plan (mask device nodes
  with `/dev/null`, remount the root read-only) as defence in depth.
  **Race-free mediation is now the primary layer:** `runtime/nilrt/src/notify.rs`
  installs a seccomp filter with `SECCOMP_FILTER_FLAG_NEW_LISTENER` and a
  supervisor thread that resolves the target from the app's dirfd/cwd
  (`/proc/<pid>/fd`, `/proc/<pid>/cwd`, symlinks, `..` clamping), consults the
  app's granted permissions, and answers allow/`-EACCES`. It mediates both
  legacy and `*at` forms of `open`, `creat`, `openat`, `openat2`, `unlink`,
  `unlinkat`, `mkdir`, `mkdirat`, `rmdir`, `rename`, `renameat`, `renameat2`
  and `truncate` — a filter without a listener gets `EPERM`, never an implicit
  allow. Unsupported kernel, missing listener, broken fd hand-off or any path
  resolution failure fails closed (strict launch aborts). The root-only
  integration test proves device-open/outside-write/symlink-escape/proc-self-root
  all return `EACCES` while a data-dir write succeeds, and the attack harness
  gained a `notify-race` case that creates the denied device entry *after* the
  mount plan is applied and is still denied (6/6 cases pass). **Open allow is
  now race-free:** `open`/`openat`/`creat` are answered with
  `SECCOMP_IOCTL_NOTIF_ADDFD` after the supervisor opens the already-resolved
  path under `/proc/<pid>/root` with the app's fsuid/fsgid; a symlink swapped
  after the check cannot redirect it (unit test opens the resolved path after a
  swap). `CONTINUE` remains only as a fallback for `openat2`, `O_PATH`/
  `O_TMPFILE`, `/proc`/`/sys`, the non-open operations (`unlink`/`rename`/
  `mkdir`/`truncate`), and kernels without `ADDFD` (logged once); those fallback
  paths are still re-lookup racy, and denials never are. **Limits:** the real
  namespace tests use the no-rootfs sandbox (a mediated `pivot_root` rootfs app
  has not been booted); the arm64 syscall table is compiled out on this host;
  `openat2`/`renameat2` argument handling is classifier-tested only; the
  `CI=true`/`NILRT_ALLOW_INSECURE_DEV=1` dev fallback stays unmediated and logs
  a warning, while strict without it still refuses to run. Default is permissive
  for non-installed dev payloads.

### E3. Simulated vs. real hardware labelling ✅ DONE

- **Goal:** Every UI screen that shows simulated data is labelled as such,
  and the README maturity table matches reality.
- **Why now:** The phone app shows "(simulated)" but the SoftBus and Android
  screens present fabricated state without any label. This has already
  caused overclaiming.
- **Done when:**
  - Each simulated screen has a visible "SIMULATED" badge.
  - The README maturity table is regenerated from a script that checks for
    the badge, so it cannot drift.
- **Risks:** Labelling is easy to forget. Make it part of the UI review
  checklist.
- **Status:** Implemented. `shell/src/simulated.rs` is the single registry of
  simulated screens; `docs/maturity.toml` is the source of truth; and
  `build/gen-maturity.py` regenerates the README maturity table and fails
  (`--check`) if the README drifts or a simulated screen lacks its badge. 12
  Python tests cover the generator, including a check that the checked-in README
  is fresh. The drift check is wired into `.github/workflows/code-quality.yml`.
  The ledger also carries `integration` (`real`/`simulated`/`ui-only`/`none`)
  and `hardware` (`validated`/`not-validated`/`qemu-only`/`none`) axes, so
  "implemented, UI simulated, hardware not validated" is expressible without
  inflating the implementation tier. On the HAL side the runtime now reports
  `HalValue::Available/Simulated/Unavailable`; a placeholder is never
  `Available` (ADR-0028).

### E4. Shell UI 3.0 (simulator) and the hardware-presenter budget

- **Goal:** The 3.0 token/glass/pulse-pill/circular-keypad design system
  renders in the simulator shell on the existing control ids, and a future
  hardware presenter has an explicit performance budget instead of inheriting
  simulator costs by accident.
- **Why now:** ADR-0042 adopted the token/primitive layer and rejected the
  draft's per-app renderers (fabricated state, dropped features, unhandled
  ids). The simulator pays two glow blends per frame and ~4× pixel work for
  2× supersampling — fine on a desktop, a design input for the panel path.
- **Done when:**
  - `nilsim --selftest` passes 37/37 with 2129 taps handled through the single
    `shell_tap` dispatcher across all three palettes (every registered
    control handled in every palette, by construction).
  - Tokens match `etc/nilos/design-tokens.json` values that pass WCAG
    measurement (light accent `#8A5B12` 5.20:1, not the draft's 4.35:1 step),
    enforced by an automatic Rust↔JSON consistency test
    (`rust_tokens_match_design_tokens_json` in `nilsim/src/ui.rs`): all five
    palette sets (105 color fields) plus the canvas metrics must agree, so
    the two token copies cannot silently fork.
  - The hardware presenter budget (damage-limited redraw, glow wash baked
    into the background surface, SSAA off unless bandwidth measurement
    justifies it, eventfd wake not polling) is written in
    `docs/development-plan.md` P1-6.5 and `docs/architecture.md` §5 — as a
    **target to measure on the 6T**, never as a result.
- **Risks:** Mistaking simulator polish for panel readiness; the walkthrough
  gate exists precisely so a pretty but unhandled control fails.
- **Status:** Implemented and **automated-tested in the simulator**
  (ADR-0042, PR #67). Hardware validated = **no**: no physical panel has run
  this chrome, and no frame-time/memory-bandwidth number is claimed.

---

## 7. Phase F — Release engineering

### F1. Reproducible images

- **Goal:** Building the same commit twice produces byte-identical images.
- **Why now:** The initramfs builder embeds a fixed mtime, which is good, but
  the kernel is downloaded and the disk image is built without reproducibility
  checks.
- **Done when:**
  - Two builds of the same commit produce identical `nilos.img` and
    initramfs hashes.
  - A CI job builds twice and compares hashes.
- **Risks:** Toolchain nondeterminism. Pin the toolchain version and document
  any remaining sources of variation.
- **Status:** Implemented and documented honestly in `docs/reproducibility.md`.
  The initramfs (`build/mkinitramfs.py`) uses deterministic newc metadata and
  gzip with `mtime=0`/no embedded filename, the synthetic disk image is
  byte-stable, and the **real ext4 image is now byte-stable too**:
  `mkdisk.build_real_image` pins the filesystem UUID, the directory hash seed,
  the block size, `SOURCE_DATE_EPOCH`/`E2FSPROGS_FAKE_TIME`, and stages
  `populate_dir` in sorted creation order with normalized mtime/ownership
  (`root_owner=0:0`). `build/check-reproducible.py` builds the initramfs, the
  synthetic image and (`--real-disk`) a real ext4 image twice and compares
  SHA-256; `build/test_reproducible.py` has 16 tests. Verified here on
  e2fsprogs 1.47.2 with two identical digests. **Kernel digest pinning is in
  place:** both `targets/qemu-x86_64/target.toml` and
  `targets/qemu-aarch64/target.toml` carry a `sha256`, and
  `mkinitramfs.ensure_kernel` verifies both a cached and a freshly downloaded
  kernel (refusing a mismatch). **Still not guaranteed:** a different e2fsprogs
  build may produce different ext4 bytes even with every input pinned, an
  unprivileged build keeps the invoking uid/gid instead of `0:0`, and Rust
  toolchain variation changes the binaries inside the initramfs. Those limits
  are stated in `docs/reproducibility.md`; the real-disk check reports
  `unsupported` rather than passing when `mke2fs` predates `-E hash_seed`.
  **Build output is gated:** `build.sh` now execs `build.py`, and
  `targets/*/target.toml` carries `[binaries] required/optional`. A missing or
  wrong-ELF-architecture required binary aborts before the kernel is downloaded,
  and `build_manifest.json` (schema 2) records per-binary `present`/`sha256`
  plus `not_run` verification statuses with a reason instead of the old
  `planned_smoke`/`not_implemented` strings. The legacy fajita ISO builder is
  archived under `archive/legacy-builds/` and the fake `build.ps1` is gone.

### F2. Signed updates with rollback

- **Goal:** `nilupd` downloads a signed update, verifies it, and applies it
  with the same crash-safety guarantees as `nilpkg upgrade`.
- **Why now:** `nilpkg` has a proven transaction model; `nilupd` is a stub.
  Reuse the journal + two-rename pattern.
- **Done when:**
  - An update is signed by a trusted key and rejected otherwise.
  - A power loss during update leaves the previous system bootable.
  - A test simulates interruption at each step and asserts recovery.
- **Risks:** Reusing the pattern without adapting it. The update payload is
  larger and may span multiple files; design for partial application.
- **Status:** Implemented in `services/nilupd` (lib + thin CLI), reusing
  nilpkg's durable-write/journal machinery. An update is accepted only if the
  image SHA-256/size and the Ed25519 manifest signature verify and the publisher
  is trusted (and not revoked); the previous slot is never touched until the new
  image is fully staged and fsynced, and the active slot is flipped with an
  atomic rename. `recover_pending` repairs an interrupted apply, and `rollback`
  restores the prior slot and is itself reversible. Tests cover valid apply,
  tamper, untrusted publisher, replay guard, crash recovery, and rollback.
  `services/nilupd/src/fetch.rs` additionally implements retrieval inside
  `nilupd` (`nilupd fetch`): HTTPS with TLS validation, bounded downloads,
  SHA-256/size + Ed25519 + publisher trust verification, and staging-residue
  cleanup. Its tests reject plain HTTP, fetch and apply over a loopback TLS
  fixture, and reject tampered, truncated, and untrusted updates. **Multi-file
  payloads are now implemented** in `services/nilupd/src/payload.rs` (ADR-0021):
  a versioned `payload.json` manifest lists every file's path/size/sha256/mode,
  is signed with the same Ed25519 scheme and trust store as the image manifest,
  and is applied by staging the whole tree, fsyncing each file and directory,
  re-hashing the staged tree, journaling, renaming the tree into the inactive
  slot, and only then flipping the active pointer. `recover_pending` discards a
  pre-flip staging tree, repairs a completed flip, and falls back to the previous
  complete slot if the active payload tree is incomplete; `rollback` re-hashes a
  payload tree before flipping. Path traversal, absolute paths, backslashes,
  duplicate/case-duplicate paths, unsupported format versions, unsafe modes,
  wrong target slot, stale base digest and downgrade index are rejected.
  **Power-cut matrix:** a test-only crash injector (`payload::crash`, compiled to
  a no-op outside `cfg(test)`) covers ten boundaries — after fetch, after
  manifest signature verification, mid-file write, after each file fsync, after
  the slot-dir fsync, after the journal write, before the tree rename, after the
  tree rename, after the active flip, and after the journal commit. Each case
  asserts recovery yields exactly the old or the new complete system, that
  journal/staging are cleared, and that a later apply and rollback still work.
  `nilupd apply`/`verify` auto-detect the layout; `apply-payload`/`verify-payload`
  are explicit. **Payload format v2** (ADR-0024) puts `mode`/`uid`/`gid` into the
  tree digest, applies ownership (root apply) and records the format version in
  slot metadata; v1 payloads still verify with their old digest. **v3**
  (ADR-0025) adds declared directories, directory modes/owners, and xattrs
  (`user.*`, `security.capability`, `system.posix_acl_*`) to the digest and the
  apply, with child-before-parent directory application and a hard failure when
  an xattr is refused. SELinux labels (`security.selinux`) remain out of scope
  until a policy exists. **A real
  power-cut matrix now runs in QEMU** (`build/qemu-powercut-test.py`): a guest
  applies the payload with the test-only `powercut` feature, halts at each of
  the ten durable boundaries, and the host SIGKILLs QEMU with `cache=none` so
  unsynced writes are actually lost; the next boot must show a complete active
  slot (old or new, never a mix). All ten boundaries pass. **Metadata (above)
  is implemented for v2/v3** — ownership, directory entries and declared
  xattrs (`user.*`, `security.capability`, `system.posix_acl_*`) round-trip
  and are in the digest. **Not done:** `security.selinux` label preservation
  (deliberately refused until device-rootfs labeling exists), and a power
  cut on physical hardware.

### F3. Endurance and soak testing

- **Goal:** The system runs for an extended period without leaking memory,
  file descriptors, or processes.
- **Why now:** Long-running bugs (leaks in the supervision loop, socket
  accumulation in daemons) are invisible to short tests.
- **Done when:**
  - A 24-hour QEMU soak run shows stable memory and process count.
  - A leak-detection test runs the supervision loop for 10,000 iterations.
- **Risks:** Soak tests are slow. Run them on a schedule, not on every push.
- **Status:** Harness implemented; a long run is still unobserved.
  `nilinit/src/supervisor.rs` has a bounded 10,000-iteration bookkeeping soak,
  and the QEMU path is now real: `nilinit/src/bin/nilsoak.rs` is started only
  when the kernel command line has `onuron.soak_secs=<n>`. It samples
  system-wide RSS, open descriptors and process count from `/proc`, prints
  `SOAK t=… rss_kb=… fds=… procs=…`, then powers the guest off.
  `build/qemu-soak.py` boots the normal initramfs, parses every sample, requires
  `SOAK DONE`, and fails on unbounded growth; CI runs a 45 s smoke on every
  push. `.github/workflows/soak.yml` runs a 4 h soak weekly and on dispatch
  (the GitHub-hosted runner limit is 6 h). **Not done:** the 24 h run itself —
  use `python3 build/qemu-soak.py --duration 86400 --interval 60` on a
  self-hosted runner. The short smoke uses loose bounds; only the long run is
  a real leak detector.

---

## 8. Sequencing and dependencies

```
A1 (CI) ──► A2, A3, A4 (boot confidence)
                 │
                 ▼
B1 (extraction) ──► B2 (retrieval) ──► B3 (key management)
                 │
                 ▼
C1 (IPC audit) ──► C2 (sandbox review) ──► C3 (verified boot) ──► C4 (encryption)
                 │
                 ▼
D1 (target board) ──► D2 (power/thermal)
                 │
                 ▼
E1 (lifecycle) ──► E2 (permissions) ──► E3 (labelling)
                 │
                 ▼
F1 (reproducible) ──► F2 (signed updates) ──► F3 (soak)
```

Phase A must land first: nothing else can be trusted until the Linux CI is
green. Phases B and C can proceed in parallel after A. D, E, and F depend on
A and partially on B and C.

---

## 9. Definition of done for "complete OS"

Onuron OS is complete when all of the following hold:

1. The Linux CI workflow is green on every push, including a QEMU boot.
2. Every daemon has unit tests and an integration test on the reference
   target.
3. The package manager can fetch, verify, install, upgrade, and roll back
   a package over HTTPS with no data loss on power failure.
4. The sandbox has passed an independent escape-resistance review.
5. `/data` is encrypted and recoverable with the device PIN.
6. A named hardware target boots to a working lock screen with display,
   touch, input, and power management.
7. Every simulated capability is labelled, and the README maturity table is
   generated from verifiable checks.
8. A signed update can be applied and rolled back, and a 24-hour soak run
   shows no leaks. (Harness and a 4-hour scheduled run exist; the 24-hour run
   itself has not been observed yet.)

Until all eight hold, this project is a prototype, and its documentation
should say so.

---

## 10. Immediate next actions (2026-12-10 order)

The maintainer's current development order replaces the old A1-first list
(A1–A4, C1/C2 live-boot gates, and the F2 multi-file/power-cut work above are
done and green in CI). **Milestone gate:** one real phone boots Onuron OS,
shows its own UI, touch works, storage persists, and one `.nilax` app runs
securely — evidenced by logs, not prose. Until that gate passes: no UI 4.0,
no additional native apps, no new system daemons.

1. **Native App Security** — the app→service broker (P0-1.6): granted
   permission → per-app uid accepted by the service → socket visible in the
   sandbox, mapped to SELinux `connectto` rules and proven by a confined-app
   probe in the enforcing boot. Then finish typed clients (P0-1.4b) and the
   socket-activation decision (P0-1.5), and write the permission matrix.
2. **Complete Native App Pipeline** — NilLang → Alap → `.nilax` → signing →
   install → sandbox → UI on QEMU *and* device: release-key signing path
   (ceremony is human), `nilapp-probe`-style evidence for a real app, pivot_root
   mediation (P0-2.3) and arm64 mediation (P0-2.4).
3. **OnePlus 6T Hardware Bring-up** — the ladder in `docs/reference-board.md`
   (serial → nilinit → display → touch → storage → battery → Wi-Fi), each rung
   with a log under `docs/evidence/oneplus-fajita/`; partition sizes from
   `fastboot getvar`, firmware checksums first. Nothing is "hardware
   validated" until its log exists.
4. **Real Display & Input** — DRAM/KMS + Wayland + NilUI on the panel against
   the P1-6.5 presenter budget (damage-limited redraw, baked glow wash, SSAA
   budgeted, eventfd wake); physical touchscreen through `inputd`.
5. **Audio, Camera & Power** — real ALSA/V4L2/battery paths replacing the
   simulated fallbacks, each behind its existing provenance flags.
6. **Android Compatibility** — real rootfs + userspace after the binderfs
   kernel contract and stub launch proof: Zygote → Binder → SurfaceFlinger →
   apps, supervised by `nilinit`, product default fails closed without userns.
7. **Production Hardening** — verified/measured boot design, release-key
   ceremony, coverage-guided fuzzing, the 24 h soak on a self-hosted runner.

Done and green, for the record: Linux CI/QEMU x86_64+aarch64 (A1), recovery
and persistence harnesses (A3/A4), sandbox attack + ADDFD mediation (C2/E2),
multi-file signed updates with a real QEMU power-cut matrix (F2), SELinux
enforcing boot with 33 domains and the app domain (C5), UI 3.0 simulator
selftest 37/37 (E4). The soak harness exists (45 s CI smoke, weekly 4 h);
the 24 h self-hosted run remains unobserved (F3).
