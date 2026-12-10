# 🗺️ Onuron OS Phased Roadmap & Milestone Deliverables

Onuron OS adheres to a strict phased engineering approach designed to maximize maintainability, focus resources, and deliver testable, reproducible vertical slices.

Official architectural ecosystem:
> **"Onuron OS — powered by NilLang + Alap"**

**Status axes (never merged):** every subsystem below is reported as
*Implemented* (code exists, at a maturity tier), *Tested* (`qemu` boot harness /
`automated` cargo-python tests / `not-run`), and *Hardware validated*
(`validated` / `qemu-only` / `not-validated` / `none`). As of 2026-12-10 no
subsystem is hardware-validated; the authoritative per-feature table is
`docs/maturity.toml` (rendered in `README.md`).

**Current development order (2026-12-10, maintainer decision):**
1. Native App Security — SELinux app IPC broker, permission matrix, typed clients
2. Complete Native App Pipeline — NilLang → Alap → `.nilax` → signing → install → sandbox → UI
3. OnePlus 6T Hardware Bring-up — boot → display → touch → storage → battery → Wi-Fi
4. Real Display & Input — DRM/KMS, Wayland, NilUI, real touchscreen
5. Audio, Camera & Power — real hardware integration
6. Android Compatibility — headless AOSP → Binder → Zygote → SurfaceFlinger → apps
7. Production Hardening — verified boot, signed OTA, encryption, fuzzing, endurance

**Milestone gate:** one real phone boots Onuron OS, shows its own UI, touch
works, storage persists, and one `.nilax` app runs securely (logs under
`docs/evidence/`). Until then there is no UI 4.0, no additional native apps,
and no new system daemons. Ordered tasks with dependencies and acceptance
commands: `docs/development-plan.md`.

---

## 1. 6-Phase Execution Roadmap

```
Phase 1: "Bootable Prototype"
├── Goal: Reliable QEMU boot with kernel, init, virtual filesystems, and early console
└── Status: 🔵 COMPLETE (x86_64 QEMU)

Phase 2: "Usable Prototype & Shell Architecture"
├── Goal: Persistent /data disk, OOBE wizard, PIN lockscreen, home launcher, SoftBus P2P
└── Status: 🔵 COMPLETE (ANSI/minifb prototype)

Phase 3: "Real Hardware & Core Subsystems" (CURRENT FOCUS)
├── Goal: DRM/KMS framebuffer, evdev input daemon, power & battery daemon, network abstraction,
│         Ed25519 signed nilpkg, ARM64 QEMU & OnePlus 6T target (candidate) │
└── Status: 🟡 ACTIVE ENGINEERING

Phase 4: "Native Application Platform"
├── Goal: Native NilLang (.nil) apps, Alap framework, NilUI declarative engine,
│         .nilax package signature verification, per-UID sandboxing
└── Status: 🟡 IN PROGRESS — pipeline proven in QEMU (sign → install → sandbox
            → nilos_app_t); app→service IPC broker and device run still open

Phase 5: "Android Compatibility"
├── Goal: Containerized Android runtime (LXC/Waydroid) + binder-shim IPC
└── Status: 🟡 KERNEL CONTRACT PROVEN — binderfs probe READY on the built kernel,
            stub-rootfs container launch proven; no Android userspace yet

Phase 6: "Production Hardening"
├── Goal: Verified Boot, A/B OTA atomic updates, fscrypt v2 encryption, SELinux Enforcing,
│         Automated security & boot CI test matrix
└── Status: 🟡 PARTIAL — SELinux enforcing boot + signed OTA + fscrypt proven in
            QEMU/CI; verified/measured boot not implemented; no hardware run
```

---

## 2. Phase Deliverables & Scope

### Phase 1: "Bootable Prototype" ✅
- **Linux LTS Kernel**: Clean boot configuration for x86_64 virtualization.
- **`nilinit` (PID 1)**: Virtual filesystem initialization (`/proc`, `/sys`, `/dev`, `/run`, `/tmp`), cgroups v2, standardized `[  OK  ]` boot logging, and service supervision.
- **Configuration Engine**: Parsing `/etc/nilos/services.toml` and starting core daemons (`nild`, `nilkeyd`, `nilbus`).
- **QEMU Automation**: Single-command builds and instant boots on Windows (`build/qemu-boot.ps1`) and Linux (`build/qemu-boot.sh`).

### Phase 2: "Usable Prototype & Shell Architecture" ✅
- **Storage Persistence**: Mounting ext4 `/data` on `/dev/vda` with fallback to tmpfs.
- **OOBE First-Boot**: Setup wizard writing PIN and user info to `/data/config/`.
- **Lockscreen & Launcher**: PIN unlock screen, status bar, and app launcher.
- **SoftBus Mesh**: Distributed device discovery via mDNS-SD + Quinn QUIC/TLS 1.3 transport.

### Phase 3: "Real Hardware & Core Subsystems" (Current Priority — bring-up ladder, NOT RUN on hardware)
- **DRM/KMS Display Pipeline**: Direct `/dev/dri/card*` dumb-buffer framebuffer management and VBLANK-synchronised page flips; ioctl/UAPI layout asserted against kernel headers (`runtime/nilui-gpu`). No panel has run it (no `/dev/dri` in the dev container).
- **Unified Input Subsystem (`inputd`)**: Linux `/dev/input/event*` (`evdev`) event reader for multitouch, power key, volume keys, and IPC dispatch; the Wayland seat consumes it through `wayland/inputd.rs` (ADR-0040). No physical touchscreen has run it.
- **Power Management (`powerd`)**: Reading `/sys/class/power_supply/`, tracking battery capacity/temperature, handling wakelocks, and screen timeout.
- **Network Management (`netd`)**: Monitoring `/sys/class/net/` interfaces, carrier states, IP assignment, and DNS servers.
- **Cryptographic Package Security (`nilpkg`)**: Ed25519 digital signature signing and SHA-256 integrity verification for `.nilax` packages.
- **ARM64 Reference Port**: QEMU aarch64 (`-M virt`) in CI and the OnePlus 6T (`fajita`, SDM845) as the single physical candidate (ADR-0007); the boot-image pipeline assembles and verifies, but no device has booted it.

