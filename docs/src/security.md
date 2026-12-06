# 🔒 Onuron OS Security Architecture & Sandboxing

Security and user privacy are foundational requirements of Onuron OS. The architecture enforces defense-in-depth through mandatory access control, cryptographic verification, credential-bound directory encryption, and process isolation.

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
   - `CLONE_NEWPID`: Process cannot see host processes and is PID 1 in its namespace.
   - `CLONE_NEWNS`: Private mount namespace with a fresh `/proc`, a hidden read-only `/sys`, and private non-executable `/tmp` and `/dev/shm`; a failed mask aborts the launch.
   - `CLONE_NEWNET`: Network access restricted unless explicitly granted by the permission broker.
   - `CLONE_NEWIPC` / `CLONE_NEWUTS`: Isolated IPC queues and a private hostname (`nilrt-app`).
   - With an app rootfs, `pivot_root` detaches the old root; a failed detach aborts the launch.
2. **Seccomp-BPF Filters**:
   - An allowlist (~114 syscalls on x86_64), not a blacklist; unknown syscalls return `EPERM`.
   - The filter rejects non-native ABIs (`seccomp_data.arch`) before comparing syscall numbers, so compat `int 0x80` calls cannot collide with the allowlist.
   - `arch_prctl` (glibc TLS) and `sigaltstack` (stack-overflow guard) are allowed; blocking them breaks or weakens a dynamically linked app.
3. **Permission Broker (`permbroker`)**:
   - Capabilities (camera, microphone, location, contacts, phone, SMS, Bluetooth, network, storage, notifications) are brokered over UNIX socket requests to `nilrt`.
   - Strict enforcement fails closed: a failed device mask or `PR_SET_NO_NEW_PRIVS` aborts the launch.
   - `build/sandbox-attack-test.py` attacks the sandbox from inside as a root CI gate (exits 77 without root namespaces); see ADR-0018.

---

## 3. Storage Encryption (`fscrypt v2` & `nilkeyd`)

User data is encrypted with native Linux `fscrypt v2` where a policy is set:
- Encryption cipher: AES-256-XTS for file contents, AES-256-CTS for filenames.
- The master key is wrapped with a KEK derived from the user PIN plus a per-device secret. The device secret is a plain `0400` file at `/data/nilos/device.secret`, not a TEE; the PIN is the credential that gates unwrapping.
- `nilkeyd` applies the policy at **PIN unlock**, not at boot (boot has no PIN). It targets `/data/user`, `/data/data`, `/data/notes`, `/data/sms`, `/data/contacts`, `/data/calls`, `/data/media`, `/data/dcim`, `/data/music` and `/data/vpn`; boot metadata and installed code are excluded.
- Re-application is idempotent and key-aware: the same key identifier succeeds, a different key or a v1 policy fails instead of reporting false success.
- fscrypt encrypts files created after the policy is set; existing plaintext directories cannot be retrofitted without a factory reset or migration. Lock-time key eviction and TEE-backed secrets are not implemented.
- `build/fscrypt-probe.py` proves the real `nilkeyd` path in QEMU on an ext4 `-O encrypt` disk, including unlock after a reboot (ADR-0019).

---

## 4. Zero-Telemetry Charter

Onuron OS guarantees complete telemetry-free operation:
- **No Diagnostics Call-Homes**: No analytical pings, unique device identifiers, or usage statistics are transmitted to remote servers.
- **Auditable Builds**: All binaries are built through reproducible pipelines so users can independently verify byte-for-byte fidelity with the source code.
- **Local-Only Crash Reporting**: `crashd` writes tombstone diagnostics strictly to local storage (`/data/log/crash/`). That path is not in the current fscrypt target list, so do not describe it as encrypted yet.
