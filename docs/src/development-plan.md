# Onuron OS — Development Plan

Status: living plan. Owner: maintainer. Last structural revision: 2026-12-08.

This plan turns the remaining gaps into ordered, verifiable work. It follows the
rules in `AGENTS.md`: nothing is "done" without a test, harness or reproducible
procedure, and every maturity claim comes from `docs/maturity.toml`.

Related documents:

- `AGENTS.md` — non-negotiable architecture and honesty rules.
- `docs/improvement-plan.md` — the original A–F gap analysis (still the detailed
  per-item status record).
- `docs/packaging.md` — what ships, what is supervised, what is a prototype.
- `docs/maturity.toml` / `README.md` — the user-facing maturity ledger.
- `docs/adr/` — decisions; a new architectural choice needs a new ADR.

## 1. How to use this plan

- Work top-down: P0 before P1 before P2, unless a dependency says otherwise.
- One PR per numbered task group. Every PR states which task IDs it closes and
  which acceptance command it ran.
- A task is closed only when its **acceptance** is green **and** its status text
  is updated in `docs/improvement-plan.md` and `docs/maturity.toml` (then
  `python3 build/gen-maturity.py`).
- If a task cannot be verified in this environment (hardware, TPM, 24 h run),
  it stays `PLANNED`/`NOT RUN` with the reason written down. Never mark it done.
- Effort sizes are relative to one maintainer: **S** ≤ 1 day, **M** 2–5 days,
  **L** 1–2 weeks, **XL** > 2 weeks. They are estimates, not commitments.

## 2. Baseline — what is actually proven today

Verified in this workspace / CI on 2026-12-08:

| Area | Evidence |
|---|---|
| Workspace builds and tests | `cargo test --workspace --all-targets` green; 167 build/harness tests |
| QEMU x86_64 boot | `build/qemu-smoke.py` PASS, 24 services active, 7/7 core sockets |
| QEMU aarch64 boot | `aarch64-qemu` CI job |
| Persistent data across reboot | `build/qemu-persistence-test.py` |
| Recovery | `build/qemu-recovery-test.py` (flag, counter, in-place reset, corrupt disk) |
| fscrypt v2 | `build/fscrypt-probe.py` (unlock, lock eviction, reboot) |
| Sandbox attack resistance | `build/sandbox-attack-test.py`, 6/6 as root |
| Permission mediation | `runtime/nilrt/tests/permission_mediation.rs` (root namespaces) |
| Signed updates | `services/nilupd` tests: image + multi-file payload + 10-point crash matrix |
| Reproducible artifacts | `build/check-reproducible.py --real-disk` (initramfs, synthetic and real ext4) |
| Packaging consistency | `build/test_mkinitramfs.py` (supervised ⊆ shipped, clean rootfs) |
| Supply chain | `cargo audit` clean; `cargo-deny` advisories gate; GitGuardian |
| IPC for six new daemons | `handle_frame` tests; boot shows all six sockets active |

Not proven anywhere yet: physical hardware, measured boot/TPM, SELinux policy,
24 h soak, remote multi-file updates, full Android container userspace,
Wayland xdg-shell/dmabuf, GPU backend, TEE-backed keys.

## 3. Priority order

Mirrors `AGENTS.md` §11:

1. Canonical architecture + status ledger
2. Reproducible QEMU path
3. `nilinit` hardening
4. Stable NilHAL boundary
5. Versioned IPC/contracts
6. Fake HAL / integration testing
7. Native `.nilax` signing and package flow
8. Per-app identity and sandboxing
9. One native app end-to-end
10. NilUI input/scene/render boundaries
11. Reference-hardware bring-up
12. DRM/KMS, touch, storage, power, networking
13. Android compatibility

The workstreams below are ordered by that list, with the dependencies made
explicit.

---

## 4. P0 — finish the security and packaging spine (next 2–3 weeks)

### P0-1. Complete IPC authorization and client coverage

**Why:** only five sockets called `authorize_stream` before this cycle; the six
new daemons now do, but `audiod`, `btd`, `camerad`, `inputd`, `netd`, `nilperf`,
`nilupd`, `powerd` and `telephonyd` still bind without a peer check. A local
process can talk to them.

Tasks:

- [x] P0-1.1 Convert the remaining nine daemons to `nilsd::ipc::serve` (or add
      `authorize_stream` to their custom loops). Keep socket activation working
      (`first_listener_or_bind`).
