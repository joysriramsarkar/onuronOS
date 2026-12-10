# ADR-0045 — Socket activation: nine activated, the rest deliberately always-on

- **Status:** accepted
- **Date:** 2026-12-10
- **Owning layer:** `etc/nilos/services.toml` supervision + `runtime/nilsd`
  listener helpers + SELinux socket labels.
- **Closes:** plan P0-1.5 (decision recorded; conversions remain future work).

## Context

Nine services are socket-activated (PID 1 binds a `setsockcreate`-labelled
listener, passes the fd, daemon answers via `first_listener_or_bind`):
inputd, telephonyd, camerad, btd, nilupd, notifyd, nilimed, nilttsd,
nilandroidd. The remaining supervised daemons — including clipd, authd,
backupd, dnsd, mediad, nilsr, nilstore, niltrace — are `restart = "always"`
and bind their own sockets at start. P0-1.5 asked for a decision per daemon
instead of this split being accidental.

## Decision

1. **Keep the nine activated.** Their listeners are labelled, the boot gate
   proves Ping/Pong through the real activation path, and they are the
   lazily-needed, occasionally-used services where activation pays.
2. **Keep the rest always-on for now.** These daemons are either (a) needed
   during early boot or continuously by the shell (auth/clipboard/audio/
   power-adjacent paths), (b) tiny framed-protocol servers whose bind cost
   is trivial, or (c) not yet exercised by a client that would benefit from
   lazy start. Converting them means: `socket_activation` + `socket_label`
   in services.toml, a PID 1 listener type in policy, `first_listener_or_bind`
   adoption, and boot-gate coverage — four coordinated changes per daemon
   with no user-visible benefit until a client actually wants lazy start.
3. **Conversion criteria** (any one triggers a per-daemon conversion PR):
   measured boot/startup cost attributable to the daemon; a client pattern
   that wants on-demand start (e.g. diagnostics/trace tools); or a security
   review asking to shrink the always-running surface. Until then, always-on
   is the recorded decision, not an oversight.
4. **Invariants regardless of mode:** every socket goes through
   `nilsd::ipc::serve*`/`authorize_stream` with a policy entry (C1); every
   daemon is in `SHIPPED_BINS` + `services.toml` (packaging test); readiness
   is via `notify_ready` markers, so supervision never assumes a socket
   exists just because the process does.

## Consequences

- `services.toml` remains the honest inventory: `socket_activation` present
  ⇔ PID 1 binds the listener (labelled); absent ⇔ daemon binds itself.
  The two modes are distinguishable by inspection, which the SELinux gate
  relies on (it connects to the nine activated sockets explicitly).
- RSS cost of the always-on set is accepted and bounded by the soak gate;
  if the 24 h soak or boot budgets (P1-6) indict a daemon, criterion 3
  converts it first.

## Validation path

- `build/test_mkinitramfs.py` (supervised ⊆ shipped), policy tests (every
  service has domain/exec/file_context/socket_label where activated),
  enforcing-boot gate (`--require-domains --require-ipc`).
