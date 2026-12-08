# ADR-0016: NilLang Statements, Expressions and Event Handlers

## Status
Accepted

## Context

ADR-0005 defines the runtime model; ADR-0014 added declared host operations.
The NilLang VM still executed UI mutations through a hardcoded event dispatcher
(`btn_launch` → `status = "Launched"`, `inc_btn` → `count += 1`, `set_k=v`), and
`runtime/nillang/README.md` listed expression evaluation, control flow, function
calls and a standard library as stubs.

That dispatcher was both a lie (an app could not say what a button does) and a
dead end (every new interactive app meant editing the VM).

## Decision

1. **Handlers are source, not VM knowledge.**

   ```nil
   on btn_increment {
       count = int(count) + 1
       if int(count) >= 10 {
           label = "many"
       } else {
           label = "few"
       }
   }
   ```

   `on <event> { … }` parses into `Handler { event, body: Vec<Stmt> }`, survives
   the bytecode round-trip (`#[serde(default)]`, so old packages load) and is
   dispatched by matching `target_id` against `event`. The hardcoded patterns
   are deleted.

2. **Statements are a closed, small set:** assignment (`state = expr`), native
   call (`native <declared-name>`), and `if/else`. There is no loop, no user
   function, no scoping: an assignment always targets a state variable. This is
   deliberate — a UI event handler does not need arbitrary computation, and a
   bounded language is easy to audit.

3. **Expressions** cover integers, strings, booleans, state variables,
   `+ - * / %`, `== != < <= > >=`, `&& || !`, parentheses, and the builtins
   `len`, `int`, `str`, `upper`, `lower`, `now`. `+` concatenates when either
   side is a string. Numbers/booleans are derived from state text on read
   (state stays a string map, so bytecode and UI stay text).

4. **Failures are values, not silence.** `dispatch_event` returns `false` and
   sets `NilVM::last_error` when a handler starts and then fails (unknown
   variable, type error, divide by zero, denied capability, statement budget of
   4096 steps). A failed statement aborts the handler; the partial state is not
   rolled back (documented, not hidden).

## Alternatives considered

- **Keep the hardcoded dispatcher and extend its pattern list.** Rejected: it
  scales by editing the VM per app and hides what an app does.
- **Support full expressions and loops now.** Rejected for this step: loops
  need a budget/termination story and functions need frames; neither is
  required to complete the documented stub list for UI handlers.
- **Boxed dynamic values instead of text state.** Rejected: bytecode,
  persistence and rendering all already speak text; a typed value layer can be
  added later without changing the file format.

## Consequences

- A `.nil` app now owns its behaviour; the VM is app-agnostic.
- Existing apps that relied on the hardcoded patterns must declare handlers.
  The two in-tree test apps and `apps/nilsend` were updated.
- Handlers cannot loop, call user functions, or return values; those remain on
  the roadmap and are listed honestly in the README.

## Validation

- `runtime/nillang` tests: expression arithmetic/string concat, `if/else`
  branch selection from state, builtins, unknown event not dispatched, unknown
  variable named in `last_error`, divide-by-zero aborts without mutating state.
- `native_app_slice`: the counter app increments through a declared
  `on btn_increment` handler reached by a real touch hit-test.
- `nilsim`/`nilsend`: the app source with its `on btn_send` handler still
  compiles, installs and runs.

## Addendum: loops and user functions

The first version of this decision deliberately stopped at `if`. Two gaps made
real apps awkward (a counter that cannot count to N, duplicated expressions), so
the statement set was extended:

- **`while <cond> { ... }`** — no `for`, no `break`/`continue`. Termination is
  guaranteed by the handler budget (`MAX_HANDLER_STEPS = 16384`), which now
  counts every statement across nested blocks and function calls; an unbounded
  loop ends with `StatementBudgetExceeded` in `last_error`.
- **`func name(params) { ... }` + `return <expr>`** — parameters are evaluated
  at the call site and bound in a fresh frame; `return` unwinds any enclosing
  `if`/`while` in that function. A function without `return` yields `""`.
  Assignment writes the innermost frame **only if the name is a parameter**;
  every other assignment still targets app state, so a function can mutate the
  app but cannot accidentally create a hidden local.
- **Bounds** — call nesting is capped at `MAX_CALL_DEPTH = 32` and returns
  `CallDepthExceeded`, not a stack overflow. The budget is shared by the whole
  dispatch (handler + every call it makes), so recursion cannot multiply work.

Still absent: `break`/`continue`, local `let`, closures, `Result`/`Option`, and
user types. Those remain listed in `runtime/nillang/README.md`.

## Addendum: loop control and block locals

ADR-0032 adds `break`, `continue` and block-scoped `let name = <expr>`, with
lexical loop scoping (a function body starts outside any loop), a per-call
scope stack, and 1-based line/column in parse and dispatch diagnostics. The
statement set described above is otherwise unchanged; closure, `Result`/
`Option` and user types are still absent.
