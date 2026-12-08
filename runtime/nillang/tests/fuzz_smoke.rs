// runtime/nillang/tests/fuzz_smoke.rs — deterministic parser/VM/bytecode fuzz smoke
//
// This is a **smoke test, not a proof**. It runs a fixed, deterministic pseudo-
// random corpus (fixed seeds, no wall clock, no OS randomness) through three
// surfaces:
//
//   1. the parser, with random byte streams and random token streams;
//   2. the VM, with random-but-valid-ish statement trees (loops, `let`,
//      `break`/`continue`, calls, native declarations);
//   3. the bytecode loader, with random mutations of a compiled package.
//
// It asserts only the safety contract: no panic, no hang (bounded by the
// existing statement budget), and either success or a *typed* error. It is not
// coverage-guided, it does not explore new inputs from feedback, and it is not
// a substitute for `cargo-fuzz`/libFuzzer. A `cargo-fuzz` target is a follow-up
// (see ADR-0014 addendum); no fuzzing crate is added here on purpose.
//
// The whole file is sized to finish in a few seconds: thousands of cases, not
// millions.

use std::collections::BTreeSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Instant;

use nillang::ast::{
    AppDef, BinOp, Expr, FuncDef, Handler, NativeDecl, Program, Span, StateVar, Stmt, UIElement,
    UnOp,
};
use nillang::{CompiledPackage, NilVM, Parser};

// ─── Deterministic PRNG (xorshift64; no new dependency) ─────────────────────

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        // xorshift64 degenerates on zero.
        Rng(seed | 1)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        debug_assert!(n > 0);
        (self.next_u64() % n as u64) as usize
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }
}

const SEEDS: [u64; 5] = [
    0x0000_0000_0000_0001,
    0x1234_5678_9abc_def0,
    0x9e37_79b9_7f4a_7c15,
    0x0000_0000_dead_beef,
    0x0f0f_0f0f_c0ff_ee00,
];

// ─── 1. Parser inputs ───────────────────────────────────────────────────────

const TOKENS: &[&str] = &[
    "app",
    "on",
    "while",
    "if",
    "else",
    "let",
    "native",
    "break",
    "continue",
    "return",
    "func",
    "build",
    "@State",
    "@Native",
    "Column",
    "Row",
    "Text",
    "Button",
    "import",
    "from",
    "struct",
    "component",
    "prop",
    "true",
    "false",
    "count",
    "label",
    "out",
    "0",
    "1",
    "-1",
    "42",
    "9223372036854775808",
    "+",
    "-",
    "*",
    "/",
    "%",
    "==",
    "!=",
    "<",
    "<=",
    ">",
    ">=",
    "&&",
    "||",
    "!",
    "=",
    "{",
    "}",
    "(",
    ")",
    "[",
    "]",
    ":",
    ";",
    ",",
    "\"",
    "\"hi\"",
    "\"matrix.send\"",
    "//",
    "/*",
    "*/",
    "\n",
    "#",
    "→",
    "নমস্কার",
    "...",
    "\\",
    "\0",
];

