# ADR-0033: Alap Lifecycle and State-Persistence Contract

## Status
Accepted (2026-12-08)

## Context

`alap` is the native application framework (ADR-0009): it owns the lifecycle
hooks, the reactive state store, the screen router and the declarative component
graph. Before this decision:

- `LifecycleState` had four states (`Uninitialized`, `Running`, `Paused`,
  `Disposed`) and every transition was an `if` guard that silently did nothing
  when it did not match. `start()` twice, `resume()` before `start()`,
  `pause()` while paused and `dispose()` twice all "succeeded" by returning
  `()` — the caller could not tell a legal transition from a no-op, and a
  diagnostic had no record of what happened.
- There was no persistence contract at all: `StateStore` was in-memory only,
  and an app that needed to survive a restart had to invent its own file format.
- There was no OS boundary. An app that wanted to react to going to the
  background would have had to call `nilrt` (or the shell) from framework code,
  which inverts the dependency direction of `docs/architecture.md` §4.

## Decision

### 1. Lifecycle is an explicit state machine

```
Created ──start──▶ Started ──pause──▶ Paused ──resume──▶ Resumed
   │                  │                  │                  │
   │                  └──────pause───────────────────────────┘
   │                                     │                  │
   └───────────────dispose───────────────┴──────dispose─────┘
                                         ▼
                                      Disposed (terminal)
```

| From | Event | To | App callback | Host notification |
| --- | --- | --- | --- | --- |
| `Created` | `start` | `Started` | `on_init` | `foreground` |
| `Created` | `dispose` | `Disposed` | `on_dispose` | `exit` |
| `Started` | `pause` | `Paused` | `on_pause` | `background` |
| `Started` | `dispose` | `Disposed` | `on_dispose` | `exit` |
| `Paused` | `resume` | `Resumed` | `on_resume` | `foreground` |
| `Paused` | `dispose` | `Disposed` | `on_dispose` | `exit` |
| `Resumed` | `pause` | `Paused` | `on_pause` | `background` |
| `Resumed` | `dispose` | `Disposed` | `on_dispose` | `exit` |
| any other pair | — | unchanged | **none** | **none** |

`Started` and `Resumed` are deliberately distinct: the first foreground entry
and a return from background have different provenance, and `on_resume` must
not run on initial launch.

Each method returns `Result<Transition, LifecycleError>`:

- `LifecycleError { from, event }` names exactly which request the table
  rejected; its `Display` is `illegal Alap lifecycle transition: pause from
  state 'created'`.
- A rejected request changes **no** state, appends **no** history entry, runs
  **no** callback and notifies the host **not at all**. This is the property
  tests pin; "silently ignore" is not an option.
- `dispose` is legal from every non-terminal state but only once. After the
  dispose callbacks run, all callback vectors are cleared, so a second dispose
  (and any later registration) cannot fire anything.

Provenance and diagnostics:

```rust
pub struct Transition { pub sequence: u64, pub from: LifecycleState,
                        pub event: LifecycleEvent, pub to: LifecycleState }
pub struct LifecycleSnapshot { pub state: LifecycleState, pub sequence: u64,
                               pub last_transition: Option<Transition> }
```

`state_sequence()` is the sequence number of the transition that produced the
current state (0 means still `Created`). `history()` returns the last
`HISTORY_CAPACITY = 32` transitions, oldest first; the sequence counter itself
is unbounded, so truncation is visible rather than silent.

### 2. Host boundary is a trait, not a call

```rust
pub trait HostRuntime: Send {
    fn foreground(&mut self) {}
    fn background(&mut self) {}
    fn exit(&mut self) {}
}
pub struct NoopHostRuntime;          // default, used by tests
impl AppLifecycle { pub fn with_host<H: HostRuntime + 'static>(host: H) -> Self; }
```

`alap` never calls `nilrt`, `nilshell` or any service crate. The host attaches
an implementation (`AppLifecycle::with_host`, `AlapApp::with_host`) and maps the
notifications to its own policy: show/hide a surface, suspend timers, send the
app to the process background helper (`nilrt`, ADR-0020), or exit the process.
Notifications run only after a legal transition, so a host cannot be asked to
suspend or exit because a stale call was rejected.

### 3. State persistence is a versioned record

`StateStore::save(path)` writes, `StateStore::restore(path)` reads:

```json
{
  "format": "onuron.alap.state",
  "version": 1,
  "entries": [
    { "id": 1, "value": 42 },
    { "id": 2, "value": "Onuron" }
  ]
}
```

- **Deterministic.** `entries` is an array sorted by ascending `StateId`, never
  a map; `serde_json::Value::Object` is a BTreeMap, so identical state produces
  identical bytes (pretty-printed, trailing newline included).
- **Atomic.** The record is written to a unique temp file in the same
  directory (`create_new`, mode `0600` on Unix), `fsync`ed, renamed over the
  target, then the directory is `fsync`ed. A reader therefore sees the previous
  complete record or the new one — never a torn file — and a failed write leaves
  the old record and no temp residue.
