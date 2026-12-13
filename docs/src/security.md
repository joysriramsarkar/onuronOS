# 🔒 Onuron OS Security Architecture & Sandboxing

Security and user privacy are foundational requirements of Onuron OS. The architecture enforces defense-in-depth through mandatory access control, cryptographic verification, encryption, and process isolation.

Official architectural ecosystem:
> **"Onuron OS — powered by NilLang + Alap"**

## Implementation Status Ledger

To keep architectural claims transparent and verifiable, every security subsystem is classified below with its current implementation maturity and verification path. Three claims are kept separate throughout: **implemented** (code exists), **tested** (a named harness/test passes — QEMU or automated), and **hardware validated** (observed on a physical device). No row below is hardware-validated; where a gate is QEMU-only, the row says so.

| Subsystem | Status | Implementation & Verification | Current Limitations |
|---|---|---|---|
| **Package Signing (`nilpkg`)** | **Implemented** (Automated tests) | Ed25519 signature + SHA-256 payload digest + safe tar/zip extraction (`pkg/nilpkg/src/extract.rs`). Verified by 45+ unit/integration tests. | Hardware token / HSM signing not yet wired. |
| **Permission Broker (`nilrt`)** | **Implemented** (Automated tests) | Per-app capability grants with atomic persistence, TTL auto-revocation, and path/device glob checks (`runtime/nilrt/src/permbroker.rs`). | Interactive UI prompt in `nilshell` is console/simulator-based. |
| **Linux Namespaces (`nilrt`)** | **Implemented** (Linux/QEMU) | `CLONE_NEWPID`, `CLONE_NEWNS`, `CLONE_NEWNET`, `CLONE_NEWIPC`, `CLONE_NEWUTS` isolation (`runtime/nilrt/src/sandbox.rs`). The adversarial harness `build/sandbox-attack-test.py` (root; 6 cases, including a device created after the mount plan) proves a fresh `/proc`, hidden `/sys`, private `/tmp` and `/dev/shm`, a detached old root, uid/gid drop, seccomp user-notification path denial, network denial without the permission, and strict fail-closed setup. | Host-side Windows simulator (`nilsim`) uses per-app WebView2 user-data directories instead of Linux namespaces. No physical device has run the namespace path. |
| **SELinux Policy (`security/selinux`)** | **Functional Prototype** (all 33 supervised services confined on QEMU, zero AVCs) | A CIL policy (`00-base.cil`..`90-neverallow.cil`) compiles with `secilc` into `policy.33`; ADR-0031/ADR-0041 record the class/user/role/SID model, domains, file contexts and boot order. `build/selinux/build-selinux-kernel.sh` builds a 6.6.110 kernel with SELinux/audit/securityfs/tmpfs-xattr; `build/selinux-probe.py` proves the kernel contract; `tools/nilselinux` applies the generated contexts before the policy exists; nilinit fails closed on labeling, load, setcon or enforce. Every one of the 33 supervised daemons has a domain, an exec type, a transition, a `file_context` and a readiness marker, and the gate reads the domain each service reports for itself (`--require-domains`). The nine socket-activated services get a `setsockcreate`-labelled listener (`socket_label`) and `nilipcprobe` gets a framed Ping/Pong over each (`--require-ipc`). The shell is a confined client (`nilshell_t` → `powerd_t`/`netd_t`/`nilbus_t`/`notifyd_sock_t`, proven by `onuron.shell_ipc_probe=1`). | The green boot is initramfs + `rootfstype=tmpfs`; the pinned Alpine kernel has no SELinux. A signed `.nilax` app now **runs** in `nilos_app_t` with an isolated uid from its installed payload (`tools/nilapp-probe`, `--require-app`), and an app **talking to a service socket** is now proven for six brokered permissions (`power.read` → powerd, `network.state` → netd, `dns.resolve` → dnsd, `media.read` → mediad and `perf.read` → nilperf read-only — broker peers cannot insert DNS cache entries, rescan the media catalog, record perf events, or see other apps' launch history — plus `notify.post` → notifyd attributed daemon-side from the grant file so an app cannot spoof another app's notifications, ADR-0044 as amended: launcher-issued per-uid grant checked by nilsd at accept, sandbox socket visibility, per-daemon read-only message sets for broker peers — no wakelocks, no wifi scans, no cache inserts, no catalog rescans, no perf recording or launch history — grant files age-bounded at 24 h and swept at boot, `--require-app-ipc` gate with granted=ok / ungranted=denied and zero AVCs). Other services/permissions still need their own table rows; MCS/per-app categories remain unproven. MCS/per-app categories, a device root filesystem and physical hardware are unproven; 271 unmatched files get the default `rootfs_t`, and `authd`/`crashd`/`logd`/`ntpd` share `nilos_data_t` for `/data/system` and `/data/logs`. |
| **Storage Encryption (`nilkeyd`)** | **Functional Prototype** (QEMU-verified) | PIN + device-secret wrapped master key (AES-256-GCM under an Argon2id KEK, m=19456 KiB / t=2 / p=1) and a Linux `fscrypt v2` policy applied by `nilkeyd` at PIN unlock (`FS_IOC_ADD_ENCRYPTION_KEY`, `FS_IOC_GET/SET_ENCRYPTION_POLICY`), with explicit-lock key eviction (`FS_IOC_REMOVE_ENCRYPTION_KEY`). Legacy PBKDF2 records still unwrap and are rewritten on the next successful unlock. `build/fscrypt-probe.py` boots a real ext4 `-O encrypt` disk and drives the real CLI through init → apply → lock → wrong PIN → unlock → idempotent re-apply → different-key refusal, plus busy-lock refusal → eviction → read denied → re-unlock. | Applies to newly created files only; a device with existing plaintext needs a factory reset/migration. The device secret is a file (`0400`), not a TEE. Eviction is explicit-lock only (no suspend hook). Not every legacy `/data` path is migrated to the encrypted targets. No physical device has run it, and no timing measurement on real hardware exists. |
| **Verified Boot (`vbmeta` / A-B)** | **Not implemented** | `build/mkvbmeta.py` produces a *custom* `ONURON_VBMETA_V1` descriptor (partition/size/root hash + Ed25519) with its own tests; no Android bootloader parses it and the fajita pipeline deliberately builds no `vbmeta.img`. `nilupd` verifies signed updates, which protects the update channel, not the bytes the bootloader loads. ADR-0039 separates the four claims (release signing / boot verification / descriptor prototype / measured boot). | No boot chain trust on a device: the stock bootloader trusts OnePlus's key, `flashing_allowed=false`, and no image has been verified at boot. No TPM/TEE measured boot. |