- [x] P0-1.2 Add their names to `etc/nilos/ipc-policy.toml` with the narrowest
      UID set that works (`nilupd` root-only; UI-facing daemons 0+1000).
- [x] P0-1.3 Add a root-only denial test per daemon: connect as an unlisted UID
      and assert the connection is dropped before a frame is served.
- [x] P0-1.4a A shared end-to-end test: `runtime/nilsd/tests/ipc_roundtrip.rs`
      runs the real `serve_with_policy` loop and exchanges a framed Ping/Pong.
- [ ] P0-1.4b Typed client crates per daemon (or one generated client) so the
      shell/apps can call them without hand-rolling frames.
- [ ] P0-1.5 Decide socket activation for the new daemons (`clipd`, `authd`,
      `nilsr`, `nilstore`, `nildns`, `niltrace`, `backupd`, `mediad`): add
      `socket_activation` where the daemon respects `LISTEN_FDS`, otherwise
      document why it binds itself.

Acceptance: `cargo test -p nilsd -p <each daemon>` plus a root harness that
proves denial; boot log shows every socket with an authorization check; no
`not available` lines.

Risks: over-blocking breaks the shell; test with the real client UID 1000.
Effort: M. ADR: none (completes C1); update its status.

### P0-2. Sandbox mediation: close the allow-side race and cover rootfs/arm64

**Why:** E2 used `SECCOMP_USER_NOTIF_FLAG_CONTINUE`, which lets the kernel redo
the lookup, so an app thread could swap a symlink in the window. (Open allow is
now ADDFD; see the tasks below.) Rootfs
(`pivot_root`) apps and arm64 are untested.

Tasks:

- [x] P0-2.1 Implement the allow path with `SECCOMP_IOCTL_NOTIF_ADDFD` so an
      allowed open is performed by the supervisor and the resulting fd is
      injected; `CONTINUE` remains only for `openat2`, `O_PATH`/`O_TMPFILE`,
      `/proc`/`/sys`, non-open ops and kernels without `ADDFD` (logged once).
- [x] P0-2.2 Adversarial test: `resolved_path_is_opened_once_after_a_symlink_swap`
      proves the supervisor opens the path resolved before the swap; the root
      attack harness and `permission_mediation` still pass with ADDFD active.
- [ ] P0-2.3 Run the permission-mediation test against a real `pivot_root`
      rootfs app (not only the no-rootfs sandbox).
- [ ] P0-2.4 Build and run the mediation test on aarch64 (QEMU), including the
      arm64 syscall table; fail closed on an unknown arch.
- [x] P0-2.5 Add a devices-cgroup plan (or document the accepted risk) for
      device-node access, per the C2 review. Documented in ADR-0018: masking is
      the mechanism today; a devices cgroup/LSM path is the revisit trigger.

Acceptance: new race test fails before the fix and passes after; rootfs and
arm64 jobs green; ADR-0022 updated with the new allow semantics.

Risks: `ADDFD` needs kernel ≥ 5.0 and careful fd lifetime handling; keep the
mount plan as defence in depth. Effort: L.

### P0-3. Update system: remote multi-file payloads, packaging CLI, metadata

**Why:** `nilupd` applies a local multi-file payload and survives ten simulated
crash boundaries, but it cannot fetch one remotely, there is no publisher CLI,
and ownership/xattrs/capabilities/SELinux labels/modes are not preserved.

Tasks:

- [x] P0-3.1 `nilupd fetch` for payloads: HTTPS manifest + file list, bounded
      download, per-file digest, resume or clean restart, staging residue
      cleanup. Reuse `fetch.rs` TLS/trust code. (`fetch_payload` +
      `nilupd fetch-payload`; tests cover a good fetch, a same-length tampered
      file rejected with staging cleaned.)
- [x] P0-3.2 Publisher CLI (`nilup payload-pack`): build `payload.json`
      from a directory, sign with the existing trust scheme, verify before
      publishing. (Remote fetch and metadata preservation remain below.)
- [x] P0-3.3a Payload format v2 (ADR-0024): `mode`/`uid`/`gid` are in the tree
      digest, apply sets ownership (root), slot metadata records the format
      version, and v1 payloads still verify.
