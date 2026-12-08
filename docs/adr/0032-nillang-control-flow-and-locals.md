# ADR-0032: NilLang Loop Control and Block-Local Variables

## Status

Accepted

## Context

ADR-0016 added `while` and user functions, but deliberately left `break`,
`continue` and local `let` out. `runtime/nillang/README.md` listed them as
missing. In practice that made the language awkward: a loop could only stop by
re-testing a state variable on every iteration, and every temporary value had
to be written into persisted app state even when it was only needed for a few
statements.

The VM must stay app-agnostic (ADR-0016): behaviour belongs in the `.nil` app.
So this is a parser/AST plus VM-scoping change, not new VM knowledge about any
control id. There is no type system, no `Result`/`Option`, no async and no new
native operation in this decision.

## Decision

### 1. Grammar additions

The statement grammar is now:

```text
statement  := assignment | local | native | if | while | break | continue | return
assignment := NAME '=' expression [';']
local      := 'let' NAME '=' expression [';']
native     := 'native' NAME [';']
if         := 'if' expression block ['else' block]
while      := 'while' expression block
break      := 'break' [';']
continue   := 'continue' [';']
return     := 'return' expression [';']
block      := '{' statement* '}'
```

`let`, `break` and `continue` are reserved words at statement position. An app
state variable or function with one of those names can no longer be assigned by
writing the bare name, which is the expected cost of a keyword.

### 2. `break` / `continue` are lexical, loop-only

- The parser tracks a lexical loop depth. `while <cond> { ... }` increments it
  for its body; `if` does not reset it, so `break`/`continue` inside an `if`
  nested in a loop is legal.
- A **function body starts at depth 0** (`parse_func` saves and clears the
  depth). A `break` inside a function can therefore only target a `while`
  written in that function, never the loop of the caller that invoked it. A
  bare `break` in a function is a parse error, exactly like one at handler top
  level.
- Using either outside a loop is a **parse error with 1-based line, column and
  the offending token**, not a runtime surprise. `Statement::Break` and
  `Statement::Continue` are only ever produced inside a `while` body.
- Runtime representation is two `Stmt` variants; `exec_block` returns
  `Flow::Break`/`Flow::Continue`, the innermost `while` consumes them, and an
  `if` forwards them. `break` exits exactly one loop; `continue` starts the
  next iteration.

### 3. `let` is block-scoped

- A `{ ... }` block is a scope. `let name = expr` declares `name` in the
  **current** scope. Nested blocks see enclosing locals and may shadow them.
- Name resolution, innermost first: the scopes of the **current call frame** in
  reverse declaration order, then app state. `let` shadows state inside its
  block only.
- Assignment (`name = expr`) writes the nearest visible local. If no local is
  visible it writes app state, so pre-existing behaviour is unchanged for every
  name that was never declared with `let`.
- Leaving a block pops its scope. **Using the name after the block resolves to
  app state again** (or is `UnknownVariable` if no such state exists). This is
  the chosen, documented behaviour: a local never becomes a hidden persistent
  variable, and there is no "use after scope" runtime error that depends on
  history.
- A function call pushes a new **call frame**; scopes belong to the frame. A
  callee cannot read or assign a caller's locals, caller locals cannot leak
  into a callee, and every recursive call gets independent `let` variables.
- Locals live only in `frames`, never in `NilVM::state`, so `|vars`/storage
  persistence cannot see them. Parameters live in the first scope of a call
  frame; a `let` in the function body may shadow a parameter inside a nested
  block.

### 4. Budget interaction

The 16384-statement budget (`MAX_HANDLER_STEPS`) is unchanged and is still
shared by the handler and every function it calls. A loop costs one step for
each condition check and one for each executed statement in its body; `break`
and `continue` are statements, so they cost one step and do not reset the
budget. Consequently:

- `while true { }` reaches the budget through condition checks alone;
- `while true { continue }` reaches it through condition checks plus the
  `continue` statement;
- a `break` terminates its loop immediately and does not consume the rest of
  the budget.

Both unbounded forms end with `StatementBudgetExceeded` in `last_error`; they
never hang the UI thread.

### 5. Source positions in diagnostics

`ParseError { message, line, column, token }` replaces the bare message string
inside the parser (`Parser::parse` is still `Result`-shaped, and
`compile_source` still returns `Result<Vec<u8>, String>` through `From`).
`Display` renders:

```text
'break' outside a loop (line 3, column 9, near 'break')
```

Positions are 1-based, columns count characters (UTF-8 source is handled), and
the token is the word/punctuation at the error position or `end of file`.

For runtime dispatch failures the parser wraps every statement in
`Stmt::Spanned { span, stmt }`. The VM records the span of the statement it is
executing and appends it to the reason, so `NilVM::last_error` reads e.g.:

```text
DivideByZero: division by zero (line 6, column 9, near 'count')
```

The wrapper is additive in the bytecode: old packages (no wrapper) still load
and simply have no position context. `nilc check`/`compile`/`run` print these
diagnostics to stderr and exit non-zero; `nilsim`'s `nilsend build`/`install`
show the same reason as a `[FAIL]` terminal line instead of reporting success.

## Alternatives considered

- **`break` with a value or labeled loops.** Rejected for now: the language has
  no value-returning control flow other than `return`, and no `for`. Labels can
  be added later without changing this scoping model.
- **Flat function-local variables (no block scope).** Rejected: it would make
  `if`/`while` bodies unable to reuse a temporary name and would differ from
  the block scoping users expect from the `.nil` syntax's braces.
- **Resolve locals dynamically and keep them after block exit.** Rejected: it
  would make a name's meaning depend on execution history and would leak
  temporaries into persisted state, which is exactly what this change avoids.
- **A typed `Result` error that changes VM signatures.** Rejected for this
  lane: the existing `Result`/`last_error` contract stays, with position text
  appended at the statement boundary.

## Consequences

- Apps can write bounded loops with early exit and short-lived temporaries
  without polluting state.
- A local name and a state name can coexist; inside the block the local wins,
  outside it the state name is visible again.
- A function body is independent of its caller's loop and locals; this is what
  makes `break` in a called function safe.
- The bytecode gains `Let`, `Break`, `Continue` and `Spanned` variants. New
  packages need a runtime that understands them; old packages remain readable.
- Still absent, intentionally: `Result`/`Option` and error propagation, `for`,
  `match`, labeled loops, `break` with a value, closures, user types, async,
  and any new native operation.

## Validation

- `runtime/nillang/src/parser.rs` tests: `break`/`continue` outside a loop are
  errors with the expected line/column/token; `break` inside an `if` nested in
  a `while` parses; a function body reset is asserted both ways; `let` parses.
- `runtime/nillang/src/vm.rs` tests: break exits only the innermost loop;
  continue skips the rest of an iteration; a break in a called function does
  not break the caller's loop; `while true { continue }` and `while true { }`
  both hit the statement budget; locals shadow, mutate, block-exit to state,
  stay isolated between caller/callee, survive recursion per call, and do not
  enter persisted state; parse and dispatch diagnostics contain line/column.
- `runtime/nillang/tests/native_app_slice.rs` continues to compile, sign,
  install and run the counter app through a real touch hit-test.
- `apps/nilsend/src/main.nil`, `apps/browser/src/main.nil` and
  `apps/vlc/src/main.nil` still pass `nilc check`, and `nilsend`'s
  build → install → run path is covered by `nilsim`/`nillang` tests; a broken
  source is reported by `nilsend::run_app` with the same line/column text.
