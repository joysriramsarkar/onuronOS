# ADR-0022: Seccomp User-Notification Path Mediation

## Status
Accepted (runtime boundary, opt-in for strict launches; revisitable)

## Context

E2 (`docs/improvement-plan.md`) enforces app permissions at the mount level:
denied device nodes are bind-masked with `/dev/null`, and the sandbox root is
remounted read-only when the app lacks `storage.write`. That mechanism has
three documented gaps:

1. **Coverage.** A device node (or any path) created *after* the mount plan is
   computed is not masked. The plan is a snapshot, not a rule.
2. **Redirection.** A symlink inside a writable directory can point at a
   denied file or device; the mount layer never sees the target.
3. **Reads.** A read-only mount does not restrict reads. An app without
   `storage.read` can still read any world-readable file, including through
   `/proc/self/root`.

The pure policy in `runtime/nilrt/src/permissions.rs` already decides these
cases, but nothing applied it to individual syscalls. Seccomp user notification
(`SECCOMP_RET_USER_NOTIF`) lets a supervisor outside the sandbox inspect each
path-relevant syscall and answer allow/deny, which closes the coverage and
redirection gaps and adds read mediation.

## Decision

**Strict launches may route a small set of path-relevant syscalls through a
seccomp user-notification supervisor. It is enabled by default for installed
apps launched through `lifecycle::launch_installed` (and `nilrt-launch`), and
is an explicit opt-in on `SandboxConfig` for tests and the attack harness.**

### Mediated syscall set

Mediated on x86-64:
`open`, `creat`, `openat`, `openat2`, `unlink`, `unlinkat`, `mkdir`,
`mkdirat`, `rmdir`, `rename`, `renameat`, `renameat2`, `truncate`.

Mediated on arm64 (no legacy aliases exist):
`openat`, `openat2`, `unlinkat`, `mkdirat`, `renameat`, `renameat2`,
`truncate`.

Rationale:

- **open + legacy aliases.** glibc/musl choose `openat` today, but a binary can
  issue `open`/`creat` directly. Mediating only the `*at` form would leave a
  trivial bypass, so both forms are listed.
- **name mutations.** `unlink*`, `mkdir*`, `rmdir`, `rename*` and `truncate`
  are the path-writing calls in the existing allowlist. Mediating them keeps a
  permission-less app from mutating a writable host path it does not own by
  mount rules alone (e.g. scratch entries shared through a bind mount).
- **not mediated.** `stat`/`statx`/`fstatat`, `access`/`faccessat`,
  `readlink*` and `getdents*` reveal metadata and directory entries but not
  file contents, cannot create/delete/redirect, and are needed by every
  dynamic loader. `execve` is allowlisted; the new process inherits the same
  filter and is still mediated. `*at2` variants are deliberately absent from
  the plain allowlist so that a filter without a listener fails closed with
  `EPERM` instead of silently allowing them.

### Install and fail-closed behaviour

- The app child installs the filter at the end of `run_in_sandbox`, after
  mounts, privilege drop and SELinux context. It uses
  `seccomp(SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_NEW_LISTENER)` and
  sends the returned listener fd to the launcher over a `CLOEXEC` Unix
  datagram socket (`SCM_RIGHTS`). The kernel creates the listener `O_CLOEXEC`,
  and the socket ends are `CLOEXEC`, so the app never inherits either.
- `EINVAL` / `ENOSYS` / `EOPNOTSUPP` from `seccomp()` are reported as
  *unsupported*. Under a strict launch that aborts the launch with a clear
  message; the code never falls back to the plain allowlist. No listener, a
  broken hand-off, or a supervisor that cannot start also aborts the launch.
- The supervisor is a thread in the launcher / dedicated
  `nilrt-sandbox-helper`, not in the app. It cannot be signalled by the app
  (different PID namespace and UID), and it is torn down with the app.
