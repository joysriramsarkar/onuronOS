# ADR-0044 — App→service broker: granted permission, per-app uid grant, socket visibility

- **Status:** accepted
- **Date:** 2026-12-10
- **Owning layer:** `runtime/nilrt` (launcher/broker decisions) +
  `runtime/nilsd` (grant enforcement at accept) + SELinux app domain.
  No new daemon (the maintainer freeze on new daemons applies).
- **Builds on:** ADR-0014 (NilLang capability table), ADR-0022 (path
  mediation), ADR-0041 (SELinux enforcing boot, app domain), plan P0-1.6/SEC-1.

## Context

A confined `.nilax` app ran in `nilos_app_t` (PR #66) but could not talk to
any system service: the sandbox case for rootfs apps has no `/run` view, and
`etc/nilos/ipc-policy.toml` authorises uids 0/1000 — not the per-app uid
(10 000–29 999) the launcher assigns. The shell is a confined client
(`nilshell_t` → powerd/netd/nilbus/notifyd, proven at boot); apps had no
equivalent path. Three independent facts blocked it, and each needs its own
fix rather than one bypass:

1. **Visibility** — the socket must exist inside the sandbox.
2. **Authorization** — the daemon must accept the per-app uid *for that app
   launch*, not for the uid range in general.
3. **MAC** — SELinux must permit the app domain to `connectto` the service.

A fourth, hidden blocker appeared only in testing: PID 1's umask 077 makes
bound sockets and run dirs 0700 root, so any non-root client got EACCES at
`connect()` before peer-credential checks could run. Filesystem mode was
silently acting as the authorization layer, contradicting the C1 design
(SO_PEERCRED is the gate).

## Decision

**The launcher is the broker.** No new daemon:

1. **Permission → socket table** (`nilrt::permissions::SERVICE_SOCKETS`):
   one row per permission-gated socket. First row: `power.read` →
   `powerd` at `/run/onuron/power.sock`. `power.read` joins nilpkg's
   `ALLOWED_PERMISSIONS`, so a signed manifest can *request* it; only the
   launcher's granted set (from the permission broker/user decision) counts.
2. **Grant issuance** (`lifecycle::issue_app_broker_grants`): for each
   granted broker permission, the root launcher writes
   `/run/nilos/app-grants/<uid>.grant` (dir 0700, file 0600, lines
   `service=<name>`) before exec and revokes exactly those services when the
   launch ends (`BrokerGrantGuard`; attached to `SandboxedChild` for
   background launches, revoked after reap). Failure to issue a requested
   grant fails the launch — never "run and hope".
3. **Enforcement at accept** (`nilsd::auth`): static policy first, then the
   grant file for the kernel-attested (`SO_PEERCRED`) uid + exact service
   name. Owner must be root or the daemon's euid. A grant for `powerd`
   implies nothing for `netd`; a stale file for yesterday's uid grants
   nothing to today's app unless a launcher issued it.
4. **Visibility**: no-rootfs launches bind-mount the socket onto itself
   (best-effort); `pivot_root` launches bind it into the rootfs *before*
   the pivot (`setup_rootfs`). No permission ⇒ no mount ⇒ ENOENT.
5. **DAC mode is not authorization**: bound sockets and run dirs are made
   connectable (`nilsd::make_socket_connectable`: socket `|0666`, parent
   `|0755`, skipped when already sufficient to avoid stray SELinux AVCs;
   PID 1 pre-creates run dirs 0755). Peer-cred + SELinux remain the gates.
6. **SELinux** (`25-app-domain.cil`): `nilos_app_t → powerd_t connectto`,
   own-socket create/connect, tmpfs/nilos_run traversal, and `mounton` on
   `sock_file` (added to the class in `00-base.cil`). This is deliberately
   domain-coarse: every `nilos_app_t` app may *connect*, but only a
   grant-holding uid is *answered*. Per-app SELinux domains/MCS would
   tighten this to per-app and are future work, recorded as such below.

## Consequences

- App→service access is now a **table row + policy row + grant**, each
  reviewable. Adding `notify.post`, `net.state`, … is copying the powerd
  row through the same three layers — and each addition is a security
  decision that must land all three together.
- The permission *request* (manifest) vs *grant* (launcher set) split is the
  whole model: the probe proves both halves — the same installed app with
  `power.read` granted gets a framed answer from powerd; with an empty
  granted set it is denied at the daemon (`[nilsd:auth] denied: uid 18441…`)
  and the client reports unreachable honestly.
- Stale grants: if the *launcher* is killed, its grant file survives until
  reboot (tmpfs `/run`) or until a later launch of the same uid overwrites/
  revokes it. The uid is free for reuse by the allocator, so a stale grant
  could in principle bless a later app with the same uid. Mitigations today:
  deterministic per-app uid derivation means the same uid ⇒ same app in the
  probe/launcher allocator; the file names only services (not data). The
  robust fix (grant age bound in nilsd + boot-time sweep in nilinit) landed
  with the amendment below the same day; it is no longer merely recorded.
- Socket modes are now world-connectable on every daemon socket. Anyone who
  can reach the path can *connect*; only authorised peers get *served*
  (peer-cred → policy/grant, SELinux → domain). This matches the C1 design
  and D-Bus practice, and is stated here so nobody re-tightens DAC as a
  substitute for authorization.

## Validation path

- Unit: `nilsd::auth` grant tests (exact uid+service only), nilrt
  `broker_sockets_for`, lifecycle issue/revoke test, sandbox mount-plan
  tests.
- Boot gate: `build/qemu-selinux-test.py --require-app-ipc` (CI
  `selinux-enforcing.yml`) — granted launch prints
  `APP POWER: ok …`, ungranted prints `APP POWER: denied …` with the
  daemon-side `[nilsd:auth] denied` line, zero AVCs.
- Not proven: rootfs-mode visibility on a real pivot_root app (plan +
  pre-pivot bind implemented, boot-probed only in no-rootfs mode), any
  service besides powerd, per-app SELinux domains, grant expiry.

## Amendment 2026-12-10 — second slice, read-only message sets, grant bounds

- **Second row:** `network.state` → `netd` at `/run/onuron/net.sock`
  (same three layers: `SERVICE_SOCKETS` row, nilpkg `ALLOWED_PERMISSIONS`,
  `nilos_app_t → netd_t connectto`). The boot gate now proves both rows:
  granted prints `APP POWER: ok` *and* `APP NET: ok`; ungranted prints both
  `denied` lines, still zero AVCs.
- **Read-only message sets (correction to the first slice):** a
  connection-level grant silently reached more than the named read — a
  `power.read` app could acquire/release wakelocks, and a `network.state`
  app could scan nearby wifi networks. `nilsd` now reports *which* layer
  admitted a peer (`AuthorizationBasis`); powerd and netd restrict
  broker-granted peers to Ping/status and their one state query
  (`PowerGetBattery` / `NetGetState`), returning `ErrorResponse` for
  wakelock control and wifi scans. Static-policy clients (root, shell)
  keep the full message set. Unit-tested in both daemons.
- **Grant bounds (the stale-grant follow-up above, implemented):** nilsd
  refuses grant files older than 24 h (`MAX_APP_GRANT_AGE_SECS`, mtime-based;
  the launcher rewrites at every launch), bounding what a dead launcher
  leaves behind in-boot; nilinit sweeps `/run/nilos/app-grants/*.grant` at
  boot before any service starts, so a persisted `/run` cannot carry grants
  across boots. The deterministic-uid argument now stands as a third,
  redundant layer rather than the only mitigation.

## Amendment 2026-12-10 (2) — third slice: `notify.post`, daemon-side attribution

- **Third row:** `notify.post` → `notifyd` at `/run/nilos/notify.sock`
  (same three layers; SELinux target is the `notifyd_sock_t` socket type,
  since PID 1's activation listener is setsockcreate-labelled). Unlike
  the first two rows this permission is a *write*, so it needed one more
  mechanism than connection admission:
- **Attribution:** notifyd's legacy protocol lets the client assert any
  `app` name — an app posting as "system" would be a spoof. For
  broker-granted peers the daemon now overrides the claimed app with the
  `app_id` the root launcher wrote into the peer's grant file, keyed by
  the kernel-attested uid (`nilsd::IpcPolicy::app_grant_app_id`), falling
  back to `uid:<uid>` if a grant file somehow lacks an app_id.
  Static-policy clients (shell/root) keep their asserted identity.
- The app-side client is strict: `nilnotify::try_post` is socket-only
  (never writes the local store itself, unlike `post`) and succeeds only
  on the daemon's `OK` reply, so a broker denial cannot forge a stored
  notification. Fields containing the protocol delimiters (`|`, newline)
  are refused client-side before sending.
- Boot gate: granted launch posts while claiming "system"; the gate
  asserts notifyd's banner shows `[org.onuron.appcheck]` exactly once
  (attribution won, denied launch posted nothing), still zero AVCs.

## Amendment 2026-12-12 (3) — fourth slice: `dns.resolve`, read-only

- **Fourth row:** `dns.resolve` → `dnsd` at `/run/nilos/dns.sock`
  (same three layers; SELinux target `dnsd_t`, the self-bound daemon
  domain). Read-only like the first two rows: broker peers may
  `DnsResolve`/`DnsStats` but `DnsInsertCache` is refused daemon-side
  — an app must not poison the shared resolver cache other clients
  trust. This row also lands the reusable basis-aware serve path
  (`nilsd::ipc::serve_for`, handler receives `(frame, is_broker_peer)`)
  so future rows no longer copy powerd/netd's hand-rolled accept
  loops; `serve`/`serve_with_policy` delegate to it unchanged.

## Amendment 2026-12-13 (4) — fifth slice: `media.read`, read-only

- **Fifth row:** `media.read` → `mediad` at `/run/nilos/media.sock`
  (same three layers; SELinux target `mediad_t`, the self-bound
  daemon domain). Read-only: broker peers may `MediaQuery` /
  `MediaStats` but `MediaRescan` is refused daemon-side — a rescan
  rewrites the shared catalog index other clients trust.

## Amendment 2026-12-13 (5) — sixth slice: `perf.read`, aggregates only

- **Sixth row:** `perf.read` → `nilperf` at `/run/nilos/perf.sock`
  (same three layers; SELinux target `nilperf_t`). Privacy-scoped
  read: the snapshot's `recent_launches` names other apps and when
  they ran (usage telemetry), so broker peers receive aggregates
  only — CPU load and frame pacing — with the launch history
  stripped daemon-side; `PerfRecordLaunch`/`PerfRecordFrame` are
  refused outright (an app must not spoof metrics). This is why
  perf is brokerable while telephony/Bluetooth state is not: the
  sensitive field is separable, and what remains carries no app
  identity.
