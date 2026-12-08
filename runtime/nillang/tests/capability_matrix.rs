// runtime/nillang/tests/capability_matrix.rs — app-facing capability checks
//
// ADR-0014 makes the host operation name an app's declaration of intent. This
// test walks every `apps/*/src/main.nil`, resolves each `@Native` declaration
// through the single capability table, and checks that the app's manifest
// actually declares the permission that operation requires. A declaration that
// maps to no capability, or an op the manifest does not cover, fails here
// instead of at the first tap in a running app.
//
// It also checks the reverse direction: every permission named in a manifest is
// one the table knows about, so a typo like `netwrok` cannot look granted.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use nillang::capabilities;

fn apps_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("apps")
}

fn manifest_permissions(path: &Path) -> BTreeSet<String> {
    let text =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let manifest: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{} is not valid JSON: {e}", path.display()));
    let permissions = manifest["permissions"]
        .as_array()
        .unwrap_or_else(|| panic!("{} has no permissions array", path.display()));
    permissions
        .iter()
        .map(|permission| {
            permission
                .as_str()
                .unwrap_or_else(|| panic!("{} has a non-string permission", path.display()))
                .to_string()
        })
        .collect()
}

#[test]
fn every_native_declaration_maps_to_a_capability_and_is_in_the_manifest() {
    let root = apps_root();
    let mut entries: Vec<PathBuf> = fs::read_dir(&root)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", root.display()))
        .map(|entry| entry.expect("app dir entry").path())
        .collect();
    entries.sort();

    let known_permissions: BTreeSet<&str> = capabilities::permissions().into_iter().collect();
    let mut apps_with_natives = 0usize;
    let mut declarations = 0usize;

    for app_dir in entries {
        let source_path = app_dir.join("src").join("main.nil");
        if !source_path.is_file() {
            continue;
        }
        let source = fs::read_to_string(&source_path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", source_path.display()));
        let program = nillang::Parser::new(&source)
            .parse()
            .unwrap_or_else(|e| panic!("{} does not parse: {e}", source_path.display()));

        let manifest_path = app_dir.join("manifest.json");
        let declared = if manifest_path.is_file() {
            manifest_permissions(&manifest_path)
        } else {
            BTreeSet::new()
        };

        for app in &program.apps {
            if app.natives.is_empty() {
                continue;
            }
            apps_with_natives += 1;
            assert!(
                manifest_path.is_file(),
                "{} declares @Native but has no manifest.json",
                source_path.display()
            );
            for permission in &declared {
                assert!(
                    known_permissions.contains(permission.as_str()),
                    "{} declares unknown permission '{permission}'",
                    manifest_path.display()
                );
            }
            for decl in &app.natives {
                let required =
                    capabilities::required_permission(&decl.capability).unwrap_or_else(|e| {
                        panic!(
                            "{}: @Native {} = \"{}\" does not map to a capability: {e}",
                            source_path.display(),
                            decl.name,
                            decl.capability
                        )
                    });
                assert!(
                    declared.contains(required),
                    "{}: @Native {} = \"{}\" needs '{required}', but {} declares {:?}",
                    source_path.display(),
                    decl.name,
                    decl.capability,
                    manifest_path.display(),
                    declared
                );
                // The VM must resolve the same operation the table does.
                assert_eq!(
                    nillang::NilVM::required_capability_for_host_op(&decl.capability),
                    Ok(required),
                    "VM and table disagree for '{}'",
                    decl.capability
                );
                declarations += 1;
            }
        }
    }

    assert!(
        apps_with_natives > 0,
        "no app with @Native declarations was found under {}",
        root.display()
    );
    assert!(
        declarations > 0,
        "no @Native declaration was checked; the scan is vacuous"
    );
}

/// NilSend is the one shipped native-op app right now. Pin the specific
/// decision so a broader scan cannot pass by finding nothing.
#[test]
fn nilsend_declares_matrix_send_and_the_network_permission() {
    let nilsend = apps_root().join("nilsend");
    let source = fs::read_to_string(nilsend.join("src").join("main.nil")).expect("nilsend source");
    let program = nillang::Parser::new(&source).parse().expect("parses");
    let ops: Vec<&str> = program
        .apps
        .iter()
        .flat_map(|app| app.natives.iter())
        .map(|decl| decl.capability.as_str())
        .collect();
    assert_eq!(ops, vec!["matrix.send"]);
    assert_eq!(
        capabilities::required_permission("matrix.send"),
        Ok(capabilities::NETWORK)
    );
    assert!(manifest_permissions(&nilsend.join("manifest.json")).contains("network"));
}