- [x] P0-3.3b Payload format v3 (ADR-0025): declared directory entries with
      mode/owner/xattrs, file xattrs (`user.*`, `security.capability`,
      `system.posix_acl_*`), xattrs in the digest, child-before-parent directory
      application, and honest failure when an xattr is refused. SELinux labels
      (`security.selinux`) remain out of scope until a policy exists.
- [x] P0-3.4 A real power-cut matrix on QEMU: `build/qemu-powercut-test.py`
      builds a throwaway guest with the `powercut` feature, halts at each of the
      ten boundaries, SIGKILLs QEMU with `cache=none` (actual cache loss), and
      asserts the next boot has a complete active slot. All ten pass.
- [ ] P0-3.5 A release-key end-to-end test: build, sign, fetch, verify, apply,
      reboot into the new slot, roll back.

Acceptance: tests for fetch rejection (plain HTTP, tamper, truncation,
untrusted publisher, replay), metadata round-trip, and the QEMU power-cut
matrix. ADR-0021 updated.

Risks: metadata preservation needs root and a real filesystem; QEMU cache
semantics must be documented. Effort: L.

### P0-4. One status source, no drift

**Why:** `PLAN.md`, `docs/improvement-plan.md`, `docs/completion-checklist.md`,
`docs/security.md`, `docs/roadmap.md` and the README table all carry status.
They have drifted before.

Tasks:

- [ ] P0-4.1 Keep `docs/improvement-plan.md` as the only narrative status and
      `docs/maturity.toml` as the only table; make the other pages link instead
      of repeating claims.
- [x] P0-4.2 Add deterministic drift guards (`build/test_status_consistency.py`):
      AGPLv3 everywhere, no bare `GPLv3`, no stray `NilOS` product usage, every
      `authorize_stream` service has a policy entry, and no stale `NOT SHIPPED`
      marker in a shipped daemon.
- [x] P0-4.3 Keep `docs/src` generated (`tools/mkdocs.sh --check` already in
      `build/test_docs_sync.py`); add `development-plan.md` to the book.

Acceptance: `gen-maturity --check`, `test_docs_sync`, and the new claim check
green. Effort: S.

### P0-5. Honest hardware reporting and key derivation

**Why:** an external review found placeholder values presented as telemetry, a
PIN KDF that is cheap to attack on GPUs, and a build path that could print
success with an incomplete image. These are code-level defects, not hardware
blockers, so they were fixed before any bring-up work.

Tasks:

- [x] P0-5.1 Argon2id key derivation (ADR-0027): PIN records
      `v2$argon2id$m=19456,t=2,p=1$salt$hash`, versioned `nilkeyd` wrapped-key
      KDF (`kdf`/`kdf_params`); `nilpkg` now writes
      `enc4$chacha20poly1305$…` AEAD records (ADR-0036, header bound as AAD)
      while still decrypting `enc3$`/`enc2$`/`enc1$` (rotation is explicit);
      v1/PBKDF2/plaintext records verify once and migrate; parameters are
      bounds-checked before derivation; the RFC 9106 and RFC 8439 vectors are
      tests. Failed-attempt backoff is capped and wired into the lockscreen.
- [x] P0-5.2 HAL provenance (ADR-0028): `HalValue`/`Provenance`, panel geometry
      from `/sys/class/drm`/`fb0` (no hardcoded 1080x2400), brightness
      `Unavailable` instead of a fabricated 80, a real evdev reader, and
      `halctl capabilities`. A placeholder is never reported as `Available`.
- [x] P0-5.3 Truthful build (schema v2 manifest): `build.sh` is a wrapper around
      `build.py`; per-target `[binaries] required/optional`; a missing or
      wrong-architecture required binary fails before kernel download or
      packaging; `build_manifest.json` records `not_run` with a reason instead
      of `planned_smoke`/`not_implemented`. `build/mkiso-fajita.py` moved to
      `archive/legacy-builds/` and the fake `build.ps1` is deleted.
- [x] P0-5.4 Maturity dual axis: `integration` (`real`/`simulated`/`ui-only`/
      `none`) and `hardware` (`validated`/`not-validated`/`qemu-only`/`none`)
      fields with safe defaults, rendered in the README table.
- [x] P0-5.5 `mkinitramfs.py` refuses to write an image when a `SHIPPED_BINS`
      entry is missing (`RequiredBinariesError`), and the packaging tests pin
      both directions: every supervised service ships, and a removed binary does
      not linger from an earlier build.
