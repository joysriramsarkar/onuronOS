# OnuronOS — Agent Instructions

## 1. Project identity

OnuronOS is an independent, Linux-based mobile operating system.

It is **not** an AOSP fork and must not be redesigned as a normal Android ROM
unless the maintainer explicitly requests such a change.

The native platform identity is:

Linux LTS
→ nilinit
→ NilHAL
→ Onuron system services
→ runtime/nilrt
→ NilLang + Alap + NilUI
→ signed native `.nilax` applications

Android compatibility is a separate compatibility subsystem under:
- `android/`
- `android-host/`

Do not make Android compatibility the architectural foundation of OnuronOS.

## 2. Canonical architectural rules

The project must preserve these boundaries:

- Linux LTS is the kernel foundation.
- `nilinit` is the native PID 1 / service-supervision layer.
- `NilHAL` is the hardware abstraction boundary.
- System functionality should be implemented as small, separately supervised services.
- `runtime/nilrt` is part of the native application isolation/runtime boundary.
- NilLang + Alap + NilUI are the native developer platform.
- `.nilax` is the native application/package identity.
- `nilpkg` owns native package operations.
- `nilshell` is the native shell/UI shell boundary.
- SoftBus is the local-first distributed/device layer.
- Security and privacy are defaults, not optional conveniences.

## 3. Never do these without explicit maintainer approval

1. Migrate the project to AOSP.
2. Turn OnuronOS into a conventional Android ROM.
3. Replace NilLang or Alap with generic web/PWA or Android APIs as the native platform.
4. Introduce `systemd` or `OpenRC` as a hidden dependency.
5. Assume that a directory existing in the repository means its feature is production-ready.
6. Claim hardware support without reproducible evidence.
7. Disable or bypass sandboxing, permissions, SELinux, seccomp, or namespace isolation merely to make a feature work.
8. Rewrite an existing subsystem when a project abstraction already provides an appropriate boundary.
9. Couple Android compatibility code directly into the native Onuron application model.
10. Make a major architectural change without documenting its owning layer and validation path.

## 4. Reality / maturity rule

Every feature or subsystem must be classified honestly as one of:

- `IMPLEMENTED`
- `FUNCTIONAL PROTOTYPE`
- `EXPERIMENTAL`
- `STUB/SIMULATED`
- `PLANNED`

Code presence is not proof of implementation maturity.

When uncertain, inspect the code, tests, build path, and current documentation before describing a feature as implemented.

## 5. Change discipline

Before changing architecture:

- Identify the layer that owns the change.
- Reuse existing interfaces where practical.
- Keep public/internal contracts versionable.
- Avoid leaking hardware details upward into application code.
- Add tests, fixtures, or a realistic validation procedure for new behavior.
- Update the relevant documentation/ADR when an interface or architectural decision changes.
- Keep Android compatibility isolated from native Onuron APIs.

## 6. Native application direction

The intended native flow is:

Source
→ NilLang / Alap
→ build
→ package as `.nilax`
→ sign
→ install with `nilpkg`
→ launch through `nilrt`
→ permissions / sandbox
→ NilUI / native services

Native applications should not access hardware directly. They should use stable Onuron APIs and service boundaries.

## 7. Hardware direction

The project prioritizes:

1. Reproducible QEMU development.
2. A controlled hardware bring-up path.
3. One clearly supported reference device before broad device claims.

A feature should not be marked hardware-supported merely because a driver, HAL stub, or source file exists.

## 8. Technology choices

Currently fixed architectural choices:

- PID 1: `nilinit`
- Kernel: Linux LTS
- Userspace preference: Rust-first
- Hardware boundary: NilHAL
- Native language/framework: NilLang + Alap
- Native package identity: `.nilax`
- Package manager: `nilpkg`
- Native shell: `nilshell`
- Distributed layer: SoftBus
- Security foundation: SELinux + seccomp + namespaces
- Update direction: signed transactional / A-B
- Primary development target: QEMU
- A specific reference device for hardware bring-up

These are intended to be stable unless the maintainer explicitly changes the architecture.

## 9. Deliberately undecided choices

Do not silently hard-code these as architectural facts:

- final package compression algorithm
- final GPU backend
- final audio backend
- exact NilLang bytecode format
- complete SoftBus transport choice
- Android container vs VM final decision
- commercial app store strategy
- desktop/convergence UI strategy

Record decisions about these in `docs/adr/`.

## 10. Standard vs custom

OnuronOS does not need to reimplement every foundational technology.

Prefer mature/standard components where they provide compatibility, security, or hardware support, including areas such as:

- Linux kernel
- DRM/KMS
- evdev
- ALSA
- camera/media infrastructure
- cryptography / TLS
- filesystem encryption
- codecs and compression
- hardware drivers
- bootloader signing infrastructure

Keep Onuron identity in project-owned components such as:

- `nilinit`
- NilHAL interfaces
- Onuron service contracts
- NilLang
- Alap
- NilUI
- `.nilax`
- `nilpkg`
- SoftBus policy
- native permission model
- Onuron shell
- Onuron update orchestration

## 11. Current work priority

When selecting work, prefer the native platform spine before compatibility breadth:

1. Canonical architecture + status ledger
2. Reproducible QEMU path
3. `nilinit` hardening
4. Stable NilHAL boundary
5. Versioned IPC/contracts
6. Fake HAL / integration testing
7. Native `.nilax` signing and package flow
8. Per-app identity and sandboxing
9. One native app end-to-end
10. NilUI input/scene/render boundaries
11. Reference-hardware bring-up
12. DRM/KMS, touch, storage, power, networking, and other real mobile foundations
13. Android compatibility after the native platform is sufficiently stable

## 12. Final rule

When making a change, ask:

> Does this strengthen OnuronOS as an independent Linux-based mobile OS with a native NilLang/Alap application platform, or does it quietly turn OnuronOS into something else?

If the latter, stop and document the architectural conflict before proceeding.

## 13. Build and test notes (verified in this workspace)

Environment: Debian 13 (trixie). Rust stable via `source $HOME/.cargo/env`.

- Full suite: `cargo test --workspace`. 0 failures on a clean tree.
- `runtime/nilrt` sandbox tests call `unshare(CLONE_NEW*)`, which returns EPERM in
  an unprivileged container. The project ships a documented dev fallback gated on
  `CI=true` or `NILRT_ALLOW_INSECURE_DEV=1`; without it the sandbox refuses to run
  unconfined (by design). Use `CI=true cargo test --workspace` on a dev host.
  On real hardware/root, no override is needed and isolation is enforced.
- Maturity ledger: `python3 build/gen-maturity.py` then
  `python3 build/gen-maturity.py --check`. The generator rejects any entry that
  declares `ui_screens` without `simulated = true`, and rejects registry keys in
  `shell/src/simulated.rs` that no entry claims. Tests: `python3 -m unittest build.test_gen_maturity`.
- `build/mkinitramfs.py` ships `SHIPPED_BINS`, and `etc/nilos/services.toml` is
  the supervision list. Both directions are now enforced: a supervised binary
  that is not shipped fails `build/test_mkinitramfs.py`, and the rootfs is
  cleaned before repopulating so a removed binary cannot linger from an earlier
  build. `nilrecovery` was once missing from the list while the recovery code
  existed — the menu was unreachable on built images until the QEMU recovery
  harness made the gap visible. Anything PID 1 execs must be in `SHIPPED_BINS`.

### Packaging: no fake build paths, no unshipped "services"

`docs/packaging.md` is the map. Rules learned the hard way:

