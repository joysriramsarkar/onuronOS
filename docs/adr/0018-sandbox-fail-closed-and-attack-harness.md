# ADR-0018: Sandbox Fail-Closed Policy and the Adversarial Harness

## Status
Accepted (runtime boundary; revisitable — see "Revisit triggers")

## Context

`runtime/nilrt/src/sandbox.rs` already used the right primitives (`unshare`,
private mount namespace, `pivot_root`/`chroot` + `chdir("/")`, fresh `/proc`,
uid/gid drop, seccomp). The C2 review in `docs/improvement-plan.md` asked for
the sandbox to be *attacked*, not read, because several setup steps were
best-effort (`let _ =` / log-and-continue). Best-effort isolation is a fail-open
path: a mount error silently leaves the host resource visible.

The attack harness found real defects on its first live runs, before any of
them were visible by inspection:

1. **The old root was never detached.** After `pivot_root`, `umount2` was given
   the *pre-pivot* path (`<app_rootfs>/.nilrt-old-root`), which no longer names
   the mount, and the error was ignored. The host root therefore stayed
   reachable at `/.nilrt-old-root` for every rootfs launch. The harness reports
   exactly that string. The cwd was also still on the old root, which would
   have made the unmount `EBUSY` even with the right path.
2. **`/dev/shm` was the host's.** A no-rootfs sandbox received the host `/dev`,
   so POSIX shared memory was a cross-app covert channel and wrote residue on
   the host. The harness detected the residue in `/dev/shm`.
3. **The x86_64 seccomp allowlist killed every strict app at startup.** glibc's
   loader uses `arch_prctl(ARCH_SET_FS)` to set up thread-local storage; the
   filter returned `EPERM`, and the process died with
   `Fatal glibc error: Cannot allocate TLS block` before reaching `main`.
   `sigaltstack` (Rust's stack-overflow guard) was also missing.
4. **Security-critical setup failures were not fatal.** A failed `/sys` mask
   left host hardware topology readable, a failed device mask left a denied
   device open, and a failed `PR_SET_NO_NEW_PRIVS` still launched.

## Decision

**A strict launch fails closed; a dev launch keeps its documented escape
hatch.**

1. Setup steps that can expose a host resource while an app is already inside
   the sandbox are fatal:
   - unmounting the old root at `/.nilrt-old-root` after `chdir("/")`; refusing
     to exec if it cannot be detached;
   - the `/sys` mount (hidden tmpfs or read-only sysfs);
   - each denied-device mask;
   - `PR_SET_NO_NEW_PRIVS` when `strict_permissions` is set.
2. `/dev/shm` is always a private, writable, non-executable tmpfs, so no-rootfs
   launches do not share host POSIX shm.
3. The audited seccomp additions are `arch_prctl` (TLS) and `sigaltstack`
   (stack-overflow guard). The allowlist stays an allowlist; additions are
   audited one by one.
4. The existing development fallback (direct launch on `unshare` `EPERM` when
   `CI=true` or `NILRT_ALLOW_INSECURE_DEV=1`) is unchanged. It is a test-host
   affordance, is loudly logged, and remains a documented gap for production
   hosts that set those variables. The harness proves that **without** those
   variables an unprivileged strict launch refuses to run.

## Verification

- `runtime/nilrt/src/bin/nilrt-sandbox-attack.rs` runs each case in its own
  process (because `spawn_sandboxed` unshares the caller's namespaces) and
  probes from inside the sandbox:
  - host PID namespace hidden (`getpid() == 1`, host marker not in `/proc`);
  - `/sys` empty; `/tmp` and `/dev/shm` private tmpfs;
  - host root unreachable at `/.nilrt-old-root` (rootfs case), `/proc/1/root`
    is `/`;
  - uid/gid drop, `NoNewPrivs`, seccomp filter mode;
  - read-only root, denied device reads as `/dev/null`, data dir and `/tmp`
    writable;
  - no-network app cannot reach a host listener, while a granted-network app
    can (positive control).
- `build/sandbox-attack-test.py` runs it as root, checks host-side residue
  (`/tmp`, `/dev/shm`) from *outside* the sandbox's mount namespace, and exits
  77 with a loud SKIP when not root. CI runs it under `sudo`; a SKIP is not a
  pass.
- Fail-before/pass-after was checked by temporarily restoring each defect:
  removing the `/dev/shm` mount produced `HOST RESIDUE: ...`, the stale
  old-root path produced `ESCAPED: the old root is still reachable`, and
  removing `arch_prctl` reproduced the glibc TLS death.

## Accepted risks (unchanged by this ADR)

- Same-UID `ptrace` without a user namespace or an enforcing LSM; mitigated by
  per-app UIDs and SELinux, not eliminated.
- No devices cgroup yet; masking is the mechanism.
- Kernel namespace/mount bugs remain exploitable.
- No physical device has exercised this path; the harness runs on a Linux host
  with root namespaces (and skips elsewhere).
- `spawn_sandboxed` unshares the *calling* process before `fork`, because
  `CLONE_NEWPID` applies to children. A call therefore changes the caller's
  mount/network/IPC/UTS namespaces. `nilrt-launch` is one process per app, so
  this is correct there; a long-lived supervisor must not reuse the caller.
  Moving to a `clone(CLONE_NEW*)`-based spawn is future work.

## Expansion (2026-12-13): userns + netbypass cases

Two cases added to the harness: `userns` (a userns-mapped fake root
must not write host-owned paths or own the UTS namespace; creation
denied outright is also a pass) and `netbypass` (UDP, raw-socket and
fresh-netns paths must deliver nothing to a host listener when the
network permission is absent — the host asserts zero delivery,
mechanism-independent). `basics` gained mknod and `/proc/sys` write
denials. Devices-cgroup enforcement still does not exist in nilrt
(no eBPF attach), so no case proves it yet — see Revisit triggers.

## Revisit triggers

- A per-app user namespace or SELinux `onuron_app` domain becomes the primary
  boundary (re-evaluate the fail-closed list).
- A devices cgroup / LSM path replaces bind-mask device denial.
- A real app needs a syscall the allowlist lacks: audit and add it, never
  switch the filter to permissive.
