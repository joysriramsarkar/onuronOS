#![no_main]

use libfuzzer_sys::fuzz_target;

/// The NilLang bytecode loader must never panic on arbitrary bytes:
/// a compiled package is untrusted data until it has been loaded
/// and inspected, and `load_package` feeds the VM directly. This is
/// the coverage-guided version of the mutation smoke in
/// `runtime/nillang/tests/fuzz_smoke.rs`: load -> render/convert ->
/// dispatch, bounded by the VM's existing budgets.
fuzz_target!(|data: &[u8]| {
    if data.len() > 256 * 1024 {
        return;
    }
    let Ok(mut vm) = nillang::load_package(data) else {
        return;
    };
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
});
