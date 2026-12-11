# QEMU performance budgets (P1-6.3/P1-6.4)

Budgets are **targets with measured baselines**, not aspirations:
every number below names where it was measured. CI gates that
already fail on regression are marked; tightening a gate without
re-measuring on the CI runner is not done here.

## Boot time (nilinit "boot completed", guest monotonic clock)

| Target | Measured | Budget | Gate today |
|---|---|---|---|
| QEMU x86_64 (compat kernel, 25 services) | 1073.84 ms (2026-12-11 serial; earlier kernel/config: 2419.50 ms) | ≤ 5000 ms | Enforcing-boot harness readiness window 45 s (`onuron.readiness_ms=45000`) — a timeout, not the budget; tightening candidate once runner variance is sampled |
| QEMU aarch64 | not recorded locally (CI `aarch64-qemu` job boots smoke/persistence/recovery) | ≤ 5000 ms (same guest-clock definition) | CI job timeout only |

Budget rationale: 2–4× headroom over the worst measured baseline
(2419 ms on the older kernel build) absorbs TCG/host variance
without masking a 2× regression.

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
