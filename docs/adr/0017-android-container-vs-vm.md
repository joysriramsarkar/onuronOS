# ADR-0017: Android Compatibility — Container-First, VM Only as a Fallback

## Status
Accepted (compatibility subsystem only; revisitable — see "Revisit triggers")

## Context

AGENTS.md §9 lists "Android container vs VM final decision" as deliberately
undecided, and §3.1–3.2 forbid turning OnuronOS into an AOSP fork or a
conventional Android ROM. The current tree already contains two halves of a
compatibility subsystem:

- `android/` + `android-host/`: a host-side app proxy that renders Android app
  runtime URLs in isolated WebView profiles (`nilsim` shows this as per-app
  sandboxes). This is a **simulation** of compatibility, not Android.
- `nilinit`, `nilrt`, SELinux/cgroups/namespace code and a hand-rolled Wayland
  compositor (`runtime/nilui-gpu`): the pieces a real compatibility layer would
  have to sit on.

A phone that claims Android compatibility needs a real Android userspace
(zygote, Binder, SurfaceFlinger, an APK framework). There are two established
ways to provide one, and the choice determines kernel features, memory budget,
graphics plumbing and the security story for years. Leaving it undecided blocks
every serious compatibility task.

## Decision

**Android compatibility runs in a container, not a full virtual machine, on the
reference device; a VM is a per-device fallback only.**

1. **Shape.** A minimal Android system image (system + vendor bits for the
   device, no Google Play services) runs in an LXC-style container supervised by
   `nilinit`, with its own mount/PID/IPC/UTS namespaces, a per-app UID range, and
   an SELinux domain (`onuron_android`). The native platform keeps its own
   namespaces and never shares them with the container.
2. **Kernel contract.** The compatibility path may require `binderfs`,
   `memfd`, `ashmem`-compatible allocation, and `SELinux` permissive domains for
   the container only. These are kernel *features*, not a second platform: if a
   reference device cannot provide them, that device does not get Android
   compatibility (it is not emulated through the NATIVE app model).
3. **Graphics.** The container's SurfaceFlinger output reaches the shell as
   **one Wayland surface** produced through `runtime/nilui-gpu`. Buffer sharing
   is the known gap (`linux-dmabuf` is not implemented); until it exists the
   container path copies through `wl_shm`, which is slow but honest. No Android
   buffer is ever composited by native app code.
4. **Bridge boundary.** Native ↔ Android communication is a narrow, versioned
   bridge: intents, notifications, clipboard and file-picker requests over
   `nilprotocol`, implemented by a supervised `nilandroidd`-style service. There
   is **no** general Binder proxy into native services, and Android permissions
   never map silently onto Onuron permissions.
5. **Identity.** The compatibility subsystem lives under `android/` and
   `android-host/`, is optional at build time, and is never the foundation of
   the native application model. The native path stays
   NilLang/Alap/NilUI/`.nilax`/`nilrt` (AGENTS.md §1–§2).
6. **VM fallback.** A full VM is permitted only when a device cannot expose the
   kernel contract in (2) *and* a maintainer accepts the memory cost; it runs
   the same image behind virtio-gpu/vsock. It is not the default and does not
   change the bridge boundary.

## Alternatives considered

- **Stay on the WebView app proxy.** Rejected as "compatibility": it cannot run
  an APK, has no Binder, and would quietly become a lie in the maturity ledger.
  It remains a useful *demo* and stays labelled `[SIMULATED]`.
- **Full VM first (ARCVM/WSA style).** Rejected as the default: roughly doubles
  the memory budget on a phone, needs virtio-gpu work before any app renders,
  and buys isolation the container already gets from SELinux + namespaces for
  the threat model this device actually has.
- **AOSP as the base OS.** Forbidden by AGENTS.md §3.1.

## Consequences

- The project can now specify and test the container path: binderfs smoke test,
  one APK, one surface, one intent, per-app data isolation, and zero native IPC
  denials.
- Graphics remains the critical path: without `linux-dmabuf`, Android UI works
  but is copied per frame. That is a performance gap, not a correctness gap,
  and it is visible in the ledger.
- The reference device must expose binderfs and the required SELinux policy
  hooks; devices that do not are explicitly out of scope rather than silently
  degraded.
- The simulator's WebView sandboxes stay as they are — labelled simulated.

## Revisit triggers

- The reference device lacks binderfs or cannot run the container with an
  acceptable SELinux policy.
- A compatibility requirement appears that genuinely needs a separate kernel
  (e.g. a vendor blob that cannot run in a shared kernel).
- `linux-dmabuf` lands in `nilui-gpu`, which changes the graphics cost model.

## Validation

### Done (steps 1–2, kernel contract)

`build/android/compat-probe.c` is a static guest init; `build/binderfs-probe.py`
boots it in QEMU and reads machine-readable `PROBE:` lines. Measured:

| Kernel | binderfs | cgroup2 | mount ns | PID ns | Exit |
|---|---|---|---|---|---|
| Repo-pinned Alpine `vmlinuz-virt` (6.6.110) | **FAIL** `mount errno=19 (No such device)` | OK | OK | OK | **77 (skip)** |
| `build/android/build-binderfs-kernel.sh` (6.6.110, `CONFIG_ANDROID_BINDERFS=y`) | OK (mount + control open + device create/open) | OK | OK, no leaked mounts (before=4 during=5 after=4) | OK (child became PID 1) | **0 (READY)** |