- [x] P0-5.6 `nilkeyd` record writes go through `durable::write_file_atomic`
      (same-directory temp file, fsync, rename, directory fsync), so a power cut
      cannot leave a half-written key record.
- [x] P0-5.7 The lockscreen failed-attempt counter and last-attempt time persist
      through `shell/src/pin.rs` (`BackoffState`, `save_backoff`) and survive a
      process restart; a corrupt file fails safe instead of resetting to zero.
- [x] P0-5.8 `nilpkg keys rotate` re-encrypts every private key and rotates
      nothing when any key fails to decrypt or re-verify.
- [ ] P0-5.9 Run `build/fscrypt-probe.py` against the Argon2id KEK path on a
      kernel with `CONFIG_FS_ENCRYPTION`; the in-crate tests do not replace it.

Acceptance: workspace and build suites green, `gen-maturity --check` and docs
sync pass, and no behaviour is described as verified without a test. Effort: M.

---

## 5. P1 — trust chain, encryption lifecycle and hardware (1–3 months)

### P1-1. Verified/measured boot

**Why:** updates are signed, but nothing verifies the kernel/initramfs at boot.
There is no bootloader or TPM in the QEMU path, so the first step is a software
root plus a TPM design, not a fake "measured boot" claim.

Tasks:

- [ ] P1-1.1 Sign the initramfs and kernel command line; `nilinit` verifies the
      digest passed by the bootloader before starting services, and refuses to
      continue on mismatch (with a documented recovery path).
- [ ] P1-1.2 Add the digest to the release manifest and to `nilupd`'s slot
      metadata so a rolled-back slot is detectable.
- [ ] P1-1.3 Write the measured-boot ADR: TPM event log, PCR usage, attestation
      flow, and what is still unproven without hardware.
- [ ] P1-1.4 On the OnePlus 6T, integrate with the bootloader/ABL verification
      path (or document why it cannot be unlocked) and record the trust anchor.
- [ ] P1-1.5 Negative tests: tampered initramfs, wrong key, downgraded slot.

Acceptance: QEMU test that a tampered initramfs is refused and a good one boots;
TPM path marked PLANNED until a device exists. ADR required. Effort: L.

### P1-2. SELinux policy that actually boots

**Why:** `nilinit` refuses to boot with SELinux and no policy (correct), so the
image currently needs `onuron.selinux=off`. A compiled policy is missing.

**Current state (2026-12-08):** `security/selinux/policy/*.cil` now **compiles**
with `secilc` into `policy.33` (6,325 bytes, deterministic hash) — it has a
`classorder`, `system_u`/`system_r`/`object_r`, `kernel`/`security`/`unlabeled`
SIDs, `fsuse`/`genfscon` for the filesystems the image mounts, `init_t` plus
`nild_t`/`inputd_t`/`netd_t`/`powerd_t`/`nilkeyd_t` domains with exec
transitions, generated `file_contexts` and neverallow guards. It is still
**not an enforcing boot**: there is no `setfiles` over the rootfs, no AVC data,
and the image still boots with `onuron.selinux=off`. See ADR-0031 and
`security/selinux/build.sh --check`.

Tasks:

- [x] P1-2.0 Base policy: users/roles/SIDs/classorder, `s0` only (`(mls false)`),
      capabilities split across `capability`/`capability2`, no unconfined
      user/role/domain, no blanket allows.
- [x] P1-2.1 Label the rootfs, load the policy in `nilinit`, read back
      `enforce=1`, and boot **enforcing** in QEMU with zero service AVCs.
      Proven (ADR-0041, `docs/evidence/selinux/kernel-contract.md`): kernel
      6.6.110 from `build/selinux/build-selinux-kernel.sh`, `tools/nilselinux`
      labels 334 paths before load, PID 1 binds `kernel_t`→`init_t`, and
      `build/qemu-selinux-test.py --require-zero-avc --require-domains
      --require-ipc` reports `enforce=1`, 24 services active, core healthy,
      **0 AVC denials**, 11 services self-reporting their own domain (the seven
      core plus `inputd`, `camerad`, `telephonyd`, `btd`), a framed Ping/Pong on
      all five activation sockets, and the confined shell reaching
      powerd/netd/nilbus through its own clients; the rest report `init_t`
      (P1-2.2b).
