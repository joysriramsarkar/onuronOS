# 📘 Onuron OS (অনুরণ ওএস)

> **A lightweight, secure, Linux-based mobile operating system powered by the Alap (আলাপ) cross-platform framework, with a 100% Rust native userspace, native NilLang (.nil) app ecosystem (.nilax), and containerized Android compatibility.**

Onuron OS combines the reliability of the Linux LTS kernel, the memory safety and efficiency of a 100% Rust native userspace (PID 1 `nilinit`, NilHAL, system daemons, `nilrt` runtime, and declarative UI shell; Android host lab integration uses a thin Java/JNI bridge), and an isolated containerized Android compatibility layer—built with a bloat-free, zero-telemetry philosophy.

Official architectural ecosystem:
> **"Onuron OS — powered by NilLang + Alap"**

---

## 📊 Subsystem Maturity & Reality

To maintain radical engineering honesty and credibility, Onuron OS uses a 5-tier **implementation** classification:
- 🟢 **Production-ready**: Fully implemented, hardened, and verified in real environments.
- 🔵 **Functional prototype**: Usable in QEMU / development prototypes, core logic working.
- 🟡 **Experimental**: Under active development; partial implementation or architecture scaffold.
- 🟠 **Stub / simulated**: Skeleton daemon or UI-level simulation; underlying hardware/protocol not yet wired.
- 🔴 **Not implemented**: Architecture planned or designed; implementation pending.

Implementation is reported separately from **integration** and **hardware**, so a working code path is never mistaken for a working device:
- **Integration**: `real` (a real code path is wired), `simulated` (the user-facing path fabricates data), `ui-only` (a screen exists without the backing subsystem), `none` (nothing is wired).
- **Hardware**: `validated` (observed on physical hardware), `qemu-only` (verified under QEMU), `not-validated` (no hardware run), `none` (no hardware involved or not implemented).

Entries that omit these fields get a safe default derived from `tier`/`simulated` (`docs/maturity.toml` documents the rules).

