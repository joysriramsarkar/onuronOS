// runtime/nillang/src/bytecode.rs — Binary Bytecode Format for NilLang
use crate::ast::Program;
use serde::{Deserialize, Serialize};

pub const BYTECODE_MAGIC: &[u8; 4] = b"NILB";
/// v2 adds two AST variants (`Expr::Ternary`, `Stmt::Block`). The variants
/// are additive, so v1 packages still deserialize; v2 is written so an older
/// runtime refuses a package it cannot represent instead of misreading it.
pub const BYTECODE_VERSION: u16 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledPackage {
    pub magic: [u8; 4],
    pub version: u16,
    pub app_name: String,
    pub program: Program,
}

impl CompiledPackage {
    pub fn new(app_name: String, program: Program) -> Self {
        Self {
            magic: *BYTECODE_MAGIC,
            version: BYTECODE_VERSION,
            app_name,
            program,
        }
    }

    pub fn serialize(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|e| format!("Bytecode serialization error: {e}"))
    }

    pub fn deserialize(bytes: &[u8]) -> Result<Self, String> {
        let pkg: Self =
            serde_json::from_slice(bytes).map_err(|e| format!("Bytecode parse error: {e}"))?;
        if &pkg.magic != BYTECODE_MAGIC {
            return Err("Invalid bytecode magic header".to_string());
        }
        if pkg.version != 1 && pkg.version != BYTECODE_VERSION {
            return Err(format!("Unsupported bytecode version: {}", pkg.version));
        }
        Ok(pkg)
    }
}
