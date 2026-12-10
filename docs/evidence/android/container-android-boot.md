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

## What remains open (next steps, in order)

- Device nodes in the container: binder/null/etc. now created (second
  run below); whether they stay visible across Android init's own
  devtmpfs mount is the open product question, as is any kmsg
  exposure beyond the bring-up gate (ADR-0017 step 3+).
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
before exec. Leading hypothesis (unproven): first-stage init mounts
devtmpfs over `/dev`, hiding the tmpfs nodes (kmsg and binder binds
alike) before it logs or opens binder. Visible next step: establish
node visibility across init's own devtmpfs mount (Waydroid/LXC solve
this in their launch ordering); until then no init log channel
exists to name the 129 cause.
- `user namespaces unavailable; container runs with HOST ROOT` — the
  degraded bring-up mode was required (initramfs-root chroot refuses
  userns creation; see `build/android/README.md`). A real-rootfs image
  (`switch_root`) is the path to the non-degraded mode.
- SELinux: the attempt ran with kernel SELinux off. The enforcing path
  needs the bootstrap in its own domain or the copy done by a domain
  the policy allows — and Android's own policy inside the container
  coexists with the host kernel policy.