- [x] P1-2.2a Domains for `init_t`, `nild_t`, `inputd_t`, `netd_t`, `powerd_t`,
      `nilkeyd_t` with only source-derived grants, exec transitions and
      `file_contexts` (37 entries); `nilos_app_t` exists with zero grants and
      neverallow rules forbid app→init, raw device/input and `/data` writes.
- [ ] P1-2.2b Domains for the remaining supervised daemons (`nilupd`,
      `thermald`, `nilwdt`, `notifyd`, `nilimed`, `nilttsd`, `nilandroidd`,
      `nilpkg`, backup/DNS/media). Done so far: `audiod_t`, `nilbus_t`,
      `nilshell_t`, `camerad_t`, `telephonyd_t` and `btd_t` — the enforcing
      boot reports 11 services in their own domain, zero AVCs, a Ping/Pong on
      each activation socket, and the confined shell reaching its daemons
      through its own clients. Still open: a confined app/`nilsr`/`nilpkg`
      client, and asserting the shell's notification path instead of only
      granting it.
- [ ] P1-2.3 Wire the SELinux QEMU harness to CI and fail on AVC denials for
      supervised services (`build/qemu-selinux-test.py --require-zero-avc`;
      the kernel build is the slow prerequisite).
- [ ] P1-2.4 Remove the `onuron.selinux=off` fallback from the release image
      (keep it only for bring-up, logged).

Acceptance: QEMU boot enforcing with zero service AVCs; the policy is built by
CI. Effort: L. ADR: policy scope and exceptions.

### P1-3. fscrypt lifecycle completion

Tasks:

- [ ] P1-3.1 Suspend/screen-off eviction once a product suspend hook exists;
      otherwise document why only explicit lock evicts.
- [ ] P1-3.2 Evict v1/unknown policies instead of refusing them (or document
      the migration requirement).
- [ ] P1-3.3 Plaintext-to-encrypted migration tool (or a factory-reset-only
      stance with a test that detects plaintext).
- [ ] P1-3.4 TEE-backed device secret design (StrongBox/TEE key), with the
      file-backed secret kept as the documented fallback.
- [ ] P1-3.5 Pin-change rewrap test that does not re-encrypt files.

Acceptance: QEMU probe extended for each item; ADR-0019/0023 updated. Effort: M–L.

### P1-4. OnePlus 6T bring-up (the single reference device)

**Why:** ADR-0007 names it; nothing has run on it.

Tasks:

- [x] P1-4.1a Pin the kernel source and carry an SDM845 config fragment:
      `targets/oneplus-fajita/kernel/source.lock` pins sdm845-mainline
      `sdm845-6.11` (`2fa4379…`) and the DTS path/sha256; the fragment covers
      DPU/DSI (`samsung,s6e3fc2x01`), Synaptics RMI4 touch (not Goodix), UFS,
      DWC3/Type-C, ath10k/WCNSS, PMIC, thermal, RTC and `ttyMSM0`. DTS and
      `sdm845-oneplus-fajita.dtb` are confirmed real build targets.
- [x] P1-4.1b Build `Image.gz` + the DTB with a cross toolchain and record the
      exact compiler versions: Linux 6.11.0 from the pinned commit with clang
      19.1.7 + LLD 19.1.7, DTS sha256 matched the lock. Artifact hashes and the
      exact commands are in `docs/evidence/oneplus-fajita/kernel-build.md`.
- [x] P1-4.2a Boot image + dry-run flash path: `build/fajita/mkbootimg.py`
      implements Android header v2 (exact AOSP offsets, page alignment, SHA-1
      `id`, deterministic output, `--verify`), `build/fajita/build_fajita.py`
      assembles config → kernel → DTB → initramfs → `boot.img` with a truthful
      manifest, and `flash-fajita.sh` refuses to write without `--confirm`,
      `--slot`, a matching sha256 and `flashing_allowed=true`.
- [ ] P1-4.2b `vbmeta`/AVB decision and a real slot flash. No `vbmeta.img` is
      produced; disabling verity needs a vbmeta the user supplies, and no
      verified-boot design exists yet. ADR-0039 separates release signing from
      boot verification and lists the prerequisites (a bootloader that trusts
      our key, standard AVB descriptors, dm-verity enforcement, rollback
      protection, a recovery path); none has run on a device.