<!-- BEGIN GENERATED: maturity -->
| Subsystem / Feature | Implementation | Integration | Hardware | Details & Reality |
|---|---|---|---|---|
| **Linux Kernel Boot (x86_64)** | 🔵 Functional prototype | `real` | `qemu-only` | Linux LTS 6.6 x86_64, bootable under QEMU with initramfs; boot completes in ~600ms with 18 services active (7 core readiness sockets verified) |
| **System Init (nilinit)** | 🔵 Functional prototype | `real` | `not-validated` | PID 1 init, mounts /proc /sys /dev /run, cgroups v2, SELinux, supervision, socket activation, recovery path |
| **Storage Hierarchy** | 🔵 Functional prototype | `real` | `qemu-only` | /data ext4 persistent disk on virtio-blk + tmpfs fallback; mobile layout (/system, /vendor, /data/app, /data/system, /data/config) |
| **QEMU Boot Automation** | 🔵 Functional prototype | `real` | `qemu-only` | Headless QEMU boot smoke test, persistent data disk, two-phase reboot persistence test |
| **DRM/KMS Direct Compositor (nilui-gpu)** | 🔵 Functional prototype | `real` | `not-validated` | Real /dev/dri/card* ioctl path: card enumeration, GETRESOURCES/GETCONNECTOR/GETENCODER/GETCRTC discovery, preferred-mode selection, CREATE_DUMB+MAP_DUMB+ADDFB2 scanout buffers, SETCRTC, and VBLANK-synchronised page flips that block on DRM_EVENT_FLIP_COMPLETE; plus a 2D rasterizer, touch compositor, bootsplash and presentation demo. ioctl request numbers and UAPI struct sizes are asserted against the kernel headers. NOT yet validated on physical hardware: no DRM node exists in the dev container, so the panel path is unproven |
| **Wayland Compositor (nilui-gpu, hand-rolled protocol)** | 🔵 Functional prototype | `real` | `not-validated` | A Wayland server written directly against the wire protocol (no libwayland): message framing, wl_display/wl_registry/wl_compositor/wl_surface/wl_shm/wl_shm_pool/wl_buffer/wl_callback/wl_output/wl_seat/wl_touch/wl_pointer/wl_keyboard, SCM_RIGHTS descriptor passing (including the keyboard keymap memfd), memfd pools, and wl_display.error before close; xdg-shell core (xdg_wm_base/xdg_surface/xdg_toplevel/xdg_popup, configure/ack, title/app_id, ping/pong, cascade-safe role lifetime) is implemented. Seat v7 advertises pointer+keyboard+touch; wl_pointer enter/leave/motion/button/axis+frame, wl_keyboard keymap/enter/leave/key/modifiers/repeat_info and wl_touch down/motion/up/frame/cancel (implicit per-id grab, `frame` per sample, `cancel` on teardown) are delivered through `inject_pointer`/`inject_key`/`inject_touch`. The real source is `wayland/inputd.rs` (ADR-0040): it consumes `services/inputd` over framed nilprotocol, asks for the tracker's geometry (0x0204/0x0205), scales to the output, hit-tests with the same `plan()` compositing uses, and ignores gesture variants because the raw contacts already represent them; nothing in the compositor reads /dev/input. Committed surfaces are composited on the CPU (scale-to-fit, source-over alpha, fullscreen/tiled layouts) into the existing DRM/KMS present path, with an eventfd wake so a presenter blocks instead of polling; `wl_region`, `wl_surface.damage`/`damage_buffer` and damage-limited redraw composite only the damaged rectangles (coalesced, byte-identical to a full redraw) with `CompositorStats` under `ONURON_TRACE=1`. Verified by 194 in-crate tests plus integration tests over real sockets: pointer/keyboard delivered to a separate client process (including the keymap fd), damage byte-equality, a fake inputd driving touch/key events into a real Wayland client with geometry scaling, and an absent-inputd retry/shutdown check. NOT implemented: linux-dmabuf/GPU buffer import, cursor rendering, pointer/keyboard grabs, key repeat, popup constraint adjustment/repositioning, subsurfaces, xdg-decoration, enforced opaque/input regions, non-1 buffer_scale rendering, touch-to-focus (keyboard focus remains compositor policy), palm rejection/pressure/rotation in the geometry payload, and inputd-driven device hotplug. No stock toolkit has been run and no physical panel has run this |
| **First-Boot Setup (OOBE)** | 🔵 Functional prototype | `real` | `not-validated` | Name & PIN setup wizard, writes configuration to /data/config |
| **Lock Screen (PIN)** | 🔵 Functional prototype | `real` | `not-validated` | Argon2id PIN record (m=19456 KiB, t=2, p=1, parameters encoded in the record) with constant-time verify; v1 SHA-256 and legacy plaintext records verify once and are rewritten, and failed attempts use a tested capped backoff. The schedule is process-local; no TEE or hardware-backed secret |
| **Shell Design System (OnuronOS 2.0 / HarmonyUX)** | 🔵 Functional prototype | `real` | `not-validated` | Sampled 2.0 "নীল-শাঁখা" 4-theme tokens (Light/Dark/AMOLED/Auto), measured 390x796 metrics, vector icon set, HarmonyUX live Service Cards, floating bottom dock, split Control Center, Super Device Hub, Indian & Global Services Hub (`AppServices` with UPI intent, ERSS 112/911, Sachet CAP 1.2 probe, NavIC probe, Passkey preview), toggleable HarmonyUX on-screen touch keyboard (`kbd:toggle` with QWERTY/symbol layouts & Indic IME commit), and Lockscreen ERSS `112` emergency bypass (`lock:emergency` without unlocking normal apps); 39 shell screens covered in the simulator walkthrough (715 registered controls via `shell_tap`, 33-check selftest) and 37 screens x 3 palettes exported headlessly; not yet validated on physical display hardware |
| **Home Launcher** | 🔵 Functional prototype | `real` | `not-validated` | HarmonyUX live Service Cards (Super Device + Services Hub), 4-column native grid (12 core tiles), separated Android Compatibility shelf, live battery/storage/package telemetry strip, floating 4-item bottom dock, and app drawer for remaining native apps |
| **Phone App** | 🔵 Functional prototype | `simulated` | `not-validated` | Dialer UI, persistent contacts (/data/contacts/) and call history (/data/calls/); VoLTE call layer uses simulated fallback when modem hardware is absent [SIMULATED] **[SIMULATED]** |
| **Messages App** | 🔵 Functional prototype | `real` | `not-validated` | SMS message threads, composer, reply & delete with atomic persistent storage under /data/sms/ |
| **Files App** | 🔵 Functional prototype | `real` | `not-validated` | Directory explorer for /data, /etc, /tmp, /data/app |
| **Settings App** | 🔵 Functional prototype | `simulated` | `not-validated` | System settings UI for Network, Sound (nilaudio), Display, Security (PIN change), Battery, Storage usage, and Accessibility (i18n); SELinux/fscrypt report simulated fallback when unmounted [SIMULATED] **[SIMULATED]** |
| **Notification Center** | 🔵 Functional prototype | `real` | `not-validated` | Persistent notification store (/data/notifications/notifications.json) wired to notifyd (/run/nilos/notify.sock) with post, dismiss, clear, and SMS integration |
| **Permission Broker** | 🔵 Functional prototype | `real` | `not-validated` | JSON-persisted grants with 7-day auto-revoke; atomic writes and corrupt-database quarantine; clock-skew safe |
| **Namespace Sandbox** | 🔵 Functional prototype | `real` | `not-validated` | unshare(CLONE_NEWPID|CLONE_NEWNS|CLONE_NEWIPC|CLONE_NEWUTS) + private mount propagation + chroot/pivot_root with chdir(/) escape fix |
| **Seccomp BPF Filter** | 🔵 Functional prototype | `real` | `not-validated` | Real prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER) syscall allowlist (~110 syscalls) with an arch guard; strict apps additionally route path syscalls through a user-notification supervisor (EACCES on denied paths, fail-closed without a listener) |
| **URI Intent & Deep-Link Router (nilrt)** | 🔵 Functional prototype | `real` | `not-validated` | Canonical URI parser & deterministic router for `upi://pay` (NPCI spec: VPA, bounded decimal amount, 3-char currency, 4-digit MCC), `tel:`, `sms:`, `mailto:`, `geo:`, `https://`, and `onuron://service/...`; fails closed as `NoHandler` for `upi://pay` until an explicit `.nilax` or Android-container PSP handler is registered (no live NPCI/bank settlement backend) |
| **SoftBus Distributed Mesh** | 🔵 Functional prototype | `simulated` | `not-validated` | Real mDNS-SD peer discovery + Quinn QUIC/TLS 1.3 transport; typed Super Device peer capability profiles (`SoftBusPeerProfile`, `SoftBusDeviceKind`, `SoftBusCapability`) and continuity handoff (`SoftBusHandoffEnvelope`/`SoftBusHandoffAck`) over `nilprotocol` (`0x0C01`–`0x0C05`) with local paired-peer persistence; `list_super_device_peers()` sets `is_simulated = true`, `send_handoff_envelope()` fails closed, and the UI marks offline peers/handoffs [SIMULATED] **[SIMULATED]** |
| **Input Daemon (inputd)** | 🔵 Functional prototype | `real` | `not-validated` | Linux evdev multitouch/key reader with calibration, rotation and gesture recognition (Tap, DoubleTap, LongPress, Swipe, Drag, Pinch), served over framed nilprotocol IPC (`/run/onuron/input.sock`) with per-client authorization. `InputEvent` and `SwipeDirection` now live in `nilprotocol` (one canonical model; JSON shape unchanged), and the daemon answers `InputGeometryRequest` (0x0204/0x0205) with the tracker's real dimensions. `InputInjectEvent` (0x0203) is a test/bring-up door: it is refused unless `NILOS_DEV_INPUT_INJECT=1`, so a client cannot forge a tap the shell treats as real. The Wayland compositor consumes the stream through `wayland/inputd.rs` (ADR-0040), scaling from this geometry and ignoring gestures (the raw contacts already represent them). The tracker is still initialised with 1080x2340 (a fajita-shaped default, not a HAL read), nilhal has a second evdev parser, and nothing has been exercised on a physical touchscreen |
| **Power Daemon (powerd)** | 🔵 Functional prototype | `real` | `not-validated` | NilHAL sysfs & Android BatteryManager bridge, wakelock governor, screen timeout, performance modes. Battery telemetry is served over the versioned `nilprotocol` frame contract (`PowerGetBattery`/`PowerBatteryInfo`) and consumed via `runtime/nilpower`; the daemon reports a failed IPC bind as `[ FAIL ]` rather than a false OK |
| **Network Daemon (netd)** | 🔵 Functional prototype | `real` | `not-validated` | NilHAL Linux sysfs & Android ConnectivityManager bridge, link status, DNS, and network IPC. Interface state is served over the versioned `nilprotocol` frame contract (`NetGetState`/`NetStateInfo`) and consumed via `runtime/nilnet`; the daemon reports a failed IPC bind as `[ FAIL ]` rather than a false OK |
| **Native Language & Platform (nillang / nilc)** | 🔵 Functional prototype | `real` | `not-validated` | Native NilLang parser, AST, portable bytecode compiler (nilc), declarative UI engine (NilVM), and end-to-end integration with nilpkg & nilrt. Native operations are gated by one capability table (`capabilities.rs`, printed by `nilc capabilities`), and a deterministic parser/VM/bytecode smoke fuzzer runs with fixed seeds; integer overflow and runaway string growth are typed errors, not panics. Coverage-guided fuzzing and Miri are not run |
| **NilLang Native Capabilities (@Native)** | 🔵 Functional prototype | `real` | `not-validated` | Apps declare a host operation (`@Native send = "matrix.send" (room, text) -> status`); the declaration is parsed, survives the bytecode round-trip and is enumerable before launch. A call needs both a granted capability (`network` for net./http./matrix./fetch) and a host-registered binding in `NativeRegistry`; a missing binding fails with NoNativeBinding and a failure is written into the app's declared result state instead of being swallowed. `invoke_host_call` no longer fabricates network/audio/camera success. Only one binding exists today (`matrix.send`); per-app UID/signature enforcement at launch is nilrt's job and is NOT applied on this path [see ADR-0014] |
| **NilLang Event Handlers & Expressions** | 🔵 Functional prototype | `real` | `not-validated` | `on <event> { ... }` handlers replace the old hardcoded btn_launch/btn/set_* dispatcher: statements are assignment, `let` locals (block-scoped, never in persisted state), `native <declared>`, `if/else`, `while`, `break`/`continue` (loop-only, a callee cannot break the caller), and `return`; user functions (`func name(a,b) { ... }`, parameters local to the frame, `MAX_CALL_DEPTH` 32) are callable from expressions. Expressions cover integers, strings, booleans, state variables, + - * / %, == != < <= > >=, && || !, parentheses and the builtins len/int/str/upper/lower/now (string concat with `+`). Handlers survive the bytecode round-trip and are matched by control id. A handler that starts and fails (unknown variable, type error, divide by zero, denied capability, 16384-step budget shared by the whole dispatch) returns false and records the reason plus line/column in NilVM::last_error; partial state is not rolled back. Still missing: native calls inside expressions, Result/Option, for/match, labeled loops, multi-app selection, real painting [ADR-0016, ADR-0032] |
| **NilSend (Matrix sender, NilLang)** | 🔵 Functional prototype | `real` | `not-validated` | `apps/nilsend/src/main.nil` is a native NilLang app whose only privileged act is the declared `matrix.send` host operation; it contains no socket code. Full local lifecycle: `nilsend build` compiles it and packs a signed `.nilax` with nilpkg (dev key, not a release trust anchor), `install` runs nilpkg install_local + verify_installed, and a send executes the installed, signature-verified package with exactly the manifest's `network` permission and nilrt's executable resolver. Matrix login (password) + joined-room listing + a `0600` session file (session wins over env, room: CLI > session > env). Network work runs on a worker thread; the frame loop folds its output into the terminal. Unconfigured/missing-binding/destination-denied failures are reported by name. Verified against a loopback HTTP homeserver (login/rooms/send). Not packaged with a release key, not launched through nilrt's kernel sandbox (in-process VM on the simulator), no E2EE/SSO/token refresh/room names |
| **Integrity Descriptor Prototype (custom, not Android AVB)** | 🟡 Experimental | `real` | `not-validated` | `build/mkvbmeta.py` writes and verifies a self-consistent `ONURON_VBMETA_V1` text descriptor (partition name, image size, SHA-256 root hash, Ed25519 signature and embedded public key). It is NOT an Android vbmeta image: no bootloader parses it, `verify` without `--pubkey` only proves the descriptor matches its own embedded key, and the fajita pipeline builds no vbmeta.img on purpose. Release signing (ADR-0035) and update verification are separate and real; boot-time verification, dm-verity enforcement, rollback protection and TPM/TEE measured boot are absent (ADR-0039) |
| **Signed A/B Updates (nilupd)** | 🔵 Functional prototype | `real` | `not-validated` | Signed single-image and multi-file payload updates (Ed25519 manifest over SHA-256 file list, trusted/revoked publisher, replay/downgrade guard) staged into the inactive slot and flipped with an atomic rename; journaled recovery and reversible rollback. Ten-point power-cut matrix runs in tests (test-only crash injector). No real hardware power cut, no remote multi-file fetch or publisher packaging CLI, and no file metadata (ownership/xattrs/capabilities/SELinux) preservation yet |
| **Storage Encryption (nilkeyd, fscrypt v2)** | 🔵 Functional prototype | `real` | `qemu-only` | PIN + device-secret wrapped master key (AES-256-GCM/Argon2) applies a Linux fscrypt v2 policy at PIN unlock; GET/SET policy checks make re-apply idempotent and reject a different key. Explicit lock evicts the key (FS_IOC_REMOVE_ENCRYPTION_KEY) and reports a busy key as still resident instead of false success. QEMU-proven on a real ext4 -O encrypt disk including a reboot. New files only, no TEE, no suspend-time eviction, no legacy plaintext migration |
| **App Permission Mediation (seccomp user-notification)** | 🔵 Functional prototype | `real` | `not-validated` | Strict installed apps install a SECCOMP_RET_USER_NOTIF filter and a supervisor resolves open/creat/unlink/mkdir/rename/truncate paths (legacy and *at forms) against granted permissions; device, outside-data-dir, symlink-escape and /proc/self/root accesses return EACCES while a data-dir write succeeds. Unsupported kernel or a broken listener aborts the launch. Allow uses CONTINUE and is not race-free; mediated pivot_root apps and arm64 are untested |
| **Backup, DNS, Media, Speech, Chunk & Trace Daemons** | 🔵 Functional prototype | `real` | `not-validated` | backupd (encrypted .nilbak create/status), dnsd (hosts + TTL cache resolve), mediad (scan/query), nilsr (announce/focus/expand), nilstore (chunk put/get/has) and niltrace (ftrace start/stop/mark) serve framed nilprotocol IPC on /run/nilos/*.sock with ipc-policy authorization; handle_frame tests cover round-trips and malformed payloads. Not exercised on hardware; niltrace falls back when ftrace is absent |
| **Package Manager (nilpkg)** | 🔵 Functional prototype | `real` | `not-validated` | Signed .nilax package format (nilpkg pack), atomic unpack & install, upgrade with rollback, uninstall, crash-recovery journal, cross-process locking, key trust/revocation, and shell integration |
| **SBOM & Release Verification** | 🔵 Functional prototype | `real` | `not-validated` | Deterministic CycloneDX 1.5 SBOM generated from Cargo.lock (sorted components, purl, lock checksums, no timestamps) with a --check drift gate; release directory verification checks checksums.txt digests and sizes, manifest kernel/initramfs digests and sizes, required artifacts, and runs the signed-update verifier. --require-signature makes every SKIP a FAIL with a named reason (unsigned, bad signature, untrusted publisher, no trust store, no tooling); an end-to-end test signs with a committed TEST-ONLY anchor and proves tamper/wrong-key/truncation rejection. No release key exists and the test anchor must never be provisioned on a device |
| **SELinux Policy (minimal CIL)** | 🟡 Experimental | `none` | `none` | CIL policy compiles with secilc into policy.33 (classorder with capability/capability2 split, process dyntransition/setcurrent/setsockcreate, fd use, system_u/system_r/object_r roles, kernel/security/unlabeled SIDs, rootfs/tmpfs/ext4/etc labeling). Every one of the 33 supervised daemons has a domain, an exec type, a typetransition, a file_context and a readiness marker (15-service-domains.cil + 45-service-access.cil for the second wave, per-service data types for six daemons); neverallow rules forbid app->init, raw device/input and /data writes. Kernel contract proven by build/selinux-probe.py on a 6.6.110 kernel built by build/selinux/build-selinux-kernel.sh: selinuxfs mounts, policy.33 loads, PID 1 binds kernel_t -> init_t, enforce=1, security.selinux xattrs work on rootfs and tmpfs. tools/nilselinux labels the rootfs before policy load; nilinit fails closed on labeling/load/setcon/enforce. QEMU initramfs enforcing boot proven by build/qemu-selinux-test.py --require-zero-avc --require-domains --require-ipc --require-app: 336 labels, policy loaded, PID 1 init_t, enforce=1, 33 services active, core healthy, zero AVC denials, all 33 services self-reporting their own domain, all nine socket-activated services answering a framed Ping with a Pong through the real activation path (setsockcreate-labelled listener, connectto, accept, read/write), the confined shell reaching powerd/netd/nilbus/notifyd through its own client libraries, and a signed .nilax app (tools/nilapp-probe) installing with nilpkg and running as nilos_app_t with an isolated uid from its installed payload (nilrt selinux_context, nnp_nosuid_transition policy capability). Caveat: an app talking to a service socket, MCS/per-app categories, a device root filesystem and physical hardware are unproven; the QEMU boot uses rootfstype=tmpfs; 271 unmatched files get the explicit rootfs_t default; and authd/crashd/logd/ntpd share nilos_data_t for /data/system and /data/logs |
| **Canonical Framed IPC (nilprotocol)** | 🔵 Functional prototype | `real` | `not-validated` | Length-prefixed binary wire frame (ONUR magic, versioned headers, bounded 1 MiB payloads) wired across core daemons |
| **Audio Policy Server & Mixer (audiod)** | 🔵 Functional prototype | `simulated` | `not-validated` | Stream focus arbitration (EmergencyCall > VoiceCall > Alarm > Notification > Media), dynamic volume ducking, ALSA PCM routing (Speaker, Earpiece, Headset, Bluetooth); audio output simulated when ALSA hardware is absent [SIMULATED] **[SIMULATED]** |
| **Camera HAL & Streaming Daemon (camerad)** | 🔵 Functional prototype | `simulated` | `not-validated` | Linux V4L2 & vendor HAL sensor discovery, image capture pipeline with frame buffers, LED torch control, preview state management; frame buffer simulated when V4L2 hardware is absent [SIMULATED] **[SIMULATED]** |
| **Bluetooth Subsystem (btd)** | 🔵 Functional prototype | `real` | `not-validated` | Linux sysfs /sys/class/bluetooth/ & RFKILL adapter discovery, device pairing state, scan discovery |
| **Cellular Telephony Daemon (telephonyd)** | 🔵 Functional prototype | `simulated` | `not-validated` | Modem detection via sysfs & dev nodes (/dev/ttyUSB*, /dev/cdc-wdm*), SIM state management, VoLTE registration, call lifecycle, SMS store; Indian ERSS (`112`, `100`, `101`, `102`, `108`, etc.) & global (`911`, `999`, `110`, `119`, `000`, `111`) emergency classifier with lockscreen/no-SIM bypass routing; OASIS CAP 1.2 XML/JSON & 3GPP TS 23.041 cell-broadcast parser (NDMA Sachet area/expiry/dedup atomic store, `AT+CSCB?`, IPC `0x0410..=0x0415`); `ServiceStatusPayload.is_simulated` & emergency routing report simulated baseband when modem hardware is absent [SIMULATED] **[SIMULATED]** |
| **Android Boot Image Tooling (mkbootimg.py)** | 🔵 Functional prototype | `real` | `not-validated` | Pure-Python Android boot image (boot.img) packager & unpacker supporting headers v0-v4, DTB & initramfs bundling, reproducible builds, and fastboot flashing |
| **Hardware Watchdog (nilwdt)** | 🔵 Functional prototype | `real` | `not-validated` | Feeds /dev/watchdog with configurable interval/timeout, subsystem health monitoring, trip-on-hang, and graceful disarm |
| **Android Compatibility Layer** | 🔵 Functional prototype | `real` | `not-validated` | Real container lifecycle in nilandroidd: rootfs probe requires an executable Android init; launch unshares USER/NS/IPC/UTS/NET, maps uid/gid, then unshares PID and forks so the container init is really PID 1 (the direct spawn is a shim that waits and mirrors the exit status); bind mounts (/system,/vendor,/data) are applied before pivot_root because their sources are host paths, virtual filesystems (/proc,/sys,/dev,/tmp) after it; exec uses the in-container path and the old root is detached at its in-root location. cgroup v2 limits are attached to the shim and the container init. Verified end-to-end by build/android/container-launch-test.py against a stub rootfs (PID 1, pivot_root, /system bind, /data write-through). No Android userspace is bundled, so no Android UI exists |
| **Android Kernel Contract Probe (binderfs)** | 🔵 Functional prototype | `none` | `none` | ADR-0017 step 1–2 as a runnable gate: build/android/compat-probe.c is a static guest init that mounts binderfs, creates and opens a binder device (BINDER_CTL_ADD, accepting a device pre-created by CONFIG_ANDROID_BINDER_DEVICES), mounts cgroup v2 and creates a child cgroup, unshares a mount namespace that is mounted into and cleaned up (mountinfo before/after compared), and unshares a PID namespace where the forked child must become PID 1. build/binderfs-probe.py compiles it, writes the newc initramfs itself, boots QEMU and reports PROBE lines; a missing binderfs (ENODEV) exits 77 with the exact CONFIG symbols instead of a fake pass, and --require-ready makes it a failure. Measured: pinned Alpine vmlinuz-virt 6.6.110 = 77 (binderfs ENODEV; cgroup2/mount-ns/PID-ns OK), kernel from build/android/build-binderfs-kernel.sh = exit 0 with all checks OK and no leaked mounts. No container image, APK, graphics or nilinit supervision is exercised yet |
| **Android Container Launch (stub rootfs proof)** | 🔵 Functional prototype | `real` | `not-validated` | Two harnesses prove the launch path with a stub rootfs: build/android/container-launch-test.py runs nilandroidd's real `--launch-once` path from a test process, and build/android/container-boot-test.py boots the initramfs and lets nilinit (PID 1) run it through a supervised service (bootstrap mounts a dedicated tmpfs, copies the layout, execs nilandroidd). Both assert: init is PID 1 in a new PID namespace, pivot_root hides the host root (rootfs-only marker), /system is bind-mounted from container storage, /data is read-write with host write-through, and the manager reaps to STOPPED; the boot harness also asserts 'boot completed'. Found and guards four spawn-path defects (PID ns applies to children, exec path after pivot, bind sources applied post-pivot, old-root detach path), the initramfs-specific pivot_root EINVAL (anchor retry), and the fact that create_user_ns() refuses a chrooted process, so an all-initramfs image cannot add a user namespace even with CONFIG_USER_NS=y. The boot proof therefore runs with the explicit, warned ONURON_ANDROID_ALLOW_NO_USERNS=1 bring-up flag; the product default fails closed and the direct harness exercises the userns path on a real root. nilinit also gained an explicit onuron.selinux=off bring-up opt-out. Still not Android: no zygote/Binder/SurfaceFlinger, no APK |
| **Android screen (nilshell)** | 🟠 Stub / simulated | `ui-only` | `none` | The screen reports the real container state from nilandroidd, but no guest Android userspace or graphics passthrough is bundled, so no Android UI can be shown [SIMULATED] **[SIMULATED]** |
| **Diagnostic Terminal (nilshell)** | 🔵 Functional prototype | `real` | `not-validated` | Real command execution: builtins run in-process (cd/pwd/export/unset/echo/which/clear/exit), every other command is resolved against $PATH and spawned as a child process with stdin/stdout/stderr wired, output capped at 64 KiB and commands killed after 20 s; exit status is reported verbatim |
| **NilHAL Unified Subsystem** | 🔵 Functional prototype | `real` | `not-validated` | Rust trait abstraction with explicitly simulated Fake/QEMU backends for CI, plus Linux sysfs/evdev and Android-host scaffold backends. Linux backend does not fabricate success: present_frame, wifi scan/connect, cellular toggle, camera capture/preview, ALSA play/record/route/volume-set, Bluetooth power/discovery/pair, telephony hangup/answer, and power timeout/performance/wakelock writes return Err (BackendUnavailable/DeviceNotFound/UnsupportedOperation/IoError) when no device/backend exists. Hardware readings carry provenance (`HalValue`/`CapabilityMatrix`, ADR-0028): display panel size is parsed from a connected `/sys/class/drm/*/modes` entry or `/sys/class/graphics/fb0/virtual_size` and is reported `Unavailable` with getter `(0,0)` when absent; refresh rate is `Unavailable` with getter `0` because those sysfs files do not expose it; brightness is read from `/sys/class/backlight/*` and is `Unavailable` with getter `0` (never 80) when absent or malformed; `LinuxInput` opens `/dev/input/event*` with EVIOCGBIT/EVIOCGABS/EVIOCGNAME probing and non-blocking `struct input_event` decoding, and `input_status()` lists the open devices. Remaining simulated/placeholder surface, precisely: (1) HalBatteryInfo values are placeholders with is_simulated=true when no /sys/class/power_supply capacity was read (Linux), and hardcoded is_simulated=true in QEMU/Fake/Android power; (2) infallible getters without provenance: Linux get_master_volume=80 (capability matrix marks audio.alsa Unavailable), sensor getters return zeros/None; (3) Linux evdev input reports raw device coordinates and has not been exercised on a physical touchscreen; (4) VulkanContext (nilui-gpu vkctx) is STUB: new() returns Err, no Vulkan instance/device exists; (5) QEMU/Fake backends are simulated by design and labelled [SIMULATED] where user-facing, and the Android host backend's display/input values are hardcoded scaffolds marked Simulated in the matrix. No physical panel, backlight or input device validated |
| **S25 Hosted Mobile Runtime** | 🔵 Functional prototype | `real` | `not-validated` | Samsung Galaxy S25 (Snapdragon 8 Elite) 120Hz AMOLED runtime & JNI bridge (android-host/) |
| **Operating Modes (1, 2, 3)** | 🟡 Experimental | `real` | `not-validated` | Mode 1 (QEMU) working; Mode 2 (Galaxy S25 Hosted Lab) in progress; Mode 3 (Future Bare Metal Phone) not implemented |
| **Status Bar (service-backed telemetry)** | 🔵 Functional prototype | `real` | `not-validated` | Battery, Wi-Fi/cellular and clock indicators are read from the owning services (`powerd` via `nilpower`, `netd` via `nilnet`), not from `/sys` directly. Each indicator falls back to a visibly-marked `[SIMULATED]` value only when its service is unreachable, and the cellular bars honour the local airplane-mode toggle when no modem hardware exists |
| **Alap Framework (alap)** | 🔵 Functional prototype | `real` | `not-validated` | Declarative mobile application framework: component graph, router stack, typed system service contracts, an explicit lifecycle transition table (illegal transitions are reported, callbacks fire once, dispose clears them), a `HostRuntime` boundary for foreground/background/exit (no nilrt dependency), and a versioned, deterministically serialized, atomically written state store that rejects corrupt/unknown records instead of resetting them. Background execution, notifications and permission prompts are still absent (ADR-0033) |
| **Canonical Target Registry** | 🔵 Functional prototype | `real` | `not-validated` | ADR-0002 canonical target registry and fail-closed flashing safety gates (qemu-x86_64, qemu-aarch64, android-host-arm64, oneplus-fajita) |
| **Calculator App** | 🔵 Functional prototype | `real` | `not-validated` | Scientific arithmetic evaluator (precedence, parentheses, exponents, modulo, trig/log/sqrt, Bengali digits, persistent history) with interactive UI |
| **Notes App** | 🔵 Functional prototype | `real` | `not-validated` | Persistent notebook (/data/notes/notes.json) with atomic writes, creation, editing, tagging, priority, search, and deletion |
| **Music Player App** | 🔵 Functional prototype | `simulated` | `not-validated` | Filesystem audio scanner (/data/music), playlist persistence, and audiod (nilaudio) volume/mute/route control; audio output simulated when ALSA hardware is absent [SIMULATED] **[SIMULATED]** |
| **Camera Viewfinder App** | 🔵 Functional prototype | `simulated` | `not-validated` | Viewfinder UI wired to nilcam::CameraClient (get_info, capture_frame to /data/dcim, set_torch, sensor switch); frame buffer simulated when V4L2 hardware is absent [SIMULATED] **[SIMULATED]** |
| **SoftBus Test App** | 🔵 Functional prototype | `real` | `not-validated` | Demonstration of SoftBus mesh capabilities (busdemo, bridgedemo, animdemo) |
| **Browser (native web engine)** | 🔵 Functional prototype | `real` | `not-validated` | Real HTTP/HTTPS fetch over ureq/rustls with a 20 s timeout and 512 KiB body cap; HTML reduced to text (script/style contents dropped, block tags become line breaks, entities decoded), title extraction, bounded scrolling; CSS, JavaScript and images are not rendered and the UI says so. One engine (runtime/nilweb) backs both the shell Browser screen and the standalone `browser` app |
| **NilBrowser (simulator host webview)** | 🟡 Experimental | `simulated` | `none` | Windows-only WebView2 (Evergreen Chromium) embed used by the desktop simulator host; not part of the mobile native platform and never built on Linux/ARM. The shell drives it through one contract: mobile UA + Client Hints + viewport overrides, and live navigation telemetry (URL after redirects, real document title, loading state, back/forward availability, readable navigation-failure reason) so the omnibar and toolbar show the page that actually loaded. Back/forward walk the engine's own history; a missing WebView2 runtime is reported instead of drawn as a blank page [SIMULATED host, real Chromium] **[SIMULATED]** |
| **Indic Multi-Script Phonetic IME (nilimed)** | 🔵 Functional prototype | `real` | `not-validated` | Rule-based phonetic transliteration engine supporting Bengali (`bn`), Hindi/Devanagari (`hi`), and English (`en`) pass-through over `nilprotocol` (`ImeTransliterate` / `ImeTransliterateLang`); `nilsim` region settings cycle `bn-IN`/`hi-IN`/`en-IN`/`en-US` |
| **Biometric & Passkey Auth (authd)** | 🔵 Functional prototype | `real` | `not-validated` | Salted SHA-256 fingerprint template matching with lockout policy plus Ed25519 + SHA-256 FIDO2/WebAuthn-style passkey store (`PasskeyStore`) with per-RP assertion signing, monotonic `sign_count`, and strict verification; wired over canonical framed `nilprotocol` IPC (`0x0610..=0x0616` on `/run/nilos/auth.sock`) and typed `runtime/nilauth::AuthClient` client boundary (`try_*` strict IPC calls + `status()` returning `AuthStatusPayload` with `is_simulated = true` honest fallback when unreachable); no physical fingerprint sensor validated in container |
| **GNSS & Indian NavIC NMEA Parser (nilhal)** | 🔵 Functional prototype | `real` | `not-validated` | NMEA-0183 parser (`$GPGGA`/`$GNGGA`/`$GIGGA`, `$GPRMC`/`$GNRMC`/`$GIRMC`, `$G*GSV`) with XOR checksum verification and Indian NavIC/IRNSS (`GI` talker ID) detection; `GnssFix::default()` reports `is_simulated = true` without hardware, `nilsim` NavIC probe labels output [SIMULATED], and no physical GNSS receiver has been validated |
<!-- END GENERATED: maturity -->
---

## 🗺️ 6-Phase Engineering Roadmap

Onuron OS adheres to a sequential 6-phase engineering trajectory:

```
┌─────────────────────────────────────────────────────────────┐
│  Phase 1: Bootable Prototype (Completed)                    │
│  Linux kernel → nilinit (PID 1) → virtual filesystems       │
│  → QEMU boot automation                                     │
└──────────────────────────────┬──────────────────────────────┘
                               ▼
┌─────────────────────────────────────────────────────────────┐
│  Phase 2: Usable Prototype & Shell Architecture (Completed) │
│  Persistent /data · PIN Lockscreen · OOBE · Launcher ·      │
│  Files · Settings · SoftBus P2P Mesh                        │
└──────────────────────────────┬──────────────────────────────┘
                               ▼ (CURRENT FOCUS)
┌─────────────────────────────────────────────────────────────┐
│  Phase 3: Real Hardware & Core Subsystems                   │
│  DRM/KMS Framebuffer · evdev Input Daemon (inputd) ·        │
│  Power Daemon (powerd) · Network Daemon (netd) ·            │
│  Ed25519 Signed nilpkg · ARM64 QEMU · hardware bring-up (planned) │
└──────────────────────────────┬──────────────────────────────┘
                               ▼
┌─────────────────────────────────────────────────────────────┐
│  Phase 4: Native Application Platform                       │
│  NilLang Native Apps (.nil) · Alap Framework · NilUI ·      │
│  .nilax Package Verification · Granular UID Sandboxing      │
└──────────────────────────────┬──────────────────────────────┘
                               ▼
┌─────────────────────────────────────────────────────────────┐
│  Phase 5: Containerized Android Compatibility               │
│  LXC/Waydroid Container · Binder shim translation ·         │
│  Headless Android Framework integration                     │
└──────────────────────────────┬──────────────────────────────┘
                               ▼
┌─────────────────────────────────────────────────────────────┐
│  Phase 6: Production Hardening                              │
│  Verified Boot · A/B OTA Updates · fscrypt v2 Encryption ·   │
│  SELinux Enforcing · Automated Security Test Matrix         │
└──────────────────────────────┘
```

---

## 📚 Technical Documentation

Modular architectural specifications are located in [`docs/`](docs/):

- **[Architecture](docs/architecture.md)** — Architectural layers, memory-safety principles, and IPC design.
- **[Boot Process](docs/boot-process.md)** — Boot chain, storage hierarchy, `nilinit` PID 1, and socket activation.
- **[DRM/KMS Compositor](docs/drm-kms-compositor.md)** — DRM/KMS framebuffer architecture, page-flipping, and Wayland IPC.
- **[Security](docs/security.md)** — SELinux policy, namespace sandboxing, Ed25519 package verification, and zero-telemetry charter.
- **[UI System](docs/ui-system.md)** — NilUI declarative framework, `nilui-gpu` renderer, and `nilshell` compositor.
- **[Hardware Support](docs/hardware-support.md)** — Linux LTS baseline, ARM64 strategy, and reference-device status (none validated).
- **[Android Compatibility](docs/android-compatibility.md)** — Headless container approach, binder-shim translation, and lifecycle management.
- **[Packaging & What Ships](docs/packaging.md)** — shipped binaries, supervised services, unshipped prototypes, and removed fake build paths.
- **[Development Plan](docs/development-plan.md)** — ordered workstreams, acceptance tests, dependencies, risks and the immediate PR queue.
- **[Roadmap & Milestones](docs/roadmap.md)** — 6-phase engineering milestones, team deliverables, and governance.

---

## 📁 Repository Structure

```
onuronOS/
├── Cargo.toml                  # Cargo Workspace configuration
├── build/                      # Build, toolchain, disk image, and QEMU boot scripts
├── kernel/                     # Kernel defconfig fragments (Base, x86, ARM64, Halium)
├── hal/                        # Hardware Abstraction Layer (C-ABI & Drivers)
├── nilinit/                    # PID 1 System Init & Supervised Socket Activation
├── runtime/
│   ├── nilsd/                  # Socket activation helper library
│   ├── nilhal/                 # Safe dlopen HAL loader & diagnostic CLI
│   ├── nilrt/                  # Namespace Sandbox, seccomp BPF, permbroker
│   ├── nilui/                  # Declarative reactive UI framework & animations
│   ├── nilui-gpu/              # Vulkan 2D renderer, SDF rects & HarfBuzz shaping
│   └── nilbus-client/          # SoftBus P2P IPC client library
├── shell/                      # Mobile Shell & Compositor (nilshell)
├── softbus/                    # Distributed SoftBus daemon (mDNS-SD + QUIC/TLS 1.3)
├── pkg/nilpkg/                 # Signed Atomic Package Manager (SHA-256 + Ed25519)
├── services/                   # System Daemons
│   ├── inputd/                 # Unified Linux evdev input daemon (multitouch, keys)
│   ├── powerd/                 # Battery governor, sysfs monitor & wakelock manager
│   ├── netd/                   # Network interface, link state & DNS manager
│   ├── btd/                    # Bluetooth daemon abstraction
│   ├── audiod/                 # Audio routing daemon
│   ├── camerad/                # Camera daemon
│   ├── thermald/               # Thermal sensor monitoring & throttling
│   └── ...                     # Additional supervised micro-daemons
├── android/                    # Android compatibility layer & in-container agent
├── apps/                       # Native Applications & Shell Demos
├── security/selinux/           # Comprehensive SELinux CIL Security Policies & CI
├── etc/nilos/                  # System services configuration & design tokens
└── docs/                       # Modular Architecture & Subsystem Documentation
```

---

## 🚀 Building & Running Onuron OS

### Quick Boot in QEMU

Onuron OS can be built and booted in QEMU on Windows, Linux, or macOS:

```powershell
# Windows (PowerShell)
.\build\qemu-boot.ps1
```

```bash
# Linux / macOS / WSL
./build/qemu-boot.sh
```

---

## 📜 License & Open-Source Guarantee

Onuron OS is distributed under the **[GNU Affero General Public License v3.0 (AGPLv3)](LICENSE)**.

> **Copyleft Protection**: Anyone is free to use, modify, contribute to, and build derivative operating systems from Onuron OS, provided that all modifications and derivative systems remain **100% free and open-source under the AGPLv3 license** — including when the software is offered to users over a network, in which case the corresponding source must be made available. Commercial use is permitted under these terms; see the ecosystem-wide policy at [onuron_project/docs/LICENSING.md](https://github.com/joysriramsarkar/onuron_project/blob/main/docs/LICENSING.md).
