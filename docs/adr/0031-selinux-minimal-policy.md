# ADR-0031: A Minimal, Compiling SELinux Policy for the Native Domains

## Status

Accepted (policy source and build wiring; deliberately not an enforcing-boot
claim)

## Context

`nilinit` refuses to boot when SELinux is enabled and
`/etc/selinux/targeted/policy/policy.33` is absent. That refusal is correct, but
it meant every image had to pass `onuron.selinux=off` on the kernel command
line. The policy under `security/selinux/policy/` was a *skeleton*: four class
declarations and a handful of `(type …)` lines with no `classorder`, no users,
roles or initial SIDs, and almost no allow rules. `secilc` rejected it, so
`security/selinux/build.sh` could only report `[SKIP]`/`[FAIL]`.

The development plan (P1-2) asks for a policy that actually boots. That is a
larger job (rootfs labeling, per-service AVC cleanup, QEMU enforcing boot).
This ADR takes the first honest step: **a minimal but real policy that compiles
and describes only what the current source does**. Enforcement is not claimed.

## Decision

### 1. Scope and non-goals

The policy is built with `secilc` into `policy.33`, the path `nilinit` loads:

```
secilc -M false -c 33 -o policy.33 -f file_contexts policy/*.cil
```

- **No enforcing boot is claimed.** The image still boots with
  `onuron.selinux=off`; `nilinit`'s refusal logic is unchanged, and no QEMU or
  hardware boot has loaded this policy or produced an AVC log.
- **No default change.** The kernel command line, `nilinit`, and the build
  image do not switch to enforcing.
- **No unconfined domain.** There is no `unconfined_t`, `unconfined_u`,
  permissive domain, or `allow * * *:* *`. Every grant is written against a
  named source, target and class.
- **No per-app MCS.** `(mls false)` is deliberate: per-app category isolation
  is not implemented in the runtime, so declaring categories would be pretend.
  `nilos_app_t` has no allow rules and no exec transition; it is a placeholder.

### 2. Class, user, role and SID model

Classes (all listed in `classorder`): `process`, `file`, `dir`, `lnk_file`,
`chr_file`, `fifo_file`, `sock_file`, `unix_stream_socket`,
`unix_dgram_socket`, `filesystem`, `capability`, `capability2`, `security`.

`capability` contains exactly the kernel's first 32 capability bits and
`capability2` the rest. The split is required: secilc rejects more than 32
permissions in one class.

- Sensitivity `s0`, level `s0`, range `s0-s0`; no categories.
- User `system_u`; roles `system_r` (domains) and `object_r` (files, sockets,
  filesystem objects). `system_u` is associated with both roles.
- Initial SIDs: `kernel`, `security`, `unlabeled`, with contexts
  `system_u:system_r:kernel_t`, `system_u:system_r:security_t` and
  `system_u:object_r:unlabeled_t`. The `unlabeled` SID is mandatory for a
  loadable policy.

### 3. Domains tied to real binaries

| Domain | Binary | Why it exists |
|---|---|---|
| `init_t` | `/init`, `/sbin/init`, `/usr/bin/nilinit` | PID 1: mounts, modules, supervision, recovery, reboot |
| `nild_t` | `/usr/bin/nild` | `HalDispatcher` loads the NilHAL light module |
| `inputd_t` | `/usr/bin/inputd` | evdev readers + IPC socket |
| `netd_t` | `/usr/bin/netd` | `/sys/class/net`, `/etc/resolv.conf` + IPC socket |
| `powerd_t` | `/usr/bin/powerd` | power-supply/backlight sysfs + IPC socket |
| `nilkeyd_t` | `/usr/bin/nilkeyd` | fscrypt key record, user-data ioctls, IPC socket |
| `nilos_app_t` | (none yet) | native app domain placeholder; no grants |

Each service binary has an `_exec_t` type and a `typetransition init_t
<exec_t> process <domain>`, plus `entrypoint` on the new domain and
`process transition` from `init_t`. The service domain attribute `domain` is
the set of the six real domains; `socket_server` excludes `nild`, which only
writes a readiness marker.

Allowed operations, all derived from the current code:

- **All domains:** `process { fork transition sigchld sigkill signal getsched
  setsched }` on self (threads, restarts, readiness/stop signals);
  `nilos_run_t` directory and file access for the
  `/run/onuron/ready/<service>` marker and fallback socket creation.
