# nillang — Onuron OS Native NilLang Runtime

> **Maturity: Prototype**
>
> This is NOT a drop-in replacement for nilLang. It runs a subset of NilLang
> syntax focused on UI app definitions.

---

## Overview

`nillang` is the native NilLang runtime for Onuron OS. It provides a parser,
JSON bytecode serializer, and a basic virtual machine for executing NilLang
application definitions.

## What Works

- ✅ **Parser** — Parses `.nil` source files into an AST
- ✅ **JSON Bytecode** — Serializes compiled packages to portable JSON format
- ✅ **Basic VM** — Executes app definitions with state management
- ✅ **Struct Definitions** — Parses and stores struct field definitions
- ✅ **App Definitions** — Parses `app` blocks with state variables and UI trees
- ✅ **Component Definitions** — Parses `component` blocks
- ✅ **Import Statements** — Parses `import` declarations
- ✅ **State Management** — Get/set state variables with reactive updates
- ✅ **Scene Rendering** — Renders UI trees to XML strings
- ✅ **Event Handlers** — `on <event> { ... }` blocks; the old hardcoded
  `btn_launch` / `btn` / `set_*` patterns are gone
- ✅ **Expressions** — integers, strings, booleans, state variables, `+ - * / %`,
  `== != < <= > >=`, `&& || !`, parentheses, and `len/int/str/upper/lower/now`
- ✅ **Control Flow** — `if` / `else`, `while` (bounded by the statement
  budget), and `for` over ranges (`0..5`, `3..=1`) and strings, desugared
  into `while` by the parser. The ternary `cond ? a : b` is an expression;
  only the taken arm evaluates
- ✅ **User Functions** — `fn name(a, b) { ... }` (canonical spelling; `func`
  remains accepted) with parameters, local parameters and `return <expr>`
- ✅ **Native capability declarations** — Parses `@Native`, carries them in the
  bytecode, and calls them only when the host both registered a binding and
  granted the required capability (ADR-0014)
- ✅ **Capability matrix** — `nilc capabilities [--json]` prints the single
  operation → permission → caller table the VM consults
- ✅ **Honest dispatch errors** — a handler that starts and fails (unknown
  variable, divide by zero, denied capability, statement budget) returns
  `false` and explains itself in `NilVM::last_error`

## Native host operations (`@Native`)

NilLang has **no ambient I/O**. An app declares what it needs from the host and
the host decides whether it exists and is allowed:

```nil
app NilSend {
    @State room: string = "!room:matrix.org"
    @State text: string = "hello"
    @State status: string = "ready"

    @Native send = "matrix.send" (room, text) -> status
}
```

- `send` — local name used when invoking.
- `"matrix.send"` — host operation name; also the key the host registers a
  binding under, and the name mapped to a capability (`network`).
- `(room, text)` — **state variable names**, passed by value in order.
- `-> status` — optional state variable that receives the result or the failure
  reason (`CapabilityDenied`, `NoNativeBinding`, `DestinationDenied`, …).

Host side:

```rust
let mut vm = nillang::load_package(&bytecode)?;
vm.grant_capability("network");
let mut registry = nillang::NativeRegistry::new();
registry.register("matrix.send", |args| { /* … */ Ok("event:$1".into()) });
vm.natives = registry;
vm.invoke_native("send")?;
```

Without a granted capability → `CapabilityDenied`. Without a registered binding
→ `NoNativeBinding` (never a fabricated success).

### Capability matrix

The operation → permission → allowed-caller mapping is one table,
`runtime/nillang/src/capabilities.rs`; the VM consults it and does not keep a
second prefix list.

| Operation | Permission | Callers |
|---|---|---|
| `net.*`, `http.*`, `matrix.*`, `fetch` | `network` | `@Native` |
| `db.read`, `storage.read` | `storage.read` | `@Native`, persistent state |
| `db.*`, `storage.*`, `persist` | `storage.write` | `@Native`, legacy host call, persistent state |
| `audio.*`, `std.audio.*` | `audio` | `@Native` |
| `camera.*` | `camera` | `@Native` |
| `location.*` | `location` | `@Native` |

Exact names win over prefixes, so `db.read` is read-only even though `db.` is a
write prefix. An operation with no row is refused. Print the full matrix with:

```text
nilc capabilities          # human table
nilc capabilities --json   # deterministic machine-readable form
```

`apps/*/src/main.nil` declarations are checked against this table and against
the app's `manifest.json` permissions by
`runtime/nillang/tests/capability_matrix.rs`.

## Event handlers

```nil
app Counter {
    @State count: string = "0"
    @State label: string = ""

    on btn_increment {
        count = int(count) + 1
        if int(count) >= 10 {
            label = "many"
        } else {
            label = "few"
        }
    }
}
```

The handler name is the control id the UI dispatches (`Button("Increment")`
without an explicit `id` becomes `btn_increment`). A statement is one of:

- `state = <expr>`
- `let name = <expr>` (block-scoped local variable)
- `native <declared-name>` (runs a `@Native` operation)
- `if <expr> { … } else { … }`
- `while <expr> { … }` (bounded by `MAX_HANDLER_STEPS`, 16384)
- `for <name> in <expr> { … }` over ranges and strings (desugared to `while`)
- `break` / `continue` (only lexically inside a `while`)
- `return <expr>` (only meaningful inside a function)

Functions live beside handlers:

```nil
fn add(a, b) {
    return int(a) + int(b)
}

on btn_sum {
    total = add(total, "5")
}
```

Parameters are local to the call. `let` declares a local in the current block:

