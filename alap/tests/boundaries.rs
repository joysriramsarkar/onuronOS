//! Dependency-direction guard for the native platform (docs/architecture.md §4).
//!
//! The framework is a leaf: it may be depended on by NilUI, the language
//! runtime and apps, but it must not depend on presentation (`nilui`,
//! `nilui-gpu`), the shell (`nilshell`), execution/sandboxing (`nilrt`) or
//! distribution (`nilpkg`). Reading the manifests as data makes a violation
//! fail here, next to the rule, instead of surfacing as a circular build much
//! later.

use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    // alap/ -> workspace root
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("alap has a parent directory")
        .to_path_buf()
}

/// Names in a Cargo `[<section>]` table, including `[<section>.name]` subtables.
fn dependency_names(manifest: &str, section: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut in_section = false;
    for raw in manifest.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            let header = line.trim_start_matches('[').trim_end_matches(']').trim();
            if header == section {
                in_section = true;
            } else if let Some(rest) = header.strip_prefix(&format!("{section}.")) {
                names.push(rest.trim().to_string());
                in_section = false;
            } else {
                in_section = false;
            }
            continue;
        }
        if !in_section {
            continue;
        }
        let key = line.split('=').next().unwrap_or("").trim();
        if !key.is_empty() {
            names.push(key.to_string());
        }
    }
    names
}

fn read_manifest(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("could not read {}: {e}", path.display()))
}

const FORBIDDEN_ALAP_DEPENDENCIES: &[&str] = &[
    "nilui",
    "nilui-gpu",
    "nilshell",
    "shell",
    "nilrt",
    "nilpkg",
    "nilprotocol",
    "nillang",
];

#[test]
fn alap_is_a_leaf_crate() {
    let manifest = read_manifest(&Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"));
    let dependencies = dependency_names(&manifest, "dependencies");

    for forbidden in FORBIDDEN_ALAP_DEPENDENCIES {
        assert!(
            !dependencies.iter().any(|name| name == forbidden),
            "alap must not depend on '{forbidden}' (framework stays below presentation, \
             shell, execution and distribution); dependencies: {dependencies:?}"
        );
    }

    // A path dependency would tie the framework to a sibling crate just as
    // surely as naming it in the forbidden list.
    assert!(
        !manifest.contains("path ="),
        "alap dependencies must be published crates, not workspace paths"
    );
}

#[test]
fn nilui_does_not_depend_on_the_shell() {
    let path = workspace_root().join("runtime/nilui/Cargo.toml");
    if !path.exists() {
        // The framework is usable from a standalone checkout; only the
        // workspace tree can be checked.
        return;
    }
    let dependencies = dependency_names(&read_manifest(&path), "dependencies");
    for forbidden in ["shell", "nilshell", "nilui-gpu"] {
        assert!(
            !dependencies.iter().any(|name| name == forbidden),
            "runtime/nilui must not depend on '{forbidden}'; the widget/render model \
             is below the shell. dependencies: {dependencies:?}"
        );
    }
}
