# ADR-0041: SELinux Enforcing Boot — Kernel Contract, Labeling Order, PID 1

## Status

Accepted. The **kernel contract is proven** (`build/selinux-probe.py`:
`selinuxfs` mounts, `policy.33` loads, `enforce=1`, `security.selinux` xattrs on
rootfs and tmpfs), and the **product QEMU initramfs boots enforcing with zero
AVC denials** (`build/qemu-selinux-test.py --require-zero-avc --require-domains
--require-ipc --require-app`: `enforce=1`, 0 denials, **all 33 supervised
services reporting their own domain**, 9 activation sockets answering a framed
Ping with a Pong, the shell's four client paths succeeding, and a signed
`.nilax` installing and running as `nilos_app_t` with an isolated uid). Every
supervised daemon runs confined; none inherits `init_t`. No physical device has
booted it.

## Context

Before this ADR, "SELinux" meant a policy that compiles:

- `security/selinux/build.sh` produced `policy.33`, and tests checked its
  structure and neverallow rules;
- the pinned QEMU kernel (Alpine `vmlinuz-virt`) has **no SELinux**
  (`selinuxfs_mount=FAIL errno=19`) and the probe now says so out loud;
- the image booted with `onuron.selinux=off`, and no file in an initramfs
  carried a `security.selinux` xattr (cpio has no xattr support);
- the daemons therefore always ran in whatever domain PID 1 had, and the exec
  transitions in the policy could never fire.

Three facts were discovered by building the kernel and running the probe, not by
reading the policy:

1. **The kernel requires `process dyntransition`.** A policy that omits it is
   rejected at load with `SELinux: process dyntransition permission is required,
   not defined in policy` (`EINVAL`). `setcurrent` is needed for the next step.
2. **Policy load leaves PID 1 as `kernel_t`.** The kernel assigns the kernel SID
   to every process that already existed when the policy was loaded. Without an
   explicit bind, PID 1 is `kernel_t`, which has no service-exec rules, and the
   boot cannot proceed.
3. **A non-MLS policy's canonical context has no level.**
   `system_u:system_r:init_t`, not `...:s0`. Writing the four-part form to
   `/proc/self/attr/current` returns `EINVAL`.
4. **An inherited descriptor keeps the SID it had at open time.** The console
   fd is opened by the kernel before the policy exists, so its file SID stays
   `rootfs_t` even after the inode is relabeled. PID 1's log path needs that
   specific rule, and labeling alone cannot fix it.

## Decision

### 1. Two gates, not one

- **Kernel contract** (`build/selinux-probe.py`): a minimal static PID 1 mounts
  `selinuxfs`, writes the compiled policy to `/selinux/load`, binds to `init_t`,
  sets `enforce=1`, reads it back, and proves a `security.selinux` xattr can be
  written on **rootfs and tmpfs**. A kernel without SELinux is `SKIP` with the
  config symbols named; `--require-ready` makes it a failure.
- **Enforcing boot** (`build/qemu-selinux-test.py`): boots the real initramfs on
  the SELinux kernel and requires labels applied, policy loaded, `enforce=1`,
  userspace reached, and (under `--require-zero-avc`) zero AVC denials.

A green kernel probe is not a green product boot, and the documents say so.

### 2. The kernel is built, not borrowed

`build/selinux/build-selinux-kernel.sh` builds Linux `6.6.110` from the same
pinned kernel.org tarball as the Android binderfs kernel
(`1bf20daf…f219fb1d`), with `SECURITY_SELINUX`, `SECURITY_SELINUX_BOOTPARAM`,
`SECURITYFS`, `AUDIT`, `TMPFS_XATTR`, built-in `EXT4_FS`/`VIRTIO_BLK`, and
`BLK_DEV_INITRD`. It **fails the build** if any required symbol is absent.
The resulting `bzImage` hash is local evidence, not a pinned artifact: the
kernel binary depends on the compiler, and pinning it would pretend otherwise.

### 3. Boot order: label, load, bind, enforce

`nilinit` now does exactly this, and refuses the boot at each failed step:

1. if `selinuxfs` is absent, log and continue (a kernel without SELinux is a
   build/harness problem, not something to fake);