So the pinned kernel already satisfies three of the four container
prerequisites; the only gap is binderfs, and it is a kernel-config gap, not a
userspace one. `CONFIG_ANDROID_BINDER_DEVICES="binder"` pre-creates the device at
mount, so the probe accepts either "already present" or `BINDER_CTL_ADD`.

The manual/monthly workflow `.github/workflows/android-kernel-contract.yml`
builds the kernel and runs the probe with `--require-ready`.

Honest limits of this step: the image is a single static PID 1, **not** a
`nilinit`-supervised container process, and no Android userspace was involved.

### Open (steps 3–6)

3. Install and launch one APK; assert its data directory is per-app.
4. Present one frame through the Wayland path and measure the copy cost.
5. Send one intent to the shell and one notification back.
6. Re-run the native test suite; compatibility must not change native behaviour.

### Step 2 (container launch) is now proven against a stub rootfs

`build/android/container-init.c` + `build/android/container-launch-test.py`
launch a stub rootfs through nilandroidd's real spawn path (as root, on Linux)
and assert what the guest can see:

```
container started            OK  357
init is PID 1                OK  pid=1
pivot_root (rootfs marker)   OK  stub-android-rootfs
system bind mount            OK  stub-system-image
data read/write              OK  ok
data reached the host        OK  container → host bind mount
manager reaped it            OK  STOPPED
```

The harness earned its keep by exposing four defects in the existing spawn path,
all fixed in `services/nilandroidd/src/container.rs`:

1. **PID namespace applied to the wrong process.** `unshare(CLONE_NEWPID)` puts
   *children* in the new namespace, so a single unshare-then-exec left the init
   in the host PID namespace. Unshare PID and `fork`: the child is PID 1, the
   parent is a shim that waits and mirrors the exit status.
2. **Host-absolute exec path after pivot.** The init was exec'd at
   `/data/android/rootfs/...`, which stops resolving once the root is pivoted;
   exec now uses the in-container path (`/init`, `/system/bin/init`).
3. **Bind mounts applied after pivot.** `/system`, `/vendor` and `/data` sources
   are host paths; they are now bound before `pivot_root` and the virtual
   filesystems (`/proc`, `/sys`, `/dev`, `/tmp`) after it — procfs in particular
   only mounts inside the new PID namespace.
4. **Old root never detached.** `umount2` used the host path after pivot, so it
   failed with `ENOENT` and the host root stayed reachable under
   `/.onuron-old-root`. The path is translated into the container before the
   detach.

Still not covered: a real Android userspace (no zygote, Binder service manager
or SurfaceFlinger), `nilinit` supervision of the launch, and the APK/bridge/
graphics steps 3–6. The screen ledger entry stays `stub`.

### Step 2b (supervision) — nilinit starts the container

`build/android/container-boot-test.py` boots the real image and lets **nilinit
(PID 1)** run the launch through a supervised service. It merges a bootstrap
binary, a stub layout and one `services.toml` entry into the initramfs, then
asserts the serial console:

```
nilinit booted (PID 1)           OK
boot completed with core services OK
service ran the container        OK  pid=438
container init is PID 1          OK  pid=1
pivot_root (rootfs marker)       OK  stub-android-rootfs
system bind mount                OK  stub-system-image
data read/write                  OK  ok
degraded isolation is reported   OK  manager warning
service reaped it                OK  STOPPED
```

Three kernel facts surfaced here, all recorded below:

1. **An initramfs root cannot be pivot_root()ed directly.** The kernel's
   `rootfs` mount is self-parented, and `pivot_root` requires the current root
   to have a parent, so it returns `EINVAL`. `enter_container_root` retries once
   after binding `/` onto an anchor and `chroot`ing into it; the retry only runs
   when the direct call failed, so a normal root keeps the simple path.
2. **User namespaces need more than CONFIG_USER_NS.** The pinned Alpine kernel
   returns `EPERM` because it has no user namespaces at all. A kernel rebuilt
   with `CONFIG_USER_NS=y` still returns `EPERM`, for a different reason:
   `create_user_ns()` refuses when the process's root differs from the mount
   namespace root (`current_chrooted()`), and an initramfs-root image reaches the
   container root through the anchor-`chroot` path from (1). The direct WSL run
   proves the code path works when `/` is a real root filesystem mounted by an
   initramfs `switch_root` — which is what a device has. The all-initramfs test
   image therefore uses the explicit
   `ONURON_ANDROID_ALLOW_NO_USERNS=1` bring-up mode, logs a WARNING, and the
   proof asserts that warning. The product default fails closed.
3. **A kernel built with SELinux but without a policy refuses to boot.** Our
   binderfs test kernel has `CONFIG_SECURITY_SELINUX=y` and nilinit correctly
   refuses an unenforced boot because the image ships no
   `/etc/selinux/targeted/policy`. The compatibility image needs a policy.

Consequence: `build/android/build-binderfs-kernel.sh` now enables
`CONFIG_USER_NS` explicitly, and the compatibility kernel contract is
**binderfs + user namespaces + SELinux policy**, not binderfs alone.

## Not covered by this ADR

- The Android system image itself (provenance, updates, signing).
- Google Play services / Play Integrity (out of scope by design).
- Exact SELinux policy text and the bridge message schema (separate ADRs).
- Any claim that compatibility works today: it does **not**. The ledger's
  "Android screen" entry stays `stub` until validation steps 1–6 run on a
  device.