- **A script that prints success must do the work.** `build-libhybris.sh`,
  `mkinitramfs.sh` and `mkinstaller.sh` printed `[OK]` while only creating
  directories or a GRUB config; they are deleted. Do not reintroduce a
  placeholder that claims to compile, package or flash.
- **One shell implementation.** `shell/*.c` was a "complete Wayland compositor"
  that printed a banner and slept, and `build/build.sh` installed it over the
  Rust `nilshell`. The C files are gone; the Rust binary is canonical.
- **A daemon with a sleeping `main()` is not a service.** `backupd`, `dnsd`,
  `mediad`, `nilsr`, `nilstore` and `niltrace` used to construct state and sleep;
  they now serve framed `nilprotocol` requests, are listed in `ipc-policy.toml`,
  and ship. Wiring another one up means an IPC loop (`nilsd::ipc::serve`), a
  `SHIPPED_BINS` entry, a `services.toml` entry, a policy entry, and the
  packaging test.
- **`fs::read("/dev/urandom")` never returns** (the device has no EOF). Reading
  it hung `backupd` the first time a backup was created; read exactly the bytes
  you need with `read_exact`.
- **`docs/src` is generated.** `tools/mkdocs.sh --check` (run by
  `build/test_docs_sync.py`) fails when the mdBook copy drifts from `docs/*.md`.
  Edit the canonical page, not the copy.


### Simulator shell: one tap dispatcher, proven by walkthrough

`nilsim` has a single tap dispatcher, `shell_tap` in `nilsim/src/main.rs`:
`apps::handle_action` (the OnuronOS 1.7 design-system shell) plus the legacy
home/phone/messages/files/memories arms. The interactive window loop calls it
on every button hit, and the headless selftest walkthrough (`nilsim --selftest`,
gated in CI on the Windows Simulator workflow) paints all 38 shell screens,
collects every registered control, and presses each one through the *same*
function. Consequences worth remembering:

- A new control that nothing handles fails the walkthrough with the exact
  screen/id pair — draw nothing you do not handle.
- The walkthrough found a real bug on its first run: the extracted dispatcher
  executed chain arms but always returned "unhandled", i.e. the compile said
  one thing and the observable contract said another. Behaviour gates beat
  code review here.
- Host-webview side effects (embedded Chromium, per-Android-app sandboxes)
  live behind `WebViewCtx`; the headless selftest and non-Windows builds run
  the identical dispatcher with a no-op context. Do not reintroduce direct
  `embedded_browser` references in dispatch arms — headless runs cannot see
  them, and the walkthrough would silently diverge from the live window.
- The selftest writes into the simulated storage root and restores what it
  touched (notes, prefs, sms store, backup dir). A new flow check that
  persists must capture-and-restore the same way.

### Simulator browser: one view, one contract

`nilsim` embeds exactly one WebView2 on Windows and drives it through
`nilbrowser::chromium`. Every other target — and the headless selftest —
compiles the *same* function signatures against an in-memory model, so the
dispatcher cannot drift per platform. Two rules keep the browser honest:

- **The toolbar reports the page, not the intention.** `NavState` is written by
  the engine's `NavigationStarting` / `SourceChanged` / `DocumentTitleChanged` /
  `NavigationCompleted` handlers (on the WebView2 thread) and read once per
  frame by `WebViewCtx::sync_browser`. The omnibar must show the URL the page
  actually reached after redirects, the real document title, and the real
  loading state. Back/forward call the engine's own history (`back`/`forward`);
  do not reintroduce a parallel list that can disagree with the page.
- **A missing WebView2 runtime is a reported state.** `browser_webview_error`
  renders a failure card with the reason. Do not draw an empty panel: it reads
  as a blank page and hides a broken install.

`ONURON_TRACE=1` prints a `[nav]` line per state change (URL, title, loading,
history availability, failure reason) — that is how the live wiring was
verified without a click robot. `--export-ui` writes `browser_page.bmp`,
`browser_page_nav.bmp` and `browser_page_no_webview.bmp` alongside the start
page, so toolbar/layout changes stay reviewable in exported art.

### NilLang native calls: declare, grant, bind

`.nil` apps have no ambient I/O. They declare a host operation
(`@Native send = "matrix.send" (room, text) -> status`), and the host must do
two things before it runs: grant the capability (`network`) **and** register a
binding (`NativeRegistry::register`). Without either, the call fails with
`CapabilityDenied` / `NoNativeBinding` — never a fabricated `network:ok`.
ADR-0014 owns this boundary; `apps/nilsend/src/main.nil` is the first app and
`nilsim`'s `nilsend` terminal command is its first host. Two rules:

- A failure is written into the app's declared result variable so the UI can
  show it, and returned as `Err`. Do not add a binding that swallows errors.
- The host decides the destination. `matrix.send` refuses a room other than the
  one `ONURON_MATRIX_ROOM` configured; do not let app state pick the target of a
  privileged token.

`nilsim --terminal-cmd "nilsend …"` runs one terminal command headless and
prints its lines — that is how the NilLang→Matrix path is verified without
synthetic keyboard input.

`nilsend` also owns the app's local lifecycle: `build` signs a `.nilax` with a
**development** key under `<storage>/var/keys/` (not a release trust anchor),
`install` runs `nilpkg install_local` + `verify_installed`, and a send executes
the installed bytes with exactly `manifest.permissions`. Matrix credentials live
in `<storage>/etc/nilmsg-session.json` (owner-only on Unix; `nilsend logout`
removes it) and session beats environment. Network commands (`login`, `rooms`,
send) run on a worker thread and their lines are drained by
`SimState::poll_nilsend_jobs` — do not call the Matrix client from the UI loop,
and do not print the access token. ADR-0015 owns these decisions.

### NilLang behaviour lives in the app, not the VM

The VM no longer knows any control id. `on <event> { ... }` is parsed into
handlers (assignment, `let` locals, `native <decl>`, `if/else`, `while`,
`break`/`continue`, `return`; expressions with `len/int/str/upper/lower/now`),
and `dispatch_event` matches the control id against the handler name. User
functions (`func name(a, b) { ... }`) are called from expressions; parameters
are local to the call, everything else assigns app state. Locals live in call
frames, never in persisted state; a block's `let` stops being visible when the
block ends. `break`/`continue` are only parsed inside a lexical loop — a callee
cannot break its caller's loop. One shared 16384-statement budget bounds loops
**and** the whole call tree; call depth is capped at 32. Adding behaviour means
editing the `.nil` source — never adding another branch to the VM. A handler
that starts and fails returns `false` and sets `NilVM::last_error` with
line/column; partial state is not rolled back,
so do not treat a `false` dispatch as "nothing happened". ADR-0016 owns this.

Do not print invented system facts either: the simulator terminal's `free` and
`uname` report the real host (or say the host could not be read) instead of
fixed numbers, and the legacy `browser` command navigates the real WebView
instead of building fake page text.

### Android compatibility needs a kernel feature the pinned image lacks