2. if a policy is shipped, run `nilselinux label --root / --contexts …`
   **before any policy exists** — at that point `setxattr(security.selinux)` is
   a kernel capability, not a policy decision;
3. load `policy.33`;
4. write `system_u:system_r:init_t` to `/proc/self/attr/current` and read it
   back;
5. set `enforce=1` and read it back.

A missing labeler, a failed label, a failed load, a failed bind or a failed
enforce stops the boot. There is no "continue permissive" path.

### 4. The labeler is a tool, not a build-time promise

`tools/nilselinux` walks a mounted rootfs and applies the generated
`file_contexts` before the policy is active. It supports exactly the spec forms
this policy emits (`/exact/path` and `/tree(/.*)?`), picks the most specific
match, is idempotent (it reads the existing xattr first), and **reports and
skips** any other regex instead of guessing. `/proc`, `/sys` and `/selinux` are
skipped; `/dev`, `/run` and `/data` are labeled from the same file.

This is an initramfs bring-up answer. A device with a persistent root filesystem
still needs offline labeling (`setfiles`) or a `restorecon`-equivalent pass; the
labeler is cheap enough for an ephemeral rootfs and would be the wrong tool to
run over a multi-gigabyte `/data` on every boot.

### 5. Policy changes this forced

All are source-derived from the kernel's own refusals and AVC output:

- `process` gains `dyntransition` and `setcurrent` (kernel requirement);
- `kernel_t` gets a `system_r` role and the `security` SID is `object_r`
  (`invalid security context` otherwise);
- a `fd` class with `use`, and a rule for the inherited console descriptor;
- `kernel_t` → `init_t` `setcurrent`/`dyntransition`;
- selinuxfs (`security_t`) search/write for `kernel_t`/`init_t`, and the
  `/proc/self` entries PID 1 reads back.

### 6. A domain is observed, not assumed

A file context plus a `typetransition` is not proof that a service changed
domain. Two ways to check it from PID 1 were rejected:

- reading `/proc/<pid>/attr/current` needs `ptrace` permission over the target
  domain, which would undo the confinement being proven;
- inferring from "the binary is labeled and the boot has no AVC" is wrong:
  executing an unlabeled binary from `init_t` is allowed and produces no denial,
  so a silently missing context would look exactly like a working transition.

Instead each service writes the context it is **actually running in** into its
own readiness marker (`nilsd::notify_ready` gains a `selinux=` line, read from
`/proc/self/attr/current`), and `onuron.selinux_report=1` makes nilinit read the
markers back and log `SELinux service domain: <name>=<context>`. The harness
then compares those lines with the expected domains (`--require-domains`).

Two test-only boot hooks exist for this, exactly as with `onuron.soak_secs`:
`onuron.selinux_report=1` (read the markers) and `onuron.activate=<names>`
(connect to the activation sockets). A lazy service never runs during a boot, so
without the second hook its domain would be a claim rather than an observation.
Product boots stay lazy.

### 7. Socket activation is part of the interface

The listener PID 1 binds is created **with the service's socket type**, not PID
1's. `nilinit` writes `/proc/self/attr/sockcreate` (`process { setsockcreate }`)
before `bind` and clears it afterwards; `etc/nilos/services.toml` carries the
type as `socket_label`. Without this the socket is `init_t`, and the daemon's
`accept()` is a cross-domain operation:

```
avc: denied { read write } for comm="camerad" path="socket:[403]"
      scontext=camerad_t tcontext=init_t tclass=unix_stream_socket
```

The policy then states the peer relationship explicitly: PID 1 may
create/bind/connect each confined listener, the owning domain may accept and do
I/O on it, and nothing else may.

The gate does not stop at "the service started": `tools/nilipcprobe` connects,
sends a framed `Ping` and requires a `Pong` (`--require-ipc`). That exercises
`connectto` (client → listener SID), `accept` and `read`/`write` (daemon → its
own socket type) instead of assuming them. Five activation sockets answer
correctly with zero denials, including `nilttsd`.

### 8. A confined client needs its own rule

