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
- ✅ **Control Flow** — `if` / `else` and `while` (bounded by the statement budget)
- ✅ **User Functions** — `func name(a, b) { ... }` with parameters, local
  parameters and `return <expr>`
- ✅ **Native capability declarations** — Parses `@Native`, carries them in the
  bytecode, and calls them only when the host both registered a binding and
  granted the required capability (ADR-0014)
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
- `native <declared-name>` (runs a `@Native` operation)
- `if <expr> { … } else { … }`
- `while <expr> { … }` (bounded by `MAX_HANDLER_STEPS`, 16384)
- `return <expr>` (only meaningful inside a function)

Functions live beside handlers:

```nil
func add(a, b) {
    return int(a) + int(b)
}

on btn_sum {
    total = add(total, "5")
}
```

Parameters are local to the call; assigning another name writes app state.
Calls nest at most `MAX_CALL_DEPTH` (32) deep — a runaway recursion is a
reported error, not a stack overflow. There is no `break`/`continue` yet.

## What's Stubbed

- ❌ **Rendering Pipeline** — the VM produces an XML string / Alap component
  graph; real painting lives in `nilui` and the shell
- ❌ **Multi-App Support** — only the first app in a package is executed
- ❌ **Native Calls In Expressions** — `@Native` runs as a statement; it cannot
  appear inside an expression or condition
- ❌ **Error Handling** — no `Result`/`Option` values or propagation; a failed
  statement aborts the handler and lands in `last_error`
- ❌ **Traits / Enums / Modules** — not parsed
- ❌ **`break` / `continue` / local `let`** — only function parameters are local;
  every other assignment targets a state variable

## Architecture

```text
nillang/
├── src/
│   ├── ast.rs       # AST definitions (Program, AppDef, StructDef, etc.)
│   ├── parser.rs    # Recursive-descent parser
│   ├── bytecode.rs  # JSON bytecode serialization
│   ├── vm.rs        # Virtual machine for app execution
│   ├── lib.rs       # Public API
│   └── main.rs      # CLI entry point
└── tests/
    └── native_app_slice.rs  # Integration tests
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

- [ ] Expression evaluator for arithmetic and logic
- [ ] Control flow execution (`if`, `while`, `for`, `match`)
- [ ] Function call support
- [ ] Error handling with `Result` and `Option`
- [ ] Standard library builtins
- [ ] Multi-app package support
- [ ] Real rendering pipeline (not XML strings)
- [ ] Generic event dispatch (not hardcoded patterns)

## License

MIT License © 2026 Joy Sarkar / Onuron Project
