# ADR-0014: NilLang Native Capabilities (`@Native`) and the First Host Binding

## Status
Accepted

## Context

NilLang is the native application language (ADR-0005). Its runtime
(`runtime/nillang`) executes a UI-oriented subset: a parser, a JSON bytecode
container, a small VM, state, scene rendering and event dispatch.

The VM has **no ambient I/O**. That is deliberate — a `.nil` app must never be
able to open a socket, read a file or touch a device on its own, because the
whole point of `nilrt` + NilHAL + versioned services is that hardware and
privileged operations sit behind a host boundary.

But "no I/O at all" is also useless: apps need to *ask* for things. Two pieces
of the platform disagree on how that asking works:

- `NilVM::invoke_host_call(op, arg)` maps an operation name to a capability and
  then answered `network:ok:<arg>` — a fabricated success. That is exactly the
  kind of pretend behaviour the project forbids.
- `NilVM::with_capabilities(...)` and `granted_capabilities` already model
  per-app permission grants lowered from the package manifest, but nothing
  real is wired to them.

The immediate need is a native app that sends a message through an open
protocol (Matrix), written in NilLang, running in the simulator terminal.

## Decision

1. **Declared host operations.** A NilLang app declares what it wants:

   ```nil
   @Native send = "matrix.send" (room, text) -> status
   ```

   - `send` is the local name.
   - `matrix.send` is the host operation name.
   - `(room, text)` are **state variable names** whose values are passed, in
     order.
   - `-> status` names the state variable that receives the result *or* the
     failure reason. It is optional (fire-and-forget).

   The declaration is part of the AST and therefore part of the bytecode, so a
   host can enumerate an app's asks (`NilVM::native_decls`) before granting
   anything.

2. **Host-owned registry.** The host registers concrete bindings:
   `NativeRegistry::register("matrix.send", handler)`. There is no default
   binding for anything: an operation that is not registered fails with
   `NoNativeBinding`. `invoke_host_call` no longer fabricates network/audio/
   camera success.

3. **Two-key authorization.** A call runs only if *both* hold:
   - the app declares the operation (`@Native`), and
   - the required capability is granted (`network` for `net.*`, `http.*`,
     `matrix.*` and `fetch`).

   Failure is written into the declared result state variable so the UI can
   show it, and returned as `Err`.

4. **Destination is host policy, not app policy.** The first binding,
   `matrix.send`, posts only to the room the host is configured for. An app
   that names a different room gets `DestinationDenied`. A `.nil` app therefore
   cannot use the host's access token to post somewhere else.

5. **First implementation.** `runtime/nilmsg` is a minimal Matrix
   client-server sender (`PUT /_matrix/client/v3/rooms/{roomId}/send/
   m.room.message/{txnId}` with `Authorization: Bearer …`).
   `apps/nilsend/src/main.nil` is the app; the simulator terminal command
   `nilsend` loads it, grants `network`, binds `matrix.send`, and runs it.

## Alternatives considered

- **Give the VM a generic `http` builtin.** Rejected: every app would hold a
  general network primitive, and URL/host policy would live in application code.
- **Implement messaging only in Rust and label the `.nil` file "illustrative".**
  Rejected: the user-facing request is a NilLang app; the runtime can carry the
  declaration honestly, so it should.
- **Full sandboxed native ABI (dlopen/FFI) now.** Rejected for this step: it
  needs per-app UIDs, signature enforcement and a real `nilrt` launch path
  first. `@Native` is the smallest boundary that is still one-way (app declares,
  host decides).

## Consequences

- NilLang gains its first real host boundary without gaining ambient authority.
- Bytecode stays backward compatible: the new `natives` field is
  `#[serde(default)]`, so packages compiled before this change still load.
- A host must do work to make a declared operation real; an unbound operation
  fails loudly instead of pretending.
- The registry is in-process. Per-app UID/signature enforcement at launch is
  still `nilrt`'s job and is **not** implemented for this path yet.

## Validation

- `runtime/nillang`: parse/bytecode round-trip of `@Native`; granted call passes
  state and stores the result; missing capability → `CapabilityDenied`;
  missing binding → `NoNativeBinding`; unknown operation rejected.
- `runtime/nilmsg`: real loopback HTTP server asserts the PUT path (room id
  percent-encoded), the bearer token, the `m.text` JSON body, and that a 403 is
  reported with the server's reason.
- `nilsim`: `nilsend` runs the embedded `.nil` source through the VM against a
  loopback homeserver, refuses an unconfigured host, and refuses a different
  destination room.

## Not covered

- `.nilax` packaging/signing of NilSend, launch through `nilrt`, and per-app
  network policy from the manifest.