- [ ] P1-4.3 Bring-up ladder, each with a recorded log: serial/earlycon →
      `nilinit` → display → touch → storage → battery → Wi-Fi → suspend.
      (The ladder and its evidence table exist in `docs/reference-board.md`;
      every rung above "pipeline assembles an image" is still NOT RUN.)
- [ ] P1-4.4 `docs/evidence/oneplus-fajita/` gets real logs and a hardware
      matrix row per capability; no row is VALIDATED until the log exists.
      Partition sizes are still not GPT reads — fill them from
      `fastboot getvar partition-size:<name>` on the device.
- [ ] P1-4.5 QEMU aarch64 parity: run the same smoke/persistence/recovery
      harnesses on `-M virt` in CI (already wired; extend to recovery).

Acceptance: a booting device with display/touch/storage/battery logs; every
other row stays NOT RUN. Effort: XL. ADR: bootloader/unlock policy.

### P1-5. Android compatibility container

**Why:** ADR-0017 chooses a container, which needs binderfs; the pinned Alpine
kernel lacks it. The probe and launch harness exist but the real userspace does
not.

Tasks:

- [x] P1-5.1 Boot the binderfs kernel in QEMU and make `binderfs-probe.py` print
      READY (exit 0): built 6.6.110 kernel, all checks OK; the kernel.org
      tarball is now SHA-256 pinned in the build script. Evidence:
      `docs/evidence/android/binderfs-probe.md`.
- [ ] P1-5.2 Real root filesystem + Android userspace (system/vendor images),
      with SELinux policy and user namespaces; remove the
      `ONURON_ANDROID_ALLOW_NO_USERNS` bring-up flag from the default path.
- [ ] P1-5.3 Supervised launch through `nilinit` (not a test PID 1), with a
      failure/restart policy.
- [ ] P1-5.4 Graphics bridge: Android surface → Wayland `wl_shm`/dmabuf →
      compositor; document the no-dmabuf fallback.
- [ ] P1-5.5 Isolation proof: no host root reachable, no host `/proc`, network
      policy, binder device only.

Acceptance: `container-boot-test.py` + `container-launch-test.py` green on a
real image, with a documented Android app launching. Effort: XL.

### P1-6. Endurance and performance budgets

Tasks:

- [ ] P1-6.1 Run the 24 h soak on a self-hosted runner
      (`build/qemu-soak.py --duration 86400 --interval 60`) and record the
      result; fix any growth it finds.
- [ ] P1-6.2 Add per-daemon FD/socket leak tests (connect/disconnect loops).
- [ ] P1-6.3 Define boot-time and memory budgets for QEMU x86_64/aarch64 and
      fail CI when they regress.
- [ ] P1-6.4 Extend `nilperf` with a real client and a frame-pacing budget.

Acceptance: a recorded 24 h run with stable RSS/FD/proc, plus budgets in CI.
Effort: M (run time dominates).

---

## 6. P2 — platform completeness (3–6 months)

### P2-1. Wayland compositor completeness and GPU decision

- [x] xdg-shell core: `xdg_wm_base`/`xdg_surface`/`xdg_toplevel`, configure/ack,
      title/app_id, ping/pong, validated role lifetime (ADR-0026).
- [x] Seat input: `wl_pointer` (enter/leave/motion/button/axis/frame),
      `wl_keyboard` (XKB v1 keymap fd, key/modifiers, monotonic serials), seat
      capabilities, and a minimal `xdg_popup` (ADR-0030). Still open: cursor
      rendering, pointer/keyboard grabs, key repeat.
- [x] `wl_touch` delivery with an implicit grab (ADR-0038): per-id grab, one
      frame per sample, cancel on object/surface/device teardown, no event to a
      second client.
- [x] Real input source instead of a synthetic demo (ADR-0040): `InputEvent`
      moved into `nilprotocol`, `inputd` answers a geometry contract
      (0x0204/0x0205), the compositor scales and hit-tests (`surface_at`
      shares `plan()`), and gestures are not injected as touch. Proven with a
      fake inputd over a real socket and a real Wayland client; no physical
      touchscreen has run it.
