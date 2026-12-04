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
