# Evidence: real Android userspace boot attempt under nilinit (QEMU)

Date: 2026-12-10. Harness: `build/android/container-android-boot-test.py`
(extraction: `build/android/extract-image.py`). This is an
attempt-and-record run: it establishes how far a real Android userspace
gets under `nilinit` supervision, and where it stops. It is **not**
Android compatibility.

## Inputs (pinned)

| Input | Value |
|---|---|
| Kernel | Linux 6.6.110 x86_64 from `build/android/build-binderfs-kernel.sh` (binderfs + USER_NS enabled); `binderfs-probe.py --require-ready` green on this exact bzImage before the run |
| System image | Waydroid LineageOS 20.0 x86_64 VANILLA `lineage-20.0-20260927-VANILLA-waydroid_x86_64-system.zip`, 847449341 bytes, sha256 `053552725bf4ae25e2d3f7e6f1947203294aa9d73dc17fe1f3abe646e5d3bd8a` |
| Vendor image | Waydroid LineageOS 20.0 x86_64 MAINLINE `lineage-20.0-20260927-MAINLINE-waydroid_x86_64-vendor.zip`, 189818687 bytes, sha256 `d911b8353f6c807b94790b1c41c67e863a9f3dcd1cf3ec0232351398235afd7a` |
| Base initramfs | `out/qemu-x86_64/nilos-initramfs.cpio.gz` (`mkinitramfs.py`), merged with the extracted trees under `/android-src/{rootfs,system,vendor,data}` |
| Guest | QEMU x86_64, 4096 MB, `onuron.selinux=off selinux=0` (see "SELinux" below), service `android-real` = `container-bootstrap --allow-no-userns --tmpfs-mb=3072` |

Note on the system zip layout: the image root is a full Android rootfs
(`/init -> /system/bin/init`); the inner `system/` directory is the
`/system` partition bound onto the container's `/system`. The vendor
image root is the vendor content directly. Extraction used
`debugfs rdump` (no root, no mount); both images were already raw ext4.

## Result (reproduced twice)

```
nilinit booted (PID 1)                 OK
boot completed with core services      OK
nilandroidd launched container         OK  pid=100
Android init first stage started       FAIL  no banner in serial
zygote mentioned (informational)       FAIL  not reached
```

Serial evidence (guest):

```
bootstrap: layout copied
[nilandroidd] WARNING: user namespaces unavailable (EPERM); container runs with HOST ROOT — bring-up mode only
linker: Warning: failed to find generated linker configuration from "/linkerconfig/ld.config.txt"
[nilandroidd] container PID 100 attached to cgroup /sys/fs/cgroup/onuron.slice/apps/android
LAUNCH: started=100
[nilandroidd] container init exited: exit status: 129
LAUNCH: state=STOPPED detail=container not started
```

What this proves, narrowly:

- nilinit supervises a container launch whose rootfs/system/vendor are a
  **real** extracted Android userspace (not the stub C init), through
  the same bootstrap → nilandroidd → pivot_root path as the stub proof.
- Android's `linker64` executed and Android `init` ran as a process
  (linker warning on serial; kernel stack-depth line names `init`).
- Android init exited with status 129 **before** its first-stage banner;
  no zygote, no Binder service, no framework. Why 129 is not visible:
  first-stage init logs to `/dev/kmsg`, and the container deliberately
  has no `/dev/kmsg` node (isolation policy in
  `services/nilandroidd/src/isolation.rs`), so its logs are lost. The
  container `/dev` is an empty tmpfs — nilandroidd creates no device
  nodes at all today (no binder/hwbinder/vbinder, no kmsg).

## Harness defects found and fixed during the attempt

1. **Kernel tree reuse had clobbered the binderfs kernel.** The on-disk
   `~/kbuild/linux-6.6.110/.../bzImage` was the SELinux kernel (identical
   md5 to `~/kbuild/selinux/bzImage`, `.config` without binder) and the
   probe correctly FAILed it. Rebuilt via the script into a separate
   workdir (`~/kbuild-binderfs/`); probe READY.
2. **cpio parent dirs.** The kernel initramfs unpacker silently aborts
   the unpack at the first entry whose parent directory has no entry —
   no error line, base system boots, tail absent (`/android-src`
   missing). Fixed by emitting explicit parent dir entries. This is
   also why cpio gained symlink support (`cpio_newc.symlink_entry`).