The shell is the first confined client. `nilshell_t` may `connectto` exactly
the sockets it uses from source -- `powerd_t`, `netd_t`, `nilbus_t` (each daemon
binds its own socket, so the listener carries that domain) and the separately
labelled `notifyd_sock_t` (notifyd still runs as `init_t`, and granting
`connectto init_t` would cover every PID 1 socket). A path existing is not
permission to use it, and the shell's own infallible accessors would hide a
denial behind a simulated payload, so `onuron.shell_ipc_probe=1` makes the shell
call the real clients with the strict accessors (`try_battery_info`,
`try_state`, `get_nearby_peers`) and print `SHELL IPC: power|net|bus=ok`. The
gate requires `ok` for all three.

`nilttsd` used to advertise `/run/nilos/tts.sock` without ever binding it: a
client that connected triggered activation, was handed the descriptor, and hung
forever. It now serves the socket it advertises -- `Ping`/`Pong`, a status
request, and a `Custom(0x0F01) Speak` that returns phonemes, sample count and a
cached WAV path -- with the standard IPC authorization. Its greeting synthesis
runs *after* the bind, because the client had been timing out on a service that
was already running.

### 9. What the next real runs found

- **A socket-activated listener is non-blocking.** The supervisor polls its copy
  with a zero timeout, so the descriptor is `O_NONBLOCK`; a daemon that took it
  and called `incoming()` got `WouldBlock` forever -- a busy spin, and for
  `telephonyd` a printed "Error accepting connection" that looked like a client
  failure. `nilsd::first_listener_or_bind()` now sets it blocking again: the
  daemon owns the accept loop, the supervisor only polls.
- **`nilttsd`'s work can outlast a client's patience.** Binding after the
  greeting synthesis meant the first request timed out (3 s) on a running
  service. Bind and report ready first, synthesize afterwards.
- **A client can start before its server's socket exists.** The shell and
  `powerd`/`netd` start in parallel; a single probe attempt reported "not
  reachable" for a daemon that was about to bind. The probe waits (bounded) and
  reports the last error instead of guessing.

### 10. The set is complete: one domain per supervised service

All 33 services in `etc/nilos/services.toml` now have a domain, an exec type, a
`typetransition` and a `file_context`. `15-service-domains.cil` holds the
second wave and `45-service-access.cil` their source-derived grants; a policy
test fails if a service entry has any of the four missing, so a new daemon
cannot quietly inherit `init_t`.

Two service entries were wrong and are fixed:

- `nilupd` was supervised as `/usr/bin/nilupd` with no argument, so it printed
  help and exited (restart loop), and the entry named
  `/run/nilos/update.sock` while `run_daemon` binds
  `/run/onuron/update.sock`. It now runs as `nilupd daemon` on the socket the
  code uses.
- `notifyd` answered only the legacy `app|title|body` line, so a canonical
  framed client (the probe) failed to read a reply. It now answers
  `Ping`/status frames and keeps the legacy line for the notification client.

All 33 write a readiness marker, so the gate's `--require-domains` covers every
service instead of only the core.

### 12. A native app runs in its own domain

An installed `.nilax` payload runs as `nilos_app_t`, not as the service it talks
to and not as `init_t`:

```
[app] APP: ctx=system_u:system_r:nilos_app_t
[app] APP: uid=18441 gid=18441
[app] APP: payload=/data/app/org.onuron.appcheck/bin/org.onuron.appcheck
[OK] a .nilax app installed and ran in nilos_app_t with an isolated uid
```

`tools/nilapp-probe` (a boot hook) does the whole chain in the guest: generate a
development key under `/run`, pack `appcheck` into a signed `.nilax`, install it
with `nilpkg`, then launch the installed copy through `nilrt` with
`LaunchSpec::selinux_context`. `nilrt` writes `/proc/self/attr/exec` after the
privilege drop, so the transition happens on `execve`; a strict launch refuses
to continue if the context cannot be set.

Four facts this forced:

- **`no_new_privs` changes the transition rule.** The sandbox always sets
  `PR_SET_NO_NEW_PRIVS`, and an exec that changes SID under NNP (or on a nosuid
  mount) requires the `nnp_nosuid_transition` policy capability plus
  `process2 { nnp_transition nosuid_transition }`. Without it the kernel returns
  **EPERM with no AVC at all** — the failure looks like a broken launcher.