ADR-0017 chooses a container, which needs binderfs. The kernel every other QEMU
test boots (Alpine `vmlinuz-virt`, pinned in `targets/qemu-x86_64/target.toml`)
**has no binderfs**: `python3 build/binderfs-probe.py` reports
`binderfs_mount=FAIL errno=19` and exits 77. cgroup2, mount namespaces and PID
namespaces already pass on it. A container claim therefore requires the kernel
from `build/android/build-binderfs-kernel.sh`, and the probe must print READY
(exit 0) before the compatibility layer is described as working. That kernel now
exists and the probe prints READY (6.6.110, all checks OK;
`docs/evidence/android/binderfs-probe.md`), with the kernel.org tarball SHA-256
pinned in the script. This proves the **kernel contract only** — no Android
userspace, no supervised container boot. Two traps:
`BINDER_CTL_ADD` is `_IOWR('b', 1, …)` (nr 1, not 3), and
`CONFIG_ANDROID_BINDER_DEVICES="binder"` pre-creates the device at mount, so
`EEXIST` is success, not failure. The probe boots a single static PID 1 — it is
not `nilinit` supervision and involves no Android userspace.

The container launch itself is gated by
`python3 build/android/container-launch-test.py` (Linux + root, else exit 77).
It caught four spawn-path bugs and now guards them: `unshare(CLONE_NEWPID)`
applies to *children* (so the init must be a forked child, with the direct child
as a wait-and-mirror shim); exec must use the in-container path after
`pivot_root`; bind mounts must happen **before** the pivot while virtual
filesystems (procfs especially) happen after; and the old root must be detached
at its in-root path or the host root stays reachable. Do not claim container
support on the strength of the code existing — run this harness.

The supervised path is gated by `python3 build/android/container-boot-test.py`,
which boots the image and lets nilinit run the launch. Two kernel traps it
exposed, both real: an **initramfs root cannot be pivot_root()ed directly**
(self-parented mount → EINVAL; the code retries after an anchor bind + chroot),
and **a user namespace cannot be created after that chroot** —
`create_user_ns()` refuses when the process root differs from the mount-namespace
root, so `CONFIG_USER_NS=y` alone does not help an all-initramfs image. A device
mounts a real root filesystem with `switch_root` and does not hit this (the WSL
harness proves the userns path). The bring-up image therefore opts into
`ONURON_ANDROID_ALLOW_NO_USERNS=1`, which logs a warning and runs with host root;
the proof asserts the warning, and the product default fails closed. Never enable
that flag outside a test.

SELinux: a kernel with SELinux but no policy makes nilinit refuse to boot
(correctly). `onuron.selinux=off` on the kernel command line is the explicit,
logged bring-up opt-out; the default stays refuse. A compiled policy is still
missing (the Debian policy modules would not resolve in a private store), so the
compatibility image needs: a real rootfs + binderfs + user namespaces + a policy.

### Recovery path: what is proven and how

`build/qemu-recovery-test.py` gates the recovery boot path on live QEMU boots,
in the x86_64 leg of `linux-qemu.yml`: the explicit `onuron.recovery=1` flag,
the failed-boot counter (a real ext4 disk seeded with
`/data/system/boot_count = 2` via `mke2fs -d`), a factory reset confirmed with
`YES`, the post-reset normal boot of the same disk (counter cleared, disk not
bricked), and a garbage disk (loud `CORRUPT DISK DETECTED`, never the silent
no-disk tmpfs fallback, full boot on emergency tmpfs, zero IPC denials).

Two facts about factory reset worth remembering:

- **The image ships no `mkfs.ext4`.** `nilrecovery` therefore remounts the
  unmounted device (filesystem type recorded from `/proc/mounts` before the
  unmount) and removes the contents in place, then writes the failed-boot
  counter to `0`. If the device cannot be remounted, the reset is reported as
  failed instead of pretending to succeed. Do not describe device factory reset
  as "reformat" unless a mkfs tool actually ships.
- **The failed-boot counter must be cleared by any successful reset.** Leaving
  it at its old value re-enters recovery on the next boot, which is how a
  recovery loop bricks a device that was just "fixed".

### Kernel ABI facts worth not re-deriving

- `struct input_event` is 24 bytes on 64-bit Linux, 16 on 32-bit. Getting this
  wrong silently misparses every evdev record.
- ioctl encodings, cross-checked against `<linux/input.h>`:
  `EVIOCGBIT(0,8) == 0x80084520`, `EVIOCGABS(0) == 0x80184540`,
  `EVIOCGNAME(256) == 0x81004506`.
- `cd` must resolve `.`/`..` lexically. `std::fs::canonicalize` alone fails on a
  path that does not exist, so `/data/..` cannot be computed off-device.

### Test-harness gotcha: flock and forked test children

`pkg/nilpkg`'s lock tests were intermittently failing under parallel test
threads. `flock` locks live on the open file description, and a concurrent
test's `fork` transiently copies every descriptor in the parent, so a sibling
test's lock was momentarily held by the forked child between `fork` and `exec`
(FD_CLOEXEC does not help inside that window). The lock itself is correct; the
tests in `pkg/nilpkg/src/lockfile.rs` now take a module-local `Mutex` so the
process-spawning test cannot overlap the others. `lock_fd_is_close_on_exec`
pins the production guarantee that the lock fd does not survive `exec`.

### DRM/KMS: what is verified and what is not

`runtime/nilui-gpu` drives `/dev/dri/card*` through raw KMS ioctls. The parts
that are *verified*:

- ioctl request numbers in `src/ioctl.rs` are asserted against values compiled
  from `/usr/include/drm/drm.h` and `drm_mode.h` (see the tests in that file).
- UAPI struct sizes and field offsets in `src/drm_uapi.rs` are asserted at
  compile time (`const _: () = { ... }`), so a layout drift breaks the build.
- opening a non-DRM file as a card must fail with the ioctl's errno; the test
  `opening_a_non_drm_file_reports_enotty_not_fake_success` is what proves the
  ioctls are actually issued rather than faked.

The part that is *not* verified: no physical panel has run this. The dev
container has no `/dev/dri` node and cannot load `vkms`, so discovery,
`SETCRTC`, and the VBLANK page-flip wait have never executed against a real
driver. Do not describe the display path as hardware-validated until a device
boots and shows a frame. `DrmDevice` reports an offscreen backend (and
`page_flip_success = false`) when there is no panel, and the `present_demo`,
`bootsplash`, and `touch_compositor` binaries exit 2 in that case rather than
printing success.

### Service boundary: the shell must not read hardware directly

The status bar used to read `/sys/class/power_supply` and `/sys/class/net`
itself, which violates §6 of this file. That is fixed: the wire types
(`BatteryInfoPayload`, `NetworkStatePayload`, `ConnectionType`) now live in
`protocol/src/lib.rs`, `powerd`/`netd` re-export them, and the shell reads
battery and network state through `runtime/nilpower` and `runtime/nilnet`.

Two things to keep in mind when touching this area:

- **Two accessors, on purpose.** `battery_info()`/`state()` are infallible and
  return a payload with `is_simulated = true` when the daemon is unreachable, so
  a UI always has something to draw. `try_battery_info()`/`try_state()` return
  `Err` instead, for callers where a placeholder is unacceptable. A UI that uses
  the infallible form must render the `[SIMULATED]` badge from the flag.
- **A failed IPC bind must not print success.** Both daemons bind on a worker
  thread, so the old code printed `[  OK  ] ... daemon active` even when the bind
  had failed and no client could connect. They now wait for the bind outcome and
  print `[ FAIL ]` without calling `notify_ready` when it fails.

What is verified: `runtime/nilpower/tests/powerd_ipc.rs` and
`runtime/nilnet/tests/netd_ipc.rs` spawn the real daemon binaries on a private
socket and read through the real clients; they assert the strict accessor errors
when no daemon runs. What is *not* verified: no physical battery or modem has
been read — `powerd` returns the `nilhal` QEMU path in the dev container.

### Wayland compositor: what is real and what is not