---

## 1. SELinux Policy Engine (CIL)

OnuronOS keeps its SELinux policy source in CIL under `security/selinux/`. The
policy is **compiled, loaded, and booting enforcing in QEMU** (ADR-0041):
`build/qemu-selinux-test.py --require-zero-avc --require-domains --require-ipc
--require-app` reports `enforce=1`, 336 labels applied by `tools/nilselinux`
before load, 33/33 supervised services self-reporting their own domain, framed
Ping/Pong on all nine activation sockets, four confined shell client calls, and
a signed `.nilax` app running as `nilos_app_t` — with **zero AVC denials**. This
is QEMU evidence only: the boot uses `rootfstype=tmpfs` and a purpose-built
6.6.110 kernel (the pinned Alpine kernel has no SELinux), and no physical
device has booted enforcing. `onuron.selinux=off` remains an explicit, logged
bring-up opt-out only; the product default fails closed.

```
security/selinux/
├── policy/00-base.cil      # classes, users/roles, SIDs, fsuse/genfscon
├── policy/05-filecon.cil   # filecon source for the generated file_contexts
├── policy/10-domains.cil   # init_t + core service domains, transitions
├── policy/15-service-domains.cil # second-wave service domains (all 33 supervised)
├── policy/20-app-mcs.cil   # app placeholders (no MCS yet, no grants)
├── policy/25-app-domain.cil# nilos_app_t grant set (deliberately not in `domain`)
├── policy/30-crypto-updates.cil  # nilkeyd / fscrypt
├── policy/31-android-bridge.cil  # deliberately deferred
├── policy/40-misc.cil      # nild, inputd, netd, powerd
├── policy/45-service-access.cil # per-service data/socket grants
├── policy/50-media.cil     # deliberately deferred
├── policy/60-a11y-vpn.cil  # deliberately deferred
├── policy/90-neverallow.cil# compile-time security constraints
├── fc/file_contexts        # generated by build.sh --emit-fc
└── build.sh                # secilc build / --check / --strict
```