3. **SELinux AVC.** With the OnuronOS policy enforcing,
   `container-bootstrap` (running in `init_t`) is denied
   `{ create } lnk_file` on `tmpfs_t` — the layout copy aborts at the
   first symlink. The bootstrap is test scaffolding, not product code;
   the harness boots this attempt with kernel `selinux=0` (bring-up
   only; Android init loads its own policy inside the container).
   Product nilandroidd runs in its own domain and does not use the
   bootstrap.
4. Bootstrap gained symlink copying (it previously skipped links
   silently) and `--tmpfs-mb=N` sizing; copy start/done now logged.

## Third run (2026-12-10): banner, second stage, binder — root causes found

Two further root causes hid behind the first attempt's 129, found by
bisecting Android init directly as guest PID 1 (diagnostic launcher,
same trees):

1. **Guest RAM wall.** At 4 GiB the kernel initramfs unpacker stops
   mid-archive (~1.8 GiB of ramfs: the compressed initrd buffer plus
   unpacked files exceed guest RAM) and boots a *partial* rootfs —
   the vendor block never lands, silently. At 8 GiB the same archive
   unpacks fully. The harness now defaults to 8192 MiB. (This also
   explains the earliest runs: vendor bind source was incomplete.)
2. **`/dev` tmpfs must not carry MS_NODEV.** Bisect matrix (direct
   PID 1, launcher variants): plain `/dev` dir → banner + second
   stage; RO sysfs pre-mounted → fine; tmpfs `/dev` **with** MS_NODEV
   (empty or populated, parent- or child-ordered) → instant silent
   death (shim sees SIGHUP, exit 129); tmpfs `/dev` with MS_NOSUID
   only → banner + second stage. Waydroid's LXC config mounts the
   same tmpfs with `nosuid` and no `nodev` — deliberate.
   Related measured trap: first-stage init creates
   kmsg/random/urandom itself; pre-creating them (on devtmpfs or
   tmpfs) makes its mknod fail EEXIST, which it counts as
   first-stage errors and aborts. So nilandroidd pre-creates only
   null/zero/full + binder binds, never kmsg/random/urandom.

With the plan fixed (tmpfs `/dev` without NODEV; node creation
limited to null/zero/full + binder binds; harness launches
`--no-copy` from the baked layout instead of copying 2.4 GiB under
emulation), the supervised container run reaches:

```
init: init first stage started!
init: init second stage started!
binder: <pid>:<pid> cannot find target node   (driver transactions flowing)
init: starting service 'zygote'...
init: Created socket '/dev/socket/zygote', mode 660, user 0, group 1000
```

i.e. binder devices are visible and the driver is serving
transactions; servicemanager no longer aborts on open. Init exits
129 at ~119 s guest time after zygote starts (its trailing log
lines are lost to printk ratelimiting on the serial console —
1580 lines suppressed — so the final fatal trigger is not yet
named). This is Android *init* running under nilinit supervision:
no framework boot completion, no SurfaceFlinger, no APK, graphics
absent (vendor HALs fail on missing display devices as expected).

## Fourth run (2026-12-11): the 129 fatal named

With `printk.devkmsg=on` on the kernel cmdline (the /dev/kmsg
per-opener ratelimit is independent of the printk_ratelimit sysctl —
verified in kernel source; sysctl writes had no effect), the full
init tail is visible. Init passes first+second stage, binder
transactions flow, zygote starts, then:

```
init: critical process 'servicemanager' exited 4 times before boot completed
init: InitFatalReboot: signal 6
init: Reboot ending, jumping to kernel
```

`reboot()` from a non-initial PID namespace fails, so init dies and
the shim reports 129. Why servicemanager exits (status 1, four
times) is not yet visible because **logd cannot exec**: the extracted
tree loses Android file ownership (debugfs rdump as an unprivileged
user; the harness cpio writer also zeroes uid/gid), so
`/system/bin/logd` (0750 root:logd in the image) is `root:root 0750`
in the guest and init's setuid-to-logd exec gets EACCES. Services
that run as non-root users are blind until ownership is preserved:
the fix is to restore uid/gid per file (image ext4 metadata via
debugfs stat, or Android fs_config) in the cpio headers — the next
bring-up step. Servicemanager's own death reason (context-object
wait loop vs BINDER_SET_CONTEXT_MGR) becomes visible once logd runs.

Also this run: harness bake streams entries to gzip instead of
materialising 2.4 GiB of bodies in RAM (the previous bake OOM-killed
small hosts); diagnostic launcher gained no sysctl writes (dead —
see above).

