# Alap (আলাপ) — OnuronOS native application framework

`alap` is the framework layer of the native OnuronOS platform (ADR-0009):

- **Lifecycle** — `AppLifecycle`, an explicit `Created → Started ⇄ Paused →
  Resumed → Disposed` state machine with typed errors, a bounded transition log
  and a `HostRuntime` trait for OS notification (ADR-0033).
- **State** — a reactive `StateStore`/`State<T>` with a versioned, deterministic
  on-disk record (`save`/`restore`, atomic write, owner-only mode).
- **Component graph** — the declarative widget tree (`Text`, `Button`, `Column`,
  `Row`, `Image`, `TextField`, `Scroll`, `Spacer`, `Switch`, `Checkbox`,
  `Progress`, `Dialog`, `List`).
- **Router** — a bounded screen stack (32 entries) with push/pop/replace.
- **Runtime** — `AlapApp`, which owns state, router, lifecycle and named event
  handlers.
- **Service contracts** — typed `TelephonyService`, `NetworkService` and
  `PowerService` traits with no host implementation in this crate.

## Canonical status

**This crate is the canonical Alap implementation in this repository.** There is
no `nilLang/pkg/alap` (Go) package here, and no such path is referenced by any
build, test or workflow. Earlier revisions of this README described this crate
as a "mirror" of that package; that claim was stale and is removed.

If Alap is ever ported to another language, that port must name its own
repository and be treated as a port of this crate — the API, lifecycle and
persistence contracts documented here (and in ADR-0033) are the source of truth
for OnuronOS.

## Boundaries

`alap` is a leaf crate. It may be depended on by the language runtime
(`nillang`), the widget model (`nilui`) and apps; it must **not** depend on
`nilui`, `nilui-gpu`, `nilshell`, `nilrt`, `nilpkg` or `nillang`. The
host/OS side is reached through traits (`HostRuntime`, the service traits), not
through those crates. `tests/boundaries.rs` enforces this against the manifests,
and `docs/architecture.md` §4 states the rule for every layer.

## Maturity

Functional prototype: the lifecycle, state, router and component graph are
implemented and unit-tested. Still absent: real background execution (the
`Paused` state is bookkeeping; process suspension is `nilrt`'s job), a host
wiring in `nilshell`/`nilsim`, notification delivery, and permission prompt UI.
See ADR-0033 for the exact list.

## Tests

```sh
cargo test -p alap
cargo clippy -p alap --all-targets
```
