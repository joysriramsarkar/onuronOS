# QEMU performance budgets (P1-6.3/P1-6.4)

Budgets are **targets with measured baselines**, not aspirations:
every number below names where it was measured. CI gates that
already fail on regression are marked; tightening a gate without
re-measuring on the CI runner is not done here.

## Boot time (nilinit self-reported "boot completed in X ms")

The budget metric is nilinit's own readiness duration, printed in
the `Onuron OS boot completed in ... ms` line — **not** the kernel
monotonic timestamp prefix (which includes kernel decompression
and boot under TCG and measured 16.7–17.5 s on the loaded local
host below while the readiness duration stayed ~1.1 s).

| Target | Measured | Budget | Gate today |
|---|---|---|---|
| QEMU x86_64 (pinned kernel, 24 services active) | 1073.84 ms (2026-12-11 serial); local variance sample 2026-12-12: n=5, min 1017.49 / median 1145.46 / max 1162.04 ms (mean 1102.28 ms); harness-printed sample 2026-12-13: 1273.58 ms; earlier kernel/config: 2419.50 ms. CI surfacing landed 2026-12-13: `qemu-smoke` prints `boot_ms=` per boot (both arches), so CI-runner samples accumulate in job logs from post-merge runs; budget unchanged until n≥5 CI values exist | ≤ 5000 ms | Enforcing-boot harness readiness window 45 s (`onuron.readiness_ms=45000`) — a timeout, not the budget; tightening candidate once **CI-runner** variance is sampled (local samples do not substitute) |
| QEMU aarch64 | not recorded locally (CI `aarch64-qemu` job boots smoke/persistence/recovery) | ≤ 5000 ms (same definition) | CI job timeout only |

Local sample conditions (2026-12-12): shared WSL2 host (kernel
6.6.114.1-microsoft-standard-WSL2, ~7 GiB RAM, other tenants),
QEMU 10.0.13, `-cpu max -m 1024 -smp 2`, initramfs
sha256 `5379554c22f87eed…`, direct QEMU runs with the smoke
harness command line (`console=ttyS0 init=/init panic=-1
onuron.readiness_ms=45000`), values extracted from the
self-reported line in each serial log.

Budget rationale: ~4.3× headroom over the worst local sample
(1162 ms) — and 2× over the older 2419 ms baseline — absorbs
TCG/host variance without masking a 2× regression. The budget
stays 5000 ms until CI-runner samples exist (surfacing landed
2026-12-13; accumulation pending); tightening on local
numbers alone would be exactly the unmeasured claim this file
exists to prevent.

## Memory / endurance (nilsoak, guest-measured)

`build/qemu-soak.py` samples guest VmRSS/FDs/proc count via
nilsoak and already fails CI (45 s smoke on every push/PR) on:

- proc count growth > +2 over the run;
- FD growth > 1.5× + 64;
- RSS growth > 1.5× + 16 MiB.

Those bounds catch *unbounded* growth, not slow leaks (by design,
see AGENTS.md soak notes). Absolute RSS baseline is
run-dependent (image contents) and is recorded per-run in the
harness output rather than frozen here; the 24 h run
(`--duration 86400 --interval 60`, P1-6.1) remains the leak gate
and has not been run.

## Frame pacing (P1-6.4 client exists; budget is a target)

`runtime/nilperf-client` records launches/frames through nilperf.
No frame-time budget is enforced yet: QEMU/TCG frame pacing does
not predict panel behaviour (P1-6.5/DSP-1 owns the hardware
presenter budget). Until a panel measures it, every frame-time
number stays labelled "target, not measured" (ADR-0042 posture).