- Because the supervisor thread must exist before `unshare(CLONE_NEWPID)` (a
  process that has unshared a PID namespace cannot create threads —
  `clone(CLONE_THREAD)` returns `EINVAL`), `Supervisor::spawn_pending` creates
  it first and `arm()` hands over the listener after the app is spawned.
- The supervisor only sends `SECCOMP_USER_NOTIF_FLAG_CONTINUE` on allow. It
  cannot fabricate an fd (`val = 0` would hand the app fd 0), so continuing the
  kernel's own syscall is the only correct allow response. Deny answers with
  `error = -EACCES`.
- If the supervisor cannot resolve a path, cannot read the app's argument
  memory, hits a symlink loop, a foreign `/proc` pid, or the target task dies,
  the request is denied (or the notification is dropped because its id is no
  longer valid). There is no "unknown therefore allow" path. Closing the
  listener makes later mediated syscalls return `ENOSYS`, which is also a
  denial.

### Path resolution

- Absolute paths are resolved from the app's root (`/proc/<pid>/root`,
  captured through a host-procfs descriptor opened before the child replaces
  `/proc`). Relative paths start at the app's `cwd` or dirfd
  (`/proc/<pid>/cwd`, `/proc/<pid>/fd/<n>`);
- `..` is handled with a directory-fd stack so it can never walk above the app
  root, even for a chroot-style root where the supervisor itself is not
  chrooted;
- symlinks are followed for open-like calls and not for the final component of
  `unlink`/`mkdir`/`rename`, mirroring kernel semantics; absolute targets reset
  to the app root; loops are capped at 40;
- `/proc/self`, `/proc/thread-self` and the app's namespace pid (`1`) are
  mapped to `/proc/<host-pid>` of the app. They are *magic links that resolve
  relative to the reader*, and the reader is the supervisor, not the app. A
  numeric `/proc/<pid>` other than the app is refused rather than resolved
  against the host procfs. `/proc/self/root...`, `/proc/self/cwd...` and
  `/proc/self/fd/N...` are then followed to their real targets and judged by
  the ordinary path policy, so they cannot be used as an escape.
- The decision uses `AppPolicy::check_mediated_path`: data dir, `/tmp` and
  `/dev/shm` are app-private scratch (always writable, matching the mount
  plan); permission-bearing devices are gated by their permission before any
  storage permission; safe pseudo-devices (`/dev/null`, `/dev/zero`,
  `/dev/full`, `/dev/random`, `/dev/urandom`) are always allowed; reads of the
  loader/libraries/locale and of the app's own install image are allowed so
  every app can start; everything else needs `storage.read`/`storage.write`.

## Verification

- Unit tests (unprivileged): `permissions.rs` covers device gating ahead of
  storage, scratch/safe devices, runtime reads vs user reads, app-specific read
  paths, write denial, and prefix-accident cases; `notify.rs` covers the ioctl
  encodings, open write-intent detection, classifier coverage of the mediated
  list, symlink/`..` resolution, dangling intermediates, and the escape-through-
  symlink policy decision; `seccomp.rs` asserts mediated syscalls return
  `USER_NOTIF` before any `ALLOW` and that the list has no duplicates.
- `runtime/nilrt/tests/permission_mediation.rs` runs a real namespaced sandbox
  as root:
  - no permissions: `/dev/video-*` open is `EACCES`; a write outside the data
    dir is `EACCES`; a data-dir symlink to a readable outside file is `EACCES`;
    `/proc/self/root<outside>` is `EACCES`; a write inside the data dir
    succeeds.
  - with `camera`: the same fake device is readable.
  The parent stays in its own namespaces; each launch runs in a child process.
- `runtime/nilrt/src/bin/nilrt-sandbox-attack.rs` + `build/sandbox-attack-test.py`
  add `notify-race`: the sandboxed probe signals readiness, the host then
  creates a new `/dev/video-*` file **after** the mount plan was computed, and
  the probe must still get `EACCES` both directly and through a symlink in its
  writable data dir. The `strict` case additionally proves read denial outside
  the data dir and through a symlink. The harness still exits 77 without root,
  and every existing case is unchanged.