`runtime/nilui-gpu/src/wayland/` implements a Wayland server directly against
the wire protocol, with no `libwayland` dependency. The reason is the same as
for `drm.rs` hand-rolling its ioctls: the headers are absent, `deny.toml` gates
unmaintained crates as a release gate, and the musl release build static-links.
Do not add a Wayland crate here without the maintainer deciding to drop that gate.

Implemented and tested: framing, `wl_display`, `wl_registry`, `wl_compositor`,
`wl_surface`, `wl_shm`/`wl_shm_pool`/`wl_buffer` (ARGB8888, XRGB8888),
`wl_callback`, `wl_output`, `wl_seat` (capabilities), `wl_touch`, and now
`wl_pointer` (enter/leave/motion/button/axis/frame), `wl_keyboard` (XKB v1
keymap over SCM_RIGHTS, key/modifiers with monotonic seat serials), the xdg-shell
core (`xdg_wm_base`/`xdg_surface`/`xdg_toplevel`, ADR-0026) and a minimal
`xdg_popup` with `popup_done` (ADR-0030). `wayland/compose.rs` blends committed
surfaces on the CPU into the existing DRM present path. `wayland/client.rs`
exposes `SurfaceProducer`. Input enters through
`WaylandServer::inject_pointer/inject_key/inject_touch`; nothing in the
compositor reads `/dev/input` (that is `services/inputd`).

The real path is `wayland/inputd.rs` (ADR-0040): one `nilprotocol` input model
(`InputEvent` lives in `protocol/`, not in the daemon), `InputGeometryRequest` /
`InputGeometryResponse` (0x0204/0x0205) so coordinates are scaled from the
tracker's geometry to the output instead of guessed, `surface_at()` for the
hit test using the same `plan()` as compositing, and one `wl_touch.frame` per
polled batch. Gesture variants (`Tap`, `Swipe`, `Drag`, `Pinch`,
`DoubleTap`, `LongPress`) are shell policy and must **not** be injected as
touch — inputd already emitted the raw contacts, so that would double-report a
finger. `services/inputd` refuses its `InputInjectEvent` unless
`NILOS_DEV_INPUT_INJECT=1`: synthetic input is a test/bring-up door, never a
product feature, and a client must not be able to forge a touch the shell
treats as real. A missing inputd is reported and retried, never faked.

Not implemented, so do not claim it: `linux-dmabuf` (no GPU buffer import —
every frame must be copied to `wl_shm`), subsurfaces, `xdg-decoration`, cursor
rendering, pointer/keyboard grabs, key repeat, enforced opaque/input regions,
non-1 `buffer_scale` rendering, and popups are not composited as separate
layers. `wl_region` and damage-limited redraw *are* implemented (ADR-0034):
damage is coalesced into disjoint rectangles, clamped through the same scaling
math as the blit, and the full-redraw fallbacks are documented — do not
reintroduce a "redraw everything on every commit" path, and keep the
byte-equality test when touching `compose.rs`. No stock GTK/Qt/winit client has
been run against this, and no physical panel has run it.

Two bugs worth remembering, because both were found by tests rather than by
reading the code:

- **The attached buffer must survive commits.** Wayland keeps the buffer set by
  `attach` current until another `attach` replaces it. The server originally took
  it with `mem::take`, so a client that attached once and committed many frames
  was drawn exactly once.
- **Header word 2 is `(size << 16) | opcode`.** Both encoder and decoder
  originally had the halves swapped, so our own client/server agreed while
  every real libwayland client desynced at the first message (found by
  running the Waydroid hwcomposer against the compositor; reproduced on the
  host with a C client). Hand-computed test vectors must use spec order.
- **Pool storage must outlive the pool object.** Clients destroy
  `wl_shm_pool` right after `create_buffer`; buffers stay valid until
  destroyed. Dropping storage at DESTROY made the first commit fail with
  "buffer refers to a pool that is gone".
- **A protocol violation must not leak descriptors.** `break`ing out of the
  session loop skipped the descriptor cleanup, leaking one fd per malformed
  message until the fd table filled. Descriptors now live in `FdGuard`, which
  closes on drop, so no exit path can leak.

- **A blocking `accept` makes `shutdown()` a no-op.** The listener was blocking,
  so the accept loop parked forever: the `WouldBlock` arm was dead code, the
  compositor could not be stopped by SIGTERM, and it kept the socket bound.
  `bind` now sets the listener non-blocking. Accepted streams stay blocking.

The presenter blocks on an eventfd signalled per commit. Polling on a timer was
tried first and drops frames: a client that commits and then destroys its surface
inside one poll interval is never drawn.

The compositor binary drops the server before `process::exit`, so the socket is
unlinked. Exiting first skips the destructor and leaves a stale socket.

A stopped process can appear in `ps` as state `Z` (zombie) when the container's
PID 1 does not reap it. Check `/proc/<pid>/stat` state, not `ps` presence, before
concluding that a process ignored its signal.

### Sandbox: attack it, do not just read it

`runtime/nilrt/src/bin/nilrt-sandbox-attack.rs` + `build/sandbox-attack-test.py`
(C2, ADR-0018) run eight cases from *inside* a real sandbox as root: host PIDs
hidden, `/sys` empty, private `/tmp` and `/dev/shm`, old root unreachable at
`/.nilrt-old-root`, uid/gid drop, seccomp filter mode, read-only root, masked
device, network denial (plus a granted-network positive control), a non-root
strict launch that must fail closed, and a `notify-race` case that creates the
denied device entry only after the mount plan is applied. Two more landed
2026-12-13: `userns` (a mapped fake-root must not write host-owned paths or
take UTS ownership) and `netbypass` (UDP, raw-socket and new-netns paths must
deliver nothing to a host listener without the network permission; the host
asserts zero delivery mechanism-independently); mknod and `/proc/sys` write
denials are folded into `basics`. The harness exits 77
when not root, so CI runs it under `sudo`; never treat a SKIP as a pass.

It found four bugs that reading the code missed. Three were fail-open; the
seccomp omission was a false denial that killed strict apps:

- **The old root was never detached.** `pivot_root` was followed by
  `umount2(<pre-pivot path>)`, which no longer names the mount, and the error
  was ignored. Any rootfs launch left the host root at `/.nilrt-old-root`.
  Unmount at the *in-root* path after `chdir("/")`, and abort if it fails.
- **`/dev/shm` was the host's** in a no-rootfs sandbox: a covert channel and
  host residue. It is now a private non-executable tmpfs.
- **The x86_64 seccomp allowlist blocked `arch_prctl(ARCH_SET_FS)`**, so every
  dynamically linked strict app died at startup with
  `Fatal glibc error: Cannot allocate TLS block` before `main`. `sigaltstack`
  was missing too. Adding a syscall to the allowlist is a security decision:
  audit it, never switch the filter to permissive.
- Failed `/sys`/device masks and a failed `PR_SET_NO_NEW_PRIVS` used to log and
  continue. Under `strict_permissions` they now abort the launch.

`spawn_sandboxed` discards the child status; use `spawn_sandboxed_status` when
a test needs it. The documented `CI=true` / `NILRT_ALLOW_INSECURE_DEV=1` dev
fallback is unchanged — without either, an unprivileged strict launch must
refuse rather than run unconfined.

### Permissions: mediate the path, then still mask the mount

