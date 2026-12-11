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

## What remains open (next steps, in order)

- Device nodes in the container: SOLVED for binder/null/etc.
  (third run above): tmpfs `/dev` without MS_NODEV, init creates
  kmsg/random/urandom itself, binder binds stay visible.
- Why servicemanager exits 1 four times: named fatal is
  `critical process 'servicemanager' exited 4 times` →
  InitFatalReboot. Its own logs are lost because logd cannot exec
  (ownership stripped in extraction). Next: preserve uid/gid in
  the baked tree (debugfs stat manifest or fs_config), which
  should also fix logd and other setuid services; then read
  servicemanager's death reason (BINDER_SET_CONTEXT_MGR path).
- Framework/graphics bring-up after that (vendor HALs already fail
  on missing display devices; zygote exits status 1 in this
  environment).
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
