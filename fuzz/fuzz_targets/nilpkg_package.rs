#![no_main]

use libfuzzer_sys::fuzz_target;
use std::io::Write;

/// `nilpkg::read_package` parses an unpacked package directory
/// (manifest.json via serde, field validation, payload read +
/// digest verify). It must return Err, never panic, on arbitrary
/// manifest bytes. The API takes a directory, so each input is
/// staged as `<tmp>/pkg/manifest.json` with an empty `bin/` —
/// manifest parsing is the fuzz surface; payload handling after a
/// valid manifest is covered by the unit tests.
fuzz_target!(|data: &[u8]| {
    if data.len() > 64 * 1024 {
        return; // manifest size cap is enforced before parsing
    }
    let root = std::env::temp_dir().join("onuron-fuzz-pkg");
    let _ = std::fs::create_dir_all(root.join("bin"));
    let manifest = root.join("manifest.json");
    if std::fs::File::create(&manifest)
        .and_then(|mut f| f.write_all(data))
        .is_err()
    {
        return;
    }
    let _ = nilpkg::read_package(&root);
});