- **An app must not inherit the console.** `/dev/console` and `/dev/null` are
  `device_t` (devtmpfs inodes created before the policy loaded keep the
  filesystem SID; `genfscon` does not relabel existing inodes), and the policy
  neverallows an app opening a device. `nilrt` now gives the app pipes and
  relays them with an `[app]` prefix; reading the pipes after the wait avoids a
  reader thread.
- **Install-time DAC matters as much as labels.** PID 1 runs with `umask 077`,
  so the directories `nilpkg` created were `0700 root` and the app could not
  read its own payload. `nilpkg` now sets `0755` on the app root and stage tree.
- **The app's files need the app's label on any filesystem.** Installing with
  `fscreate` set to `nilos_app_data_t` gives the payload the same type on the
  diskless QEMU tmpfs as on an xattr `/data`; the kernel then requires
  `filesystem { associate }` for that type on the filesystem.

Still not covered: an app talking to a service socket (the sandbox rootfs has no
`/run` view and the IPC policy authorises uids 0/1000, not the per-app uid —
that is a broker/permission design decision, not a label), and MCS/per-app
categories.

### 13. What the first SELinux runs found

- **A socket-activated service does not run at boot at all.** `camerad`,
  `telephonyd`, `btd`, `nilupd`, `notifyd`, `nilimed`, `nilttsd`, `nilandroidd`
  and `inputd` are started on demand. A zero-AVC boot says nothing about them,
  which is why the domain report needed an activation hook.
- **`btd` hung on startup.** Its banner printed and then it stopped forever:
  three `manager.lock()` calls inside one `println!` deadlock because the
  temporary guard of the first call lives until the end of the statement. It had
  never been started, so nothing had ever seen it. Fixed by holding one guard.
- **`fs::write` on a procfs attribute is not a plain write.** Opening
  `/proc/self/attr/sockcreate` with `O_CREAT|O_TRUNC` makes the kernel take the
  `CAP_DAC_OVERRIDE` path and log a `capability { dac_override }` denial for PID
  1. libselinux opens it write-only; `nilinit` does the same.

## Alternatives considered

- **Use the Alpine kernel and skip the probe.** Rejected: it has no SELinux; a
  claim without a boot is the exact failure mode this project is removing.
- **Make the `kernel` SID's context `init_t`.** It avoids `setcon`, but gives
  every kernel thread `init_t`, which is worse than one explicit transition.
- **Keep PID 1 as `kernel_t` and grant it everything.** Rejected: that erases
  the boundary the policy exists for.
- **Rely on `setfiles` from policycoreutils in the image.** It is absent from
  musl/initramfs and the image ships no such tool; the labeler covers the
  subset this policy emits.

## Consequences

- "SELinux is enforcing" now has both a probe log and a boot log. A compiling
  policy, a shipped binary or a green unit test is still not enough.
- The green boot is an initramfs boot with **every** supervised service in its
  own domain (33 of 33 report their context), nine activation sockets answering
  a framed Ping/Pong, and four shell client calls succeeding. "Zero AVC" now
  covers the whole supervised set, not a subset.
- What is still not covered: a confined *app* talking to a service socket (the
  sandbox has no `/run` view and the IPC policy authorises uids 0/1000, not the
  per-app uid), MCS/per-app categories, a device root filesystem, and any
  physical hardware. The app domain itself is proven: a signed `.nilax` installs
  and runs in `nilos_app_t` with its own uid. Data directories are per-owner
  types for the daemons that own one (`nilupd_data_t`, `backup_data_t`,
  `nilstore_data_t`, `perf_data_t`, `android_data_t`, `tts_cache_t`), but
  `authd`/`crashd`/`logd`/`ntpd` share `nilos_data_t` for `/data/system` and
  `/data/logs`.
- `rootfstype=tmpfs` is required for the QEMU initramfs: the default `rootfs`
  (ramfs) does not support `security.selinux` xattrs, so labeling cannot work
  there. A device root filesystem (ext4) uses `fs_use_xattr` and needs an
  offline labeling or restorecon pass instead.
- The kernel build is a separate, slow prerequisite. CI must build or cache it;
  the harness skips with instructions when it is absent, and the SELinux
  workflow uses `--require-ready`/`--require-zero-avc` where the kernel exists.
- Remaining, explicitly not claimed: a device rootfs labeled on disk, per-app
  MCS categories, a confined app payload talking to the service sockets, and any
  hardware validation.
