# 🏛️ Onuron OS Architecture Specification

Onuron OS is structured as a modern, layered mobile operating system engineered for memory safety, security isolation, and hardware portability.

Official architectural ecosystem:
> **"Onuron OS — powered by NilLang + Alap"**

---

## 1. High-Level Architectural Stack

```
┌─────────────────────────────────────────────────────────────┐
│                      Onuron Applications                    │
│   Native NilLang (.nilax)  ·  Alap Framework  ·  Android   │
├─────────────────────────────────────────────────────────────┤
│                    App Runtime & Framework                  │
│   NilUI Declarative Engine · Sandboxing (namespaces/seccomp)│
│       Permission Broker · nilpkg Package Manager            │
├─────────────────────────────────────────────────────────────┤
│                       UI Shell                              │
│   nilshell (Wayland / DRM KMS) · SoftBus Distributed Mesh   │
│        Input Routing Engine · Convergence (Mobile → Desktop)│
├─────────────────────────────────────────────────────────────┤
│                     Core System Services                    │
│   nilinit (PID 1) · inputd · powerd · netd · nilbus (P2P)   │
│       audiod (Audio) · btd (Bluetooth) · camerad (Camera)   │
├─────────────────────────────────────────────────────────────┤
│               Hardware Abstraction Layer (HAL)              │
│       NilHAL C-ABI · Safe Rust dlopen · Halium Bridge       │
├─────────────────────────────────────────────────────────────┤
│                      Linux LTS Kernel                       │
│    GKI Baseline · DRM/KMS Drivers · SELinux enforcing (QEMU)│
└─────────────────────────────────────────────────────────────┘
```

---

## 2. Core Architectural Principles

### 1. Memory Safety by Default
All userspace services, daemons, runtimes, package management, and system init are authored in **Rust**. This eliminates over 70% of historical operating system vulnerabilities (buffer overflows, use-after-free, double frees, data races) without requiring heavy runtime garbage collection.

### 2. Micro-Service Supervision
Unlike monolithic init systems or heavy Java frameworks, Onuron OS uses `nilinit`—a lean PID 1 supervisor managing lightweight independent daemons. Daemons communicate across local UNIX domain sockets with support for **socket activation**, allowing background services to stay idle until requested.

### 3. Separation of Concerns & Portability
The system strictly separates hardware drivers from the userspace through the **NilHAL** interface. Driver vendors or legacy Android BSPs (Board Support Packages) interface through well-defined C-ABI boundaries or `libhybris` bridges, preserving system compatibility across kernel upgrades.

### 4. Distributed Multi-Device Fabric (SoftBus)
Cross-device capabilities are baked into the protocol layer rather than bolted on through proprietary cloud backends. Near-field P2P discovery (mDNS, BLE, Wi-Fi Aware) and encrypted QUIC streams enable hardware-to-hardware handoff, shared clipboards, and remote displays.

---

## 3. Userspace Workspace Layout

The Onuron OS codebase is organized as a unified Cargo workspace:

- `nilinit`: PID 1 supervisor, virtual filesystem initialization, SELinux policy loader, and standardized boot logs.
- `services/inputd`: Linux `evdev` event processor for multitouch, power, and volume keys; `runtime/nilui-gpu`'s bridge scales its geometry and injects the events into the Wayland seat (ADR-0040).
- `services/powerd`: Linux `/sys/class/power_supply` reader, wakelock tracker, and power governor.
- `services/netd`: Network interface monitor, link state, and DNS configuration.
- `services/nild`: System coordinator daemon.
- `services/nilkeyd`: PIN-derived fscrypt v2 key lifecycle daemon (file-backed device secret; no TEE), applies policy at unlock.
- `softbus`: Distributed device discovery daemon (mDNS + QUIC TLS 1.3).
- `shell`: Display server and mobile UI compositor (`nilshell`).
- `alap`: Native application framework (lifecycle, routing, reactive state, component graph, service contracts).
- `runtime/nillang`: NilLang lexer/parser, compiler (`nilc`) and bytecode VM.
- `runtime/nilrt`: Process isolation sandbox with Linux namespaces, seccomp BPF filters, and permission broker.
- `runtime/nilui`: Reactive declarative UI framework with spring physics.
- `runtime/nilui-gpu`: DRM/KMS present path (raw KMS ioctls) + hand-rolled Wayland server (no libwayland) + CPU compositing into that present path. The Vulkan context is a stub (`new()` returns `Err`); there is no GPU backend yet — see `docs/maturity.toml`.
- `pkg/nilpkg`: Atomic package manager with Ed25519 signatures and SHA-256 integrity verification.

---

## 4. Native Platform Boundaries

The native platform is a **directed graph**, not a bag of crates: each layer may
depend only on the layers below it, and the boundary is enforced by tests, not
by habit. The rule for each technology:

| Technology | Crate | Owns | May depend on | Must not depend on |
| --- | --- | --- | --- | --- |
| **NilLang** | `runtime/nillang` | Language syntax, lexer/parser, bytecode (`.nib`), `nilc`, `NilVM`, app event handlers | `alap` (component types only), `nilui` (element conversion) | `nilshell`, `nilrt` supervision, hardware |
| **Alap** | `alap` | Framework: lifecycle, routing, reactive state + persistence, component graph, typed service contracts | `serde`, `serde_json` only (leaf crate) | `nilui`, `nilui-gpu`, `nilshell`, `nilrt`, `nilpkg`, `nillang` |
| **NilUI** | `runtime/nilui` | Widget/state/render model: layout, animation, hit-testing, rendering onto a backend trait | `alap`, `protocol`-free primitives | `nilshell` internals, `nilrt` |
| **nilui-gpu** | `runtime/nilui-gpu` | Presentation: DRM/KMS ioctls, dumb buffers, page flips, hand-rolled Wayland server, inputd→seat bridge | kernel UAPI, `libc`, graphics crates, `nilprotocol` | `alap`, `nillang`, `nilshell`, `nilrt` |
| **nilrt** | `runtime/nilrt` | Execution and isolation: install→launch, namespaces, seccomp, permission mediation, app lifecycle helpers | `nilpkg` (install path), `nilsd` IPC, kernel APIs | `alap`, `nilui`, `nillang`, `nilshell` |
| **nilpkg** | `pkg/nilpkg` | Distribution: signed `.nilax` manifests, verification, atomic install/uninstall, keys | crypto/filesystem crates | `alap`, `nilui`, `nilrt`, `nilshell` |
| **nilshell** | `shell` | Host UI shell: surfaces, input routing, app launch requests, system status | presentation/runtime/service crates | — (nothing depends on it) |

Consequences that are easy to get wrong:

- **`nilshell` depends on presentation and services; `nilui` must not depend on
  `nilshell` internals.** A widget model that imports the shell's screen types
  cannot be tested headless and cannot be reused by another host.
- **`alap` never calls `nilrt`.** Lifecycle transitions are reported through the
  `HostRuntime` trait (`alap::lifecycle`); the host (shell, simulator or a test)
  implements foreground/background/exit. This keeps the framework usable in a
  unit test and prevents an app-facing API from acquiring sandbox privileges.
- **`nilui-gpu` has no framework types.** It presents buffers; it does not know
  what a `Button` is. Layout and hit-testing belong to `nilui`.
- **`nilpkg` and `nilrt` deal in bytes, manifests and processes.** They do not
  import component or lifecycle types; `.nilax` install is complete before an
  app is launched.

Allowed direction (arrows read "depends on"):

```text
nilshell / nilsim (host: surfaces, input, app launch decisions)
      │
      ├──▶ runtime/nilui ──▶ alap
      ├──▶ runtime/nilui-gpu ──▶ DRM/KMS, Wayland wire protocol
      ├──▶ runtime/nillang ──▶ alap, nilui
      ├──▶ runtime/nilrt ──▶ pkg/nilpkg (install path)
      └──▶ pkg/nilpkg ──▶ signed manifests, filesystem

alap  ──▶ serde / serde_json          (leaf; no platform crates)
nilrt ──▶ kernel / nilsd              (no framework or presentation crates)
```

Verification: `cargo test -p alap --test boundaries` reads `alap/Cargo.toml`
and `runtime/nilui/Cargo.toml` and fails if the framework gains a dependency on
presentation, shell, execution or distribution crates, if `alap` gains a
`path =` dependency, or if `nilui` depends on `shell`/`nilshell`/`nilui-gpu`.
The lifecycle and persistence contracts themselves are in ADR-0033.

---

## 5. Evidence axes, milestone and the presenter budget

Every feature claim in this project carries three independent axes (the
columns of `docs/maturity.toml`, rendered into `README.md`). They must never
be collapsed into one another:

| Axis | Question it answers | Values |
|---|---|---|
| **Implemented** | Does the code exist, at what maturity tier? | production / functional-prototype / experimental / stub / not-implemented |
| **Tested** | What automated evidence exercises it? | `qemu` (boot harness) / `automated` (cargo/python tests, incl. the `nilsim --selftest` walkthrough) / `not-run` / `none` |
| **Hardware validated** | Has it run on a physical device? | `validated` / `qemu-only` / `not-validated` / `none` |

As of 2026-12-10 **no subsystem is hardware-validated**. The SELinux app domain
is the worked example of why the axes stay separate: `nilos_app_t` is
*implemented*, *tested* (enforcing QEMU boot with `--require-app`, zero AVCs),
and *not* hardware-validated — and an app talking to a service socket is a
fourth, still-open design item (a broker that grants a permission, accepts the
per-app uid, and makes the socket visible inside the sandbox), not a label.

**Current milestone gate** (maintainer decision, 2026-12-10): one real phone
(OnePlus 6T) booting Onuron OS, showing its own UI, with working touch,
persistent storage, and one `.nilax` app running securely, evidenced by logs
under `docs/evidence/`. Until that gate passes, the development order is
native-app security → complete native pipeline → OnePlus 6T bring-up → real
display/input → audio/camera/power → Android compatibility → production
hardening, and UI generations, additional apps and new daemons are frozen.
Tasks, dependencies and acceptance commands: `docs/development-plan.md`.

**Hardware-presenter performance budget (target, not measured).** ADR-0042
notes the simulator pays two soft-disc glow blends per frame and ~4× pixel
work for 2× supersampling; that is acceptable for a desktop simulator and is
*not* a hardware design. When the DRM/KMS presenter drives a real panel, the
budget to validate on the 6T (development-plan P1-6.5) is: damage-limited
redraw only (no full-frame composite per commit), the ambient-glow wash baked
into the background surface instead of blended per frame, supersampling off
by default unless the memory-bandwidth measurement justifies it, and the
presenter woken by the existing eventfd/commit signal rather than polling.
No frame-time number is claimed until a panel measures it.