fn random_bytes(rng: &mut Rng) -> String {
    let len = rng.below(400);
    let bytes: Vec<u8> = (0..len).map(|_| rng.next_u64() as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn random_tokens(rng: &mut Rng) -> String {
    let count = rng.below(120);
    let mut out = String::new();
    for _ in 0..count {
        out.push_str(rng.pick(TOKENS));
        match rng.below(4) {
            0 => {}
            1 => out.push(' '),
            2 => out.push('\n'),
            _ => out.push_str("  "),
        }
    }
    out
}

#[test]
fn the_parser_never_panics_on_random_input() {
    let started = Instant::now();
    let mut cases = 0usize;

    for seed in SEEDS {
        let mut rng = Rng::new(seed);
        for case in 0..400 {
            let input = if case % 2 == 0 {
                random_bytes(&mut rng)
            } else {
                random_tokens(&mut rng)
            };
            let result = catch_unwind(AssertUnwindSafe(|| Parser::new(&input).parse()));
            match result {
                // A valid AST or a positioned error are both fine.
                Ok(Ok(program)) => {
                    // Touch the AST once so a malformed-but-parsed tree cannot
                    // hide a panic in the accessors.
                    let _ = program.apps.len();
                    let _ = program.structs.len();
                    let _ = program.components.len();
                }
                Ok(Err(error)) => {
                    // Rendering the diagnostic must not panic either.
                    let text = error.to_string();
                    assert!(
                        text.contains("line "),
                        "diagnostic lost its position: {text}"
                    );
                }
                Err(_) => {
                    panic!("parser panicked (seed=0x{seed:016x}, case={case}, input={input:?})")
                }
            }
            cases += 1;
        }
    }

    assert_eq!(cases, SEEDS.len() * 400);
    assert!(
        started.elapsed().as_secs() < 20,
        "parser fuzz took {:?}; a case is probably hanging",
        started.elapsed()
    );
}

// ─── 2. VM statement trees ──────────────────────────────────────────────────

const VARS: &[&str] = &["count", "label", "out", "a", "b", "flag", "missing"];
const TARGETS: &[&str] = &["count", "label", "out", "a", "b", "flag", "s"];
const LET_NAMES: &[&str] = &["n", "m", "count", "tmp"];
const INTS: &[i64] = &[0, 1, 2, -1, 7, i64::MAX, i64::MIN, i64::MAX - 1];
const STRS: &[&str] = &["", "x", "0", "true", "-1", "9223372036854775807", "নমস্কার"];
const BINOPS: &[BinOp] = &[
    BinOp::Add,
    BinOp::Sub,
    BinOp::Mul,
    BinOp::Div,
    BinOp::Mod,
    BinOp::Eq,
    BinOp::Ne,
    BinOp::Lt,
    BinOp::Le,
    BinOp::Gt,
    BinOp::Ge,
    BinOp::And,
    BinOp::Or,
];

fn gen_expr(rng: &mut Rng, depth: usize) -> Expr {
    if depth == 0 || rng.chance(3) {
        return match rng.below(4) {
            0 => Expr::Str(rng.pick(STRS).to_string()),
            1 => Expr::Int(*rng.pick(INTS)),
            2 => Expr::Bool(rng.next_u64() & 1 == 0),
            _ => Expr::Var(rng.pick(VARS).to_string()),
        };
    }
    match rng.below(3) {
        0 => Expr::Binary {
            op: *rng.pick(BINOPS),
            left: Box::new(gen_expr(rng, depth - 1)),
            right: Box::new(gen_expr(rng, depth - 1)),
        },
        1 => Expr::Unary {
            op: if rng.chance(2) { UnOp::Not } else { UnOp::Neg },
            expr: Box::new(gen_expr(rng, depth - 1)),
        },
        _ => {
            let (name, arity) = match rng.below(8) {
                0 => ("len", 1),
                1 => ("int", 1),
                2 => ("str", 1),
                3 => ("upper", 1),
                4 => ("lower", 1),
                5 => ("f0", 1),
                6 => ("f1", 2),
                _ => ("rec", 1),
            };
            Expr::Call {
                name: name.to_string(),
                args: (0..arity).map(|_| gen_expr(rng, depth - 1)).collect(),
            }
        }
    }
}

fn maybe_span(rng: &mut Rng, stmt: Stmt) -> Stmt {
    if rng.chance(3) {
        Stmt::Spanned {
            span: Span {
                line: rng.below(10_000) + 1,
                column: rng.below(1_000) + 1,
                token: "fuzz".to_string(),
            },
            stmt: Box::new(stmt),
        }
    } else {
        stmt
    }
}

fn gen_block(rng: &mut Rng, depth: usize, in_loop: bool, max_len: usize) -> Vec<Stmt> {
    let len = rng.below(max_len + 1);
    let mut body = Vec::with_capacity(len);
    for _ in 0..len {
        let stmt = if depth == 0 {
            match rng.below(8) {
                0 => Stmt::Assign {
                    target: rng.pick(TARGETS).to_string(),
                    value: gen_expr(rng, 2),
                },
                1 => Stmt::Let {
                    name: rng.pick(LET_NAMES).to_string(),
                    value: gen_expr(rng, 2),
                },
                2 => Stmt::NativeCall {
                    name: if rng.chance(2) {
                        "net_probe".to_string()
                    } else {
                        "mystery".to_string()
                    },
                },
                3 => Stmt::Return(gen_expr(rng, 1)),
                4 if in_loop => {
                    if rng.chance(2) {
                        Stmt::Break
                    } else {
                        Stmt::Continue
                    }
                }
                _ => Stmt::Assign {
                    target: rng.pick(TARGETS).to_string(),
                    value: gen_expr(rng, 2),
                },
            }
        } else {
            match rng.below(10) {
                0 => Stmt::Assign {
                    target: rng.pick(TARGETS).to_string(),
                    value: gen_expr(rng, 3),
                },
                1 => Stmt::Let {
                    name: rng.pick(LET_NAMES).to_string(),
                    value: gen_expr(rng, 3),
                },
                2..=3 => Stmt::If {
                    cond: gen_expr(rng, 2),
                    then_body: gen_block(rng, depth - 1, in_loop, 4),
                    else_body: if rng.chance(2) {
                        gen_block(rng, depth - 1, in_loop, 4)
                    } else {
                        Vec::new()
                    },
                },
                4 => Stmt::While {
                    cond: gen_expr(rng, 2),
                    body: gen_block(rng, depth - 1, true, 4),
                },
                5 => Stmt::NativeCall {
                    name: if rng.chance(2) {
                        "net_probe".to_string()
                    } else {
                        "mystery".to_string()
                    },
                },
                6 => Stmt::Return(gen_expr(rng, 2)),
                7 if in_loop => {
                    if rng.chance(2) {
                        Stmt::Break
                    } else {
                        Stmt::Continue
                    }
                }
                8 if rng.chance(20) => Stmt::Break,
                _ => Stmt::Assign {
                    target: rng.pick(TARGETS).to_string(),
                    value: gen_expr(rng, 3),
                },
            }
        };
        body.push(maybe_span(rng, stmt));
    }
    body
}

fn sample_program(rng: &mut Rng) -> Program {
    let state_vars = [
        ("count", "0"),
        ("label", ""),
        ("out", ""),
        ("a", "1"),
        ("b", "2"),
        ("flag", "true"),
        ("huge", "9223372036854775807"),
    ]
    .iter()
    .map(|(name, value)| StateVar {
        name: (*name).to_string(),
        var_type: "string".to_string(),
        initial_value: (*value).to_string(),
    })
    .collect();

    let natives = vec![
        NativeDecl {
            name: "net_probe".to_string(),
            capability: "net.get".to_string(),
            args: Vec::new(),
            result: Some("out".to_string()),
        },
        // A declared operation that the capability table refuses: the VM must
        // report "Unknown or forbidden host operation", not run it.
        NativeDecl {
            name: "mystery".to_string(),
            capability: "forbidden.op".to_string(),
            args: vec!["out".to_string()],
            result: Some("label".to_string()),
        },
    ];

    let functions = vec![
        FuncDef {
            name: "f0".to_string(),
            params: vec!["n".to_string()],
            body: vec![Stmt::Return(Expr::Binary {
                op: BinOp::Add,
                left: Box::new(Expr::Var("n".to_string())),
                right: Box::new(Expr::Int(1)),
            })],
        },
        FuncDef {
            name: "f1".to_string(),
            params: vec!["a".to_string(), "b".to_string()],
            body: gen_block(rng, 1, false, 3),
        },
        // Unconditional self-recursion: must end in CallDepthExceeded.
        FuncDef {
            name: "rec".to_string(),
            params: vec!["n".to_string()],
            body: vec![Stmt::Return(Expr::Call {
                name: "rec".to_string(),
                args: vec![Expr::Var("n".to_string())],
            })],
        },
    ];

    let handlers = (0..3)
        .map(|index| Handler {
            event: format!("h{index}"),
            body: gen_block(rng, 3, false, 5),
        })
        .collect();

    Program {
        imports: Vec::new(),
        structs: Vec::new(),
        components: Vec::new(),
        apps: vec![AppDef {
            name: "Fuzz".to_string(),
            state_vars,
            root_ui: Some(UIElement {
                tag: "Column".to_string(),
                text_content: None,
                properties: Vec::new(),
                children: vec![UIElement {
                    tag: "Text".to_string(),
                    text_content: Some("out".to_string()),
                    properties: Vec::new(),
                    children: Vec::new(),
                }],
            }),
            natives,
            handlers,
            functions,
        }],
    }
}

/// Every runtime failure carries a known, machine-readable code prefix. A new
/// untyped message or a raw panic fails the fuzz instead of slipping through.
fn typed_error(reason: &str) -> bool {
    const CODES: &[&str] = &[
        "UnknownVariable",
        "TypeError",
        "DivideByZero",
        "Overflow",
        "ValueTooLarge",
        "ArgumentError",
        "ValueError",
        "CallDepthExceeded",
        "StatementBudgetExceeded",
        "UnknownFunction",
        "UnknownNative",
        "CapabilityDenied",
        "NoNativeBinding",
        "Unknown or forbidden host operation",
        "NativeCall",
        "BreakOutsideLoop",
    ];
    CODES.iter().any(|code| reason.starts_with(code))
}

#[test]
fn the_vm_only_returns_success_or_a_typed_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_path = dir.path().join("state.json");
    let started = Instant::now();
    let mut programs = 0usize;
    let mut failures = 0usize;

    for seed in SEEDS {
        let mut rng = Rng::new(seed);
        for case in 0..60 {
            let program = sample_program(&mut rng);
            let package = CompiledPackage::new("fuzz".to_string(), program);
            let mut vm = NilVM::new(package);

            for handler in 0..3 {
                let event = format!("h{handler}");
                let result = catch_unwind(AssertUnwindSafe(|| {
                    let ok = vm.dispatch_event(&event, "tap");
                    (ok, vm.last_error.clone())
                }));
                let (ok, error) = match result {
                    Ok(value) => value,
                    Err(_) => {
                        panic!("VM panicked (seed=0x{seed:016x}, case={case}, event={event})")
                    }
                };
                if ok {
                    assert!(error.is_none(), "success must not carry an error");
                } else {
                    let reason = error.expect("a failed dispatch must explain itself");
                    assert!(
                        typed_error(&reason),
                        "untyped runtime error (seed=0x{seed:016x}, case={case}): {reason}"
                    );
                    failures += 1;
                }
            }

            // The only persistence entry points are explicit and gated: no
            // capability means no write, and the fuzz dir must stay empty.
            assert!(vm.save_persistent_state(&state_path).is_err());
            assert!(vm.load_persistent_state(&state_path).is_err());

            programs += 1;
        }
    }

    assert_eq!(programs, SEEDS.len() * 60);
    assert!(failures > 0, "the corpus produced no failure paths to test");
    assert!(
        std::fs::read_dir(dir.path())
            .expect("read tempdir")
            .next()
            .is_none(),
        "the VM wrote persistent state without a capability"
    );
    assert!(
        started.elapsed().as_secs() < 20,
        "VM fuzz took {:?}; the statement budget is not bounding execution",
        started.elapsed()
    );
}

// ─── 3. Bytecode mutations ──────────────────────────────────────────────────

const BYTECODE_SEED_SOURCE: &str = r#"
app FuzzTarget {
    @State count: string = "0"
    @State out: string = ""
    @State status: string = "idle"

    @Native send = "matrix.send" (out) -> status

    func double(n) {
        return int(n) * 2
    }

    on tick {
        let i = 0
        while i < 3 {
            i = i + 1
            if i % 2 == 0 {
                continue
            }
            count = int(count) + 1
        }
        out = double(count)
    }

    on boom {
        out = 1 / 0
    }

    build() {
        Column {
            Text(out)
        }
    }
}
"#;

fn mutate(rng: &mut Rng, bytes: &mut Vec<u8>) {
    if bytes.is_empty() {
        return;
    }
    match rng.below(6) {
        0 => {
            let index = rng.below(bytes.len());
            bytes[index] ^= 1 << rng.below(8);
        }
        1 => {
            let index = rng.below(bytes.len());
            bytes[index] = rng.next_u64() as u8;
        }
        2 => {
            let keep = rng.below(bytes.len());
            bytes.truncate(keep);
        }
        3 => {
            let index = rng.below(bytes.len() + 1);
            bytes.insert(index, rng.next_u64() as u8);
        }
        4 => {
            let index = rng.below(bytes.len());
            bytes[index] = b'"';
        }
        _ => {
            let index = rng.below(bytes.len());
            let end = (index + rng.below(8) + 1).min(bytes.len());
            for byte in &mut bytes[index..end] {
                *byte = rng.next_u64() as u8;
            }
        }
    }
}

#[test]
fn mutated_bytecode_either_fails_to_load_or_loads_safely() {
    let baseline =
        nillang::compile_source(BYTECODE_SEED_SOURCE, "fuzz-target").expect("baseline compiles");
    let started = Instant::now();
    let mut loaded = 0usize;

    for seed in SEEDS {
        let mut rng = Rng::new(seed);
        for case in 0..100 {
            let mut bytes = baseline.clone();
            let mutations = 1 + rng.below(4);
            for _ in 0..mutations {
                mutate(&mut rng, &mut bytes);
            }

            let result = catch_unwind(AssertUnwindSafe(|| nillang::load_package(&bytes)));
            let vm = match result {
                Ok(Ok(vm)) => vm,
                Ok(Err(_)) => continue,
                Err(_) => panic!(
                    "bytecode loader panicked (seed=0x{seed:016x}, case={case}, len={})",
                    bytes.len()
                ),
            };
            loaded += 1;

            // If it loaded, every safe entry point must also stay safe.
            let handled = catch_unwind(AssertUnwindSafe(|| {
                let mut vm = vm;
                let _ = vm.native_decls();
                let _ = vm.render_scene();
                let _ = vm.to_alap_component();
                let events: Vec<String> = vm
                    .package
                    .program
                    .apps
                    .first()
                    .map(|app| app.handlers.iter().map(|h| h.event.clone()).collect())
                    .unwrap_or_default();
                for event in events.iter().take(16) {
                    vm.dispatch_event(event, "tap");
                }
            }));
            assert!(
                handled.is_ok(),
                "a loaded mutant panicked (seed=0x{seed:016x}, case={case})"
            );
        }
    }

    // Mutations of a JSON container often still parse; assert the corpus
    // exercised both sides rather than silently rejecting everything.
    assert!(loaded > 0, "no mutant loaded; the corpus proves nothing");
    assert!(
        started.elapsed().as_secs() < 20,
        "bytecode fuzz took {:?}",
        started.elapsed()
    );
}

#[test]
fn random_bytes_never_panic_the_loader() {
    for seed in SEEDS {
        let mut rng = Rng::new(seed ^ 0xa5a5_a5a5_a5a5_a5a5);
        for case in 0..40 {
            let len = rng.below(96);
            let bytes: Vec<u8> = (0..len).map(|_| rng.next_u64() as u8).collect();
            let result = catch_unwind(AssertUnwindSafe(|| nillang::load_package(&bytes)));
            match result {
                Ok(Ok(vm)) => {
                    // Astronomically unlikely, but treat it like any package.
                    let _ = vm.render_scene();
                }
                Ok(Err(_)) => {}
                Err(_) => {
                    panic!("loader panicked on random bytes (seed=0x{seed:016x}, case={case})")
                }
            }
        }
    }
}

/// A tiny guard against accidental nondeterminism: the same seed produces the
/// same token stream.
#[test]
fn the_corpus_is_reproducible_from_its_seeds() {
    let mut first = Rng::new(SEEDS[1]);
    let mut second = Rng::new(SEEDS[1]);
    let a: Vec<String> = (0..20).map(|_| random_tokens(&mut first)).collect();
    let b: Vec<String> = (0..20).map(|_| random_tokens(&mut second)).collect();
    assert_eq!(a, b);

    let unique: BTreeSet<u64> = SEEDS
        .iter()
        .map(|seed| Rng::new(*seed).next_u64())
        .collect();
    assert_eq!(unique.len(), SEEDS.len(), "seeds must not collide");
}