- [x] `wl_region`, surface damage (`damage`/`damage_buffer`) and damage-limited
      redraw (ADR-0034): coalesced rectangles, full-redraw fallbacks, byte-equal
      output, `CompositorStats`. Still open: enforced opaque/input regions and
      non-1 `buffer_scale` rendering.
- [ ] linux-dmabuf import (or document the wl_shm-only limit) and the GPU
      backend ADR (Vulkan vs GLES vs software).
- [ ] A stock GTK/Qt client smoke test (no stock toolkit has run yet, even
      with input in place).
- [ ] Physical panel validation on the 6T.

Acceptance: a real toolkit window runs; no-copy path measured or explicitly
deferred. Effort: XL.

### P2-2. Native platform: NilLang, Alap, NilUI, packages

- [x] NilLang capability matrix (ADR-0014 amendment): one table in
      `runtime/nillang/src/capabilities.rs` maps every native op to its
      permission and allowed caller; the VM consults it (no second prefix list),
      `nilc capabilities [--json]` prints it, and a test scans every
      `apps/*/src/main.nil` `@Native` against its `manifest.json`.
- [x] NilLang fuzz smoke: deterministic parser/program/bytecode generators
      (no panics, typed errors, budget holds) found two real bugs — i64 overflow
      and unbounded string growth — both now typed errors.
- [ ] Coverage-guided fuzzing (`cargo-fuzz`/libFuzzer target, corpus, Miri);
      the current test is a smoke test, not a proof.
- [ ] `.nilax` release signing: HSM/offline key, not the dev key; verify on
      install and before launch.
- [x] Alap lifecycle, state and layer boundaries documented with tests
      (ADR-0033): transition table, `HostRuntime` trait (no nilrt dependency),
      versioned atomic state store, and `alap/tests/boundaries.rs` enforcing the
      dependency direction. NilUI input/scene/render boundaries are described in
      `docs/architecture.md`; background execution and notifications remain open.
- [ ] One native app end-to-end on device (nilsend or notes): build → sign →
      `nilpkg` → `nilrt` sandbox → UI.
- [ ] Decide the deliberately-undecided items (package compression, audio
      backend, SoftBus transport) in ADRs before implementing.

Acceptance: installed app runs sandboxed on QEMU and the 6T; signature
verification is a release gate. Effort: L–XL.

### P2-3. Release engineering and supply chain

- [x] SBOM: deterministic CycloneDX 1.5 from `Cargo.lock`
      (`build/gen-sbom.py --check`, checked-in `docs/sbom.cdx.json`, CI gate).
- [x] Release artifact verification (`build/check-release.py`): checksums,
      sizes, manifest digests, signature step with explicit skip semantics.
- [x] Release signature gate (`build/check-release.py --require-signature`) with
      named failure reasons (unsigned / bad signature / untrusted publisher /
      no trust store / no tooling) and an end-to-end test that signs with a
      committed **test-only** anchor, then tampers, swaps keys and truncates
      (ADR-0035). The anchor is public, never provisioned on a device, and is
      not a release key.
- [ ] Signed release artifacts: the real key ceremony/HSM, key provenance and
      revocation records, and trust-store provisioning. This is a human
      process, not a CI step.
- [ ] Pin e2fsprogs and the Rust toolchain for cross-machine reproducibility;
      document the remaining variance.
- [ ] `cargo-deny` sources/licenses gates; remove the pre-existing clippy
      warnings from merged crates.

Acceptance: two machines produce identical artifacts (same toolchain) and a
release verifies. Effort: M.

### P2-4. Security testing and hardening

- [ ] Fuzz targets: `nilprotocol` frame parser, `nilpkg` archive extraction,
      NilLang parser/VM, `nilupd` manifest, fscrypt policy parser.
- [ ] Expand the attack harness: ptrace/user-ns, devices cgroup, network
      namespace bypass, `/proc` mounts.
- [ ] Per-app UID allocation and lifecycle; SELinux domain per app.
- [ ] Threat-model update for the new IPC daemons and the Android container.

Acceptance: fuzzers run in CI for a bounded time with no crashes; each new
attack case fails before its fix. Effort: L.

### P2-5. Accessibility and localisation

- [ ] nilsr client in the shell; announcements for focus changes, toasts,
      lockscreen and OOBE.
- [ ] Screen-reader coverage test (headless) for the main flows.
- [ ] Translation completeness check for bn/en (and any additional locale).