E2 is two layers (ADR-0022). The mount plan (mask denied device nodes with
`/dev/null`, read-only root) is still applied, but the primary check is a seccomp
user-notification supervisor in `runtime/nilrt/src/notify.rs`: the filter routes
path syscalls to a supervisor thread that resolves the real target from the app's
dirfd/cwd and answers allow or `-EACCES`. Four things worth not re-deriving:

- **Create the supervisor thread before `unshare(CLONE_NEWPID)`.** `clone(CLONE_THREAD)`
  returns `EINVAL` after the unshare; `Supervisor::spawn_pending` + `arm()`
  exist for that ordering, and the listener fd is handed to the child over
  `SCM_RIGHTS` (CLOEXEC).
- **`/proc/self` is reader-relative.** A supervisor that opens `/proc/self/root`
  reads its *own* root. Map `/proc/self`, `/proc/thread-self` and `/proc/1` to the
  app's host `/proc` entry and refuse other numeric `/proc/<pid>` paths.
- **Mediate both legacy and `*at` forms** (`open`/`creat` and
  `openat`/`openat2`, `unlink`/`unlinkat`, `mkdir`/`mkdirat`, `rename*`,
  `truncate`); glibc and musl pick different ones. `openat2`/`renameat2` must not
  sit in the plain allowlist — without a listener they have to be `EPERM`, or
  they become a bypass.
- **Open allow is ADDFD, not CONTINUE.** The supervisor opens the already
  resolved path under `/proc/<pid>/root` with the app's fsuid/fsgid and installs
  the fd with `SECCOMP_IOCTL_NOTIF_ADDFD`; a symlink swapped after the check
  cannot redirect it. `newfd` must be `0` without `SECCOMP_ADDFD_FLAG_SETFD`
  (`-1` is `EINVAL`). `CONTINUE` is only a fallback for `openat2`,
  `O_PATH`/`O_TMPFILE`, `/proc`/`/sys` (reader-relative/masked), the non-open
  ops (`unlink`/`rename`/`mkdir`/`truncate`) and kernels without `ADDFD`; those
  fallback paths are still re-lookup racy, denials never are. Do not open
  `/proc/self`-style paths through `/proc/<pid>/root` for injection — that reads
  the supervisor's view.

Fail closed: an unsupported kernel (`EINVAL`/`ENOSYS`/`EOPNOTSUPP` on
`SECCOMP_FILTER_FLAG_NEW_LISTENER`), a listener that does not arrive within the
hand-off timeout, a broken fd transfer, or any resolution failure aborts a strict
launch. The dev fallback (`CI=true`/`NILRT_ALLOW_INSECURE_DEV=1`) stays
unmediated by design and logs a warning.

The root-only proof is `runtime/nilrt/tests/permission_mediation.rs` plus the
attack harness's `notify-race` case: device-open, outside-write,
symlink-escape and `/proc/self/root` all return `EACCES`, an in-data-dir write
succeeds, and a device entry created after the mount plan is still denied.

### Soak: sample the guest, not the host

`build/qemu-soak.py` measures the guest, not QEMU's host RSS. It boots the normal
initramfs with `onuron.soak_secs=<n>`; nilinit then starts
`/usr/bin/nilsoak`, which sums `VmRSS` and open descriptors over every `/proc`
process and prints `SOAK t=… rss_kb=… fds=… procs=…` every interval, then powers
the guest off with `RB_POWER_OFF`. The harness requires `SOAK DONE` and fails on
unbounded growth.

- `nilsoak` is in `mkinitramfs.SERVICE_BINS`; a new test-only binary that PID 1
  execs must be added there or it is absent from the image (the harness then
  fails with either "no 'SOAK DONE'" or "only N samples").
- CI runs a 45 s smoke on every push/PR to `main` (this repo's CI triggers on
  `main`; a `test` branch only runs it after merge). `.github/workflows/soak.yml` runs 4 h
  weekly/dispatch because GitHub-hosted jobs are capped at 6 h. The 24 h run is
  `python3 build/qemu-soak.py --duration 86400 --interval 60` on a self-hosted
  runner and has **not** been observed; do not describe the project as
  soak-proven until it has.
- Short-run bounds are deliberately loose (procs +2, FDs 1.5×+64, RSS 1.5×+16
  MiB). They catch unbounded growth, not a slow leak; only the long run does.

### App lifecycle: background goes through a helper process

`spawn_sandboxed`/`lifecycle::launch` block until the app exits.
`LaunchSpec::memory_limit_bytes` becomes `RLIMIT_AS` in the forked child (the
launcher is not limited); `runtime/nilrt/tests/memory_limit.rs` proves a denied
1 GiB reservation under 256 MiB. The state dir must be under `/var/tmp`, not
`/tmp`, because the sandbox mounts a private tmpfs on `/tmp`.

`lifecycle::launch_background` returns a `SandboxedChild`, but it does **not**
call the in-process spawner: `nilrt-sandbox-helper` unshares/mounts and reports
the app pid over a pipe; the supervisor's `/proc`/`/tmp`/`/sys` stay intact.
The helper is a shipped binary (`mkinitramfs.SERVICE_BINS`), discovered from
`/usr/bin` or `NILRT_SANDBOX_HELPER`. `suspend`/`resume` send
`SIGSTOP`/`SIGCONT` to the app's process group; `kill`/`wait`/`Drop` reap the
helper. Do not move the unshare/mount back into the caller: ADR-0020 and the
`background.rs` parent-`/proc` assertion exist because that broke a supervisor.

`nilrt-sandbox-helper` is started once per background app; its stdout/stderr are
inherited by the app, and the report fd is CLOEXEC so the app cannot write it.

### fscrypt v2: unlock-time, not boot-time

The user-data key is derived from the PIN, so it cannot be applied at boot, and
`nilkeyd` deliberately refuses to emit the unwrapped key over its socket. The
old `nilinit` `GET_KEY` path was dead four times over (no PIN, daemon answered
with a fingerprint, socket not bound yet, and it targeted the `/data` root
after files existed). It is deleted. `nilinit` now only logs that user-data
dirs stay locked; `nilshell` runs `nilkeyd fscrypt` after OOBE PIN creation and
after every successful lockscreen PIN check.

Two facts worth not re-deriving:

- **`FS_IOC_SET_ENCRYPTION_POLICY` is encoded with the 12-byte v1 policy
  size**, even when a v2 policy is passed. Encoding it with
  `sizeof(fscrypt_policy_v2)` (24) returns `ENOTTY`, which reads as "filesystem
  does not support fscrypt" and hides a caller bug.
- **`EEXIST` is not success.** Read the directory policy first with
  `FS_IOC_GET_ENCRYPTION_POLICY_EX`: the same key identifier is an idempotent
  success, a different identifier or a v1 policy must fail. Without that check
  a wrong master key gets reported as "encrypted" while the data is unreadable.

`build/fscrypt-probe.py` boots the pinned kernel with a real ext4
`-O encrypt` virtio disk and drives the actual `nilkeyd` musl binary though
init → apply → write → unmount/remount → wrong PIN refused → correct PIN
unlocks → idempotent re-apply → different key refused. A second two-boot phase
uses the default `/data/nilos` paths and the default target-dir list, and proves
the same PIN unlocks the file after a real reboot. That phase is load-bearing: the device secret used to live
under `/metadata`, which is a tmpfs in the image, so every boot regenerated it
and the persistent record could never be unwrapped. It is now
`/data/nilos/device.secret` (0400). The probe exits 77 when the kernel lacks
`CONFIG_FS_ENCRYPTION` (the WSL kernel does; the pinned Alpine kernel does
not). Alpine's ext4/virtio_blk support is modular, so the probe initramfs loads
the modloop modules before `/dev/vda` exists. `mkdisk.py` now formats with
`-O encrypt` (the flag only enables the capability; no policy is set until
unlock).

