# Evidence: permission mediation in QEMU guest (incl. pivot_root rootfs)

Date: 2026-12-11. Harness: `build/permission-mediation-test.py`
(guest init: `build/mediate-init.c`). Kernel: compat 6.6.110 from
`build/android/build-binderfs-kernel.sh` (CONFIG_SECCOMP_FILTER=y,
CONFIG_USER_NS=y). The musl-static `permission_mediation` test binary
+ `nilrt-permission-probe` run as guest root — the unprivileged dev
host cannot unshare, so the test skips there by design.

## Result (reproduced)

```
── mediation case deny ──      test result: ok. 1 passed
── mediation case camera ──    test result: ok. 1 passed
── mediation case rootfs ──    test result: ok. 1 passed
test result: ok. 2 passed; 0 failed
MEDIATION_RC=0
```

All three structural cases pass in the guest: no-permission deny
suite, camera grant allow-device, and the new **pivot_root rootfs**
case (P0-2.3): probe binary inside a minimal rootfs (`/probe`),
data dir at `<rootfs>/data` addressed in-container as `/data`,
device/secret at host paths that do not exist after the pivot —
mediation still fails closed with EACCES and the data-dir write
succeeds (probe assertions are exit-status based; the driver
re-execs itself per case, so a vacuous pass is not possible).

## Bug found by the rootfs case (fixed)

First rootfs run failed the launch with EINVAL:
`[nilrt:sandbox] failed to start org.onuron.mediation.rootfs:
Invalid argument`. `setup_rootfs` did a bare `pivot_root()` into
the app rootfs; on an initramfs/ramfs-root guest the path root is
the mount-namespace root (self-parented), so pivot_root returns
EINVAL. nilandroidd already had the anchor-bind + chroot retry
for exactly this shape; nilrt did not. `setup_rootfs` now retries
via `/run/nilrt-root-anchor` on EINVAL only (same pattern, same
reasoning — on a normal /data-backed rootfs the direct pivot is
unchanged). This was a real product-path bug: any pivot_root app
launch from an initramfs-root boot would have failed.

## arm64 run (P0-2.4, same day)

`build/permission-mediation-test.py --arch aarch64` (pinned Alpine
vmlinuz-virt, sha256 verified against `targets/qemu-aarch64/target.toml`;
launcher is now the Rust bin `nilrt-mediate-init` for both arches):
all three cases pass identically (`MEDIATION_RC=0`).

Bugs found by the arm64 run, fixed in-tree:

- **Probe SIGSEGV at startup under the arm64 filter.** The arm64
  allowlist was missing syscalls musl/Rust startup needs; with the
  EPERM default the probe died before main. Bisected additions
  (each audited, read-only or same-class as existing entries):
  `ppoll` (73 — musl's `poll()` on arm64; this was the killer:
  x86_64 has `poll` in its list, arm64 only ever had epoll variants),
  `clone3`, `close_range`, `faccessat`, `faccessat2`, `getcpu`,
  `membarrier`, `capget`, `getpgid`. Unknown-arch launches still
  fail closed (`Err` in both filter builders).
- **Rootfs data-dir classification + writable bind.** In pivot mode
  the supervisor classified the *logical* path (`/data/ok.txt`)
  against the *host*-spelled data_dir and denied storage.write;
  and the writable-path bind targeted the host spelling inside
  the pivoted root (useless nested tree), leaving /data EROFS
  after the read-only remount. Fixes: supervisor maps logical →
  host spelling via the config rootfs (not /proc readlink — after
  an anchor-chroot pivot that reports the anchor path, measured);
  `apply_permission_restrictions` binds the in-rootfs data path
  onto itself (pivoted computed pre-pivot). Both arches now pass
  the rootfs case deterministically (an earlier x86_64 pass was a
  stale-artifact accident — harness artifact pick is now
  mtime-based and prefers plain bin artifacts over libtest
  harnesses, which otherwise run as /init and panic).

## What this does not prove

- arm64 mediation is proven only for the deny/camera/rootfs cases
  above on the pinned Alpine kernel in QEMU.
- The mediated *background* helper path (`launch_background` via
  `nilrt-sandbox-helper`) is covered by its own tests, not this run.
- No physical device: kernel is the compat defconfig build in QEMU.
