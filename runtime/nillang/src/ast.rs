// runtime/nillang/src/ast.rs — AST definitions for NilLang
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Program {
    pub imports: Vec<ImportStmt>,
    pub structs: Vec<StructDef>,
    pub apps: Vec<AppDef>,
    pub components: Vec<ComponentDef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImportStmt {
    pub symbols: Vec<String>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StructField {
    pub name: String,
    pub field_type: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StructDef {
    pub name: String,
    pub fields: Vec<StructField>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateVar {
    pub name: String,
    pub var_type: String,
    pub initial_value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UIProperty {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UIElement {
    pub tag: String,
    pub text_content: Option<String>,
    pub properties: Vec<UIProperty>,
    pub children: Vec<UIElement>,
}

/// Declaration of a host-provided operation.
///
/// NilLang itself has no ambient I/O: an app can only *declare* that it wants
/// a named host operation, which state variables are its arguments and where
/// the result should land. Whether the operation exists, what it actually
/// does and whether the app is allowed to call it are all decided by the host
/// (see ADR-0014). The declaration compiles into the bytecode so a runtime can
/// list what an app asks for before granting anything.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeDecl {
    /// Local name used by the app (`@Native send = ...` → `send`).
    pub name: String,
    /// Host operation name, e.g. `matrix.send`. This is also the key the host
    /// registers a binding under.
    pub capability: String,
    /// State variables passed as arguments, in declaration order.
    #[serde(default)]
    pub args: Vec<String>,
    /// State variable that receives the result (or the failure reason).
    #[serde(default)]
    pub result: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppDef {
    pub name: String,
    pub state_vars: Vec<StateVar>,
    pub root_ui: Option<UIElement>,
    /// Host operations this app declares. Empty for apps that need none.
    #[serde(default)]
    pub natives: Vec<NativeDecl>,
    /// Event handlers (`on <event> { ... }`). Replaces the old hardcoded
    /// `btn_launch` / `btn` / `set_*` dispatch patterns.
    #[serde(default)]
    pub handlers: Vec<Handler>,
    /// User-defined functions (`func name(a, b) { ... }`).
    #[serde(default)]
    pub functions: Vec<FuncDef>,
}

/// A user-defined function. It may `return` a value; without one the call
/// yields an empty string.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FuncDef {
    pub name: String,
    pub params: Vec<String>,
    pub body: Vec<Stmt>,
}

/// A parsed `on <event> { ... }` block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Handler {
    pub event: String,
    pub body: Vec<Stmt>,
}

/// 1-based source position of a statement, recorded by the parser so a runtime
/// failure can say where it happened. `token` is the first token of the
/// statement (`count`, `if`, `let`, `break`, …).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub line: usize,
    pub column: usize,
    pub token: String,
}

/// A statement the VM can execute.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Stmt {
    /// `name = <expr>`
    Assign { target: String, value: Expr },
    /// `let name = <expr>` — a block-scoped local variable.
    Let { name: String, value: Expr },
    /// `native <declared-name>` — runs a declared host operation.
    NativeCall { name: String },
    /// `if <expr> { ... } else { ... }`
    If {
        cond: Expr,
        then_body: Vec<Stmt>,
        else_body: Vec<Stmt>,
    },
    /// `while <expr> { ... }` — bounded by the handler statement budget.
    While { cond: Expr, body: Vec<Stmt> },
    /// `break` — leaves the innermost enclosing loop.
    Break,
    /// `continue` — skips to the next iteration of the innermost loop.
    Continue,
    /// `return <expr>` — leaves the enclosing function with a value.
    Return(Expr),
    /// A braced statement sequence with its own scope. The parser uses it
    /// to sequence a `for` loop's setup with its lowered `while`.
    Block(Vec<Stmt>),
    /// Source position wrapper inserted by the parser. The VM records the span
    /// while executing `stmt`, so a dispatch failure can name line/column.
    /// Hand-built ASTs may omit it; old bytecode has no such wrapper.
    Spanned { span: Span, stmt: Box<Stmt> },
}

/// An expression over state variables, literals and builtins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Expr {
    Str(String),
    Int(i64),
    Bool(bool),
    Var(String),
    Binary {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Unary {
        op: UnOp,
        expr: Box<Expr>,
    },
    Call {
        name: String,
        args: Vec<Expr>,
    },
    /// `<cond> ? <then> : <else>` — only the selected arm is evaluated.
    Ternary {
        cond: Box<Expr>,
        then_expr: Box<Expr>,
        else_expr: Box<Expr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnOp {
    Not,
    Neg,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComponentDef {
    pub name: String,
    pub props: Vec<StructField>,
    pub root_ui: Option<UIElement>,
}
