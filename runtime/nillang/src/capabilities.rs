// runtime/nillang/src/capabilities.rs — the NilLang native-operation capability matrix
//!
//! One table is the single source of truth for the host operations a `.nil` app
//! may name, the permission each one requires, and which VM entry points are
//! allowed to exercise it (ADR-0014). The VM, `nilc capabilities` and the tests
//! all read this table; there is no second copy of the prefix list.
//!
//! An operation is matched by trimming it and then consulting **exact** rows
//! first, **prefix** rows second. That ordering is what makes `db.read` and
//! `storage.read` read-only even though `db.` / `storage.` are write prefixes.
//! A host operation that matches no row is refused (`Unknown or forbidden host
//! operation`) rather than silently mapped to something permissive.

/// Who is asking for a host operation.
///
/// This is the "callers" column: it records which VM paths may use a row, so a
/// future entry point cannot inherit an old permission merely by knowing an
/// operation name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Caller {
    /// A `@Native` declaration executed through `NilVM::invoke_native`.
    Native,
    /// The legacy single-string `NilVM::invoke_host_call`.
    LegacyHostCall,
    /// `NilVM::save_persistent_state` / `NilVM::load_persistent_state`, which
    /// check the permission directly instead of naming an operation.
    PersistentState,
}

impl Caller {
    pub fn as_str(self) -> &'static str {
        match self {
            Caller::Native => "native",
            Caller::LegacyHostCall => "legacy-host-call",
            Caller::PersistentState => "persistent-state",
        }
    }
}

impl std::fmt::Display for Caller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

// Permission names. The matrix below and the VM's storage helpers share these
// constants so a permission cannot be spelled one way in the table and another
// way in a grant check.
pub const NETWORK: &str = "network";
pub const STORAGE_READ: &str = "storage.read";
pub const STORAGE_WRITE: &str = "storage.write";
pub const AUDIO: &str = "audio";
pub const CAMERA: &str = "camera";
pub const LOCATION: &str = "location";

/// How an operation name is matched against the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpMatch {
    /// The operation name equals the row's name.
    Exact,
    /// The operation name starts with the row's name (which ends in `.`).
    Prefix,
}

impl OpMatch {
    pub fn as_str(self) -> &'static str {
        match self {
            OpMatch::Exact => "exact",
            OpMatch::Prefix => "prefix",
        }
    }
}

/// One row of the capability matrix.
#[derive(Debug, Clone, Copy)]
pub struct NativeOp {
    /// The operation name or prefix, e.g. `matrix.` or `fetch`.
    pub operation: &'static str,
    pub kind: OpMatch,
    pub permission: &'static str,
    /// VM entry points allowed to use this operation.
    pub callers: &'static [Caller],
}

impl NativeOp {
    pub fn allows(self, caller: Caller) -> bool {
        self.callers.contains(&caller)
    }

    fn matches(self, clean: &str) -> bool {
        match self.kind {
            OpMatch::Exact => clean == self.operation,
            OpMatch::Prefix => clean.starts_with(self.operation),
        }
    }
}