The build uses `secilc -M false -c 33` and writes
`/etc/selinux/targeted/policy/policy.33` plus the generated `file_contexts`.
`build.sh --check` compiles into a temporary directory and reports the policy
size and SHA-256; a compile error is fatal and never leaves a `policy.*`
behind. The committed `fc/file_contexts` is regenerated with
`build.sh --emit-fc`, not edited by hand.

The policy defines `init_t` for PID 1 and a domain + exec type + transition +
`file_context` + readiness marker for **every** supervised service (all 33 in
`etc/nilos/services.toml`; `build/test_selinux_policy.py` fails if a new service
entry lacks any of the four). Grants are source-derived, not AVC-derived.
There is no `unconfined` domain or role and MLS/MCS is disabled (per-app
categories are not implemented). The native app domain `nilos_app_t`
(`25-app-domain.cil`) is deliberately **not** a member of the service `domain`
attribute: its whole grant set is payload execute/entrypoint, its own `/proc`
entries, the stdio pipes `nilrt` hands it, and read of the installed tree.
`nilrt` applies it via `/proc/self/attr/exec` after the privilege drop
(`LaunchSpec::selinux_context`); because the sandbox sets
`PR_SET_NO_NEW_PRIVS`, the policy also carries the `nnp_nosuid_transition`
capability and `process2 { nnp_transition nosuid_transition }` — without them
the kernel returns EPERM with no AVC. What is still missing by design: an
app→service IPC path (broker + per-app uid acceptance + socket visibility in
the sandbox), MCS categories, and device-rootfs offline labeling.

### Inviolable Invariants (`90-neverallow.cil`)
- **No Direct Hardware Access**: The app domain may never read or write raw
  device nodes (`device_t`, `input_dev_t`).
- **No Unconfined Daemons**: Every service operates within a named domain with
  only the grants its code currently needs.
- **No App Escalation**: An app can never transition into `init_t` or write the
  native `nilos_data_t` store.

---

## 2. Process Sandboxing (`nilrt`)

Every native and third-party application runs inside an isolated sandbox managed by the `nilrt` runtime:

1. **Linux Namespaces**:
   - `CLONE_NEWPID`: Process cannot see other processes on the host, and is PID 1 in its namespace.
   - `CLONE_NEWNS`: Private mount namespace. A fresh `/proc` is mounted after the PID namespace, `/sys` is hidden behind an empty read-only tmpfs (or a read-only sysfs), and `/tmp` plus `/dev/shm` are private, non-executable tmpfs mounts.
   - `CLONE_NEWNET`: Network access restricted unless explicitly granted by the permission broker.
   - `CLONE_NEWIPC` / `CLONE_NEWUTS`: Isolated IPC queues and hostname.
   - With an app rootfs, `pivot_root` establishes a new root and the old root is detached at `/.nilrt-old-root`; a failed detach aborts the launch instead of leaving the host root reachable.
2. **Seccomp-BPF Filters**:
   - An allowlist (~114 syscalls on x86_64), not a blacklist; unknown syscalls return `EPERM`. `arch_prctl` (glibc TLS setup) is required for a dynamically linked app to start; `sigaltstack` keeps the stack-overflow guard working. The filter also checks `seccomp_data.arch` first and kills a process that tries a compat/non-native ABI (e.g. `int 0x80`), so 32-bit syscall-number collisions cannot bypass the allowlist.
   - For strict installed apps the filter installs a **user-notification listener** (`SECCOMP_FILTER_FLAG_NEW_LISTENER`) and a supervisor thread resolves each path syscall against the app's granted permissions. Device, outside-data-dir, symlink-escape and `/proc/self/root` accesses return `EACCES`; an unsupported kernel or a broken listener fails the launch closed. The mount plan remains as defence in depth. Open allow is race-free via `SECCOMP_IOCTL_NOTIF_ADDFD` (supervisor opens the resolved path under `/proc/<pid>/root` with the app's fsuid/fsgid); `CONTINUE` is only a fallback for `openat2`, `O_PATH`/`O_TMPFILE`, `/proc`/`/sys`, non-open operations and kernels without `ADDFD` (ADR-0022).