- **Socket servers plus `init_t`:** `sock_file` create/read/write/getattr/
  setattr/unlink/rename under `nilos_run_t`, and `unix_stream_socket` create/
  bind/listen/accept/read/write/getattr/setattr on self.
- **`init_t`:** `capability { sys_admin sys_module sys_boot }` (mounts,
  `finit_module`, reboot/poweroff); `filesystem { mount remount unmount
  getattr }` for `fs_t`, `rootfs_t`, `tmpfs_t`, `proc_t`, `sysfs_t`,
  `devpts_t`, `device_t`; read `/proc/cmdline` and `/proc/mounts`; read
  `/etc/nilos`; execute `/usr/bin/nilinstall` from the initramfs; create the
  `/data` skeleton and recovery boot counter; write `/dev/kmsg` and
  `/dev/console`.
- **`nild_t`:** read/search/dlopens `rootfs_t` under `/usr/lib/nilhal` and
  `/vendor/lib/nilhal`.
- **`inputd_t`:** read/search `input_dev_t` (`/dev/input`) and open/read/ioctl
  `chr_file` event nodes.
- **`netd_t`:** read/search `sysfs_t` (including symlinks) and read
  `net_conf_t` (`/etc/resolv.conf`).
- **`powerd_t`:** read/search `sysfs_t` and write the backlight `brightness`
  file when one exists.
- **`nilkeyd_t`:** read/write `nilos_data_t` (wrapped key, device secret,
  `.fscrypt` marker), read/write/ioctl `nilos_user_data_t` (fscrypt target
  directories), and a best-effort `/proc` scan when reporting a busy key.

### 4. Filesystem labeling

`05-filecon.cil` is the single source of file contexts; `secilc -f` writes
`file_contexts`, and `build.sh --emit-fc` updates the committed
`security/selinux/fc/file_contexts`. Required contexts include `/init`,
`/sbin/init`, `/usr/bin/nilinit`, the five service binaries,
`/run/nilos(/.*)?`, `/run/onuron(/.*)?`, `/data/nilos(/.*)?`, `/etc/nilos(/.*)?`
and `/dev/input(/.*)?`, plus the `/data` user-data and app directories, the
`/data` metadata directories, `/etc/resolv.conf`, `/dev/null`, `/dev/kmsg`,
`/dev/console` and `/dev/ttyS0`.

There is deliberately **no catch-all `/data(/.*)?`** rule; overlapping specs
made the generated context order ambiguous. `/data` itself and each specific
subtree are listed instead.

Filesystem defaults (`00-base.cil`): `ext4` uses xattr labeling with `fs_t`;
`tmpfs`, `devtmpfs` and `devpts` use `fsuse trans` with `tmpfs_t`, `device_t`
and `devpts_t`; `rootfs`, `proc`, `sysfs` and `selinuxfs` use `genfscon` with
`rootfs_t`, `proc_t`, `sysfs_t` and `security_t`.

### 5. Build and test wiring

`security/selinux/build.sh`:

- compiles with `secilc -M false -c 33`, writes
  `$ROOTFS/etc/selinux/targeted/policy/policy.33` and the generated
  `file_contexts`;
- **fails loudly (non-zero) on any secilc error** and removes the partial
  output — the old non-strict path exited 0; it no longer does;
- with no `secilc` installed, keeps the honest `[SKIP]` (non-strict, exit 0) and
  `[FATAL]` (strict, exit 1) behaviour, with no success text;
- `--check` compiles into a temporary directory, prints the policy size and
  SHA-256, and fails if the generated file contexts differ from the committed
  copy;
- `--emit-fc` is the only way the committed `fc/file_contexts` is produced;
- `SELINUX_POLICY_DIR` and `SELINUX_POLICY_VERSION` are test hooks, not
  production configuration.

`build/test_selinux_policy.py` proves: compilation and non-zero size/hash;
determinism across two `--check` runs with fixed `SOURCE_DATE_EPOCH`; a
deliberately broken module fails and leaves no `policy.*`; no blanket allow or
`unconfined`; every declared class is in `classorder`; every domain has a
`system_r` role; every file-context type has an `object_r` role; and the
required paths are present. `build/test_selinux_audit.py` keeps the textual
neverallow audit and the “no success without a policy” guard
(`build/test_selinux_build.py`).

### 6. Verification performed

On this host (secilc 3.8.1-1, Debian 13):