/// Every built-in native operation, grouped by permission.
///
/// The public `@Native` surface is `Native` only; `LegacyHostCall` is retained
/// for the pre-`@Native` `invoke_host_call` path and only the storage-write
/// operations have a real implementation there. Everything else fails with
/// `NoNativeBinding` instead of pretending to work.
pub const BUILTIN_NATIVE_OPS: &[NativeOp] = &[
    // Network: declared host operations only. The legacy host call path
    // deliberately has no network implementation (ADR-0014).
    NativeOp {
        operation: "net.",
        kind: OpMatch::Prefix,
        permission: NETWORK,
        callers: &[Caller::Native],
    },
    NativeOp {
        operation: "http.",
        kind: OpMatch::Prefix,
        permission: NETWORK,
        callers: &[Caller::Native],
    },
    NativeOp {
        operation: "matrix.",
        kind: OpMatch::Prefix,
        permission: NETWORK,
        callers: &[Caller::Native],
    },
    NativeOp {
        operation: "fetch",
        kind: OpMatch::Exact,
        permission: NETWORK,
        callers: &[Caller::Native],
    },
    // Read-only storage. The exact rows must win over the `db.` / `storage.`
    // write prefixes below.
    NativeOp {
        operation: "db.read",
        kind: OpMatch::Exact,
        permission: STORAGE_READ,
        callers: &[Caller::Native, Caller::PersistentState],
    },
    NativeOp {
        operation: "storage.read",
        kind: OpMatch::Exact,
        permission: STORAGE_READ,
        callers: &[Caller::Native, Caller::PersistentState],
    },
    // Writes. This is the only permission the legacy host call can execute.
    NativeOp {
        operation: "db.",
        kind: OpMatch::Prefix,
        permission: STORAGE_WRITE,
        callers: &[
            Caller::Native,
            Caller::LegacyHostCall,
            Caller::PersistentState,
        ],
    },
    NativeOp {
        operation: "storage.",
        kind: OpMatch::Prefix,
        permission: STORAGE_WRITE,
        callers: &[
            Caller::Native,
            Caller::LegacyHostCall,
            Caller::PersistentState,
        ],
    },
    NativeOp {
        operation: "persist",
        kind: OpMatch::Exact,
        permission: STORAGE_WRITE,
        callers: &[
            Caller::Native,
            Caller::LegacyHostCall,
            Caller::PersistentState,
        ],
    },
    NativeOp {
        operation: "audio.",
        kind: OpMatch::Prefix,
        permission: AUDIO,
        callers: &[Caller::Native],
    },
    NativeOp {
        operation: "std.audio.",
        kind: OpMatch::Prefix,
        permission: AUDIO,
        callers: &[Caller::Native],
    },
    NativeOp {
        operation: "camera.",
        kind: OpMatch::Prefix,
        permission: CAMERA,
        callers: &[Caller::Native],
    },
    NativeOp {
        operation: "location.",
        kind: OpMatch::Prefix,
        permission: LOCATION,
        callers: &[Caller::Native],
    },
];

/// The whole matrix, in declaration order (deterministic).
pub fn matrix() -> &'static [NativeOp] {
    BUILTIN_NATIVE_OPS
}

/// Resolves an operation name to its row: exact rows first, then prefixes.
pub fn operation(op: &str) -> Option<&'static NativeOp> {
    let clean = op.trim();
    BUILTIN_NATIVE_OPS
        .iter()
        .find(|row| row.kind == OpMatch::Exact && row.matches(clean))
        .or_else(|| {
            BUILTIN_NATIVE_OPS
                .iter()
                .find(|row| row.kind == OpMatch::Prefix && row.matches(clean))
        })
}

/// The permission an operation requires, or the same "unknown" error the VM
/// has always produced.
pub fn required_permission(op: &str) -> Result<&'static str, String> {
    operation(op)
        .map(|row| row.permission)
        .ok_or_else(|| format!("Unknown or forbidden host operation: {}", op.trim()))
}

/// Distinct permissions referenced by the matrix, sorted and de-duplicated.
pub fn permissions() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = BUILTIN_NATIVE_OPS
        .iter()
        .map(|row| row.permission)
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// Renders the matrix as a stable human-readable table (used by
/// `nilc capabilities`).
pub fn matrix_table() -> String {
    let headers = ["operation", "match", "permission", "callers"];
    let rows: Vec<[String; 4]> = BUILTIN_NATIVE_OPS
        .iter()
        .map(|row| {
            let callers = row
                .callers
                .iter()
                .map(|caller| caller.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            [
                row.operation.to_string(),
                row.kind.as_str().to_string(),
                row.permission.to_string(),
                callers,
            ]
        })
        .collect();

    let mut widths = headers.map(str::len);
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row.iter()) {
            *width = (*width).max(cell.chars().count());
        }
    }

    let mut out = String::new();
    let mut write_row = |cells: &[String; 4]| {
        for (index, cell) in cells.iter().enumerate() {
            if index > 0 {
                out.push_str("  ");
            }
            out.push_str(cell);
            if index + 1 < cells.len() {
                out.push_str(&" ".repeat(widths[index] - cell.chars().count()));
            }
        }
        out.push('\n');
    };
    write_row(&headers.map(str::to_string));
    let rule: [String; 4] = widths.map(|width| "-".repeat(width));
    write_row(&rule);
    for row in &rows {
        write_row(row);
    }
    out
}

