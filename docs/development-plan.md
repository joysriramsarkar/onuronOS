# Onuron OS — Development Plan

Status: living plan. Owner: maintainer. Last structural revision: 2026-12-10
(maintainer re-sequencing + SELinux/UI-3.0 drift reconciliation).

This plan turns the remaining gaps into ordered, verifiable work. It follows the
rules in `AGENTS.md`: nothing is "done" without a test, harness or reproducible
procedure, and every maturity claim comes from `docs/maturity.toml`.

**Three axes, never merged.** Every task and every maturity entry reports
*Implemented* (code exists at a tier), *Tested* (`qemu` harness / `automated`
cargo-python tests incl. the `nilsim --selftest` walkthrough / `not-run`), and
*Hardware validated* (`validated` only with a physical-device log;
`qemu-only` / `not-validated` otherwise). As of 2026-12-10 nothing is
hardware-validated.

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
- Every new workstream carries: **Task ID** (stable, e.g. `SEC-1`, `PIPE-2`,
  `HW-1`), **Priority** (P0/P1/P2), **Dependencies**, **Acceptance criteria**,
  and the exact **test commands** that prove it — plus which of the three axes
  (Implemented / Tested / Hardware validated) the PR moves, and explicitly
  which it does not. Legacy IDs (P0-1.4b, P1-2.2c, …) remain stable and are
  cross-referenced, not renumbered silently.

## 2. Baseline — what is actually proven today

Verified in this workspace / CI on 2026-12-09/10 (HEAD `6d9ed1e`, PRs #66/#67
merged; counts are from that run, re-run §8 before quoting them as current):

| Area | Evidence |
|---|---|
| Workspace builds and tests | `CI=true cargo test --workspace` green (1044 passed); 330 build/harness tests |
| QEMU x86_64 boot | `build/qemu-smoke.py` PASS, 33 services active |
| QEMU aarch64 boot | `aarch64-qemu` CI job |
| SELinux enforcing boot | `build/qemu-selinux-test.py --require-zero-avc --require-domains --require-ipc --require-app`: `enforce=1`, 336 labels, **0 AVCs**, 33/33 self-reported domains, 9 activation sockets Ping/Pong, 4 shell clients, signed `.nilax` app in `nilos_app_t` (CI: `selinux-enforcing.yml`) |
| Simulator shell behaviour | `cargo run -p nilsim -- --selftest`: 37/37 checks, 2129 taps handled across all three palettes (UI 3.0, ADR-0042) |
| Persistent data across reboot | `build/qemu-persistence-test.py` |
| Recovery | `build/qemu-recovery-test.py` (flag, counter, in-place reset, corrupt disk) |
| fscrypt v2 | `build/fscrypt-probe.py` (unlock, lock eviction, reboot) |
| Sandbox attack resistance | `build/sandbox-attack-test.py`, 6/6 as root |
| Permission mediation | `runtime/nilrt/tests/permission_mediation.rs` (root namespaces) |
| Signed updates | `services/nilupd` tests: image + multi-file payload + remote fetch + publisher CLI + 10-point crash matrix, QEMU power-cut matrix |
| Reproducible artifacts | `build/check-reproducible.py --real-disk` (initramfs, synthetic and real ext4) |
| Packaging consistency | `build/test_mkinitramfs.py` (supervised ⊆ shipped, clean rootfs) |
| Supply chain | `cargo audit` clean; `cargo-deny` advisories gate; GitGuardian |
| IPC authorization | `handle_frame` tests + `etc/nilos/ipc-policy.toml` (24 services); boot shows all sockets active, zero legitimate denials |

Not proven anywhere yet: **any physical hardware** (no subsystem is
hardware-validated), measured boot/TPM, app→service IPC, MCS/per-app
categories, device-rootfs SELinux labeling, 24 h soak, full Android container
userspace, linux-dmabuf/GPU backend, stock GTK/Qt client, TEE-backed keys.
SELinux *is* proven — in QEMU only (custom 6.6.110 kernel, `rootfstype=tmpfs`).

## 3. Priority order (2026-12-10 maintainer decision)

The architecture spine in `AGENTS.md` §11 is unchanged (native platform before
compatibility breadth); the *development sequence* is now:

1. **Native App Security** — SELinux app IPC (broker + permission matrix),
   typed clients. (Workstream P0-1, esp. new P0-1.6.)
2. **Complete Native App Pipeline** — NilLang → Alap → `.nilax` → signing →
   install → sandbox → UI, on QEMU and then on device. (P2-2.)
3. **OnePlus 6T Hardware Bring-up** — boot → display → touch → storage →
   battery → Wi-Fi. (P1-4.)