Acceptance: a headless accessibility walkthrough passes. Effort: M.

---

## 7. Immediate PR queue (ordered)

1. **PR-A** IPC authorization completion (P0-1.1–1.3) + policy tests.
2. **PR-B** End-to-end client tests for the six new daemons (P0-1.4).
3. **PR-C** E2 allow-side race (`ADDFD`) + symlink-race test (P0-2.1–2.2).
4. **PR-D** nilupd remote payload fetch + publisher CLI (P0-3.1–3.2).
5. **PR-E** nilupd metadata preservation + mode in digest (P0-3.3).
6. **PR-F** QEMU power-cut matrix with real cache loss (P0-3.4).
7. **PR-G** SELinux policy build + enforcing boot (P1-2).
8. **PR-H** initramfs signature verification in `nilinit` (P1-1.1–1.2).
9. **PR-I** 6T kernel/DTB/boot-image bring-up skeleton + flashing safety (P1-4.1–4.2).
10. **PR-J** 24 h soak run + budgets (P1-6).

Each PR must include: code, tests, harness/CI wiring, ADR if the interface
changes, and status updates in `docs/improvement-plan.md` + `docs/maturity.toml`.

## 8. Validation matrix (run before claiming anything)

```bash
cargo test --workspace --all-targets
python3 -m unittest discover -s build -p 'test_*.py'
python3 build/gen-maturity.py --check
bash tools/mkdocs.sh --check
python3 build/check-reproducible.py --real-disk
python3 build/qemu-smoke.py
python3 build/qemu-persistence-test.py
python3 build/qemu-recovery-test.py
python3 build/fscrypt-probe.py
python3 build/qemu-soak.py --duration 45 --interval 5
sudo python3 build/sandbox-attack-test.py        # root; 77 is a SKIP, not a pass
cargo audit                                       # advisory gate
cargo deny check advisories                       # dependency policy
```

Physical/TPM/24 h results must be attached as logs under `docs/evidence/`, never
asserted in prose alone.

## 9. Definition of done for "complete OS"

A claim is allowed only when all of the following are true for the item:

1. The code exists and is covered by a test that fails without the fix.
2. The test runs in CI (or a documented root/hardware harness with a recorded
   log for the parts CI cannot run).
3. The relevant ADR records the interface and its limits.
4. `docs/improvement-plan.md` and `docs/maturity.toml` are updated, and
   `gen-maturity.py --check` passes.
5. The claim names what is **not** proven (hardware, TEE, 24 h, etc.).

## 10. Explicit non-goals

- Do not migrate to AOSP or turn the project into an Android ROM.
- Do not add systemd/OpenRC, or a hidden dependency on either.
- Do not replace NilLang/Alap/NilUI with web/PWA or Android APIs.
- Do not claim hardware support from a driver file, a HAL stub or a passing
  unit test.
- Do not disable SELinux/seccomp/namespaces to make a test pass; a bring-up
  opt-out must be explicit, logged, and absent from the product default.
- Do not invent measured-boot/TPM results without a TPM.

## 11. Risk register

| Risk | Impact | Mitigation |
|---|---|---|
| No physical 6T available | P1-4 stalls | keep QEMU aarch64 parity; document the ladder so it can run when a unit appears |
| No TPM/bootloader | measured boot unprovable | software root (signed initramfs) first; TPM ADR; mark PLANNED |
| SELinux modules unavailable | enforcing boot blocked | vendor the policy or build with secilc in CI; keep the logged opt-out only for bring-up |
| GitHub-hosted 6 h cap | 24 h soak impossible there | self-hosted runner; weekly 4 h remains the CI smoke |
| e2fsprogs/Rust toolchain variance | reproducibility claim narrows | pin versions; document the exact digest environment |
| Metadata preservation needs root | update apply incomplete | root-only apply path + explicit failure when metadata cannot be set |
| Over-blocking IPC breaks UI | boot/UI regressions | denial tests with uid 1000; policy review per daemon |
| Android container scope creep | delays native spine | keep it behind `android/`, never a dependency of native services |

## 12. Decision log still needed

These are deliberately undecided in `AGENTS.md` §9; each needs an ADR before
implementation: GPU backend, audio backend, package compression, SoftBus
transport, desktop/convergence UI, app-store strategy, and the final Android
container-vs-VM confirmation (ADR-0017 chose container).
