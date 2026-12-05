# ADR-0015: NilSend Packaging, Matrix Session, and Non-Blocking Terminal Work

## Status
Accepted

## Context

ADR-0014 gave NilLang apps a declared, host-granted native capability and
`apps/nilsend/src/main.nil` became its first user. Three gaps remained before
it behaves like an app rather than a demo:

1. The app only ran from source. Real native apps are signed `.nilax`
   packages installed by `nilpkg` and located by `nilrt`.
2. Every send needed a pasted access token. A phone app needs a login and a
   remembered session.
3. A Matrix request can take up to the network timeout. Running it on the UI
   thread freezes the whole shell (the browser already learned this lesson).

## Decision

### 1. Packaging is real, the development key is not
`nilsend build` compiles the embedded `.nil` source to NilLang bytecode and
packs a signed `.nilax` with `nilpkg::pack_package`. `nilsend install` runs
`nilpkg::install_local` + `nilpkg::verify_installed`; `nilsend run` (and the
default send, when the app is installed) locates the executable with
`nilrt::lifecycle::resolve_executable`, re-verifies the package, and grants
exactly `manifest.permissions`.

The signing key is a **development** key under `<storage>/var/keys/`
(`nilpkg-dev.key`, public half in `keys/trusted/developer.pub`). It proves the
pipeline and nothing about publisher identity: it is not a release trust anchor
and must not be distributed.

### 2. Permissions come from the signed manifest
The app cannot grant itself anything. The VM receives `manifest.permissions`, so
a package that omits `network` fails with `CapabilityDenied` even if the
host has a binding. (The in-tree source path grants `network` explicitly, which
is why `install` is the more trustworthy mode.)

### 3. Session is a file, treated like a cookie store
`POST /_matrix/client/v3/login` (password) returns an access token. The
`nilmsg::Session` (homeserver, token, user id, device id, last room) is stored
at `<storage>/etc/nilmsg-session.json` with owner-only permissions
(`0600` on Unix) and removed by `nilsend logout`. It is **not encrypted** — the
same trade-off as a browser's cookie jar — and it must never be logged: the
terminal prints the user id, never the token.

Credential precedence: saved session → `ONURON_MATRIX_*` environment.
Room precedence: command line → session's last room → `ONURON_MATRIX_ROOM`.

### 4. Network work never runs on the UI thread
`nilsend login|rooms|<send>` returns immediately with an acknowledgement line
and a channel; the worker thread performs the request; the frame loop drains
finished jobs into the terminal (`SimState::poll_nilsend_jobs`). The headless
`--terminal-cmd` waits for the job explicitly so its printed output is complete.

## Alternatives considered

- **Keep running from source only.** Rejected: it bypasses signature and
  manifest permissions, which is exactly the boundary the platform claims.
- **Reuse the release signing key for the demo.** Rejected: a demo key in a
  simulator would quietly become a trusted publisher.
- **Store the token in `prefs.json`.** Rejected: prefs are broad app state and
  not permission-restricted.
- **Block the UI thread with a shorter timeout.** Rejected: still a freeze, and
  it hides slow networks instead of reporting them.
- **Spawn `nilc run` via `nilrt::launch_installed` for the terminal.** Rejected
  for now: the child inherits the console, so output would not appear in the
  in-app terminal. The in-process path applies the same signature/permission
  gate; kernel isolation is listed as a gap below.

## Consequences

- `nilsend` has a complete local lifecycle: build → sign → install → verify →
  run, with the installed bytes being what executes.
- A failed login, a missing session, a revoked capability and a rejected
  destination each have distinct, honest terminal output.
- The simulator host still runs the VM **in-process**: nilrt's namespace/
  seccomp sandbox is a Linux launch path and is not applied here. On device,
  `nilrt` must own the process; until then this is `nilsim`'s limitation, not a
  property of the app.
- No E2EE, no room-name lookup (ids only), no token refresh, no SSO.

## Validation

- `nilsim` tests: full lifecycle (build → install → verify → run against a
  loopback homeserver), destination refusal, honest unconfigured error,
  session-less `rooms` answering immediately.
- `nilmsg` tests: login request/response, wrong password explanation,
  `joined_rooms` parsing, session round-trip with `0600` on Unix, send body.
- `nilsim --selftest`: the build → install → verify chain plus the existing
  "failures are honest" check.