- Matrix login, room membership, E2EE, threading and attachments.
- Any operation other than `matrix.send` having a binding.

## Addendum: the capability matrix is data

The original decision described the operation → permission mapping in prose,
and the VM held a second copy in a `match`. That mapping is now one table,
`runtime/nillang/src/capabilities.rs`, and the VM delegates to it
(`NilVM::required_capability_for_host_op` is a thin wrapper). There is no
second prefix list.

An operation is trimmed, then matched against **exact** rows first and
**prefix** rows second. That ordering is load-bearing: `db.read` and
`storage.read` are read-only even though `db.` and `storage.` are write
prefixes.

| Operation | Match | Permission | Allowed callers |
|---|---|---|---|
| `net.` | prefix | `network` | `Native` |
| `http.` | prefix | `network` | `Native` |
| `matrix.` | prefix | `network` | `Native` |
| `fetch` | exact | `network` | `Native` |
| `db.read` | exact | `storage.read` | `Native`, `PersistentState` |
| `storage.read` | exact | `storage.read` | `Native`, `PersistentState` |
| `db.` | prefix | `storage.write` | `Native`, `LegacyHostCall`, `PersistentState` |
| `storage.` | prefix | `storage.write` | `Native`, `LegacyHostCall`, `PersistentState` |
| `persist` | exact | `storage.write` | `Native`, `LegacyHostCall`, `PersistentState` |
| `audio.` | prefix | `audio` | `Native` |
| `std.audio.` | prefix | `audio` | `Native` |
| `camera.` | prefix | `camera` | `Native` |
| `location.` | prefix | `location` | `Native` |

`Native` is a declared `@Native` operation run through
`NilVM::invoke_native`; `LegacyHostCall` is the pre-`@Native`
`invoke_host_call` path, which only has a real implementation for storage
writes and answers `NoNativeBinding` for everything else; `PersistentState`
names `save_persistent_state`/`load_persistent_state`, which check the
permission directly rather than naming an operation. `nilc capabilities`
prints this table, and `nilc capabilities --json` prints
`{"permissions": [...], "operations": [...]}` with stable ordering.

The matrix reproduces the previous `match` exactly; a table-driven test pins
every old decision (including `storage.read.all` being a *write* and `net`
being unknown). `runtime/nillang/tests/capability_matrix.rs` scans every
`@Native` in `apps/*/src/main.nil`, fails when an operation has no row, and
requires the app's `manifest.json` to declare the resulting permission. That is
why `apps/nilsend/manifest.json` exists and why `nilsim` builds the package
from it instead of a hard-coded `vec!["network"]`: the declaration and the grant
now have one source each.

Still not covered: there is no per-app UID/signature check at the VM boundary
(that remains `nilrt`'s job), and the table only constrains *names*; a host can
still register a binding for an operation it should not offer. The two-key rule
(declared + granted) is unchanged.

## Addendum: deterministic fuzz smoke, not a proof

`runtime/nillang/tests/fuzz_smoke.rs` is a **smoke test**. It uses a fixed
xorshift PRNG with five fixed seeds and no wall-clock or OS randomness:

- 2,000 parser inputs (random UTF-8 byte streams and random token streams);
- 300 generated programs / 900 handler dispatches (nested `while`, `if`,
  `let`, `break`/`continue`, user calls including unbounded recursion, native
  declarations);
- 500 byte mutations of a compiled package plus 200 random byte blobs fed to
  the loader.

The assertion is the safety contract only: no panic, no hang, and either
success or a *typed* error. The statement budget bounds execution. A bytecode
mutant that loads is exercised through `native_decls`, `render_scene`,
`to_alap_component` and its handlers.

This is not coverage-guided fuzzing, it does not learn from failures, and it
does not replace a `cargo-fuzz`/libFuzzer target. Adding that target (and a
corpus) is a follow-up; no fuzzing crate is added by this decision, matching
the no-new-crates constraint. Thousands of cases, not millions.

The fixed corpus does reach the arithmetic failure path and several typed-error
families; the string ceiling is covered by a direct VM test. Two real defects
surfaced while writing the generator and are fixed here:

- **Integer overflow panicked in debug builds.** `i64::MAX + 1`,
  `i64::MIN * -1`, `i64::MIN / -1`, `i64::MIN % -1` and unary `-i64::MIN`
  reached unchecked Rust arithmetic. They now return
  `Overflow: integer arithmetic overflow in '<op>'`.
- **String concatenation could exhaust memory.** `s = s + s` inside a loop
  doubles the value each step and the statement budget does not bound bytes.
  `+`, `upper` and `lower` now refuse a computed string over
  `MAX_VALUE_BYTES` (1 MiB) with `ValueTooLarge`. Host-provided state is
  trusted input and is not re-measured.