```nil
on btn_count {
    let n = 0
    while n < 10 {
        n = n + 1
        if n % 2 == 0 {
            continue
        }
        if n >= 7 {
            break
        }
    }
    total = n
}
```

Rules worth relying on:

- A local shadows app state **inside its block only**. After the block, the
  name resolves to app state again (or is `UnknownVariable` if no state has
  that name).
- Assignment writes the nearest visible local, otherwise app state. A name that
  was never declared with `let` keeps the old behaviour.
- Each `{ … }` is its own scope; an inner block may update an enclosing local.
- Blocks pop on every exit path (normal, `return`, `break`/`continue`, error).
- A function call has its own call frame: a callee cannot see a caller's
  locals, caller locals are unchanged by the call, and recursion gets a fresh
  `let` per invocation.
- Locals never enter `|vars`/persisted state.
- `break` exits exactly the innermost loop and `continue` starts its next
  iteration. Inside a function, they only refer to loops written in that
  function; a bare one is a parse error.
- Calls nest at most `MAX_CALL_DEPTH` (32) deep and the whole dispatch shares
  the statement budget; `while true { }` and `while true { continue }` both end
  with `StatementBudgetExceeded`, not a hang.

Parse errors carry a 1-based line/column and the offending token, e.g.
`'break' outside a loop (line 3, column 9, near 'break')`. A dispatch error
names the failing statement position too
(`DivideByZero: division by zero (line 6, column 9, near 'count')`) and is
returned via `last_error`, never as a success.

## Robustness bounds

- Arithmetic is checked: overflow (`i64::MAX + 1`, `i64::MIN / -1`, unary
  `-i64::MIN`, …) is `Overflow`, never a debug panic or a silent wrap.
- `+`, `upper` and `lower` refuse a computed string over `MAX_VALUE_BYTES`
  (1 MiB) with `ValueTooLarge`; `s = s + s` in a loop therefore ends in a typed
  error instead of memory exhaustion.
- The 16384-statement budget, `MAX_CALL_DEPTH` (32) and
  `MAX_UI_RECURSION_DEPTH` (64) are unchanged.
- `tests/fuzz_smoke.rs` is a **smoke test**, not a proof: fixed-seed random
  parser/VM/bytecode inputs, no coverage guidance, no `cargo-fuzz` target yet.

## What's Stubbed

- ❌ **Rendering Pipeline** — the VM produces an XML string / Alap component
  graph; real painting lives in `nilui` and the shell
- ❌ **Multi-App Support** — only the first app in a package is executed
- ❌ **Native Calls In Expressions** — `@Native` runs as a statement; it cannot
  appear inside an expression or condition
- ❌ **Error Handling** — no `Result`/`Option` values or propagation; a failed
  statement aborts the handler and lands in `last_error`
- ❌ **Traits / Enums / Modules** — not parsed
- ❌ **Advanced loop control** — no labeled loops and no `break <value>`;
  `break`/`continue` only target the innermost loop in the same function.
  `for` iterates ranges and strings (desugared); iterating an array is
  refused by name because this runtime has no array values yet — the same
  named-refusal rule covers array/hash literals, indexing, member access
  and string interpolation
- ✅ **Loop control and locals** — `break`, `continue` and block-scoped `let`
  (ADR-0032)

## Architecture

```text
nillang/
├── src/
│   ├── ast.rs       # AST definitions (Program, AppDef, StructDef, etc.)
│   ├── capabilities.rs # Native operation → permission → caller matrix
│   ├── parser.rs    # Recursive-descent parser
│   ├── bytecode.rs  # JSON bytecode serialization
│   ├── vm.rs        # Virtual machine for app execution
│   ├── lib.rs       # Public API
│   └── main.rs      # CLI entry point
└── tests/
    ├── native_app_slice.rs   # Integration tests
    ├── capability_matrix.rs  # Every @Native maps to a manifest permission
    └── fuzz_smoke.rs         # Deterministic parser/VM/bytecode smoke fuzz
```

## Usage

### Compiling a NilLang program

```rust
use nillang::compile_source;

let bytecode = compile_source(source, "my_app")?;
```

### Loading and running a bytecode package

```rust
use nillang::load_package;

let vm = load_package(&bytecode)?;
let scene = vm.render_scene()?;
```

### State management

```rust
vm.update_state("count", "42");
let value = vm.get_state("count");
```

## Bytecode Format

The bytecode format is JSON-based with the following structure:

```json
{
  "magic": "NILB",
  "version": 1,
  "app_name": "my_app",
  "program": {
    "imports": [],
    "structs": [],
    "apps": [...],
    "components": []
  }
}
```

## Integration with Onuron OS

This runtime is part of the Onuron OS native platform stack:

```text
Linux LTS → nilinit → NilHAL → Onuron system services
  → runtime/nilrt → NilLang + Alap + NilUI → signed .nilax apps
```

## Future Work

- [x] Expression evaluator for arithmetic and logic
- [x] Control flow execution (`if`, `while`, `for` over ranges/strings)
- [ ] `match` execution
- [x] Function call support (`fn`/`func`, recursion bounded by call depth)
- [ ] Error handling with `Result` and `Option`
- [x] Standard library builtins (`len`/`int`/`str`/`upper`/`lower`/`now`)
- [ ] Array/hash values, indexing and member access (refused by name today)
- [ ] Multi-app package support
- [ ] Real rendering pipeline (not XML strings)
- [ ] Generic event dispatch (not hardcoded patterns)

## License

MIT License © 2026 Joy Sarkar / Onuron Project