## Accepted risks / not proven

- **Open allow is race-free; the rest of the mediated set is not.** For
  `open`/`openat`/`creat` the supervisor opens the already-resolved path under
  `/proc/<pid>/root` with the app's fsuid/fsgid (per-thread credentials) and
  installs that fd with `SECCOMP_IOCTL_NOTIF_ADDFD`, so a symlink swapped after
  the policy check cannot redirect the syscall. The app gets the supervisor's
  opened file, not a re-lookup. Fallbacks to `CONTINUE` remain for: `openat2`
  (its `open_how` resolve/extension semantics), `O_PATH`/`O_TMPFILE`,
  `/proc` and `/sys` (reader-relative / masked mounts), the non-open operations
  (`unlink`, `rename`, `mkdir`, `truncate`), and kernels without `ADDFD`
  (detected once, logged, and never fatal). Those fallback paths are still
  re-lookup racy; denials are never racy because the kernel never performs the
  syscall.
- **`ADDFD` install semantics are easy to get wrong.** Without
  `SECCOMP_ADDFD_FLAG_SETFD`, `newfd` must be `0`; passing `-1` returns `EINVAL`.
  The supervisor's `srcfd` is opened with `O_CLOEXEC` and closed after the
  ioctl. `ADDFD` also cannot be used for `/proc/self`-style paths: opening them
  through `/proc/<pid>/root` resolves against the supervisor's view (the same
  reader-relative trap the resolver already handles).
- **Resolution is anchored to the launched app's fd table.** A forked
  descendant that uses its own different dirfd/cwd may be resolved against the
  app's table; unknown or mismatched descriptors fail closed. Descendants that
  reuse the inherited table are covered.
- **Rootfs/pivot_root launches with mediation are not exercised by a live
  test.** The integration test and the attack harness use the no-rootfs
  sandbox where the root tree is shared. Resolution starts from the app's root
  fd (`/proc/<pid>/root`), which is the same mechanism container tools use, but
  this repository has not booted a mediated pivot_root app; treat it as
  unproven.
- **No physical device has run this.** All verification is on the WSL2 kernel
  (`6.6.114.1-microsoft-standard-WSL2`) where
  `/proc/sys/kernel/seccomp/actions_avail` lists `user_notif`. A kernel without
  that feature makes a strict mediated launch fail closed with a reported
  error; it has not been tested on such a kernel.
- `/proc/<pid>/mounts` and similar namespace-wide files resolved through the
  app's host proc entry are generated for the supervisor's view; this may leak
  the launcher's mount topology to a `/proc` read. It grants no file access.
- `stat`/`access`/`readlink` are not mediated, so existence and metadata are
  still observable. File *contents* and names that can be opened/created are
  mediated.
- The unprivileged `CI=true` / `NILRT_ALLOW_INSECURE_DEV=1` dev fallback is
  unchanged and does **not** install mediation; it logs a warning. Without
  those variables an unprivileged strict launch still refuses to run, as the
  `no-fallback` attack case proves.

## Revisit triggers

- A kernel without `ADDFD` appears in the field: decide whether strict mode
  should refuse instead of falling back to `CONTINUE`.
- A strict app needs `openat2` or a non-open operation to be race-free: extend
  the injected-fd path (or deny those syscalls in strict mode).
- A real strict app needs a path syscall not in the mediated set, or a runtime
  read path not in `RUNTIME_READ_PREFIXES`: audit and add it explicitly.
- A mediated installed app with a pivot_root rootfs is brought up on QEMU or a
  device: run the integration suite against it and remove the "unproven" note
  only with evidence.
- A descendants-aware supervisor (pid-namespace translation) becomes necessary
  for apps that fork and open new dirfds.