### Phase 4: "Native Application Platform"
- **NilLang Native Apps**: First-class execution of compiled `.nil` applications, gated by the one capability table (`runtime/nillang/src/capabilities.rs`).
- **Alap Framework & NilUI**: Lifecycle/routing/state framework (ADR-0033) and the declarative UI model; the simulator shell reached UI 3.0 tokens/glass/circular keypads (ADR-0042, simulator-only).
- **Per-UID App Sandboxing**: mount/pid/net namespaces, seccomp user-notification mediation, an isolated per-app uid, and an SELinux app domain (`nilos_app_t`) — proven end-to-end in the enforcing QEMU image for `appcheck`. Still open: the app→service IPC broker (permission grant + per-app uid acceptance + socket visibility) and any device run.
- **Standardized Native APIs**: typed service clients exist for power/net/auth/notify/audio/camera/bus/android (`runtime/nil*`); the remaining daemons still need typed clients (development-plan P0-1.4b).

### Phase 5: "Android Compatibility"
- **Kernel contract**: binderfs probe prints READY on the kernel built by `build/android/build-binderfs-kernel.sh` (the pinned Alpine kernel lacks binderfs); evidence in `docs/evidence/android/binderfs-probe.md`. This proves the kernel contract only.
- **Container launch (stub)**: `build/android/container-launch-test.py` and the supervised `container-boot-test.py` prove namespace/pivot_root/bind-mount launch against a stub rootfs. No Android userspace (no Zygote/Binder/SurfaceFlinger/APK) is bundled or supervised yet.
- **Wayland Surface Passthrough**: the hand-rolled Wayland server and `wl_shm` compositing exist for native clients; Android surface forwarding is not built.
- **MicroG Setup**: not started; depends on a real Android userspace.

### Phase 6: "Production Hardening"
- **Hardware-Rooted Verified Boot**: not implemented — `build/mkvbmeta.py` is a custom descriptor prototype no bootloader parses, and TPM/measured boot is absent (ADR-0039).
- **A/B Partitioning & Atomic OTA**: signed single-image and multi-file payload updates with journaled crash recovery and a QEMU power-cut matrix; remote payload fetch and the publisher CLI are implemented. No hardware power cut has been performed.
- **Fscrypt v2**: PIN-unlock-time application proven in QEMU on a real `-O encrypt` ext4 disk including lock eviction and reboot; new files only, file-backed device secret (no TEE).
- **SELinux Enforcing**: proven in the QEMU initramfs (33/33 services in their own domains, nine activation sockets, confined shell clients, `.nilax` app in `nilos_app_t`, zero AVCs; CI gate `selinux-enforcing.yml`). Device rootfs labeling and MCS categories remain open.
- **Automated Boot & Security CI**: QEMU boot/persistence/recovery/soak/SELinux gates run in CI on every push to `main`.

---

## 3. Subsystem Matrix — Implemented / Tested / Hardware validated

Authoritative per-feature rows (with evidence paths) live in
`docs/maturity.toml` → `README.md`. Summary:

| Subsystem | Implemented | Tested | Hardware validated |
|---|---|---|---|
| **Boot / init** | QEMU-proven (`nilinit`, 33 services) | `qemu` (smoke/persistence/recovery) | No (`qemu-only`) |
| **Display** | DRM/KMS ioctls + hand-rolled Wayland/`wl_shm` compositing; Vulkan stub | `automated` (header-assert + socket tests) | No — no panel run |
| **Input** | `inputd` evdev + geometry contract + seat bridge (ADR-0040) | `automated` | No — no touchscreen run |
| **Power / Network** | `powerd`/`netd` sysfs services + typed clients | `automated` (IPC tests) + QEMU shell clients | No |
| **Packages** | Signed `.nilax`, atomic install, remote fetch, publisher CLI | `automated` | No |
| **Native apps** | NilLang/Alap pipeline; installed app runs confined (`nilos_app_t`, isolated uid) in QEMU | `automated` + SELinux QEMU gate | No — app→service IPC broker open |
| **Security** | Sandbox + seccomp mediation + SELinux 33 domains + shell clients | `qemu` (enforcing boot, zero AVC) + `automated` | No (`qemu-only` SELinux; device rootfs unproven) |
| **Fscrypt / updates** | fscrypt v2 unlock/lock lifecycle; signed A/B + payload updates | `qemu` (fscrypt probe, power-cut matrix) | No |
| **Android compat** | Binderfs kernel contract + stub container launch | `qemu` (probe/launch harnesses) | No — no Android userspace |
| **Verified boot** | Descriptor prototype only (`ONURON_VBMETA_V1`) | `automated` (self-consistency) | No — not implemented as boot verification |

---

## 4. Governance & Open-Source Principles

- **Copyleft Guarantee**: Onuron OS is licensed under the **GNU Affero General Public License v3.0 (AGPLv3)**. All derivatives and vendor modifications must remain open source, including when the software is offered to users over a network.
- **Community First**: Decisions are conducted via public RFCs (Request For Comments) with open technical discussion.
