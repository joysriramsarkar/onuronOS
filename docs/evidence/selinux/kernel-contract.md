# SELinux kernel contract — evidence

Date: 2026-12-09. Host: Debian 13 (WSL2), gcc 14.x, QEMU x86_64, `secilc`
installed. Source tree: `test` at the commit that added the probe and the
labeler.

## Why this exists

The pinned QEMU kernel (Alpine `vmlinuz-virt`, pinned in
`targets/qemu-x86_64/target.toml`) has **no SELinux**. Before this work the
policy compiled and the image booted with `onuron.selinux=off`; no boot had ever
loaded a policy.

```
$ python3 build/selinux-probe.py --kernel out/qemu-x86_64/vmlinuz-virt
  VERDICT            NO_SELINUX
  selinuxfs_mount    FAIL   errno=19:No such device
[SKIP] kernel has no SELinux ...
```

## Kernel

Built with `bash build/selinux/build-selinux-kernel.sh`:

| Item | Value |
|---|---|
| Version | Linux 6.6.110 |
| Tarball SHA-256 (pinned) | `1bf20daf5543b8759f325e55fb0da4913715e68741627a13380e66aaf219fb1d` |
| `bzImage` | 12,612,608 bytes, sha256 `28bca7317b4b97e3268a66494c49d3e6c6c5a65604b80ca2481a05aa0c2d385e` |
| Config checks | `SECURITY_SELINUX`, `SECURITY_SELINUX_BOOTPARAM`, `SECURITYFS`, `AUDIT`, `TMPFS_XATTR`, `EXT4_FS`, `BLK_DEV_INITRD` — build fails if any is missing |

The `bzImage` hash is **local evidence**, not a pinned release artifact: it
depends on the compiler and is not reproducible across toolchains.

## Probe result (the kernel contract)

```
$ python3 build/selinux-probe.py --kernel ~/kbuild/selinux/bzImage --require-ready
==> policy: 6661 bytes
  enforce            OK     enforce=1
  policy_load        OK
  policy_read        OK     bytes=6661
  policyvers         OK     policyvers=33
  self_context       OK     system_u:system_r:kernel_t
  selinuxfs_mount    OK
  setcon             OK     system_u:system_r:init_t
  xattr_rootfs       OK     u:object_r:nilos_etc_t:s0
  xattr_tmpfs        OK     u:object_r:nilos_etc_t:s0
  VERDICT            READY
[OK] SELinux is available: policy loaded, enforcing, xattr written
```

This proves the kernel can mount `selinuxfs`, load this policy, bind PID 1 to
`init_t`, switch to enforcing, and store a `security.selinux` xattr on both the
initramfs rootfs (ramfs) and tmpfs.

It does **not** prove the product image boots enforcing. That is
`build/qemu-selinux-test.py`'s job.

## Facts the kernel forced into the policy

Each was a real `EINVAL`/AVC, not a guess:

1. `SELinux: process dyntransition permission is required, not defined in
   policy` → `process` class gained `dyntransition` and `setcurrent`.
2. `SELinux: invalid security context` → `kernel_t` had no `system_r` role, and
   the `security` initial SID used `system_r` with an `object_r`-only type.
3. After load, `/proc/self/attr/current` read `system_u:system_r:kernel_t`.
   Writing `…:init_t:s0` returned `EINVAL`; a non-MLS policy's canonical form is
   `system_u:system_r:init_t` (no level).
4. After `setcon`, writing to the inherited `/dev/console` descriptor was
   denied with `tcontext=rootfs_t`: the fd kept the SID from open time. The
   policy now allows `init_t` to write the inherited rootfs chr_file, and the
   labeler labels `/dev/console` for descriptors opened later.

## Enforcing image boot (green)

The packaged initramfs was rebuilt with the policy and `nilselinux`, then booted
on the kernel above with `rootfstype=tmpfs` (the default ramfs root has no
`security.selinux` xattr support):

```
$ python3 build/qemu-selinux-test.py --kernel ~/kbuild/selinux/bzImage \
      --require-zero-avc --require-domains --require-ipc
  labels      labeled=336 unchanged=0 unmatched=293 failed=0
  policy      loaded
  enforce     1
  userspace   reached
  AVC denials 0
  ipc         4 probe(s)
    PONG                     /run/nilos/bt.sock
    PONG                     /run/nilos/camera.sock
    PONG                     /run/nilos/input.sock
    PONG                     /run/nilos/telephony.sock
  domains     24 service(s) self-reported
    audiod       system_u:system_r:audiod_t
    btd          system_u:system_r:btd_t
    camerad      system_u:system_r:camerad_t
    inputd       system_u:system_r:inputd_t
    netd         system_u:system_r:netd_t
    nilbus       system_u:system_r:nilbus_t
    nild         system_u:system_r:nild_t
    nilkeyd      system_u:system_r:nilkeyd_t
    nilshell     system_u:system_r:nilshell_t
    powerd       system_u:system_r:powerd_t
    telephonyd   system_u:system_r:telephonyd_t
    ...          (13 more services reported init_t)
[   OK   ] Onuron OS boot completed in 12575 ms
           (24 services active, core services verified healthy)
[OK] enforcing boot proven with zero unexpected AVC denials
[OK] every expected service reported its own SELinux domain
[OK] every confined service socket answered a Ping with a Pong
```

Each service writes the context it is running in into its readiness marker
(`nilsd::notify_ready`, `selinux=`), and the harness compares the reported
domain with the expected one. PID 1 never reads `/proc/<pid>/attr/current`, so
proving the transition does not require `ptrace` over the domain being checked.

The four socket-activated services are reached through the real activation path:
PID 1 binds their listeners with the service's socket type (`setsockcreate`
before `bind`, `socket_label` in `services.toml`), the boot hook runs
`nilipcprobe` against each, and the probe requires a framed `Ping`/`Pong` answer.
That exercises `connectto`, `accept`, `read` and `write` across domains.

What this proves: the image labels itself before loading the policy, loads
`policy.33`, binds PID 1 to `init_t`, switches to enforcing, starts the
supervised set, and completes the boot without an AVC denial **for this
policy**, with 11 services observed in their own domains and working IPC on the
four confined activation sockets.

What it does not prove: full per-service confinement (13 reporting services ran
as `init_t`; several eager daemons do not write a readiness marker and are not
in the report at all), a confined *client* such as `nilshell_t` talking to these
sockets (the probe runs as `init_t`), `nilttsd`'s advertised socket (it never
serves), a device root filesystem, MCS categories, or any physical hardware. The
293 "unmatched" files received the explicit default `rootfs_t` label rather than
a per-path type.

## What remains

- A domain for each remaining supervised daemon (11 are confined and observed;
  the rest still run as `init_t`).
- Client-side peer rules: let `nilshell_t` (and later app domains) connect to
  the service sockets it is actually authorised to use, instead of only PID 1.
- `nilttsd` advertises `/run/nilos/tts.sock` but never binds or accepts; fix it
  or drop the entry, then include it in the probe.
- Per-app MCS categories and a domain for `nilpkg`/`nilupd`/media/Android.
- Offline labeling or restorecon for a persistent device root filesystem.
- An enforcing boot on a physical OnePlus 6T (no device has run this).