/// Machine-readable matrix: `{"permissions": [...], "operations": [...]}`.
///
/// `serde_json` object keys are sorted, and the operations list keeps table
/// order, so the same build prints identical bytes.
pub fn matrix_json() -> Result<String, String> {
    let operations: Vec<serde_json::Value> = BUILTIN_NATIVE_OPS
        .iter()
        .map(|row| {
            let callers: Vec<&str> = row.callers.iter().map(|caller| caller.as_str()).collect();
            serde_json::json!({
                "operation": row.operation,
                "match": row.kind.as_str(),
                "permission": row.permission,
                "callers": callers,
            })
        })
        .collect();
    let document = serde_json::json!({
        "permissions": permissions(),
        "operations": operations,
    });
    serde_json::to_string_pretty(&document)
        .map_err(|e| format!("capability matrix serialization error: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pins the decisions the pre-table `match` in `vm.rs` made. If this test
    /// changes, the capability boundary changed and the ADR must say so.
    #[test]
    fn the_matrix_reproduces_the_previous_match_arm() {
        let cases: &[(&str, Option<&str>)] = &[
            ("net.fetch", Some(NETWORK)),
            ("net.", Some(NETWORK)),
            ("http.get", Some(NETWORK)),
            ("matrix.send", Some(NETWORK)),
            ("matrix.ping", Some(NETWORK)),
            ("fetch", Some(NETWORK)),
            (" fetch ", Some(NETWORK)),
            ("db.read", Some(STORAGE_READ)),
            ("storage.read", Some(STORAGE_READ)),
            ("db.write", Some(STORAGE_WRITE)),
            ("storage.write", Some(STORAGE_WRITE)),
            ("storage.read.all", Some(STORAGE_WRITE)),
            ("persist", Some(STORAGE_WRITE)),
            ("audio.play", Some(AUDIO)),
            ("std.audio.play", Some(AUDIO)),
            ("camera.capture", Some(CAMERA)),
            ("camera.", Some(CAMERA)),
            ("location.get", Some(LOCATION)),
            ("", None),
            ("browser.open", None),
            ("filesystem.read", None),
            ("Network.get", None),
            ("net", None),
            ("fetchall", None),
        ];
        for (op, expected) in cases {
            let actual = required_permission(op).ok();
            assert_eq!(actual, *expected, "operation {op:?}");
        }
    }

    #[test]
    fn exact_rows_beat_prefix_rows_regardless_of_table_order() {
        assert_eq!(
            operation("db.read").map(|row| row.kind),
            Some(OpMatch::Exact)
        );
        assert_eq!(
            operation("storage.read").map(|row| row.kind),
            Some(OpMatch::Exact)
        );
        assert_eq!(required_permission("storage.read").ok(), Some(STORAGE_READ));
        // A name that merely contains a row name is not a match.
        assert!(required_permission("prefix.db.read").is_err());
    }

    #[test]
    fn only_the_documented_callers_may_use_a_row() {
        assert!(operation("matrix.send").unwrap().allows(Caller::Native));
        assert!(!operation("matrix.send")
            .unwrap()
            .allows(Caller::LegacyHostCall));
        assert!(operation("storage.write")
            .unwrap()
            .allows(Caller::LegacyHostCall));
        assert!(operation("db.write")
            .unwrap()
            .allows(Caller::PersistentState));
        assert!(operation("storage.read")
            .unwrap()
            .allows(Caller::PersistentState));
        assert!(!operation("storage.read")
            .unwrap()
            .allows(Caller::LegacyHostCall));
        assert!(operation("audio.play").unwrap().allows(Caller::Native));
        assert!(!operation("audio.play")
            .unwrap()
            .allows(Caller::LegacyHostCall));
    }

    #[test]
    fn every_row_maps_to_a_known_permission_and_has_a_caller() {
        for row in matrix() {
            assert!(
                permissions().contains(&row.permission),
                "row {} has an unknown permission",
                row.operation
            );
            assert!(
                !row.callers.is_empty(),
                "row {} has no caller",
                row.operation
            );
            if row.kind == OpMatch::Prefix {
                assert!(
                    row.operation.ends_with('.'),
                    "prefix row {} must end with '.'",
                    row.operation
                );
            }
        }
    }

    #[test]
    fn table_and_json_are_deterministic() {
        assert_eq!(matrix_table(), matrix_table());
        let first = matrix_json().expect("json");
        assert_eq!(first, matrix_json().expect("json"));
        let parsed: serde_json::Value = serde_json::from_str(&first).expect("valid json");
        assert_eq!(
            parsed["operations"].as_array().map(|ops| ops.len()),
            Some(matrix().len())
        );
        assert_eq!(
            parsed["permissions"],
            serde_json::json!([
                "audio",
                "camera",
                "location",
                "network",
                "storage.read",
                "storage.write"
            ])
        );
        for row in parsed["operations"].as_array().expect("operations") {
            assert!(row["operation"].is_string());
            assert!(row["permission"].is_string());
            assert!(row["callers"].is_array());
        }
    }
}
