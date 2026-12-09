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
  labels      labeled=336 unchanged=0 unmatched=271 failed=0
  policy      loaded
  enforce     1
  userspace   reached
  AVC denials 0
  ipc         9 probe(s)
    PONG  android.sock · bt.sock · camera.sock · ime.sock · input.sock
    PONG  notify.sock · telephony.sock · tts.sock · update.sock
  clients     4 shell client call(s)
    bus      ok
    net      ok
    notify   ok
    power    ok
  domains     33 service(s) self-reported
    alarmd       system_u:system_r:alarmd_t
    audiod       system_u:system_r:audiod_t
    authd        system_u:system_r:authd_t
    backupd      system_u:system_r:backupd_t
    btd          system_u:system_r:btd_t
    camerad      system_u:system_r:camerad_t
    clipd        system_u:system_r:clipd_t
    crashd       system_u:system_r:crashd_t
    dnsd         system_u:system_r:dnsd_t
    inputd       system_u:system_r:inputd_t
    logd         system_u:system_r:logd_t
    mediad       system_u:system_r:mediad_t
    netd         system_u:system_r:netd_t
    nilandroidd  system_u:system_r:nilandroidd_t
    nilbus       system_u:system_r:nilbus_t
    nild         system_u:system_r:nild_t
    nilimed      system_u:system_r:nilimed_t
    nilkeyd      system_u:system_r:nilkeyd_t
    nilperf      system_u:system_r:nilperf_t
    nilshell     system_u:system_r:nilshell_t
    nilsr        system_u:system_r:nilsr_t
    nilstore     system_u:system_r:nilstore_t
    niltrace     system_u:system_r:niltrace_t
    nilttsd      system_u:system_r:nilttsd_t
    nilupd       system_u:system_r:nilupd_t
    nilwdt       system_u:system_r:nilwdt_t
    notifyd      system_u:system_r:notifyd_t
    ntpd         system_u:system_r:ntpd_t
    powerd       system_u:system_r:powerd_t
    telephonyd   system_u:system_r:telephonyd_t
    thermald     system_u:system_r:thermald_t
    userd        system_u:system_r:userd_t
    vpnd         system_u:system_r:vpnd_t
[   OK   ] Onuron OS boot completed in 4036 ms
           (33 services active, core services verified healthy)
[OK] enforcing boot proven with zero unexpected AVC denials
[OK] every expected service reported its own SELinux domain
[OK] every confined service socket answered a Ping with a Pong
[OK] the shell reached powerd, netd, nilbus and notifyd through its own clients
```

Each service writes the context it is running in into its readiness marker
(`nilsd::notify_ready`, `selinux=`), and the harness compares the reported
domain with the expected one. PID 1 never reads `/proc/<pid>/attr/current`, so
proving the transition does not require `ptrace` over the domain being checked.
All 33 supervised services report, so a daemon that forgets its marker (or its
domain) fails the gate instead of quietly running as `init_t`.

The nine socket-activated services are reached through the real activation path:
PID 1 binds their listeners with the service's socket type (`setsockcreate`
before `bind`, `socket_label` in `services.toml`), the boot hook runs
`nilipcprobe` against each, and the probe requires a framed `Ping`/`Pong` answer.
That exercises `connectto`, `accept`, `read` and `write` across domains.

The shell is the first *confined client*: `nilshell_t` may `connectto` exactly
`powerd_t`, `netd_t`, `nilbus_t` and the labelled `notifyd_sock_t`, and
`onuron.shell_ipc_probe=1` makes it call the real client libraries with the
strict accessors and print `SHELL IPC: power|net|bus|notify=ok`. The gate
requires all four. The notification client is the interesting one: `post()`
writes the local store even when the daemon is unreachable, so the probe uses
`post_reporting()`, which says whether the socket write actually happened.

A native app runs in its own domain. `tools/nilapp-probe` builds a signed
`.nilax` from the shipped `appcheck` payload (development key generated under
`/run`, never committed), installs it with `nilpkg`, and launches the installed
copy through `nilrt` with `LaunchSpec::selinux_context`:

```
[app] APP: ctx=system_u:system_r:nilos_app_t
[app] APP: uid=18441 gid=18441
[app] APP: payload=/data/app/org.onuron.appcheck/bin/org.onuron.appcheck
[OK] a .nilax app installed and ran in nilos_app_t with an isolated uid
```

The app domain is not a member of the service `domain` attribute, so it has no
service baseline: only its payload (execute/entrypoint), its own `/proc` entries,
the stdio pipes `nilrt` hands it, and read/execute of the installed tree.

What this proves: the image labels itself before loading the policy, loads
`policy.33`, binds PID 1 to `init_t`, switches to enforcing, starts the
supervised set, and completes the boot without an AVC denial **for this
policy**, with all 33 supervised services observed in their own domains, working
IPC on all nine activation sockets, a confined client reaching four daemons, and
a signed native app running confined from its installed payload.

What it does not prove: an app talking to a service socket (the sandbox rootfs
has no `/run` view and the IPC policy authorises uids 0/1000, not the per-app
uid — a broker/permission decision, not a label), MCS/per-app categories, a
device root filesystem, or any physical hardware. The 271 "unmatched" files
received the explicit default `rootfs_t` label rather than a per-path type. Data
directories are per-owner types for six daemons, but `authd`, `crashd`, `logd`
and `ntpd` share `nilos_data_t` for `/data/system` and `/data/logs`.

## What remains

- An app→service broker: a permission the app is granted, a per-app uid the
  service accepts, and the socket visible inside the sandbox.
- Per-app MCS categories.
- Offline labeling or restorecon for a persistent device root filesystem.
- An enforcing boot on a physical OnePlus 6T (no device has run this).

