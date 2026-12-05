# ADR-0020: Background Apps Spawn Through a Helper Process

## Status
Accepted (runtime lifecycle; revisitable)

## Context

E1 needs a supervisor to launch an app, background it, resume it, and reap it.
The sandbox's one-shot path (`spawn_sandboxed` / `lifecycle::launch`) calls
`unshare(CLONE_NEWPID|NEWNS|NEWNET|NEWIPC|NEWUTS)` in the **calling process** and
then mounts `/proc`, `/tmp`, `/sys` and `/dev/shm` in the shared mount
namespace. That is correct for `nilrt-launch`, which exists only to launch one
app, but a long-lived supervisor would lose its own `/proc`, `/tmp` and `/sys`.

A first attempt exposed `launch_background`/`SandboxedChild` directly on top of
that spawner. The C2 review rejected it: the tests only appeared to work because
the child's mounts leaked back into the caller. The code was removed before the
first commit rather than shipped.

## Decision

**A dedicated `nilrt-sandbox-helper` process performs the namespace/mount
setup; the supervisor only holds a handle.**

1. `lifecycle::launch_background` serializes the `SandboxConfig`, command and
   args to a request file and starts `nilrt-sandbox-helper`.
2. The helper reads the request, calls the in-process spawner
   (`spawn_sandboxed_and_report`), and reports the app's host pid over a
   **pipe** (fd 3, CLOEXEC) before waiting for it. A path would fail after
   `pivot_root` into an app rootfs; a descriptor survives it.
3. The supervisor keeps its original namespaces. `SandboxedChild::suspend` and
   `resume` send `SIGSTOP`/`SIGCONT` to the app's own process group;
   `kill` signals the group; `wait`/`Drop` reap the helper.
4. The helper is shipped in the image (`mkinitramfs.SERVICE_BINS`) and found at
   `/usr/bin/nilrt-sandbox-helper`, next to the caller, or via
   `NILRT_SANDBOX_HELPER` (tests use the last one).
5. The request file lives in a `0700` directory under `/var/tmp`; the helper
   reads it before unsharing. It contains no secrets (paths, ids, permissions).

## Validation

`runtime/nilrt/tests/background.rs`:

- launches the test binary through `launch_background`;
- asserts the **parent's** `/proc/self/status` is still readable (the helper did
  not mutate the caller);
- waits for a heartbeat, suspends the app, asserts the heartbeat stops, resumes
  and asserts it continues, kills the group, waits, and checks the app's data
  survived;
- passes in the real namespace sandbox (run as root) and in the documented
  `CI=true`/`NILRT_ALLOW_INSECURE_DEV=1` fallback.

## Limits

- The shell/recents UI does not call `launch_background` yet; the runtime API
  and tests are the current proof.
- One helper process per app. If the helper is killed without the app, the app's
  PID-1 namespace is orphaned until it exits; the helper is the reaper.
- If the app dies from a signal, the helper exits with code 1, not 128+signal.
  The supervisor sees a non-success status but not the exact signal.
- Background apps share the supervisor's stdin/stdout/stderr.
- The memory-pressure proof is `RLIMIT_AS`, not a cgroup OOM test.

## Revisit triggers

- A single supervisor needs many apps; replace one-helper-per-app with a
  long-lived spawner service.
- The UI needs exact signal status; pass the raw wait status over the pipe.
- A cgroup-based lifecycle replaces signals.
