# 🔒 Onuron OS Security Architecture & Sandboxing

Security and user privacy are foundational requirements of Onuron OS. The architecture enforces defense-in-depth through mandatory access control, cryptographic verification, encryption, and process isolation.

Official architectural ecosystem:
> **"Onuron OS — powered by NilLang + Alap"**

## Implementation Status Ledger

To keep architectural claims transparent and verifiable, every security subsystem is classified below with its current implementation maturity and verification path:

| Subsystem | Status | Implementation & Verification | Current Limitations |
|---|---|---|---|
| **Package Signing (`nilpkg`)** | **Implemented** (Automated tests) | Ed25519 signature + SHA-256 payload digest + safe tar/zip extraction (`pkg/nilpkg/src/extract.rs`). Verified by 45+ unit/integration tests. | Hardware token / HSM signing not yet wired. |
| **Permission Broker (`nilrt`)** | **Implemented** (Automated tests) | Per-app capability grants with atomic persistence, TTL auto-revocation, and path/device glob checks (`runtime/nilrt/src/permbroker.rs`). | Interactive UI prompt in `nilshell` is console/simulator-based. |
| **Linux Namespaces (`nilrt`)** | **Implemented** (Linux/QEMU) | `CLONE_NEWPID`, `CLONE_NEWNS`, `CLONE_NEWNET`, `CLONE_NEWIPC`, `CLONE_NEWUTS` isolation (`runtime/nilrt/src/sandbox.rs`). The adversarial harness `build/sandbox-attack-test.py` (root; 6 cases, including a device created after the mount plan) proves a fresh `/proc`, hidden `/sys`, private `/tmp` and `/dev/shm`, a detached old root, uid/gid drop, seccomp user-notification path denial, network denial without the permission, and strict fail-closed setup. | Host-side Windows simulator (`nilsim`) uses per-app WebView2 user-data directories instead of Linux namespaces. No physical device has run the namespace path. |
| **SELinux Policy (`security/selinux`)** | **Functional Prototype** | CIL policy modules (`00-base.cil`..`90-neverallow.cil`) audited in CI (`build/test_selinux_audit.py`) and runtime mode probe in `nilrt`. | Full enforcing mode across all hardware device nodes is a release-hardening milestone. |
| **Storage Encryption (`nilkeyd`)** | **Functional Prototype** (QEMU-verified) | PIN + device-secret wrapped master key (AES-256-GCM / Argon2) and a Linux `fscrypt v2` policy applied by `nilkeyd` at PIN unlock (`FS_IOC_ADD_ENCRYPTION_KEY`, `FS_IOC_GET/SET_ENCRYPTION_POLICY`), with explicit-lock key eviction (`FS_IOC_REMOVE_ENCRYPTION_KEY`). `build/fscrypt-probe.py` boots a real ext4 `-O encrypt` disk and drives the real CLI through init → apply → lock → wrong PIN → unlock → idempotent re-apply → different-key refusal, plus busy-lock refusal → eviction → read denied → re-unlock. | Applies to newly created files only; a device with existing plaintext needs a factory reset/migration. The device secret is a file (`0400`), not a TEE. Eviction is explicit-lock only (no suspend hook). Not every legacy `/data` path is migrated to the encrypted targets. No physical device has run it. |
| **Verified Boot (`vbmeta` / A-B)** | **Experimental** | `mkvbmeta.py`, preflight checks, and `nilupd` signed A/B slot transactions (`services/nilupd`). | Bootloader root-of-trust fuse locking on physical reference hardware is not yet enabled. |

---

## 1. SELinux Policy Engine (CIL)

Onuron OS implements Common Intermediate Language (CIL) SELinux policies in enforcing mode:

```
security/selinux/
├── 00-base.cil         # System types, roles, classes, permissions
├── 10-domains.cil      # Core daemon isolation & execution transitions
├── 20-app-mcs.cil      # Multi-Category Security (MCS) per-app isolation
├── 90-neverallow.cil   # Inviolable security constraints (neverallow rules)
└── file_contexts       # Cryptographic file label mappings
```

### Inviolable Invariants (`90-neverallow.cil`)
- **No Direct Hardware Access**: User applications can never read or write directly to raw device nodes (`/dev/block/*`, `/dev/kmem`, `/dev/mem`).
- **No Unconfined Daemons**: Every service operates within a strictly defined domain with minimal privileges.
- **Immutable System**: Read-only system image cannot be remounted read-write by any non-recovery process.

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

---

## 3. Cryptographic Package Verification (`nilpkg`)

All `.nilax` packages must be cryptographically signed by an enrolled developer or system authority:
- **Digest**: SHA-256 integrity hash computed over package payload bytes.
- **Digital Signature**: Ed25519 public-key signature over canonical manifest metadata.
- **Enforcement**: Any package with an invalid signature, mismatched hash, or missing signature is rejected at install time.

---

## 4. Storage Encryption (`fscrypt v2` & `nilkeyd`)

Data at rest is secured via a defense-in-depth model combining credential-bound key wrapping and native Linux `fscrypt v2`:
- **Active Data Protection**: Device master keys are wrapped with AEAD (AES-256-GCM / Argon2 / SHA-256) bound to the device secret fingerprint and user PIN. Unwrapping requires the valid credential and matches device credentials.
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
