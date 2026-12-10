# Android compatibility: kernel-contract probe

ADR-0017 chooses a **container** for Android compatibility, which needs specific
kernel features. This directory holds the smallest possible proof of that
contract, and nothing about Android UI.

| File | What it is |
|---|---|
| `compat-probe.c` | Static guest init (PID 1 in QEMU). Mounts binderfs, creates/opens a binder device via `BINDER_CTL_ADD`, mounts cgroup v2 and creates a child cgroup, unshares a mount namespace (mounted into, unmounted, `mountinfo` compared), and unshares a PID namespace where the forked child must become PID 1. Prints `PROBE:` lines and a verdict, then powers off. |
| `container-init.c` | Stub *Android* init used by the container proofs. Prints the PID it got, reads the rootfs/system markers and exercises `/data`; it proves isolation, not Android. |
| `container-bootstrap.c` | Bring-up helper: mounts a tmpfs for the container storage (the initramfs root is `MNT_LOCKED` and cannot be pivoted into), copies the stub layout, opts into the explicitly-degraded no-userns mode, then execs nilandroidd. |
| `container-launch-test.py` | Builds a stub rootfs and launches it through `nilandroidd --launch-once`, asserting PID 1, pivot_root, the `/system` bind, `/data` write-through and clean reaping. Needs Linux + root, exits 77 otherwise. |
| `container-boot-test.py` | Boots the real initramfs and lets **nilinit** run the launch through a supervised service, asserting the same facts plus "boot completed" and the degraded-isolation warning. Needs Linux + QEMU, exits 77 otherwise. |
| `container-android-boot-test.py` | Same supervision, but the container layout is a **real** extracted Android userspace (system+vendor images) instead of the stub. Reports how far Android init gets; exit 0 only if its first-stage banner appears. Bring-up only: boots with kernel `selinux=0` (bootstrap-in-`init_t` is denied symlink creation by the host policy — measured AVC). See `docs/evidence/android/container-android-boot.md`. |
| `extract-image.py` | Unpacks a Waydroid/Lineage OTA zip (sparse or raw ext4 `.img`) to a tree via sparse→raw conversion + `debugfs rdump`. No root needed. |
| `container-launcher.c` | Diagnostic front-end baked as rootfs `/init` with `--diagnostic-launcher`: probes the container environment, then execs Android init. Test scaffolding only. |
| `cpio_newc.py` | cpio reader/writer so the harness can merge entries into an initramfs without the `cpio` tool. |
| `build-binderfs-kernel.sh` | Builds a small x86_64 kernel (`CONFIG_ANDROID_BINDERFS=y`, no modules, no debug info) for the probe. Needed because the repo's pinned QEMU kernel has no binderfs. |
| `../binderfs-probe.py` | Harness: compiles the probe, writes the initramfs itself (newc cpio + gzip), boots QEMU, parses the verdict. |

## Measured result

Pinned Alpine kernel (what every other QEMU test boots):

```
$ python3 build/binderfs-probe.py
kernel: …/vmlinuz-virt (sha256 ea2e787d…)
  binderfs_mount         FAIL (mount errno=19 (No such device))
  cgroup2                OK
  mount_namespace        OK (mounts before=3 during=4 after=3)
  pid_namespace          OK (child became PID 1)
verdict: kernel has no binderfs (ENODEV); the container needs CONFIG_ANDROID_BINDERFS…
skip: this kernel cannot run the container path; not a pass.   (exit 77)
```

Kernel built by `build-binderfs-kernel.sh`:

```
$ python3 build/binderfs-probe.py --kernel ~/kbuild/linux-6.6.110/arch/x86/boot/bzImage --require-ready
  binderfs_mount         OK
  binder_control_open    OK
  binder_device_create   OK (already created at mount)
  binder_device_open     OK
  cgroup2                OK
  mount_namespace        OK (mounts before=4 during=5 after=4)
  pid_namespace          OK (child became PID 1)
verdict: kernel contract satisfied (binderfs + cgroup2 + mount namespace)   (exit 0)
```

Two details worth knowing:

- `BINDER_CTL_ADD` is `_IOWR('b', 1, struct binderfs_device)` (nr **1**, not 3,
  from `include/uapi/linux/android/binderfs.h`). Wrong numbers return `EINVAL`.
- With `CONFIG_ANDROID_BINDER_DEVICES="binder"` the device already exists at
  mount, so `BINDER_CTL_ADD` answers `EEXIST`. The probe treats "already
  present" and "created now" the same, then opens the node.

## Running it

```sh
# 1. Build a kernel that has binderfs (once; ~5–15 min)
bash build/android/build-binderfs-kernel.sh "$HOME/kbuild"

# 2. Prove the contract (must be green)
python3 build/binderfs-probe.py \
  --kernel "$HOME/kbuild/linux-6.6.110/arch/x86/boot/bzImage" \
  --require-ready
```

Requirements: `gcc`, `qemu-system-x86_64`, `python3`; for the kernel,
`build-essential bison flex bc libelf-dev libssl-dev m4`.

The manual workflow `.github/workflows/android-kernel-contract.yml` runs the
same two commands on a monthly schedule or on demand.

## What this does not prove

No Android system image, no APK, no SurfaceFlinger/Wayland surface, no bridge
message, no `nilinit`-supervised container process. Those are ADR-0017
validation steps 3–6 and remain open; the `Android screen` ledger entry stays
`stub` until they run on a device.

## Container launch proof

Direct launch (test process is the parent):

```sh
cargo build -p nilandroidd --release
sudo python3 build/android/container-launch-test.py --binary target/release/nilandroidd
```

Supervised launch (nilinit starts it, real image boot):

```sh
python3 build/mkinitramfs.py --target qemu-x86_64
sudo python3 build/android/container-boot-test.py
```

Both were measured green. The boot harness additionally asserts
`Onuron OS boot completed` and that the degraded-isolation warning is printed
(the pinned Alpine kernel has no user namespaces; see the kernel contract below).

The direct test must run from a directory tree the container's mapped root can
traverse (`/tmp` is the default). It found four real defects in the spawn path —
PID namespace applied to the wrong process, host-absolute exec path after
`pivot_root`, bind mounts applied after the pivot, and the old root never
detached — all fixed; see ADR-0017's step-2 section.

## Kernel contract (binderfs is not enough)

The boot run surfaced two more requirements:

- **User namespaces.** `unshare(CLONE_NEWUSER)` returns `EPERM` on the pinned
  Alpine `vmlinuz-virt` (no `CONFIG_USER_NS`). Rebuilding with `CONFIG_USER_NS=y`
  is **not enough** for this image: `create_user_ns()` refuses when the process's
  root differs from the mount-namespace root, and an initramfs-root image reaches
  the container root through the anchor-`chroot` path. A real device mounts a
  real root filesystem from the initramfs (`switch_root`) before running
  services, so it does not hit this. The manager fails closed; the bring-up image
  opts into `ONURON_ANDROID_ALLOW_NO_USERNS=1`, logs a WARNING, and the harness
  asserts it.
- **SELinux policy.** A kernel with SELinux but no
  `/etc/selinux/targeted/policy/policy.33` makes nilinit refuse an unenforced
  boot (correctly). nilinit now honours an explicit `onuron.selinux=off` on the
  kernel command line for bring-up images, logging a WARNING; the default stays
  "refuse". Building a policy with the Debian tooling in a private store failed
  (`Failed to resolve selinuxuser statement`), so the policy remains open.

So: binderfs **and** user namespaces **and** a policy. `build-binderfs-kernel.sh`
now enables `CONFIG_USER_NS` explicitly; the policy is still open.