## Fifth run (2026-12-11): ownership restored; lmkd/PSI is the next fatal

Ownership preservation implemented: `extract-image.py --owners`
walks an extracted tree and records uid/gid/mode per path from one
batched debugfs stat session (fails loudly on count mismatch);
the harness feeds those manifests into the cpio headers (streaming
writer carries uid/gid; `cpio_newc.merge` matches on name only).
Result: logd now execs and runs (sockets created, auditd/klogd up),
and the critical-process fatal moves one service later:

```
init: critical process 'lmkd' exited 4 times before boot completed
init: InitFatalReboot: signal 6
```

lmkd exits status 0 within ~300 ms every time. The compat kernel
has `CONFIG_PSI` unset; modern lmkd requires PSI
(`/proc/pressure/memory`) and exits when it cannot initialise.
`build-binderfs-kernel.sh` now enables PSI (kernel contract grows:
binderfs/binder devices + USER_NS + PSI). Rebuild + rerun pending
at time of writing; servicemanager survived this run (binder
context registration works with correct ownership in place —
its earlier exits were in the pre-ownership runs and in the
no-binder configuration).

## Sixth run (2026-12-11): binder mode fix — init survives the full window

Servicemanager's own log line (via the logcat reader):
`Binder driver '/dev/binder' could not be opened ... Permission
denied` as uid 1000. Binderfs device inodes are created mode 0600
(kernel source, drivers/android/binderfs.c); root-owned services
opened them fine, uid-1000 servicemanager did not. Fix:
nilandroidd chmods the bound binder files to 0666 after binding
(the same operation Waydroid host setup performs).

Result: **no critical-process fatal in a full 2400 s guest window**
(130k serial lines). Init stays alive through late-init service
churn; binder transactions flow; zygote starts. Remaining failures
are downstream framework/graphics: surfaceflinger exits (no
display/GPU device in the container), some media binaries fail to
link (`libandroidicu.so` — APEX payloads not all mounted), cameraserver
and friends cycle. `sys.boot_completed` is not reached. This is
Android init + core services running under nilinit supervision —
not a booted Android system, and no APK/UI claim follows.

Ownership note: with manifests restored, logd runs and its buffer
is readable via the diagnostic launcher's logcat fork; servicemanager
survived the ownership fix in most runs (lmkd was critical in one
pre-PSI run; PSI kernel fixed that path — fatal rotation between
runs pre-fix was timing-dependent).

## What remains open (next steps, in order)

- Device nodes in the container: SOLVED for binder/null/etc.
  (third run above): tmpfs `/dev` without MS_NODEV, init creates
  kmsg/random/urandom itself, binder binds stay visible.
- Servicemanager critical-process fatal (run 4): superseded —
  with ownership preserved (run 5) servicemanager survives; the
  fatal moved to lmkd (CONFIG_PSI missing in compat kernel).
  Kernel contract now also requires PSI.
- Framework/graphics bring-up: surfaceflinger exits (no display
  device passed to the container), APEX payloads partially mounted
  (media libs missing), zygote exits status 1 in this environment.
  `sys.boot_completed` not reached in 2400 s guest time.
  Superseded in part by run 7 below: APEX payloads now link
  (`libandroidicu.so` failures 567 → 0, `CANNOT LINK` 0) after the
  devpts/ptmx and APEX pre-bind fixes; the remaining blocker is
  the missing host Wayland display for Waydroid's hwcomposer.
- Why init exits 129 needs its logs: with a kmsg node (if decided) or a
  logd socket, the first-stage failure reason becomes visible.

## Second run (2026-12-10, device nodes added)

`nilandroidd` now creates device nodes on the container `/dev` tmpfs
(`create_container_dev_nodes`): null/zero/full/random/urandom, binder
devices bind-mounted from a binderfs mount at `/run/binderfs`, and
`/dev/kmsg` only behind the explicit bring-up gate
`ONURON_ANDROID_ALLOW_KMSG=1` (mirrors the existing no-userns gate;
the isolation profile still forbids kmsg as a mount source). The
compat kernel now pre-creates `binder,hwbinder,vbinder`
(`CONFIG_ANDROID_BINDER_DEVICES`).