Limits are in ADR-0019: new files only (existing plaintext needs a factory
reset/migration), no TEE, the master key file lives in `/run` until reboot,
and not every legacy `/data` path is a target yet.

**Lock evicts; it never pretends.** `nilkeyd fscrypt lock` (ADR-0023) issues
`FS_IOC_REMOVE_ENCRYPTION_KEY` with the 16-byte identifier read from each
target's own policy — no PIN or master key needed — then confirms with
`FS_IOC_GET_ENCRYPTION_KEY_STATUS`. `FILES_BUSY`/`OTHER_USERS` is *not* success:
the command exits 1 and says the key is still resident, and `nilshell` shows that
warning on the lock screen. `ENOKEY`/absent is idempotent success. Three facts
worth not re-deriving:

- **Do not hold the target dir's fd while removing its key**, or the kernel
  reports `FILES_BUSY` on the directory inode itself. The ioctls run from the
  filesystem mount root (`/proc/self/mountinfo`).
- **On ext4 a locked lookup fails with `ENOENT`**, not `ENOKEY`: encrypted names
  cannot be resolved. The probe accepts `ENOENT`/`ENOKEY`/`EACCES` and proves the
  file was hidden rather than deleted by unlocking again.
- **Eviction is wired to the explicit lock action only.** There is no product
  suspend/screen-off hook, and an app may hold files open; do not add eviction
  to a timer or to screen-off without a busy-file story.

`build/fscrypt-probe.py` covers busy-lock refusal → lock → read denied →
idempotent lock → wrong PIN refused → correct PIN re-unlock, plus a
default-path lock before the reboot phase. `nilkeyd fscrypt lock` with the
default target list also scrubs `/run/nilos/master.key`; a `--dir` subset leaves
it and says so.

### Key derivation: versioned records, fail closed

PIN verification is Argon2id (`v2$argon2id$m=19456,t=2,p=1$<salt>$<hash>`);
`nilkeyd` records name their KDF (`kdf`/`kdf_params`) so old PBKDF2-SHA256
records still unwrap, and `nilpkg` writes AEAD records
(`enc4$chacha20poly1305$m=..,t=..,p=..$salt$nonce$ciphertext`, ADR-0036) while
still decrypting `enc3$`/`enc2$`/`enc1$` without rewriting them. Rotate with
`nilpkg keys rotate`. Three rules:

- Never hand-roll a cipher construction for key material. The old `enc3$`
  HMAC-SHA256 keystream + XOR is read-only legacy; new writes go through
  ChaCha20-Poly1305 with the record header as AAD, so parameter/salt/nonce
  tampering is an authentication failure, not a re-derivation.

- Parameters live in the record and are bounds-checked before derivation
  (`m` 8192–262144 KiB, `t` 1–32, `p` 1–8, `m*t <= 1_000_000`); a hostile
  record must fail fast, never hang the device.
- A v1/legacy record verifies once and returns `VerifiedNeedsMigration`; the
  caller rewrites it. `unwrap_master_key` stays pure and never rewrites (a test
  pins that), and migration proves the new record decrypts before writing.
- A 4–8 digit PIN is still at most 10^8 candidates and there is no TEE.
  Argon2id raises the attack cost; it does not make the PIN strong. The
  failed-attempt backoff is process-local and only the lockscreen uses it.

### HAL provenance: a placeholder is never "Available"

`runtime/nilhal` reports
`HalValue<T> { Available, Simulated, Unavailable }`. Panel geometry is parsed
from `/sys/class/drm/*/modes` (connected connector) or
`/sys/class/graphics/fb0/virtual_size`; brightness from
`/sys/class/backlight/*`. If the read fails the value is `Unavailable`, never a
hardcoded 1080×2400 or 80. `LinuxInput` decodes real evdev records; an empty
poll means nothing is pending, not that a device produced input. `nilui-gpu`
still owns the DRM present path, so `present_frame` stays
`BackendUnavailable` by design.

### Build manifest: required means required

`build/build.sh` execs `build/build.py`. `targets/*/target.toml` carries
`[binaries] required/optional`; a missing or wrong-ELF-architecture required
binary aborts before kernel download, and `build_manifest.json` records
per-binary `present`/`sha256` plus `not_run` verification statuses with a
reason. `runtime/nilrt` is a library, not a shipped executable — do not re-add
it to the required list.

### Reference devices: one image per phone, two SDM845 candidates

`targets/oneplus-fajita/` (OnePlus 6T) is the primary reference device and
`targets/poco-f1/` (Xiaomi POCO F1, `beryllium`) is a second bring-up
candidate on the same pipeline (ADR-0043). Each image is for its exact phone
(and, for POCO F1, its exact panel variant) only: the DTB, partition layout
and bootloader policy are per-device, and a fajita image will not boot
`enchilada`, carrier variants, a `beryllium`, or vice versa.

- `build/fajita/mkbootimg.py` is the canonical packer (Android header v2,
  4096-byte pages, SHA-1 `id` over kernel/ramdisk/second/recovery_dtbo/dtb,
  deterministic, plus the append-DTB layout beryllium uses). It has a
  `--verify` mode; a produced image must round-trip.
- `build/fajita/build_fajita.py` is the generic SDM845 pipeline, parameterised
  by spec (id must match its `targets/<id>/` directory; device facts come
  from the spec + kernel lock, never from the script). It refuses to produce
  anything without a kernel tree, toolchain, DTB, rootfs and firmware;
  `flashing_allowed` stays `false` and `build_manifest.json` records
  `device_boot: not_run` until a phone actually boots. Never hand-edit that
  field. A spec with several DTB variants (beryllium: `tianma`/`ebbg`) must
  be built with an explicit `--dtb-variant` — never guess a panel.
- `build/collect-device-info.py` reads GPT partition sizes (and product/slot/
  unlocked) from a real device over fastboot into an evidence JSON; its
  output is always `verified_on_device: false` until a maintainer confirms
  it. `build/record-firmware.py` pins per-file `sha256` into a firmware
  manifest (leaving `verified` untouched); the pipeline refuses a file whose
  hash mismatches a recorded one. Neither tool invents values.
- `flash-fajita.sh` / `flash-beryllium.sh` are dry-run by default and need
  `--confirm`, `--slot`, a matching sha256 **and** `flashing_allowed=true`
  to write.
- No `vbmeta.img` is built, and disabling verity is not a verified-boot design.
  Partition sizes are not GPT reads — get them with
  `fastboot getvar partition-size:<name>`.
- Do not call anything here "verified boot". Release artifact signing
  (ADR-0035), boot-time image verification (absent), the custom
  `ONURON_VBMETA_V1` descriptor (prototype, no bootloader parses it) and
  TPM/TEE measured boot (absent) are four different claims; ADR-0039 owns the
  separation. `mkvbmeta.py verify` without `--pubkey` proves only
  self-consistency.
- The upstream DTS uses **Synaptics RMI4** touch (`rmi4_f12`), not Goodix. The
  stale Goodix claim reappears in old docs; correct it, do not copy it.

### SELinux: compile, then enforce — never claim either early

`security/selinux/policy/*.cil` compiles with `secilc` into `policy.33`
(`build.sh --check` prints the size and hash; it is deterministic). The policy
has a real `classorder`, `system_u`/`system_r`/`object_r`, `kernel`/`security`/
`unlabeled` SIDs, `fsuse`/`genfscon` for the mounted filesystems, and a domain +
exec type + transition + `file_context` + readiness marker for **every** service
in `etc/nilos/services.toml` (all 33). Rules:

- Grants are source-derived, not AVC-derived. The **kernel contract is proven**
  (`build/selinux-probe.py` with a `build/selinux/build-selinux-kernel.sh`
  kernel: `selinuxfs` mount, `policy.33` load, PID 1 → `init_t`, `enforce=1`,
  rootfs+tmpfs `security.selinux` xattr), and the **QEMU initramfs boots
  enforcing with zero AVCs** (`build/qemu-selinux-test.py --require-zero-avc
  --require-domains --require-ipc`: 336 labels, `enforce=1`, 33 services, core
  healthy, all 33 reporting their own domain, Ping/Pong on all nine activation
  sockets, four shell client calls). Do not extend that to a physical device, to
  MCS/per-app categories or to a confined app payload: those are unproven. The
  pinned Alpine kernel has no SELinux (`selinuxfs_mount=FAIL errno=19`), and the
  QEMU root must be `rootfstype=tmpfs` because the default ramfs root cannot
  store `security.selinux` xattrs.
- **A new service needs all four pieces.** `build/test_selinux_policy.py` fails
  if a `services.toml` entry has no `<name>_t`, no `<name>_exec_t`, no exec
  transition or no `/usr/bin/<binary>` context — and if a socket-activated one
  has no `socket_label`. Add them when adding a daemon; `init_t` inheritance is
  a silent failure, not a default.
- **A domain is observed, not assumed.** Each service writes the context it is
  really running in into its readiness marker (`nilsd::notify_ready`,
  `selinux=`), and `onuron.selinux_report=1` makes nilinit log
  `SELinux service domain: <name>=<context>`. Do not "prove" a transition by
  reading `/proc/<pid>/attr/current` (that needs `ptrace` over the domain being
  checked) or by pointing at a zero-AVC boot: executing an unlabeled binary from
  `init_t` is allowed and silent. Socket-activated services never run during a
  boot, so the gate connects to them with `onuron.activate=<names>` and a real
  client (`tools/nilipcprobe`) that requires a framed Ping/Pong.
- **An activation listener is labelled when it is created, and belongs to the
  daemon.** PID 1 writes `/proc/self/attr/sockcreate` before `bind` (type comes
  from `socket_label` in `etc/nilos/services.toml`) and clears it afterwards;
  unlabelled, the socket is `init_t` and the daemon's `accept()` is a
  cross-domain denial. The policy grants create/bind/connectto to PID 1,
  accept/read/write to the owning domain, and nothing else. Write the attribute
  with a plain write-only open (`OpenOptions`), never `fs::write`: `O_CREAT|O_TRUNC`
  on a procfs attribute makes the kernel take the `CAP_DAC_OVERRIDE` path and
  logs a `dac_override` denial for PID 1. A socket-activated daemon must use
  `nilsd::first_listener_or_bind()`; a plain `bind()` unlinks PID 1's listener
  and drops the connection that triggered activation, and the passed descriptor
  is `O_NONBLOCK` for the supervisor's poll, so the daemon must switch it back
  to blocking or its accept loop spins on `WouldBlock`.
- **A confined client needs its own `connectto`.** A path existing is not
  permission to use it, and the shell's infallible accessors (`battery_info`,
  `state`) hide a denial behind a simulated payload. Grant
  `nilshell_t -> powerd_t/netd_t/nilbus_t` (roughly: the server domain, because
  a daemon that binds its own socket labels it with its own SID) and
  `nilshell_t -> notifyd_sock_t` for notifyd, which still runs as `init_t` and
  is labelled so the client does not get `connectto init_t`. Prove it with
  `onuron.shell_ipc_probe=1` and the strict accessors (`try_battery_info`,
  `try_state`), never by pointing at a path check.
- **A lazy daemon's first client can beat its bind.** The shell and powerd/netd
  start in parallel, and nilttsd used to bind only after its greeting synthesis;
  a single connect attempt reports a running service as unreachable and a 3 s
  read timeout expires on a service that is up. Bind before doing slow work,
  report ready after binding, and let a probe retry within a bounded window.
- **A native app runs in `nilos_app_t`, and `no_new_privs` changes the
  transition rule.** `nilrt` applies `LaunchSpec::selinux_context` with
  `/proc/self/attr/exec` after the privilege drop; the sandbox always sets
  `PR_SET_NO_NEW_PRIVS`, so an exec that changes SID needs the
  `nnp_nosuid_transition` policy capability (`(policycap ...)`) and
  `process2 { nnp_transition nosuid_transition }`. Without them the kernel
  returns **EPERM with no AVC**, which reads like a broken launcher. Two more
  traps: an app must never inherit the console (`/dev/console` and `/dev/null`
  stay `device_t` because devtmpfs inodes created before the policy load keep the
  filesystem SID; `genfscon` does not relabel them), so `nilrt` gives sandboxed
  apps pipes and relays them; and an installed payload needs `fscreate` at
  install time plus `filesystem { associate }` or it becomes `tmpfs_t` on a
  diskless `/data` and the entrypoint rule never matches. `nilpkg` must also set
  `0755` on the app tree — PID 1's `umask 077` otherwise leaves the payload
  unreadable to the app's uid.
- **One mutex guard per `println!`.** `btd` hung in its first real start because
  `manager.lock().unwrap()` appeared twice in one `println!`; the temporary
  guard lives to the end of the statement, so the second lock deadlocked. A
  never-started socket-activated daemon can carry a startup deadlock for a long
  time — the boot gate that starts it is what found this.
- **`services.toml` is the supervision contract, and it can lie.**
  `nilupd` was listed as `/usr/bin/nilupd` with no argument, so it printed help
  and exited, and its entry named `/run/nilos/update.sock` while the code binds
  `/run/onuron/update.sock`; `nilttsd` advertised a socket it never bound;
  `notifyd` answered only the legacy line protocol. A service entry that starts
  the wrong command line or names the wrong socket is a silent boot failure, so
  compare `exec`/`socket_activation` with the source when touching either. The
  packager takes the **first token** of `exec` as the shipped binary
  (`load_supervised_bins`), which is what lets `exec = "/usr/bin/nilupd daemon"`
  work.
- Boot order is label → load → setcon → enforce, all fail-closed in `nilinit`.
  Labeling (`tools/nilselinux`) must run **before** the policy exists; after
  load the kernel gives PID 1 `kernel_t`, so `nilinit` writes
  `system_u:system_r:init_t` (no `:s0`: non-MLS canonical contexts have no
  level) to `/proc/self/attr/current` and reads it back before `enforce=1`.
- The kernel rejects a policy without `process dyntransition`; `kernel_t` needs
  a `system_r` role and the `security` SID is `object_r`. An inherited console
  fd keeps its open-time `rootfs_t` SID, which is why `init_t` has a narrow
  chr_file rule — relabeling the inode cannot fix an already-open fd.
- The labeler must label **every** inode on an `fs_use_xattr` filesystem: a
  missing xattr means `unlabeled_t`, not the filesystem default. `nilinit`
  passes `--default system_u:object_r:rootfs_t` for files no rule names. The
  default ramfs root has **no** xattr support, so the QEMU boot uses
  `rootfstype=tmpfs`; devtmpfs is `fs_use_trans`, so the nodes that matter are
  labelled by `genfscon` (`/console`, `/kmsg`, `/null`, `/input`) and an
  inode first touched before the policy load keeps its pre-policy label.
  Anonymous pipes need a `genfscon pipefs` entry or a daemon's stdout becomes
  an `unlabeled_t` denial loop.