- **Owner-only.** The file is created with mode `0600`; replacing an existing
  record reapplies the mode instead of inheriting the process umask.
- **Versioned, fail closed.** The format marker and exactly version `1` are
  required. A newer (or unknown) version returns
  `StateError::UnsupportedVersion { found, supported }`; a different format
  returns `WrongFormat`; unparsable JSON or non-UTF-8 returns `Corrupt`. None of
  these reset the store: the in-memory values are untouched.
- **All-or-nothing apply.** `restore` validates the whole record before
  mutating anything. Duplicate ids (`DuplicateState`) and ids the store does not
  know (`UnknownState { ids }`) are errors, not silently dropped state. Cells
  that exist in the store but not in the record (state added by a newer app
  build) are left at their current value and counted in
  `RestoreReport { restored, untouched }`.
- Restored values flow through the normal invalidation path, so a UI sees the
  change (`is_dirty`/`flush_dirty`/`invalidation_count`).

Because ids are positional (`create_state` assigns 1, 2, … in creation order),
an app must create its states in a stable order to restore a saved record. This
is documented on `create_state` and enforced by the `UnknownState` error rather
than papered over.

## Alternatives considered

- **Keep the no-op guards and return `bool`.** Rejected: a bool cannot say
  which transition was rejected, and callers still cannot distinguish success
  from "did nothing".
- **Make `pause`/`resume` idempotent.** Rejected for `start`/`dispose` (whose
  callbacks must run once) and inconsistent for the rest; an explicit error is
  cheaper to debug than a silent no-op.
- **Typed `State<T>` persistence via per-type files.** Rejected: the store is
  already a JSON value map; one record keeps atomic replace and version checks
  in one place.
- **Write in place with a lock file.** Rejected: a crash mid-write leaves a
  truncated record; temp+rename is the only simple scheme where a reader can
  never observe a torn file.
- **Let `alap` depend on `nilrt` to get real pause/exit.** Rejected: it inverts
  `docs/architecture.md` §4 and makes the framework untestable on the host.

## Consequences

- A caller that ignored the old return value (`()`), must handle the error or
  `unwrap` it. In-tree callers are tests only (`alap/src/lib.rs`); no other crate
  drives `AppLifecycle` today, so nothing silently swallowed a newly-failing
  transition.
- The lifecycle contract and the file format are now versioned API. Changing
  either requires a new ADR or a new record version with a migration.
- Persistence is explicit: nothing saves automatically on pause. The host (or
  app) calls `save_state`/`store.save` at the points it chooses; a crash without
  a save loses the unsaved changes, which is honest.
- No encryption is added at this layer. At-rest protection is filesystem-level
  (`nilkeyd` fscrypt, ADR-0019); `alap` does not invent its own crypto.

## Validation

`cargo test -p alap` (and `cargo clippy -p alap --all-targets`):

- `lifecycle::tests::legal_transition_table_is_exact` — all 5×4 state/event
  pairs agree with the table above.
- `legal_path_records_every_transition_and_runs_each_callback_once` — callback
  counts `init=1, dispose=1, pause/resume per transition`, history and host
  notifications in order.
- `illegal_transitions_are_reported_and_run_nothing` — 12 illegal pairs; state,
  history, callbacks and host log all unchanged.
- `dispose_runs_once_and_clears_callbacks` — second dispose errors; hooks
  registered after dispose never fire.
- `history_is_bounded_but_sequence_keeps_counting`.
- `state::tests` — round-trip, deterministic bytes, version guard, corrupt file,
  wrong format, duplicate/unknown ids, newer cells untouched, reader never sees a
  torn record under 200 concurrent rewrites, mode `0600` before and after a
  rewrite.
- `tests/boundaries.rs` — `alap` depends on no presentation/shell/execution/
  distribution crate and no workspace path; `runtime/nilui` does not depend on
  the shell.

## What is still absent (and must not be claimed)

- **Real background execution.** `Paused` is lifecycle bookkeeping. `alap` does
  not suspend the process, freeze timers or hand the app to
  `nilrt`'s background helper (ADR-0020); that wiring needs a host that owns
  process control.
- **A product host implementation.** Nothing in `nilshell`/`nilsim` attaches a
  `HostRuntime` yet; the default is `NoopHostRuntime`. Wiring the shell's
  focus/back/screen-off events to `start`/`pause`/`resume`/`dispose` is a
  follow-up, behind the trait.
- **Notifications.** `alap` has no dependency on `nilnotify` and no
  post/update/cancel API; apps cannot raise a notification through the
  framework.
- **Permission prompts.** Capabilities come from the signed manifest and are
  mediated by `nilrt` (ADR-0022). There is no runtime "ask the user" flow, no
  framework API to request a capability at use time, and no UI to present it.
- **Automatic save/restore.** No save on pause, no restore on resume, no
  migration for an incompatible record (only rejection).
- **Transitions driven by the OS.** Only explicit calls move the state machine;
  there is no signal handler, timer or watcher inside `alap`.