Measured: binderfs mount **succeeds** (an earlier `ENODEV` was the
filesystem type name — it is registered as `binder`, not `binderfs`;
verified with a standalone guest probe in initial/cloned/user
namespaces), the kmsg warning fires, Android linker+init still
execute, and init still exits 129 before any banner — and still
nothing reaches the serial log even with the kmsg node created
before exec. (Hypothesis at the time — wrong; superseded by the
third run below: init reuses a pre-mounted tmpfs `/dev`, and the
killers were MS_NODEV on that tmpfs and the 4 GiB unpack wall.)
- `user namespaces unavailable; container runs with HOST ROOT` — the
  degraded bring-up mode was required (initramfs-root chroot refuses
  userns creation; see `build/android/README.md`). A real-rootfs image
  (`switch_root`) is the path to the non-degraded mode.
- SELinux: the attempt ran with kernel SELinux off. The enforcing path
  needs the bootstrap in its own domain or the copy done by a domain
  the policy allows — and Android's own policy inside the container
  coexists with the host kernel policy.

## Seventh run (2026-12-11, devpts/ptmx + loop/dm + APEX pre-bind)

Three container-contract fixes landed together, each bisected
separately:

1. **Compat kernel** (`build/android/build-binderfs-kernel.sh`):
   `CONFIG_DM_VERITY=y` and `CONFIG_FS_VERITY=y` added (were
   unset). Kernel probe still prints READY after the rebuild.
   `nilandroidd` also creates `/dev/loop0..7`, `/dev/loop-control`
   and `/dev/mapper/control` in the container `/dev` (apexd mounts
   loop-backed APEXs through dm-verity; loop minors are
   kernel-capped — see the threat-model addendum for the dm-control
   residual risk).
2. **Flattened-APEX pre-binds** in `spawn_container`: each
   `system_dir/apex/*` dir is bind-mounted onto `rootfs/apex/*`
   before pivot (run log: `apex pre-bind: 25 flattened APEX dirs
   bound`). The first attempt derived the source from
   `rootfs.parent()/system/apex` — in the harness layout that is an
   empty mount-point dir, so it silently bound nothing. A host-side
   `--launch-once` probe (stub init statting the paths) verifies the
   binds are visible to container PID 1 after pivot; this probe is
   the fast way to test launch-path changes without a 15-minute
   guest boot.
3. **devpts + ptmx** in `create_container_dev_nodes`: mount devpts
   at `/dev/pts` (`mode=620,ptmxmode=0666` — no `gid=` option:
   gid 5 is unmapped in the container user namespace and devpts
   rejects the mount with EINVAL, measured on the host probe) and
   symlink `/dev/ptmx`. This was the actual root cause of the
   run-5/6 `update_linker_config` failure: init's builtin runs
   linkerconfig through a logwrapper pty, `openpty()` needs
   `/dev/ptmx`, and the failure surfaced as the misleading "failed
   to execute linkerconfig: No such file or directory" preceded by
   `logwrapper: Cannot create parent ptty`. Real devices get
   devpts from devtmpfs/first-stage init; the container's first
   stage is a no-op, so nilandroidd provides it (Waydroid's LXC
   config does the same).

Result (900 s guest window): `update_linker_config` succeeded
(481 ms), `perform_apex_config` succeeded (339 ms), zero
`CANNOT LINK EXECUTABLE` lines (was the dominant failure class),
`libandroidicu.so not found` 567 → 0. SurfaceFlinger now starts
and reaches "Initializing graphics H/W…".

Remaining blocker, named: Waydroid's hwcomposer
(`hwcomposer.waydroid.so`) is a **Wayland client** — it reads
`WAYLAND_DISPLAY=wayland-0` and `XDG_RUNTIME_DIR=/run/user/1000`
and exits 1 with `Couldn't open Wayland display` when no host
compositor socket exists. Its `onrestart` kills surfaceflinger
and zygote, producing a ~270-cycle restart cascade of the whole
core set (zygote, surfaceflinger, audioserver, netd, media,
cameraserver, wificond, hwcomposer) and `sys.boot_completed` is
still not reached. Binary inspection: hwcomposer needs
wl_compositor/wl_shm and degrades gracefully without
wl_subcompositor; it also expects Waydroid's host input files
(`/dev/input/wl_*_events`). The fix is a display bridge — the
host-side Wayland compositor (`runtime/nilui-gpu`, ADR-0047 CPU
wl_shm path) accepting the container's hwcomposer client — which
is a separate slice with its own design decision, not a container
launch bug. No display/device is passed into the container until
that decision exists (isolation policy forbids DRM master).

## Eighth/ninth runs (2026-12-11, display bridge): SF stable, ART fd-path blocker