- No unconfined user/role/domain, no `allow *`, no permissive domain.
  `secilc` rejects more than 32 permissions in one class, which is why
  `capability` and `capability2` are split. A boot that fails labeling, load,
  setcon or enforce must stop, never continue permissive.
- Adding a domain means adding its `filecon`, its `typetransition` and an
  entrypoint rule; a service with no domain is a known gap, not an allowed one.
- MCS/MLS is `s0` only because per-app categories do not exist yet.

### Alap: a framework with a contract, not a label

`alap` owns app lifecycle, routing, component tree and state. Its transitions go
through one table; an illegal transition returns `LifecycleError` and changes
nothing. `HostRuntime` is how the host learns about foreground/background/exit —
`alap` must not depend on `nilrt`, the shell or `nilui-gpu`
(`alap/tests/boundaries.rs` parses the manifests and fails if it does).

State is persisted as `onuron.alap.state` v1: deterministic JSON, atomic
temp+fsync+rename with `0600`, and a restore that rejects corrupt or unknown
versions instead of resetting a user's data. Saving/restoring is explicit; there
is no automatic migration, background execution, notification API or permission
prompt yet (ADR-0033). Do not describe `Paused` as a suspended process.

### NilLang: one capability table, bounded values

`runtime/nillang/src/capabilities.rs` is the only native-op → permission/caller
map. The VM must consult it; do not add a second prefix list in `vm.rs` or a
new `match` arm. Exact rows beat prefix rows (`db.read` is `storage.read`
although `db.` is `storage.write`). `nilc capabilities [--json]` prints it, and
`runtime/nillang/tests/capability_matrix.rs` fails if an app's `@Native` op has
no row or its `manifest.json` omits the resolved permission.

The VM returns typed errors for i64 overflow (`Overflow`) and for strings above
1 MiB (`ValueTooLarge`) — a statement budget bounds steps, not bytes, so
`while true { s = s + s }` used to grow without limit. Keep both limits. The
fuzz smoke test (`tests/fuzz_smoke.rs`) is deterministic and bounded; it is not
coverage-guided and does not replace a `cargo-fuzz` target.

### Release signatures: the gate is real, the key is not

`build/check-release.py --require-signature` turns every SKIP into a FAIL with a
named reason (unsigned / bad signature / untrusted publisher / no trust store /
no tooling), and `build/test_release_signing.py` proves the wiring end to end
against `build/tests/fixtures/release/TEST-ONLY-NOT-A-RELEASE-KEY.*`.

- No private key material is committed, not even a test one. The fixture keeps
  only the public key and its trust-store copy; the test seed is derived from a
  documented label at runtime. A committed key trips secret scanners and invites
  someone to copy the pattern — never add a `*.seed` or PEM under
  `build/tests/fixtures/`.
- The fixture is explicitly named `TEST-ONLY-NOT-A-RELEASE-KEY`: never provision
  it on a device, point a product default at it, or treat a green CI run as
  release authorization.
- No release key exists yet; the ceremony (offline/HSM, provenance, revocation,
  trust-store provisioning) is a human process, not a CI step.
- Do not add a flag that skips signature verification.

### Updates: a signed file list, not an archive

`nilupd` accepts two layouts (ADR-0021): the original single signed image, and a
multi-file payload — `payload.json` plus `files/<relative path>`. The manifest
lists every path/size/sha256/mode, is signed with the same Ed25519 scheme and
trust store as the image manifest, and is rejected for unsigned/bad/wrong/
revoked publisher, tampered/truncated/missing files, absolute/`..`/backslash
paths, duplicate or case-duplicate paths, unsafe modes, wrong slot, stale base
digest and downgrade index. The active pointer never names an unverified tree:
stage → fsync every file and directory → re-hash the staged tree → fsync the
journal → rename the tree into the inactive slot → fsync slot meta → atomic
`active` flip → drop the journal. `recover_pending` discards pre-flip staging,
repairs a completed flip, and falls back to the previous complete slot if the
active payload tree is incomplete; `rollback` re-hashes before flipping.

The ten-point power-cut matrix lives in `payload.rs`
(`power_cut_at_every_payload_boundary_recovers_to_a_complete_slot`). The
injector is `#[cfg(test)]`-only (`payload::crash`), so a production build has no
crash switch to flip. Each case must end in exactly the old or the new complete
system, never a mix.

**The real cache-loss matrix is a QEMU harness, not a unit test.**
`build/qemu-powercut-test.py` builds a throwaway guest with the test-only
`powercut` feature (a separate build; release builds compile `crash_point` to a
no-op), applies a payload, halts at each boundary, and SIGKILLs QEMU with
`cache=none` so unsynced writes are genuinely lost. The next boot must show a
complete active slot. It caught a real bug in the harness itself: `/proc/cmdline`
values include the trailing newline, so `pc_crash=Point` never matched until the
value was stripped. All ten boundaries pass.

**v3 metadata (ADR-0025).** Directories are declared entries (`PayloadDirectory`)
with mode/owner/xattrs; file xattrs are limited to `user.*`,
`security.capability` and `system.posix_acl_access/default`. The v3 digest
covers both lists; apply creates dirs parent-first, applies directory xattrs and
modes child-before-parent, and fails the update when a required xattr is
refused. `security.selinux` is deliberately refused until a policy exists —
do not add it as a "just another xattr" without testing an enforcing boot.

Limits, stated in ADR-0021 and not to be papered over: `nilupd fetch` still
fetches single-image updates only (a payload is applied from a local directory);
there is no publisher packaging CLI; ownership/xattrs/capabilities/ACLs/SELinux
labels and directory modes are not preserved; symlinks/hardlinks/devices are
rejected; the tree digest excludes `mode`; an interrupted staging tree is
discarded and restaged (no resume); and no real power cut on hardware has been
performed — the test panics at the same durable boundaries, but the host page
cache is not actually lost.

### Reproducibility: pin mkfs, not just the tree

`build/mkdisk.build_real_image` makes a real ext4 image byte-identical across
builds on the same e2fsprogs: fixed `-U` UUID, `-E hash_seed`, `-b 4096`,
`SOURCE_DATE_EPOCH`/`E2FSPROGS_FAKE_TIME`, and `populate_dir` staged in sorted
creation order with normalized mtime/ownership (`root_owner=0:0`). The staging
copy matters because `mke2fs -d` allocates inodes and directory entries in
readdir order; copying in place leaks the host's ordering. `build/check-reproducible.py
--real-disk` builds twice from its own fixture (no cargo or `out/` needed) and
compares SHA-256; it prints `unsupported` instead of passing when `mke2fs`
predates `-E hash_seed` (e2fsprogs < 1.43). Verified here on 1.47.2 with two
identical digests.

Do not overclaim: a different e2fsprogs build can produce different bytes with
every input pinned, an unprivileged build keeps the caller's uid/gid instead of
`0:0`, and the initramfs is only deterministic given identical Rust binaries
(toolchain variation is not pinned away). A fixed image UUID is a build constant
only — runtime never reads it.

### Test-harness note: never count process-wide descriptors

`rejected_messages_do_not_leak_descriptors` checks for a leak by inode, not by
counting `/proc/self/fd`. Counting is process-wide, and Rust runs test functions
in parallel threads, so other tests' sockets appear in the count and the result
is flaky. Check the specific inode instead.