4. **Real Display & Input** — DRM/KMS, Wayland, NilUI, real touchscreen,
   against the P1-6.5 presenter budget. (P2-1.)
5. **Audio, Camera & Power** — real hardware integration behind the existing
   provenance flags. (P1-4 ladder + P2-1.)
6. **Android Compatibility** — headless AOSP → Binder → Zygote →
   SurfaceFlinger → apps, after the binderfs kernel contract. (P1-5.)
7. **Production Hardening** — verified boot, signed OTA ceremony, encryption
   lifecycle, fuzzing, endurance. (P1-1, P1-3, P1-6, P2-3, P2-4.)

**Milestone gate:** one real phone boots Onuron OS, shows its own UI, touch
works, storage persists, and one `.nilax` app runs securely — with logs under
`docs/evidence/`. Until that gate passes, do not start UI 4.0, additional
native apps, or new system daemons as features; finish the spine above first.
The workstreams below are ordered by the P0/P1/P2 risk bands that feed this
sequence, with dependencies made explicit.

---

## 4. P0 — finish the security and packaging spine (next 2–3 weeks)

### P0-1. Complete IPC authorization and client coverage

**Why (reconciled 2026-12-10):** server-side authorization is now complete —
every socket in `etc/nilos/ipc-policy.toml` (24 services, `nilupd` root-only,
UI-facing daemons uid 0+1000) drops unlisted peers before serving a frame, and
the enforcing SELinux boot proves the shell as a confined client
(powerd/netd/nilbus/notifyd). What remains is the *client/app* side: typed
clients do not cover every daemon, the always-on daemons have no
socket-activation decision yet, and a sandboxed app cannot talk to any service
at all (no `/run` view in the sandbox; `ipc-policy.toml` authorises uids
0/1000, not the per-app uid; no SELinux `connectto` grant for `nilos_app_t`).
That app→service path is a broker + permission design, not a label.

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
      shell/apps can call them without hand-rolling frames. Exists today:
      `runtime/nilpower`, `nilnet`, `nilphone` (telephonyd state),
      `nilbt` (btd state), `nilupdate` (nilupd status, read-only),
      `nildns` (dnsd resolve/stats/insert), `nilperf-client` (nilperf
      snapshot/record), `nilbackup` (backupd status/create),
      `nilmedia` (mediad query/stats/rescan), `nilsr-client` (nilsr
      announce/focus/next/status/expand), `nilstore-client` (chunk
      put/get/has/stats), `niltrace-client` (start/mark/stop/status),
      `nilclip` (clipd SET/GET/CLEAR over its line protocol),
      `nilauth`, `nilnotify`, `nilaudio`,
      `nilcam`, `nilbus-client`, `nilandroid-client` (plus `nilmsg` for the
      Matrix path and the Wayland seat's internal `inputd` bridge).
      Every framed daemon now has a typed client; `inputd` deliberately
      has no separate shell-facing crate — the compositor's
      `runtime/nilui-gpu/src/wayland/inputd.rs` is its client.
      The telephony/bluetooth/perf/dns/backup/media/sr/store/trace
      clients carry strict + infallible accessors and
      real-daemon round-trip tests like `powerd_ipc.rs`; their state
      payloads gained `is_simulated` (daemon-reported, serde-defaulted)
      with pessimistic `Default` impls in `protocol`, and the
      payloads/message codes (0x0D00/0x0E00/0x0F00/0x1000/0x1100/0x1200/0x1300)
      moved into `protocol` so daemon and client share one definition.
      clipd gained `ONURON_CLIP_SOCKET` and a bounded line-buffered
      read (its single 4096-byte read truncated larger SETs).
      *Task ID: SEC-2. Acceptance: one strict (`try_*`) + one infallible
      accessor per client, IPC round-trip tests like
      `runtime/nilpower/tests/powerd_ipc.rs`, and a boot-log client call for
      each service the shell actually uses.*
- [x] P0-1.5 Socket-activation decision recorded (ADR-0045: nine activated stay activated; the always-on set stays always-on until a conversion criterion fires). Decide socket activation for the always-on daemons (`clipd`,
      `authd`, `nilsr`, `nilstore`, `dnsd`, `niltrace`, `backupd`, `mediad`):
      today they are `restart = "always"` and bind their own sockets; only
      the nine services in `etc/nilos/services.toml` carry `socket_activation`
      + `socket_label`. Add activation where the daemon respects `LISTEN_FDS`
      (`nilsd::first_listener_or_bind`), otherwise record the decision and
      rationale in an ADR. Note `dnsd` (not `nildns`).
- [x] P0-1.6 **App→service broker implemented and boot-proven, six slices** (ADR-0044 + amendments; `power.read`→powerd, `network.state`→netd, `notify.post`→notifyd with daemon-side attribution from the grant file so an app cannot post as another app, `dns.resolve`→dnsd read-only with cache insertion refused to broker peers, `media.read`→mediad read-only with catalog rescan refused to broker peers, and `perf.read`→nilperf aggregates-only (launch history stripped daemon-side, recording refused): launcher-issued per-uid grant file checked by nilsd at accept, sandbox socket visibility incl. pivot pre-bind, SELinux connectto; `--require-app-ipc` gate proves granted=ok / ungranted=denied for all rows with zero AVCs). Broker peers are restricted to read-only message sets per daemon (no wakelocks, no wifi scans); grant files are age-bounded at 24 h in nilsd and swept by nilinit at boot; the gate also asserts the posted notification carries the grant-attributed app id exactly once. Adding further service rows is per-service follow-up. **App→service broker** (new, top of the 2026-12-10 order;
      *Task ID: SEC-1, Priority P0, no dependencies*). Design + implement:
      a granted permission maps to (a) a socket visible inside the sandbox
      rootfs, (b) a per-app uid the target service's policy accepts (extend
      `ipc-policy.toml` semantics — never blanket-allow app uids), and
      (c) an SELinux `connectto` grant for `nilos_app_t` scoped to exactly
      that service's socket type, default-deny. *Acceptance: a confined
      `.nilax` app installed by `nilpkg` completes one granted
      permission-gated request (e.g. battery or notify) in the enforcing
      QEMU boot, an ungranted app is denied at the broker/policy layer, and a
      second app without the permission gets no `connectto` AVC-free path.*
      Test commands: `python3 build/qemu-selinux-test.py --kernel <selinux bzImage>
      --require-zero-avc --require-domains --require-ipc --require-app
      --require-app-ipc` (new flag) and `cargo test -p nilsd -p nilrt`.
      This closes the old P1-2.2c "confined app client" item properly:
      running confined is done (PR #66); *talking* is this task.

Acceptance: `cargo test -p nilsd -p <each daemon>` plus a root harness that
proves denial; boot log shows every socket with an authorization check; no
`not available` lines; P0-1.6 probe green with zero AVCs.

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
- [x] P0-2.3 Run the permission-mediation test against a real `pivot_root`
      rootfs app (not only the no-rootfs sandbox). Done in a QEMU guest
      as root (`build/permission-mediation-test.py`): deny, camera and
      rootfs cases all pass. Found and fixed a real bug en route —
      nilrt's pivot_root had no anchor retry, so rootfs launches from
      an initramfs-root boot failed EINVAL. Evidence:
      `docs/evidence/permission-mediation-qemu.md`.
- [x] P0-2.4 Build and run the mediation test on aarch64 (QEMU), including the
      arm64 syscall table; fail closed on an unknown arch. Done:
      `--arch aarch64` guest run green (deny/camera/rootfs);
      arm64 allowlist completed (ppoll was the startup killer);
      pivot-mode data-dir classification + writable-bind fixes.
      Evidence: `docs/evidence/permission-mediation-qemu.md`.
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

- [x] P0-4.1 Keep `docs/improvement-plan.md` as the only narrative status and
      `docs/maturity.toml` as the only table; make the other pages link instead
      of repeating claims. *Progress 2026-12-10: development-plan, roadmap,
      security, architecture, README and maturity.toml were reconciled in one
      pass (Implemented / Tested / Hardware-validated separated everywhere).
      Closed 2026-12-12: PLAN.md is now a thin index linking to the single
      sources (its dated session log and stale gap claims — Android compat
      "placeholder", remote payload fetch listed as missing — are gone;
      history lives in improvement-plan.md), and
      `test_plan_is_a_thin_index_not_a_status_copy` guards the links and
      the stale markers. roadmap/security/completion-checklist already
      link instead of restating per-feature numbers.*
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
- [x] P0-5.9 `build/fscrypt-probe.py` PASS against the Argon2id KEK path on the SELinux kernel rebuilt with `CONFIG_FS_ENCRYPTION` + CTS/XTS crypto (init→apply→lock eviction→wrong-PIN refusal→unlock→reboot unlock, all phases; the in-crate tests remain the unit layer; the probe also runs in CI (`selinux-enforcing.yml`) against the same kernel with `--require-ready`, so a kernel/config regression that drops fscrypt fails the job instead of skipping). Run `build/fscrypt-probe.py` against the Argon2id KEK path on a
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

- [x] P1-1.1 Sign the initramfs and kernel command line; `nilinit` verifies the
      digest passed by the bootloader before starting services, and refuses to
      continue on mismatch (with a documented recovery path). *Done
      2026-12-12 (ADR-0046 slice 1): `mkinitramfs.py` embeds a signed boot
      manifest (content digest over the rootfs tree + kernel/cmdline
      sha256, Ed25519) when `ONURON_BOOT_SIGN_SEED_HEX` is set;
      `nilinit/src/boot_manifest.rs` verifies signature, bootloader
      anchor, live content digest and canonical cmdline before
      supervising, else drops to recovery. Absent digest parameter =
      skipped (legacy harnesses unaffected). QEMU-proven tamper
      evidence only — no hardware root claimed.*
- [x] P1-1.2 Add the digest to the release manifest and to `nilupd`'s slot
      metadata so a rolled-back slot is detectable. *Done 2026-12-13
      (ADR-0046 slices 2a/2b): signed payload and image manifests
      carry an optional `boot_content_digest` (computed and signed
      by nilup); nilupd verifies it at apply against the staged
      tree/image, records it in slot metadata, and rollback
      re-verifies it and refuses divergence for both layouts;
      mkinitramfs records it in the release manifest, check-release
      cross-verifies the embedded boot manifest, and the QEMU
      downgrade scenario (`qemu-powercut-test.py`) proves refusal
      in-guest. Tamper evidence only — slot metadata is unsigned;
      hardware binding needs the TPM slice.*
- [x] P1-1.3 Measured-boot ADR written (ADR-0046: software-root slice first, TPM PCR 8/9 design, 6T ABL reality). Implementation slices P1-1.1/1.2/1.5 remain open below. Write the measured-boot ADR: TPM event log, PCR usage, attestation
      flow, and what is still unproven without hardware.
- [ ] P1-1.4 On the OnePlus 6T, integrate with the bootloader/ABL verification
      path (or document why it cannot be unlocked) and record the trust anchor.
- [x] P1-1.5 Negative tests: tampered initramfs, wrong key, downgraded slot.
      *Tampered + wrong-key done 2026-12-12 in
      `build/qemu-boot-manifest-test.py` (CI `linux-qemu` job): both
      refused to recovery, good image boots verified. Downgraded-slot
      refusal is unit-proven since P1-1.2 slice 2a (payload rollback
      re-verifies the recorded boot digest) and its QEMU case runs
      in `qemu-powercut-test.py` (downgrade scenario, CI linux-qemu
      job).*

Acceptance: QEMU test that a tampered initramfs is refused and a good one boots;
TPM path marked PLANNED until a device exists. ADR required. Effort: L.

### P1-2. SELinux policy that actually boots

**Why:** `nilinit` refuses to boot with SELinux and no policy (correct).
MAC is only worth having if the product image boots enforcing.

**Current state (2026-12-10, supersedes the 2026-12-08 text):**
`security/selinux/policy/*.cil` compiles with `secilc` into `policy.33`
(deterministic; `bash security/selinux/build.sh --check` prints size/hash) and
**boots enforcing in QEMU with zero AVCs** (ADR-0041):
`tools/nilselinux` labels 336 paths before load, PID 1 binds
`kernel_t`→`init_t`, `enforce=1`, all 33 supervised services self-report
their own domain, nine activation sockets answer framed Ping/Pong through
real `setsockcreate`-labelled listeners (`socket_label` in `services.toml`),
the confined shell reaches powerd/netd/nilbus/notifyd through its own typed
clients, and a signed `.nilax` app installs with `nilpkg` and runs as
`nilos_app_t` with an isolated uid from its installed payload. Axes:
Implemented = yes; Tested = `qemu` (custom 6.6.110 kernel,
`rootfstype=tmpfs` — the pinned Alpine kernel has no SELinux); Hardware
validated = **no**. `onuron.selinux=off` survives only as an explicit, logged
bring-up opt-out. See ADR-0041 and `docs/evidence/selinux/kernel-contract.md`.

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
      --require-ipc` reports `enforce=1`, 33 services active, core healthy,
      **0 AVC denials**, all 33 services self-reporting their own domain, a
      framed Ping/Pong on all nine activation sockets, and the confined shell
      reaching powerd/netd/nilbus/notifyd through its own clients.
- [x] P1-2.2a Domains for `init_t`, `nild_t`, `inputd_t`, `netd_t`, `powerd_t`,
      `nilkeyd_t` with only source-derived grants, exec transitions and
      `file_contexts`; `nilos_app_t` defined with neverallow rules forbidding
      app→init, raw device/input and `/data` writes (its grant set is now
      P1-2.2d).
- [x] P1-2.2b Domains for every supervised daemon (all 33: the core set, the
      nine socket-activated services and the rest), each with an exec type, a
      transition, a `file_context` and a readiness marker. Socket-activated
      listeners are labelled with the service's socket type and every one
      answers a framed Ping/Pong; client peer rules cover the shell. A new
      service entry without all four pieces fails a policy test.
- [x] P1-2.2d (was part of old P1-2.2c) A confined native app *runs*: a signed
      `.nilax` installs with `nilpkg` and runs as `nilos_app_t` with an
      isolated uid from its installed payload in the enforcing image
      (`tools/nilapp-probe`, `nilrt` `selinux_context`, `nnp_nosuid_transition`
      capability + `process2` rules). `nilos_app_t` is deliberately not in the
      service `domain` attribute; `25-app-domain.cil` holds its whole grant set.
- [x] P1-2.2c A confined app *talks* to a service: P0-1.6/SEC-1 broker with `power.read`→powerd and `network.state`→netd boot-proven read-only (`--require-app-ipc`, zero AVCs; ADR-0044 as amended). A confined app *talks* to a service: the P0-1.6/SEC-1
      broker (permission grant → per-app uid accepted by the service → socket
      visible in the sandbox → scoped `connectto`). Not a missing label.
- [x] P1-2.3 Wire the SELinux QEMU harness to CI and fail on AVC denials for
      supervised services: `.github/workflows/selinux-enforcing.yml` builds
      the 6.6.110 kernel (cached), runs the kernel-contract probe
      (`--require-ready`), then the enforcing boot with
      `--require-zero-avc --require-domains --require-ipc --require-app`.
- [x] P1-2.4 `onuron.selinux=off` audited out of the release path: neither `build.py` nor the QEMU boot scripts emit it (pinned by `test_qemu_selinux.py`); it survives only as the logged bring-up opt-out in nilinit + the Android container harness. Remove the `onuron.selinux=off` fallback from the release image
      (keep it only for bring-up, logged).

Acceptance: QEMU boot enforcing with zero service AVCs; the policy is built by
CI. Effort: L. ADR: policy scope and exceptions.

### P1-3. fscrypt lifecycle completion

Tasks:

- [ ] P1-3.1 Suspend/screen-off eviction once a product suspend hook exists;
      otherwise document why only explicit lock evicts.
- [x] P1-3.2 Lock evicts v1 policies: the descriptor at offset 4 of the raw policy is extracted (`v1_descriptor`, unit-tested) and removed via a DESCRIPTOR key spec through the same status-verified path; unknown versions still fail closed instead of guessing. QEMU coverage landed: `build/fscrypt-probe.py` now also creates a real v1-policy directory (descriptor key spec + 12-byte v1 policy), and the probe proves `nilkeyd fscrypt lock` evicts it, a second lock is idempotent, and the data reads back after the descriptor key is re-added. Evict v1/unknown policies instead of refusing them (or document
      the migration requirement).
- [x] P1-3.3 Factory-reset-only stance kept, now with detection: `assess_migration`/`decide_migration` count existing plaintext files and apply refuses with the count + reset/migrate instruction instead of an opaque ENOTEMPTY (unit-tested). No migration tool is built (recorded stance in ADR-0019 + this plan). Plaintext-to-encrypted migration tool (or a factory-reset-only
      stance with a test that detects plaintext).
- [x] P1-3.4 TEE-backed device secret design recorded (ADR-0048: NilHAL keystore seam, record gains tee_alias, file-backed fallback permanent). Implementation NOT RUN -- needs a HAL keystore backend + device. TEE-backed device secret design (StrongBox/TEE key), with the
      file-backed secret kept as the documented fallback.
- [x] P1-3.5 Pin-change rewrap test exists and passes (`rewrap_preserves_master_and_blobs_still_decrypt`: master preserved, blob decrypts after rewrap, old PIN rejected). Pin-change rewrap test that does not re-encrypt files.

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
- [x] P1-4.6 Device-readiness tooling (no device needed): appended-DTB packer
      layout (`--append-dtb`, ADR-0029 fallback + beryllium requirement),
      `build/collect-device-info.py` (fastboot GPT reads → unreviewed evidence
      JSON), `build/record-firmware.py` (pin firmware sha256 → pipeline
      refuses mismatches). Firmware hashes and GPT sizes themselves stay
      unrecorded until a reviewed source/unit exists.
- [x] P1-4.7 POCO F1 (beryllium) target built out (ADR-0043): spec with two
      mandatory panel variants (`--dtb-variant`), kernel lock with both DTS
      pins, config fragment (EBBG-touch driver gap recorded, not hidden),
      15-file firmware manifest, FLASHING.md + dry-run flash wrapper.
      *Task ID: HW-B. Depends on: a physical unit for rungs B7+ (reference-board
      §4b). Acceptance so far: `--check` green, variant-refusal and
      appended-DTB packaging tests green, `flashing_allowed=false`.*
- [ ] P1-4.8 Beryllium bring-up rungs B7–B14 (panel identification → GPT reads
      → unlock → kernel build → flash → serial → panel/touch → radio). Each
      rung needs its log under `docs/evidence/poco-f1/`; EBBG touch stays
      blocked until a `focaltech,ft8719` driver exists in the pinned kernel.
- [ ] P1-4.4 `docs/evidence/oneplus-fajita/` gets real logs and a hardware
      matrix row per capability; no row is VALIDATED until the log exists.
      Partition sizes are still not GPT reads — fill them from
      `fastboot getvar partition-size:<name>` on the device.
- [x] P1-4.5 QEMU aarch64 parity for recovery: `build/qemu-recovery-test.py --target qemu-aarch64` is wired into the `aarch64-qemu` CI job alongside smoke/persistence (same harness, arm64 initramfs/disk already built there). First green run is this change's CI. QEMU aarch64 parity: run the same smoke/persistence/recovery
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
      Attempted (2026-12-10): Waydroid LineageOS 20 x86_64 system+vendor
      extracted (`build/android/extract-image.py`) and booted under
      nilinit supervision (`container-android-boot-test.py`). Third
      run: init passes first+second stage, binder serves
      transactions, zygote starts, and init stays alive a full
      2400 s guest window (no critical-process fatal). Fixes en
      route: uid/gid preserved via debugfs-stat manifests (logd
      execs again); binderfs inodes are 0600 so nilandroidd chmods
      bound binder files 0666 for uid-1000 servicemanager;
      CONFIG_PSI enabled in the compat kernel (lmkd).
      Root causes bisected and fixed en route: 4 GiB guest RAM
      wall truncates the initramfs unpack mid-archive; MS_NODEV on
      the /dev tmpfs kills init pre-banner; pre-creating
      kmsg/random/urandom aborts first stage (init creates them);
      /dev/kmsg write ratelimiting is per-opener (printk.devkmsg=on
      disables it, sysctls do not). Recorded in
      `docs/evidence/android/container-android-boot.md`; the attempt
      ran degraded (no userns, kernel `selinux=0`). Next: preserve
      uid/gid in the baked tree, then framework/graphics bring-up.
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
- [x] P1-6.2 Shared-server FD leak loop (`runtime/nilsd/tests/ipc_roundtrip.rs`): 30 connect/disconnect cycles (some abrupt) against the real `serve_with_policy` loop, socket-fd count back to baseline. Per-daemon binaries share this loop; binary-level leak runs remain soak territory. Add per-daemon FD/socket leak tests (connect/disconnect loops).
- [ ] P1-6.3 Define boot-time and memory budgets for QEMU x86_64/aarch64 and
      fail CI when they regress. Budgets defined with measured baselines
      in `docs/evidence/qemu-budgets.md` (boot ≤5000 ms nilinit
      self-reported readiness vs 1074–2420 ms measured; local variance
      sampled 2026-12-12: n=5, 1017–1162 ms — see the budgets evidence;
      soak growth bounds already gate CI); tightening the readiness
      window to the budget needs CI-runner variance samples first
      (local samples recorded, deliberately not substituted;
      qemu-smoke now prints boot_ms so CI samples accumulate).
- [ ] P1-6.4 Extend `nilperf` with a real client and a frame-pacing budget.
- [ ] P1-6.5 **Hardware-presenter performance budget** (*Task ID: DSP-1,
      Priority P1, depends on P1-4.3 display rung*). ADR-0042 records the
      simulator costs (≈2 glow blends/frame; 2× SSAA ≈4× pixel work) as
      acceptable for a desktop simulator only. Before the DRM/KMS presenter
      is described as panel-ready, define and then measure on the 6T:
      damage-limited redraw only (no full composite per commit; keep the
      byte-equality gate), ambient-glow wash baked into the background
      surface instead of blended per frame, supersampling factor budgeted
      against measured memory bandwidth (off by default), presenter woken by
      the commit/eventfd signal (never timer polling), and a frame-time +
      memory budget recorded under `docs/evidence/oneplus-fajita/`.
      *Acceptance: a measured frame-time/memory log on the panel; until then
      every number stays labelled “target, not measured”.*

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
- [ ] linux-dmabuf import (or document the wl_shm-only limit). The wl_shm-only limit is documented in the maturity Wayland entry.
- [x] GPU backend ADR (ADR-0047): stay on CPU `wl_shm` compositing; Vulkan remains an explicit stub until a panel measurement or dmabuf need triggers it.
- [ ] A stock GTK/Qt client smoke test (no stock toolkit has run yet, even
      with input in place).
- [ ] Physical panel validation on the 6T, against the P1-6.5/DSP-1 presenter
      budget (damage-limited redraw, baked glow wash, SSAA budgeted) — a
      budget is a target until a panel measures it.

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
- [ ] Coverage-guided fuzzing beyond the bounded smokes (`cargo-fuzz`
      targets + weekly CI smokes landed for every parser surface);
      a continuous campaign (corpus service) and Miri remain open;
      the deterministic NilLang smoke is still not a proof.
- [ ] `.nilax` release signing: HSM/offline key, not the dev key; verify on
      install and before launch.
- [x] Alap lifecycle, state and layer boundaries documented with tests
      (ADR-0033): transition table, `HostRuntime` trait (no nilrt dependency),
      versioned atomic state store, and `alap/tests/boundaries.rs` enforcing the
      dependency direction. NilUI input/scene/render boundaries are described in
      `docs/architecture.md`; background execution and notifications remain open.
- [x] One native app end-to-end **in QEMU** (axis: Tested=`qemu`): a signed
      `.nilax` (`appcheck`, PR #66) builds with a dev key, installs with
      `nilpkg`, and runs confined (`nilos_app_t`, isolated uid) from its
      installed payload; `nilsend` additionally proves build→install→verify
      in the simulator selftest.
- [ ] One native app end-to-end **on device** (the milestone gate): build →
      sign (release path, P2-3) → `nilpkg` → `nilrt` sandbox + app broker
      (SEC-1) → UI, with a log. *Task ID: PIPE-1. Depends on SEC-1, HW bring-up.*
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
- [x] `cargo-deny` sources/licenses gates: full `cargo deny check`
      (advisories, bans, licenses, sources) in CI; every first-party
      crate declares `AGPL-3.0-or-later`. (Pre-existing clippy warnings
      were removed 2026-12-11: workspace is at zero warnings and the CI
      gate is now `-D clippy::all`.)

Acceptance: two machines produce identical artifacts (same toolchain) and a
release verifies. Effort: M.

### P2-4. Security testing and hardening

- [x] Fuzz targets: `nilprotocol` frame parser, `nilpkg` archive extraction,
      NilLang parser/VM, `nilupd` manifest, fscrypt policy parser.
      Done (`fuzz/` workspace): `nilprotocol_frame`, `nilpkg_package`,
      `nillang_source` (parse -> compile -> bounded VM run),
      `nillang_bytecode` (load -> render/dispatch), `nilupd_payload`
      (signed-manifest parse/validate/canonicalize) and
      `nilkeyd_records` (derivation-free KeyRecord/KDF-params
      validation + fscrypt policy parsing) and `shell_pin`
      (PIN-record parse/check, derivation only after bounds pass)
      targets added with bounded CI smokes
      (`.github/workflows/fuzz-smoke.yml`, weekly): all five
      wishlist surfaces now have coverage-guided smokes —
      crash-regression runs only, not continuous campaigns.
- [ ] Expand the attack harness: ptrace/user-ns, devices cgroup, network
      namespace bypass, `/proc` mounts. *Progress 2026-12-13: `userns`
      (fake-root containment) and `netbypass` (UDP/raw/new-netns must
      deliver nothing) cases added; mknod + `/proc/sys` write denials
      folded into `basics`; ptrace denial already asserted in
      `strict`. Remaining: devices-cgroup enforcement does not exist
      in nilrt yet (no eBPF attach), so no case can prove it.*
- [ ] Per-app UID allocation and lifecycle; SELinux domain per app.
- [x] Threat-model update for the new IPC daemons and the Android container.
      Addendum 2026-12-11 in `docs/threat-model.md` (typed-client daemon
      bounds, container loop/dm/binder device risks, degraded-mode
      caveats); RoT row corrected to the ADR-0039 verified-boot posture.

Acceptance: fuzzers run in CI for a bounded time with no crashes; each new
attack case fails before its fix. Effort: L.

### P2-5. Accessibility and localisation

- [x] nilsr client in the shell; announcements for focus changes,
      lockscreen and OOBE. The real shell (`shell/src/sr.rs`) announces
      every screen change (spoken title via the i18n catalog) and
      lockscreen/OOBE events (invalid/mismatched/wrong PIN, fscrypt
      lock/unlock notices) through `nilsr-client` when its `sr on`
      toggle is enabled; delivery is recorded honestly (never fake
      speech), mirroring the simulator. Playback is wired end to end:
      nilsr forwards each queued announcement to nilttsd
      (`TtsSpeak`, bounded timeouts, off-thread) — which also gives
      the simulator audible playback whenever a real nilsr+nilttsd
      pair answers on the host. (The shell has no toast widget; event
      announcements cover the transient-message sites instead.)
- [x] Screen-reader coverage test (headless) for the main flows:
      shell unit tests pin a localized title for every screen,
      disabled-reader no-attempt semantics, honest delivery records,
      and the screen-change predicate; nilsr tests drive a fake
      nilttsd over a real socket (spoken round-trip + honest absence);
      the simulator's `sr_announce_tap` test and selftest walkthrough
      (reader toggled mid-pass in all 3 palettes) cover tap flows.
- [x] Translation completeness check for bn/en: catalog test asserts
      every row has non-empty English and Bengali and no duplicate
      keys, and every screen title resolves in both locales.

Acceptance: a headless accessibility walkthrough passes. Effort: M.

---

## 7. Immediate PR queue (ordered, 2026-12-10)

Done since the original queue (PR-A–G, PR-I skeleton): IPC authorization,
ADDFD mediation, remote payloads + publisher CLI + metadata, QEMU power-cut
matrix, SELinux enforcing boot + CI gate, app domain end-to-end, UI 3.0,
6T kernel/DTB/boot-image pipeline with flashing safety.

Next, in the §3 order — each entry: Task ID · Priority · Dependencies ·
acceptance command sketch (full criteria in the workstream above):

1. **SEC-1 broker design + probe** · P0 · deps: none · app→service IPC
   (P0-1.6/P1-2.2c): ADR first, then broker + scoped `connectto` + a
   `--require-app-ipc` enforcing-boot probe, zero AVCs.
2. **SEC-2 typed clients** · P0 · deps: SEC-1 design for the app-facing
   surface · remaining daemons (P0-1.4b) + socket-activation decision
   (P0-1.5, ADR if deferred).
3. **PIPE-1 device pipeline prep** · P0/P1 · deps: SEC-1 · pivot_root
   mediation (P0-2.3), arm64 mediation (P0-2.4), release-signing path
   (P2-2/P2-3) so the *same* app binary can run on the 6T.
4. **HW-1 6T firmware/partition facts** · P1 · deps: a physical unit ·
   firmware checksums, `fastboot getvar partition-size:*`, stock-restore
   path recorded *before* any flash attempt (P1-4.4).
5. **HW-2..HW-8 bring-up ladder** · P1 · deps: HW-1 · serial → nilinit →
   display → touch → storage → battery → Wi-Fi, one log per rung (P1-4.3).
6. **DSP-1 presenter budget** · P1 · deps: HW display rung · measure
   P1-6.5 budgets on the panel (damage redraw, baked glow, SSAA, frame time).
7. **PR-H** initramfs signature verification in `nilinit` (P1-1.1–1.2) ·
   production-hardening track, after the milestone gate is in reach.
8. **PR-J** 24 h soak on a self-hosted runner + budgets (P1-6.1–6.3).

Each PR must include: code, tests, harness/CI wiring, ADR if the interface
changes, and status updates in `docs/improvement-plan.md` + `docs/maturity.toml`.

## 8. Validation matrix (run before claiming anything)

```bash
CI=true cargo test --workspace --all-targets      # fallback only on unprivileged dev hosts
python3 -m unittest discover -s build -p 'test_*.py'
python3 build/gen-maturity.py --check
bash tools/mkdocs.sh --check
bash security/selinux/build.sh --check
python3 build/gen-sbom.py --output docs/sbom.cdx.json --check
python3 build/gen-third-party.py --check
cargo run -p nilsim -- --selftest                  # 37/37, 2129 taps / 3 palettes (UI 3.0)
python3 build/check-reproducible.py --real-disk
python3 build/qemu-smoke.py
python3 build/qemu-persistence-test.py
python3 build/qemu-recovery-test.py
python3 build/fscrypt-probe.py
python3 build/selinux-probe.py --kernel ~/kbuild/selinux/bzImage --require-ready
python3 build/qemu-selinux-test.py --kernel ~/kbuild/selinux/bzImage \
    --require-zero-avc --require-domains --require-ipc --require-app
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
6. Implemented / Tested / Hardware-validated are stated separately; a PR that
   moves one axis says so and does not imply the others. Hardware claims
   require a log under `docs/evidence/`, never prose alone.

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
| SELinux device rootfs/MCS unproven | enforcing boot is QEMU-only today | offline labeling + per-app categories are explicit open tasks (P1-2.2c/SEC-1); keep the logged `onuron.selinux=off` opt-out for bring-up only, never the product default |
| App→service IPC has no broker | confined apps cannot reach services | SEC-1 design before implementation: granted permission → per-app uid acceptance → socket visibility → scoped `connectto`; default-deny |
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