The display bridge was implemented as an opt-in bring-up gate
(`ONURON_ANDROID_DISPLAY_BRIDGE=1`, harness `--display-bridge`):
nilandroidd spawns the host `wayland_compositor` (ADR-0047 CPU
wl_shm server, offscreen/VKMS present), bind-mounts its runtime
dir at container `/run/user/1000`, recreates the host DRM card0 +
renderD128 nodes by number (0666, dir 0755), and injects
`ro.hardware.gralloc=minigbm_gbm_mesa` + `ro.apex.updatable=false`
via `/default.prop` and `/vendor/default.prop`. The compat kernel
gained `CONFIG_DRM_VKMS=y` plus two local patches in
`build/binderfs-kernel.sh` (vkms `DRIVER_RENDER`; `MODE_CREATE_DUMB`
render-allowed — GBM's kms_swrast path allocates dumb buffers,
denied on render nodes stock).

Two real `nilui-gpu` bugs were found by running a real libwayland
client (host reproduction with a C client against the compositor,
then the guest hwcomposer):

- **Wire header halves swapped.** `Encoder` wrote (size, opcode) and
  the decoder read them back the same wrong way, so our own
  client/server agreed while every real libwayland client
  desynced (`wl_display has no event 64`). Now spec-order
  (opcode, size); hand-computed test vectors corrected.
- **Pool lifetime.** `wl_shm_pool.destroy` dropped pool storage
  immediately; buffers must outlive the pool object. Storage now
  dies with its last buffer (regression test
  `buffer_survives_pool_destroy_until_commit`).

With those fixed: hwcomposer connects, registers IComposer, and
SurfaceFlinger runs stably (0 exits/alloc failures across full
900 s guest windows; bootanim starts). Minigbm allocator works
through the VKMS render node.

Remaining blocker, named precisely: zygote aborts in
`forkSystemServer` at ART's fd allowlist
(`Not allowlisted (4): /run/onuron-root-anchor/sys/kernel/tracing/trace_marker`,
next fd `/apex/com.android.art/javalib/core-oj.jar`). Mechanism,
bisected with a guest probe and mountinfo/fd dumps from inside
the container: zygote unshares a new mount namespace during its
own setup, so its fs-root mount is a clone that differs from the
container root mount its files' mounts hang from; kernel path
rendering then walks past the root mount into the anchor bind's
ancestry and emits the `/run/onuron-root-anchor` prefix. The
same readlink from any other container process (launcher,
watcher) renders clean. `ro.apex.updatable=false` injection
(single namespace for flattened APEX) was necessary but not
sufficient — the mismatch is zygote's own unshare. Direct-pivot
boots (real rootfs) do not have the anchor level and are
unaffected in principle; on the initramfs anchor path the fix
needs a root switch whose ancestry contributes no named
mountpoint (self-bind-root pivot variants were probed; mounting
over the current root does not behave as needed on this kernel).
Until that lands, `sys.boot_completed` is not reached. This is
Android init + core services + display stack running under
nilinit supervision — not a booted Android system.

## Runs 23–28 (2026-12-12): clone-stack pivot kills the ART blocker; next wall is DisplayManagerService

Three container changes, each measured in the guest:

1. **Clone-stack pivot (E2)** replaces the named anchor retry in
   `enter_container_root`: self-bind `/` recursively, chroot via a
   dirfd to the current root (magic link — path walk does not cross
   mounts stacked at the fs root), `open_tree(AT_RECURSIVE)` clone
   of the rootfs stacked over `/` via `move_mount`, then
   `pivot_root(".", ".onuron-old-root")`. Every ancestry mountpoint
   is the container root itself, so kernel fd-path rendering crosses
   only `/`. Probe-verified before landing (clean fd paths incl. a
   cloned mount-namespace child — the zygote shape).
2. **User-namespace id maps are parent-written and opt-in.** A
   self-write may only map the caller's euid, leaving Android
   service uids/gids (1000, tmpfs gid=1000) unmapped — measured as
   `tmpfs: Bad value for 'gid'` and init exit 129 pre-banner. The
   child now unshares and signals over a socketpair (side thread in
   the daemon, because `cmd.spawn()` blocks until exec while the
   child blocks in `pre_exec` — a main-thread sync deadlocks,
   measured on the host `--launch-once` path); the daemon writes
   wide identity maps (`0 0 65536`) to `/proc/<pid>/uid_map|gid_map`.
   Entering a userns at all breaks first-stage init's mount
   sequence (selinuxfs/sysfs EPERM in a user-owned mount namespace,
   bisected with a host launch probe), so userns is now opt-in via
   `ONURON_ANDROID_ALLOW_USERNS=1`; the default is the degraded
   host-root mode with a loud warning (matching Waydroid's actual
   deployment model), and `ONURON_ANDROID_ALLOW_NO_USERNS=1` keeps
   its fail-closed meaning for kernels without userns.