3. **Permission Broker (`permbroker`)**:
   - Capabilities (`camera`, `microphone`, `location`, `contacts`, `phone`, `sms`, `bluetooth`, `network`, `storage`, `notifications`) must be brokered over UNIX socket requests to `nilrt`.
   - Permissions support `DENIED`, `GRANTED`, and `GRANTED_WHILE_IN_USE` with 7-day auto-revocation.
   - Strict enforcement fails closed: a failed `/sys` mask, denied-device mask, or `PR_SET_NO_NEW_PRIVS` aborts the launch rather than running with the restriction missing.
4. **Adversarial verification**: `runtime/nilrt/src/bin/nilrt-sandbox-attack.rs` attacks the sandbox from inside, and `build/sandbox-attack-test.py` runs it as root (CI gate; exits 77 when root namespaces are unavailable). See ADR-0018 for the findings this harness made real.
5. **SELinux app domain**: a strict installed app additionally transitions to `nilos_app_t` on exec and never inherits the console (`nilrt` hands it pipes and relays lines with an `[app]` prefix, because `/dev/console` and `/dev/null` stay `device_t`). Proven end-to-end in the enforcing QEMU image (`tools/nilapp-probe`: sign → `nilpkg` install → launch installed payload, isolated uid). **Broker slices proven:** the app opening a service socket works for two read-only brokered permissions plus one attributed write (`power.read` → powerd, `network.state` → netd, `notify.post` → notifyd with the claimed app overridden by the grant file's app_id, ADR-0044 as amended): the launcher issues a per-uid grant file, nilsd checks the kernel-attested uid at accept (and reports the admission basis so daemons restrict broker peers to read-only messages — wakelock control and wifi scans stay privileged), the sandbox makes the socket visible, grant files expire after 24 h in nilsd and are swept by nilinit at boot, and the boot gate proves granted=ok / ungranted=denied for both rows with zero AVCs (`--require-app-ipc`). Further permissions are per-service table rows; rootfs-mode visibility is implemented but boot-probed only in no-rootfs mode.

---

## 3. Cryptographic Package Verification (`nilpkg`)

All `.nilax` packages must be cryptographically signed by an enrolled developer or system authority:
- **Digest**: SHA-256 integrity hash computed over package payload bytes.
- **Digital Signature**: Ed25519 public-key signature over canonical manifest metadata.
- **Enforcement**: Any package with an invalid signature, mismatched hash, or missing signature is rejected at install time.
- **Private key at rest**: `nilpkg keygen` wraps the Ed25519 signing key under Argon2id (m=19456 KiB, t=2, p=1) and a standard ChaCha20-Poly1305 AEAD (`enc4$chacha20poly1305$m=…$<salt>$<nonce>$<ciphertext+tag>`), with the record header (parameters, salt, nonce) bound as associated data. Earlier records still decrypt read-only: `enc3$` (hand-rolled HMAC-SHA256 encrypt-then-MAC), `enc2$` (PBKDF2-HMAC-SHA256) and `enc1$`. Nothing migrates automatically — `nilpkg keys rotate` is the explicit rewrite path and verifies every re-encrypted key. Wrong passphrases, tampered headers/ciphertext, malformed fields and out-of-range parameters are all rejected, and the parameter bounds are enforced before the KDF runs. See ADR-0036.

### Device PIN record

The lock-screen PIN is never stored in plaintext. Current records are
`v2$argon2id$m=19456,t=2,p=1$<salt_hex>$<hash_hex>` (16-byte salt, 32-byte
tag), written owner-only (`0600`) to `/data/nilos/pin_hash`. `v1$…` (iterated
SHA-256) and legacy plaintext files still verify, but `check_pin` returns
`VerifiedNeedsMigration`; `nilshell` and the lockscreen rewrite the file after
a successful unlock. The PIN is a 4–8 digit device credential: there is no TEE
and no hardware-backed secret, so Argon2id raises the offline guessing cost but
does not remove it. Online guessing is slowed by a pure backoff schedule
(0 s, 0 s, 30 s, 5 min, then a 30 min cap) applied by the lockscreen; the
schedule is process-local, so a restart clears a pending wait.

---

## 4. Storage Encryption (`fscrypt v2` & `nilkeyd`)

Data at rest is secured via a defense-in-depth model combining credential-bound key wrapping and native Linux `fscrypt v2`:
- **Active Data Protection**: Device master keys are wrapped with AEAD (AES-256-GCM) under a KEK derived with **Argon2id** (m=19456 KiB, t=2, p=1) and mixed with the device secret via SHA-256 domain separation. The record states its KDF and parameters (`"kdf": "argon2id", "kdf_params": "m=19456,t=2,p=1"`); `pbkdf2-sha256` records written before the change still unwrap and are re-wrapped under Argon2id on the next successful unlock. Unwrapping requires the valid credential and matches the device secret fingerprint. Parameter strings are range-checked before derivation, so a tampered record cannot cause an unbounded allocation or runtime.
- **Kernel Directory Encryption (`fscrypt v2`)**: `nilkeyd` drives the kernel ioctls (`FS_IOC_ADD_ENCRYPTION_KEY`, `FS_IOC_GET_ENCRYPTION_POLICY_EX`, `FS_IOC_SET_ENCRYPTION_POLICY`) for AES-256-XTS contents and AES-256-CTS filenames.
  - **Unlock-time, not boot-time.** The key is PIN-derived, so boot cannot apply it. `/data` mounts with user-data dirs locked; `nilinit` logs that fact and claims no encryption. On OOBE PIN creation and on every successful lockscreen verification, `nilshell` runs `nilkeyd fscrypt`; the daemon unwraps the master key and applies the policy. The raw key never crosses the daemon socket.
  - **Idempotent and key-aware.** Before setting a policy, nilkeyd reads the directory's policy. The same key identifier is a success (a reboot re-adds the key); a different identifier is a failure, never a false success; v1/unknown policies are rejected. `EEXIST` is re-verified, not assumed.
  - **Targets**: `/data/user`, `/data/data`, `/data/notes`, `/data/sms`, `/data/contacts`, `/data/calls`, `/data/media`, `/data/dcim`, `/data/music`, `/data/vpn`. Boot metadata (`/data/system`, `/data/nilos`, `/data/config`) and installed code (`/data/app`) are deliberately excluded.
  - **Lock eviction.** The explicit lock action runs `nilkeyd fscrypt lock`, which issues `FS_IOC_REMOVE_ENCRYPTION_KEY` for each target's policy identifier and confirms with `FS_IOC_GET_ENCRYPTION_KEY_STATUS`. A busy key (`FILES_BUSY`/`OTHER_USERS`) is reported as "still resident — data NOT locked" with a non-zero exit and a lock-screen warning; it is never reported as success. `ENOKEY`/absent is idempotent success. A default-target lock also scrubs `/run/nilos/master.key`.
  - **Verified** by `build/fscrypt-probe.py` in QEMU: the pinned kernel mounts a real ext4 `-O encrypt` disk and the real `nilkeyd` binary must complete init → apply → lock → wrong-PIN refusal → unlock → idempotent re-apply → different-key refusal, plus busy-lock refusal → lock → read denied → idempotent lock → wrong PIN refused → correct PIN re-unlock. A second two-boot phase uses the default `/data/nilos` record and `/data/nilos/device.secret` (0400): boot 2 must still be locked, and a default-path lock followed by the same PIN must unlock it. That phase caught the device secret being stored on `/metadata` (tmpfs), which made the record undecryptable after a reboot. A kernel/filesystem without `CONFIG_FS_ENCRYPTION` exits 77 (SKIP), never a pass.
- **Limits**: fscrypt encrypts files created after the policy is set; existing plaintext directories cannot be retrofitted without a factory reset or a migration tool. The master key is unwrapped to `/run/nilos/master.key` (`0600`, tmpfs); eviction is wired to the explicit lock action only (no product suspend/screen-off hook), TEE-backed device secrets and full per-UID home migration are not implemented yet, and v1/unknown policies are refused rather than evicted. The device secret is a plain `0400` file next to the record, not a hardware-backed key.

---

## 5. Zero-Telemetry Charter

Onuron OS guarantees complete telemetry-free operation:
- **No Diagnostics Call-Homes**: No analytical pings, unique device identifiers, or usage statistics are transmitted to remote servers.
- **Auditable Builds**: All binaries are built through reproducible pipelines so users can independently verify byte-for-byte fidelity with the source code.
- **Local-Only Crash Reporting**: `crashd` writes tombstone diagnostics strictly to local encrypted storage (`/data/logs/crash/`).
