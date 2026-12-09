# ⚡ Onuron OS Boot Process & Init Lifecycle

This document describes the end-to-end boot sequence of Onuron OS, from firmware handoff to system supervision.

Official architectural ecosystem:
> **"Onuron OS — powered by NilLang + Alap"**

---

## 1. Multi-Stage Boot Pipeline

```
┌─────────────────┐
│     Stage 0     │  Firmware / Bootloader
│   (Bootloader)  │  Enforces whatever chain the device vendor signed.
│                 │  OnuronOS has no AVB signing path: no vbmeta.img is
│                 │  produced and no image has been verified by a bootloader.
└────────┬────────┘
         │
         ▼
┌─────────────────┐
│     Stage 1     │  Kernel (vmlinuz-lts) unpacks initramfs into tmpfs
│   (initramfs)   │  Executes /init (nilinit) in early environment
└────────┬────────┘
         │
         ▼
┌─────────────────┐
│     Stage 2     │  Mounts the root filesystem and supervises services.
│  (System Root)  │  SELinux policy source compiles but is not enforced on
│                 │  any boot yet (the image passes `onuron.selinux=off`).
└─────────────────┘
```

> **Status, not intent.** `build/mkvbmeta.py` produces a self-consistent
> `ONURON_VBMETA_V1` descriptor signed with Ed25519, but no Android bootloader
> reads that format. It is an integrity-descriptor prototype, not verified
> boot; see ADR-0039. The QEMU initramfs path is the only boot this project has
> executed end to end.

---

## 2. Partition Topology & Mobile Storage Hierarchy

Onuron OS utilizes standard GPT / UFS partition layouts with A/B slot redundancy to guarantee fail-safe over-the-air updates:

| Partition | Type | Mount Point | Purpose |
|---|---|---|---|
| `boot_a` / `boot_b` | Raw | N/A | Linux LTS kernel + boot DTB |
| `system_a` / `system_b` | ext4 / EROFS | `/system` | Immutable base system image & binaries |
| `vendor_a` / `vendor_b` | ext4 / EROFS | `/vendor` | Device-specific HAL blobs and firmware |
| `cache` | ext4 | `/cache` | Temporary OTA download buffer |
| `recovery` | ext4 | `/recovery` | Standalone disaster recovery environment |
| `metadata` | ext4 | `/metadata` | Rollback/boot counters (the device secret now lives at `/data/nilos/device.secret`) |
| `userdata` | ext4 (`encrypt` feature) | `/data` | User data; selected dirs encrypted at PIN unlock, not at boot |

### Subdirectories under `/data`:
- `/data/user/` — Documented per-user home (an encryption target; per-UID migration is still pending)
- `/data/data/<app_id>/` — App-private data (an encryption target)
- `/data/app/` — Atomic `.nilax` package installations (not encrypted: code, not user data)
- `/data/system/` — Boot counters and state metadata (readable before unlock)
- `/data/media/`, `/data/notes/`, `/data/sms/`, `/data/contacts/`, `/data/calls/`, `/data/dcim/`, `/data/music/`, `/data/vpn/` — User data (encryption targets)
- `/data/config/` — System configuration flags (e.g. `oobe_done`)

---

## 3. `nilinit`: PID 1 System Supervisor

`nilinit` serves as the initial userspace process (PID 1). Written in Rust, it provides:
1. **Early Mounts**: Mounts standard Linux virtual filesystems:
   - `/proc` (`proc`)
   - `/sys` (`sysfs`)
   - `/dev` (`devtmpfs`)
   - `/run` (`tmpfs`)
   - `/tmp` (`tmpfs`)
2. **Clean Standardized Logging**: Emits clean `[  OK  ]` status notifications to `/dev/kmsg` and `/dev/console`.
3. **Cgroups & Slices**: Sets up unified cgroups v2 hierarchy (`/sys/fs/cgroup/onuron.slice`).
4. **SELinux Policy Injection**: Reads `/etc/selinux/targeted/policy/policy.33` and writes to `/sys/fs/selinux/load`.
5. **Service Supervision & Socket Activation**: Parses `/etc/nilos/services.toml`.

### Service Topology (`services.toml`)

```toml
# Unified evdev input daemon
[[services]]
name = "inputd"
exec = "/usr/bin/inputd"
restart = "always"

# Linux sysfs power governor & battery daemon
[[services]]
name = "powerd"
exec = "/usr/bin/powerd"
restart = "always"

# Network manager daemon
[[services]]
name = "netd"
exec = "/usr/bin/netd"
restart = "always"

# Display shell compositor
[[services]]
name = "nilshell"
exec = "/usr/bin/nilshell"
restart = "always"

# Lazy, socket-activated service (spawns only when client writes to socket)
[[services]]
name = "notifyd"
exec = "/usr/bin/notifyd"
socket_activation = "/run/onuron/notify.sock"
```

---

## 4. Socket Activation Lifecycle

For lazy services (e.g., `notifyd`, `nilimed`, `nilttsd`):
1. `nilinit` binds the listening UNIX socket at startup (e.g., `/run/onuron/notify.sock`).
2. Sockets are placed in non-blocking mode with event polling.
3. When a client application attempts to connect, `nilinit` detects the pending connection.
4. `nilinit` launches the service with file descriptors passed via environment variables (`LISTEN_FDS=1`, `LISTEN_FDNAMES=notifyd`).
5. The spawned daemon adopts the descriptor via the `nilsd` crate and services the request immediately.