3. **`/dev/vndbinder` second bind + `/dev/block/loop` skeleton.**
   Without the vndbinder name, vendor binder clients fall back to
   `/dev/binder` and corrupt the system servicemanager's parcel
   stream (measured: "Mixing copies of libbinder" spam and vold's
   `addService` failing with `Failed to opendir`). The vbinder
   device is now bound at both names.

Results across the window (900 s guest boots, compat kernel,
display bridge on):

- ART fd-allowlist fatal: **gone** (0 occurrences; zygote forks
  system_server; SystemServer enters repeatedly).
- vold: `VoldNativeService::start() completed OK`, 0 exits.
- SurfaceFlinger: **0 exits** in the final run (was 11 in run
  26); hotplug connected, power mode set, alive at window end;
  bootanim started in run 27. HWC `presentOrValidate` still
  returns `NoResources (6)` and RenderEngine runs on llvmpipe
  after "Failed to open any DRM device" for EGL. Cause of the
  present failure found in the same log, host side: the bridge
  compositor's KmsPresenter logs `Framebuffer size mismatch:
  rendered buffer has 2592000 pixels, DumbBuffer expects 786432`
  — Waydroid's hwcomposer renders 1080x2400 while the VKMS
  connector mode (and thus the presenter's dumb buffer) is
  1024x768, so every present is rejected. Fix belongs in the
  presenter/output-mode contract (next task).
- `/dev/null|zero|full` are mode **0666** in the guest (launcher
  probes). Two defects fixed to get there: first-stage init's own
  tmpfs nodes stay 0600 because ueventd never fires for them in
  the container (measured fatal cascade: ActivityManager native
  stack dumps → libdebuggerd opens `/dev/null` → F/libc exit in
  vold/SurfaceFlinger/HALs; 39 fatals in run 27, **0 in run 28**),
  fixed by a host-side thread chmodding through
  `/proc/<container-pid1>/root` (the grandchild found by PPid —
  the shim's root is the host root, targeting it chmodded the
  host's `/dev/null` and changed nothing, run 27); and our own
  phase-1 `mknod` modes were masked by PID 1's umask 077
  (0666→0600), now chmodded after creation.

### Runs 29–34 (2026-12-12): HWC present path unblocked; DMS deadlock isolated

Two more measured container/display fixes:

1. **Presenter resolution follows the connector mode.** `KmsPresenter` sized
   its slots to the requested resolution, but the dumb buffers are allocated
   at the connector's real mode; on the VKMS test connector (1024x768) a
   1080x2400 request produced `Framebuffer size mismatch` on every present
   (668 rejected frames). Slots now use `drm_device.mode` on hardware, and
   `wayland_compositor` advertises that same effective size through
   `wl_output` (so clients render buffers the presenter can actually copy).
   Guest run 29: mismatch 0, compositor banner `1024x768`, backend
   `drm_kms_hardware`; unit tests pin both hardware and offscreen branches.
2. **`sys.use_memfd=1`** is injected alongside the other display-bridge
   properties. The compat kernel has no `CONFIG_ASHMEM` (removed from
   upstream), so libcutils' default ashmem open failed with
   `Unable to open /dev/ashmem (ENOENT)` → `E/FMQ mmap failed: 9` →
   `HwcComposer failed to prepare a new message queue` → 668
   `presentOrValidate: NoResources (6)` errors. `ro.vndk.version=33`
   permits the memfd path (zygote already logs "Using memfd for future
   sealing"). Guest run 30: ashmem errors 0, FMQ 0, NoResources 0,
   boot animation playing in log.

**Current wall, isolated by SIGQUIT thread dumps (runs 31–33):** `sys.boot_completed`
is still not reached. The diagnostic launcher now sends SIGQUIT to
system_server and reads back tombstoned's `/data/anr/trace_00`. The full
ART dump shows the exact deadlock:

- main thread (`Blocked`) at `DisplayManagerService.onBootPhase:556`,
  waiting to lock DMS `mSyncRoot`, **held by thread 17** (`android.display`);
- thread 17 is in `LocalDisplayAdapter.<init>:94` →
  `SurfaceControlProxy.getBootDisplayModeSupport:1431` (state `Native`),
  i.e. a binder call into SurfaceFlinger;
- AOSP's `SurfaceFlinger::getBootDisplayModeSupport` schedules
  `getHwComposer().hasCapability(BOOT_DISPLAY_CONFIG)` onto SF's main-thread
  scheduler and blocks on `future.get()`. Kernel `wchan` sampling shows
  SF main idle in `do_epoll_wait` while several SF binder threads sit in
  `binder_ioctl` — the HWC capability query is not returning, so DMS keeps
  SyncRoot and watchdog kills system_server (3–5 cycles per 900 s window).

`SurfaceFlinger` itself is alive, display 0 connected/hotplugged, power mode
set, boot animation playing, 0 SurfaceFlinger exits. What in the Waydroid
hwcomposer capability path holds the scheduled lambda is the next bisect.
Until then: Android init, zygote, SurfaceFlinger and SystemServer all run
under nilinit supervision — not a booted Android system, and no Android UI.

### Runs 35–40 (2026-12-12): deadlock narrowed to SF binder threads; SIGQUIT-to-SF is unsafe

Further diagnostics on the same wall (bridge on, unless noted):

- **SIGQUIT to SurfaceFlinger is unsafe and was reverted.** SF is a
  `critical` init service; signal 3 made init SIGKILL it and cascade-restart
  zygote (measured). Only system_server's ART dump is safe to request.
- **No-bridge control run:** without the display bridge, hwcomposer
  restart-loops (281 exits) and system_server never starts — so the bridge
  is not the deadlock's cause; it is what lets SF/HWC run at all.
- **Binder-pool starvation (decisive):** `E/IPCThreadState(108): binder
  thread pool (4 threads) starved for 47439 ms`, with repeated
  `binder: send failed reply for transaction ..., target dead` kernel lines.
  SF's binder threads are all occupied for tens of seconds returning no
  replies, which is exactly why DMS's transaction never completes.
- Kernel-state sampling (`/proc/<tid>/wchan` + `/proc/<tid>/syscall`, SF and
  hwcomposer) shows every SF/hwcomposer binder thread parked in a normal
  `binder_ioctl` (`nr 16, 0xc0306201`) or `futex_wait_queue` — no thread is
  spinning or stuck in an obviously wrong syscall. The block is therefore
  inside SF's transaction handling (or a nested call from it), not at the
  kernel/driver boundary we own.

Status at this point: the presenter/memfd fixes are landed and
guest-verified; the DMS deadlock is **isolated but not fixed**. A fix most
likely belongs in the Waydroid hwcomposer capability path (`BOOT_DISPLAY_CONFIG`
never being answered) or in how its binder threads are serviced — both
inside the extracted vendor image, outside our container code. `sys.boot_completed`
remains unreached; no Android UI is claimed.

### Runs 41–43 (2026-12-12): compositor own-layer fixes; DMS deadlock improved, not fixed

Before blaming the vendor image further, three defects in our own
compositor/presenter were fixed — each found by reading the protocol
against what real clients (the Waydroid HWC) actually do:

1. **`wl_surface.frame` callbacks completed only on commit.** A client
   that requests a frame *before* committing (the vsync-throttling
   pattern) deadlocks against a commit-only server. Callbacks now carry
   a refresh deadline (`Instant`-based; event timestamps from
   `monotonic_ms()`), and the session loop's read timeout wakes at the
   earliest deadline to complete due callbacks
   (`emit_due_frame_callbacks`). Regression test:
   `frame_callback_completes_without_commit`.
2. **`surface.enter(0)` when no output was bound.** `create_surface`
   emitted `enter` with output id 0 if the client had not bound
   `wl_output` yet; real clients wait for a real enter before attaching
   a buffer. Enter is now sent only when an output is bound, and the
   `wl_output` bind path sends deferred enters for surfaces created
   earlier. Regression test:
   `surface_created_before_output_bind_gets_enter_on_bind`.
3. **The presenter never programmed the CRTC, and its flip wait was
   unbounded.** Nothing called SETCRTC in production, so PAGE_FLIP
   raced an unprogrammed CRTC (`EBUSY`, events that never arrive), and
   the flip-event wait was a blocking `read` that could wedge the
   compositor loop forever. Fixed: SETCRTC once at presenter setup
   using the connector's own enumerated `drm_mode_modeinfo` verbatim
   (`DisplayInfo::modeinfo`) — reconstructing timings from
   width/height/refresh zeroes clock/htotal/vtotal and the kernel
   rejects it `EINVAL` (measured on VKMS) — a per-flip sequence as
   `user_data` (fb_id repeats), and a bounded poll wait for the flip
   event (50–250 ms).

Guest runs (900 s windows, `--diagnostic-launcher --display-bridge`,
compat kernel):

- **Run 41** (fix 1 only): DMS phase completes once per run (1064 ms);
  SF binder pool starved 117 s; 3 compositor frames.
- **Run 42** (fixes 1+2+3, synthesized modeinfo): 5 frames; starved
  38–41 s; DMS completes once; PAGE_FLIP errors still present.
- **Run 43** (fixes 1+2+3 with enumerated modeinfo): 5 frames on
  `drm_kms_hardware` (1024x768), longest frame interval 22.6 s during
  the starved period; **no SETCRTC failure line** (previously EINVAL at
  every setup) and **0 PAGE_FLIP errors**; binder pool starved 1× for
  41327 ms; the DMS phase completed once, taking 42661 ms; the watchdog
  killed system_server 4×; `sys.boot_completed` still 0.

The present path no longer errors, but SF's binder pool still starves
for tens of seconds inside the vendor image's capability path. The DMS
deadlock is **improved, not fixed**; `sys.boot_completed` remains
unreached and no Android UI is claimed. Tracked in issue #105.

### Runs 44–50 (2026-12-13/14): DMS root cause fixed via GLES backend; wall moved to PMS/OMS/HAL

The launcher's dumper now records kernel stacks (`/proc/<tid>/stack`) and,
when ≥3 SF/HWC threads park in `binder_ioctl`, bounded `debuggerd -b` native
backtraces (max 3 per boot; it does not signal-kill the target). Findings,
one bottleneck at a time:

- **Run 44 (root cause):** SF main thread in `composeSurfaces` futex-waits
  on the RenderEngine future while the render thread is inside
  `libgallium_dri.so` → `libLLVM22.so` MCJIT (`SelectionDAGISel`,
  `MCJIT::emitObject`): Skia shader compilation under TCG takes minutes.
  Binder starvation (139 s in this run) is a *downstream symptom*.
- **Run 45 (`GALLIUM_DRIVER=softpipe` on SF/HWC rc):** rejected — SF
  aborts (signal 6) in `chooseEglConfig`, restart loop, no DMS progress.
- **Run 46 (`debug.renderengine.backend=gles`, injected via the display
  bridge props):** `RenderEngine with GLES Backend`; DMS phase now
  completes in 1.5–3 s instead of tens of seconds. Next stack: SF main in
  `eglClientWaitSync` (`gallium dri_client_wait_sync`) with frame 2 taking
  37 s; watchdog still killed system_server 3×.
- **Run 47 (all APK dirs trimmed as a bisect):** watchdog kills 0, but PMS
  aborts with `There must be exactly one installer; found []` — the trim
  overshot. Proves the package scan load *is* what trips the 60 s watchdog
  (main thread stays runnable for minutes, it is not deadlocked).
- **Run 48 (apps restored + `ro.hw_timeout_multiplier=10`, AOSP's own
  slow-hardware knob, bridge props):** watchdog deadline scaled (~600 s,
  kills dropped to 2 over 1800 s) but the main thread then spent 10 min in
  `IIdmap2.createIdmap` (OverlayManagerService switching user, 50 overlay
  APKs in `product/overlay`); later instances reuse the idmap cache and
  progressed to `SecondaryZygotePreload` (17.4 s).
- **Run 49/50 (overlays moved out, 50 entries, reversible):** a single
  system_server instance, no watchdog kills, OMS passed; at 300 s it was
  in `startOtherServices` (`InstallSystemProviders`), at 480 s it was
  retrying a missing vendor HAL: `android.hardware.sensors@1.0::ISensors/
  default` ("Waited one second for ...", repeated). `sys.boot_completed`
  remains 0.

Committed from this work (nilandroidd, display-bridge only): the GLES
backend and watchdog-multiplier props, and the launcher diagnostics.
The overlay trim and the rc-file experiments are image-side bisect
steps (outside the repo, reversible), not product decisions.

Honest status: the DMS deadlock's *cause* was found and removed (GLES
backend), and the next walls (PMS scan, OMS idmap, a missing sensors HAL)
are each isolated with logs. The boot still does not complete; no Android
UI is claimed.
