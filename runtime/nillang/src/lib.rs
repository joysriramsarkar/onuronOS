// runtime/nillang/src/lib.rs — Onuron OS Native NilLang Platform
pub mod ast;
pub mod bytecode;
pub mod capabilities;
pub mod parser;
pub mod vm;

pub use ast::*;
pub use bytecode::CompiledPackage;
pub use capabilities::{Caller, NativeOp};
pub use parser::Parser;
pub use vm::{NativeRegistry, NilVM};

/// Compiles `.nil` source code into portable binary bytecode.
pub fn compile_source(source: &str, app_name: &str) -> Result<Vec<u8>, String> {
    let mut parser = Parser::new(source);
    let program = parser.parse()?;
    let package = CompiledPackage::new(app_name.to_string(), program);
    package.serialize()
}

/// Loads and prepares a compiled bytecode package for execution.
pub fn load_package(bytes: &[u8]) -> Result<NilVM, String> {
    let package = CompiledPackage::deserialize(bytes)?;
    Ok(NilVM::new(package))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_NIL: &str = r#"
import { Text, Column, Button } from "nil/ui"

struct Bookmark {
    id: string
    url: string
}

app NotesApp {
    @State title: string = "My Quick Notes"
    @State count: string = "5"

    build() {
        Column {
            Text("Notes Application")
            Button("Add Note")
        }
    }
}
"#;

    #[test]
    fn test_parse_and_compile_roundtrip() {
        let bytecode = compile_source(SAMPLE_NIL, "notes").expect("compile successful");
        assert!(bytecode.len() > 10);
        let vm = load_package(&bytecode).expect("load successful");
        assert_eq!(vm.package.app_name, "notes");
        assert_eq!(
            vm.state.get("title").map(|s| s.as_str()),
            Some("My Quick Notes")
        );
        let scene = vm.render_scene().expect("scene rendered");
        assert!(scene.contains("<Column>"));
        assert!(scene.contains("Notes Application"));
    }

    #[test]
    fn test_corrupt_bytecode_rejected() {
        let corrupt = b"BAD_DATA_FOR_BYTECODE";
        assert!(load_package(corrupt).is_err());
    }

    #[test]
    fn native_declarations_survive_the_bytecode_roundtrip() {
        let src = r#"
app MatrixSender {
    @State room: string = "!r:example.org"
    @State body: string = "hi"
    @State status: string = "idle"

    @Native send = "matrix.send" (room, body) -> status
    @Native ping = "matrix.ping"

    build() {
        Column {
            Text(status)
        }
    }
}
"#;
        let bytes = compile_source(src, "org.onuron.nilsend").expect("compile");
        let vm = load_package(&bytes).expect("load");
        let decls = vm.native_decls();
        assert_eq!(decls.len(), 2);
        assert_eq!(decls[0].capability, "matrix.send");
        assert_eq!(decls[0].args, vec!["room", "body"]);
        assert_eq!(decls[0].result.as_deref(), Some("status"));
        // A fire-and-forget declaration has no result variable.
        assert_eq!(decls[1].name, "ping");
        assert!(decls[1].args.is_empty());
        assert!(decls[1].result.is_none());
    }
}