```
$ security/selinux/build.sh --check
policy: policy.33 6325 bytes sha256=a1719ba66fd264b4bda2f29f2cbf6d58c1a9676ecdd5a9243d01823695c84438
[OK] file_contexts matches fc/file_contexts
```

The same `--check` run with `SOURCE_DATE_EPOCH=1700000000` twice produced the
same SHA-256. The full `python3 -m unittest discover -s build -p 'test_*.py'`
suite passes. This proves the policy **compiles**; it does not prove it boots
enforcing.

## Alternatives considered

- **Start from the reference policy (`refpolicy`/Debian modules).** It is much
  larger, its build environment is not vendored here, and most of its rules
  describe interfaces this project does not implement. A minimal base is
  auditable and honest about its scope.
- **Keep the skeleton and only improve the failure message.** That preserves
  the exact gap P1-2 exists to close: a policy that cannot be compiled cannot
  ever become enforcing.
- **Enable MCS now.** There is no per-app category allocation in `nilrt`, so
  the categories would be decorative; a false isolation claim is worse than
  none.
- **Declare every supervised daemon.** `audiod`, `camerad`, `vpnd`, `nilsr`,
  `nilandroidd`, `nilshell`, `nilpkg`, `nilbus` and SoftBus have no audited
  device/IPC contract yet; guessed grants would recreate the skeleton with
  more lines. They are listed as deliberate absences below.

## What is still missing for an enforcing boot

1. **Labeling at image build.** `fc/file_contexts` is generated, but no
   `setfiles`/`restorecon` step runs over the rootfs, so a built image's files
   still carry filesystem-default labels (`rootfs_t`, `device_t`, …). Without
   labels the `typetransition` rules cannot fire.
2. **A QEMU enforcing boot with zero service AVCs.** None has run. The grants
   here are source-derived, not AVC-derived.
3. **Kernel policy-version and initial-SID compatibility** with the pinned
   Alpine `vmlinuz-virt`. The pinned kernel has SELinux but no policy was ever
   loaded.
4. **`security_load_policy`/enforcing details.** `nilinit` loads the policy and
   reads back `enforce=1`; that path has not been exercised against this
   policy. The `security` class grants are intent markers, not proof.
5. **Capability and filesystem-class targets.** The exact target SID for
   `filesystem mount` checks and whether writing `/dev/kmsg` needs
   `CAP_SYSLOG`/`capability2 syslog` were not verified on a live kernel.
   `syslog` is therefore **not** granted; expect a denial until it is measured.
6. **Socket peer labels and IPC policy.** `nilsd::auth` authorizes by peer
   credentials, not SELinux labels; no `unix_stream_socket` `connect`/`accept`
   peer rules exist for `nilshell` and other clients because those domains are
   not defined yet.
7. **Domains not yet written:** `audiod`, `camerad`, `telephonyd`, `btd`,
   `nilupd`, `thermald`, `nilwdt`, `notifyd`, `nilimed`, `nilttsd`,
   `nilandroidd`, `nilshell`, `nilpkg`, `nilbus`, SoftBus, `authd`, `alarmd`,
   `clipd`, `crashd`, `logd`, `userd`, `vpnd`, `ntpd`, `nilperf`, `backupd`,
   `dnsd`, `mediad`, `nilsr`, `nilstore`, `niltrace`.
8. **No device coverage:** no real input, power-supply, backlight, network,
   audio, camera, modem or DRM node has been tested under these types.
9. **No `security.selinux` xattr support in `nilupd`** (ADR-0025), so an update
   cannot carry labels yet.
10. **Recovery and installer paths** run inside `init_t`; their broader file
    access (factory reset, disk repair, live installer) has not been audited
    beyond the `/data`/proc/config rules above.

## Consequences

- The policy is no longer a skeleton: `secilc` accepts it, the build fails
  loudly when it does not, and the domain/file-context model is reviewable.
- The project can start labeling an image and booting it permissively to
  collect the real AVC list without changing `nilinit` or the boot default.
- The `onuron.selinux=off` fallback stays necessary until items 1–3 above are
  done. Do not describe the image as SELinux-enforcing before then.

## Revisit triggers

- The first enforcing QEMU boot (update the allowed list from AVCs, not from
  guesses).
- A per-app identity/category model in `nilrt` (then enable MCS and write the
  app rules).
- A real Android container on a binderfs kernel (add `nilandroidd_t` with its
  measured contract).
- `nilupd` learning to preserve `security.selinux` (then label updates).
