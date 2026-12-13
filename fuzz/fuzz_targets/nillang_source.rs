#![no_main]

use libfuzzer_sys::fuzz_target;

/// The NilLang source pipeline (parse -> compile -> run) must never
/// panic on arbitrary bytes: `.nil` app source is parsed on device,
/// including sideloaded apps whose source is untrusted. This is the
/// coverage-guided version of the deterministic smoke in
/// `runtime/nillang/tests/fuzz_smoke.rs`; execution stays bounded by
/// the VM's existing statement/call/byte budgets.
fuzz_target!(|data: &[u8]| {
    // Real `.nil` sources are small. The cap keeps worst-case parser
    // recursion and AST size bounded; libFuzzer shrinks oversized
    // inputs back under it instead of burning the run on multi-MB text.
    if data.len() > 8 * 1024 {
        return;
    }
    let source = String::from_utf8_lossy(data).into_owned();
    let Ok(program) = nillang::Parser::new(&source).parse() else {
        return;
    };
    let package = nillang::CompiledPackage::new("fuzz".to_string(), program);
    let mut vm = nillang::NilVM::new(package);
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
});
