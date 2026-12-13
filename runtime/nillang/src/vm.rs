// runtime/nillang/src/vm.rs — Execution Virtual Machine for NilLang
use crate::ast::{AppDef, BinOp, Expr, NativeDecl, Span, Stmt, UIElement, UnOp};
use crate::bytecode::CompiledPackage;
use crate::capabilities::{self, Caller};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

pub const MAX_UI_RECURSION_DEPTH: usize = 64;
/// Ceiling on statements a single event handler (and any functions it calls)
/// may execute. Loops are bounded by this, not by a wall clock.
pub const MAX_HANDLER_STEPS: usize = 16_384;
/// User function calls may nest this deep before the VM refuses, so a runaway
/// recursion is an error rather than a stack overflow.
pub const MAX_CALL_DEPTH: usize = 32;
/// Ceiling on a string produced by `+`, `upper`/`lower`, so `s = s + s` in a
/// loop is a typed error instead of memory exhaustion. Host-provided state is
/// trusted input and is not re-measured.
pub const MAX_VALUE_BYTES: usize = 1024 * 1024;

/// What executing a block produced.
enum Flow {
    Next,
    Return(Value),
    /// `break` reached an enclosing loop.
    Break,
    /// `continue` reached an enclosing loop.
    Continue,
}

/// The budget for one dispatch, shared by the handler and every function it
/// calls (`while true {}` and `while true { continue }` both end here).
fn budget_error() -> String {
    format!("StatementBudgetExceeded: handler ran more than {MAX_HANDLER_STEPS} statements")
}

/// Integer arithmetic is checked: a fuzzed `i64::MAX + 1` must be a typed
/// error rather than a debug-build panic or a silent wrap in release.
fn overflow_error(op: &str) -> String {
    format!("Overflow: integer arithmetic overflow in '{op}'")
}

fn value_too_large(len: usize) -> String {
    format!("ValueTooLarge: computed string is {len} bytes (limit {MAX_VALUE_BYTES})")
}

/// Rejects a computed string over [`MAX_VALUE_BYTES`].
fn bounded_string(text: String) -> Result<Value, String> {
    if text.len() > MAX_VALUE_BYTES {
        Err(value_too_large(text.len()))
    } else {
        Ok(Value::Str(text))
    }
}

/// A value inside an expression. State is stored as strings (the bytecode and
/// the UI both speak text), so `from_state` picks the natural interpretation:
/// integer, boolean, otherwise string.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    Str(String),
    Int(i64),
    Bool(bool),
}

impl Value {
    fn from_state(raw: &str) -> Self {
        if raw.eq_ignore_ascii_case("true") {
            return Value::Bool(true);
        }
        if raw.eq_ignore_ascii_case("false") {
            return Value::Bool(false);
        }
        if let Ok(number) = raw.trim().parse::<i64>() {
            return Value::Int(number);
        }
        Value::Str(raw.to_string())
    }

    fn truthy(&self) -> bool {
        match self {
            Value::Bool(flag) => *flag,
            Value::Int(number) => *number != 0,
            Value::Str(text) => !text.is_empty() && !text.eq_ignore_ascii_case("false"),
        }
    }

    fn display(&self) -> String {
        match self {
            Value::Str(text) => text.clone(),
            Value::Int(number) => number.to_string(),
            Value::Bool(flag) => flag.to_string(),
        }
    }

    fn into_state_string(self) -> String {
        match self {
            Value::Str(text) => text,
            Value::Int(number) => number.to_string(),
            Value::Bool(flag) => flag.to_string(),
        }
    }

    fn type_name(&self) -> &'static str {
        match self {
            Value::Str(_) => "string",
            Value::Int(_) => "number",
            Value::Bool(_) => "boolean",
        }
    }
}

impl BinOp {
    fn symbol(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Mod => "%",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "&&",
            BinOp::Or => "||",
        }
    }
}

/// A host function bound to one declared capability.
pub type NativeBinding = Arc<dyn Fn(&[String]) -> Result<String, String> + Send + Sync>;

/// Host-side registry of native operations.
///
/// Nothing is available unless the host explicitly registers it, and the VM
/// still checks the granted capability before calling into the registry. That
/// keeps the trust direction one-way: the app declares intent, the host
/// decides what exists (ADR-0014).
#[derive(Default, Clone)]
pub struct NativeRegistry {
    bindings: HashMap<String, NativeBinding>,
}

impl NativeRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register<F>(&mut self, capability: &str, handler: F)
    where
        F: Fn(&[String]) -> Result<String, String> + Send + Sync + 'static,
    {
        self.bindings
            .insert(capability.to_string(), Arc::new(handler));
    }

    pub fn is_bound(&self, capability: &str) -> bool {
        self.bindings.contains_key(capability)
    }

    pub fn bound_capabilities(&self) -> Vec<String> {
        let mut names: Vec<String> = self.bindings.keys().cloned().collect();
        names.sort();
        names
    }

    pub fn invoke(&self, capability: &str, args: &[String]) -> Result<String, String> {
        match self.bindings.get(capability) {
            Some(handler) => handler(args),
            None => Err(format!(
                "NoNativeBinding: the host does not provide '{capability}'"
            )),
        }
    }
}

pub struct NilVM {
    pub package: CompiledPackage,
    pub state: HashMap<String, String>,
    pub granted_capabilities: HashSet<String>,
    /// Host-provided implementations of declared native operations.
    pub natives: NativeRegistry,
    /// Why the last `dispatch_event` did not run (unknown event, expression
    /// error, denied capability). Cleared at the start of each dispatch.
    pub last_error: Option<String>,
    /// Call frames in flight (innermost last). Each call frame owns its block
    /// scopes, so a caller's locals are invisible to a callee.
    frames: Vec<Vec<HashMap<String, Value>>>,
    call_depth: usize,
    steps_left: usize,
    /// Span of the last statement the VM started. Appended to a dispatch error
    /// so the reason names a line/column as well as a token.
    current_span: Option<Span>,
}

impl NilVM {
    pub fn new(package: CompiledPackage) -> Self {
        let mut state = HashMap::new();
        if let Some(app) = package.program.apps.first() {
            for v in &app.state_vars {
                state.insert(v.name.clone(), v.initial_value.clone());
            }
        }
        Self {
            package,
            state,
            granted_capabilities: HashSet::new(),
            natives: NativeRegistry::new(),
            last_error: None,
            frames: Vec::new(),
            call_depth: 0,
            steps_left: 0,
            current_span: None,
        }
    }

    /// Replaces the native registry (e.g. when the host builds its bindings
    /// before loading the package).
    pub fn with_natives(mut self, natives: NativeRegistry) -> Self {
        self.natives = natives;
        self
    }

    /// Host operations the loaded app declares, in source order.
    pub fn native_decls(&self) -> &[NativeDecl] {
        self.package
            .program
            .apps
            .first()
            .map(|app| app.natives.as_slice())
            .unwrap_or(&[])
    }

    /// Calls a declared native operation.
    ///
    /// Resolution order: declaration → arguments from state → capability
    /// check → host binding. A failure is written into the declared result
    /// state variable (so a UI can show it) and returned as `Err`.
    pub fn invoke_native(&mut self, name: &str) -> Result<String, String> {
        let decl = self
            .native_decls()
            .iter()
            .find(|decl| decl.name == name)
            .cloned()
            .ok_or_else(|| format!("UnknownNative: '{name}' is not declared by this app"))?;

        let mut args = Vec::with_capacity(decl.args.len());
        for arg in &decl.args {
            match self.state.get(arg) {
                Some(value) => args.push(value.clone()),
                None => {
                    let reason = format!("NativeCall: argument '{arg}' is not in state");
                    self.write_native_result(&decl, &reason);
                    return Err(reason);
                }
            }
        }

        let outcome = match capabilities::operation(&decl.capability) {
            None => Err(format!(
                "Unknown or forbidden host operation: {}",
                decl.capability.trim()
            )),
            Some(row) if !row.allows(Caller::Native) => Err(format!(
                "NoNativeBinding: the host does not provide '{}' (use a @Native declaration)",
                decl.capability
            )),
            Some(row) if !self.has_capability(row.permission) => Err(format!(
                "CapabilityDenied: operation '{}' requires capability '{}'",
                decl.capability, row.permission
            )),
            Some(_) => self.natives.invoke(&decl.capability, &args),
        };

        match outcome {
            Ok(value) => {
                self.write_native_result(&decl, &value);
                Ok(value)
            }
            Err(reason) => {
                self.write_native_result(&decl, &reason);
                Err(reason)
            }
        }
    }

    fn write_native_result(&mut self, decl: &NativeDecl, value: &str) {
        if let Some(result) = &decl.result {
            self.state.insert(result.clone(), value.to_string());
        }
    }

    pub fn with_capabilities<I, S>(mut self, caps: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        for cap in caps {
            self.granted_capabilities.insert(cap.into());
        }
        self
    }

    pub fn grant_capability(&mut self, cap: &str) {
        self.granted_capabilities.insert(cap.to_string());
    }

    pub fn revoke_capability(&mut self, cap: &str) {
        self.granted_capabilities.remove(cap);
    }

    pub fn has_capability(&self, cap: &str) -> bool {
        self.granted_capabilities.contains(cap)
    }

    /// Maps a host operation name (direct or indirect alias) to its required
    /// capability.
    ///
    /// The mapping lives in [`crate::capabilities`]; this is a thin delegate so
    /// the VM cannot drift from the published matrix.
    pub fn required_capability_for_host_op(op: &str) -> Result<&'static str, String> {
        capabilities::required_permission(op)
    }

    /// Authorizes a host operation without executing it: does it map to a
    /// known capability domain, and has that capability been granted?
    pub fn authorize_host_op(&self, op: &str) -> Result<&'static str, String> {
        let required = Self::required_capability_for_host_op(op)?;
        if !self.has_capability(required) {
            return Err(format!(
                "CapabilityDenied: operation '{op}' requires capability '{required}'"
            ));
        }
        Ok(required)
    }

    /// Legacy single-string host call.
    ///
    /// Only the state-write form has a real implementation here. Everything
    /// else must go through a bound [`NativeRegistry`] entry
    /// ([`NilVM::invoke_native`]); without a binding this now fails loudly
    /// instead of reporting a fake success.
    pub fn invoke_host_call(&mut self, op: &str, arg: &str) -> Result<String, String> {
        let required = self.authorize_host_op(op)?;
        let legacy_allowed =
            capabilities::operation(op).is_some_and(|row| row.allows(Caller::LegacyHostCall));
        if !legacy_allowed {
            return Err(format!(
                "NoNativeBinding: the host does not provide '{op}' (use a @Native declaration)"
            ));
        }
        match required {
            capabilities::STORAGE_WRITE => {
                if let Some((k, v)) = arg.split_once('=') {
                    self.state
                        .insert(k.trim().to_string(), v.trim().to_string());
                }
                Ok(format!("storage:ok:{arg}"))
            }
            _ => Err(format!(
                "NoNativeBinding: the host does not provide '{op}' (use a @Native declaration)"
            )),
        }
    }

    /// Persists the VM's reactive state to a JSON file inside the app's private data directory.
    /// Requires the `"storage.write"` capability.
    pub fn save_persistent_state(&self, path: &Path) -> Result<(), String> {
        if !self.has_capability(capabilities::STORAGE_WRITE) {
            return Err(
                "CapabilityDenied: saving persistent state requires 'storage.write'".into(),
            );
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create_dir_all: {e}"))?;
        }
        let bytes =
            serde_json::to_vec_pretty(&self.state).map_err(|e| format!("serialize: {e}"))?;
        std::fs::write(path, bytes).map_err(|e| format!("write state: {e}"))
    }

    /// Loads reactive state from a JSON file inside the app's private data directory.
    /// Requires the `"storage.read"` capability.
    pub fn load_persistent_state(&mut self, path: &Path) -> Result<(), String> {
        if !self.has_capability(capabilities::STORAGE_READ) {
            return Err(
                "CapabilityDenied: loading persistent state requires 'storage.read'".into(),
            );
        }
        if !path.is_file() {
            return Ok(());
        }
        let data = std::fs::read(path).map_err(|e| format!("read state: {e}"))?;
        let loaded: HashMap<String, String> =
            serde_json::from_slice(&data).map_err(|e| format!("deserialize state: {e}"))?;
        for (k, v) in loaded {
            self.state.insert(k, v);
        }
        Ok(())
    }

    pub fn primary_app(&self) -> Option<&AppDef> {
        self.package.program.apps.first()
    }

    pub fn update_state(&mut self, key: &str, value: &str) {
        self.state.insert(key.to_string(), value.to_string());
    }

    pub fn get_state(&self, key: &str) -> Option<&str> {
        self.state.get(key).map(|s| s.as_str())
    }

    /// Dispatches an event to the handler declared with `on <event> { ... }`.
    ///
    /// Returns whether a handler ran. A handler that starts and then fails
    /// (bad expression, denied native call, statement budget) returns `false`
    /// and records the reason in `last_error` — it is never reported as a
    /// successful dispatch.
    pub fn dispatch_event(&mut self, target_id: &str, _action: &str) -> bool {
        let event = target_id.trim().to_string();
        self.last_error = None;

        let body = match self
            .package
            .program
            .apps
            .first()
            .and_then(|app| app.handlers.iter().find(|handler| handler.event == event))
        {
            Some(handler) => handler.body.clone(),
            None => return false,
        };

        self.steps_left = MAX_HANDLER_STEPS;
        self.call_depth = 0;
        self.current_span = None;
        // The handler body runs in its own call frame. Block scopes are pushed
        // and popped by `exec_block`, so a `let` dies with its block.
        self.frames.clear();
        self.frames.push(Vec::new());
        let outcome = self.exec_block(&body);
        self.frames.clear();
        match outcome {
            Ok(Flow::Next) | Ok(Flow::Return(_)) => true,
            // The parser rejects both outside a loop, so this can only come
            // from a hand-built AST. Report it instead of a silent success.
            Ok(Flow::Break) | Ok(Flow::Continue) => {
                let reason = self.with_position(
                    "BreakOutsideLoop: 'break'/'continue' outside a loop".to_string(),
                );
                self.last_error = Some(reason);
                false
            }
            Err(reason) => {
                let reason = self.with_position(reason);
                self.last_error = Some(reason);
                false
            }
        }
    }

    /// Appends the last statement position (when known) to a dispatch error.
    fn with_position(&self, reason: String) -> String {
        match &self.current_span {
            Some(span) => format!(
                "{reason} (line {}, column {}, near '{}')",
                span.line, span.column, span.token
            ),
            None => reason,
        }
    }

    /// Executes a block in a fresh scope. The scope is popped on every exit
    /// path — normal completion, `return`, `break`/`continue` and errors — so
    /// a local can never outlive its block.
    fn exec_block(&mut self, body: &[Stmt]) -> Result<Flow, String> {
        let created_frame = self.frames.is_empty();
        if created_frame {
            self.frames.push(Vec::new());
        }
        self.frames
            .last_mut()
            .expect("call frame exists")
            .push(HashMap::new());
        let result = self.exec_stmts(body);
        if let Some(scopes) = self.frames.last_mut() {
            scopes.pop();
        }
        if created_frame {
            self.frames.pop();
        }
        result
    }

    fn exec_stmts(&mut self, body: &[Stmt]) -> Result<Flow, String> {
        for stmt in body {
            if self.steps_left == 0 {
                return Err(budget_error());
            }
            self.steps_left -= 1;
            match self.exec_stmt(stmt)? {
                Flow::Next => {}
                other => return Ok(other),
            }
        }
        Ok(Flow::Next)
    }

    /// Executes one statement without charging the budget (the enclosing
    /// `exec_stmts` does that once per source statement, including a
    /// `Spanned` wrapper).
    fn exec_stmt(&mut self, stmt: &Stmt) -> Result<Flow, String> {
        match stmt {
            Stmt::Spanned { span, stmt } => {
                self.current_span = Some(span.clone());
                self.exec_stmt(stmt)
            }
            Stmt::Assign { target, value } => {
                let value = self.eval(value)?;
                self.assign(target, value);
                Ok(Flow::Next)
            }
            Stmt::Let { name, value } => {
                let value = self.eval(value)?;
                self.declare_local(name, value);
                Ok(Flow::Next)
            }
            Stmt::NativeCall { name } => {
                self.invoke_native(name)?;
                Ok(Flow::Next)
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
            } => {
                let branch = if self.eval(cond)?.truthy() {
                    then_body
                } else {
                    else_body
                };
                self.exec_block(branch)
            }
            Stmt::While { cond, body } => self.exec_while(cond, body),
            Stmt::Block(stmts) => self.exec_block(stmts),
            Stmt::Break => Ok(Flow::Break),
            Stmt::Continue => Ok(Flow::Continue),
            Stmt::Return(expr) => Ok(Flow::Return(self.eval(expr)?)),
        }
    }

    fn exec_while(&mut self, cond: &Expr, body: &[Stmt]) -> Result<Flow, String> {
        loop {
            if self.steps_left == 0 {
                return Err(budget_error());
            }
            self.steps_left -= 1;
            if !self.eval(cond)?.truthy() {
                return Ok(Flow::Next);
            }
            match self.exec_block(body)? {
                // `continue` (like falling off the end) starts the next
                // iteration; `break` leaves this loop and only this loop.
                Flow::Next | Flow::Continue => {}
                Flow::Break => return Ok(Flow::Next),
                Flow::Return(value) => return Ok(Flow::Return(value)),
            }
        }
    }

    /// Assignments update the nearest visible local, otherwise app state.
    ///
    /// Only the innermost call frame is searched: a callee cannot see (and so
    /// cannot mutate) a caller's locals.
    fn assign(&mut self, target: &str, value: Value) {
        if let Some(scopes) = self.frames.last_mut() {
            for scope in scopes.iter_mut().rev() {
                if scope.contains_key(target) {
                    scope.insert(target.to_string(), value);
                    return;
                }
            }
        }
        self.state
            .insert(target.to_string(), value.into_state_string());
    }

    fn declare_local(&mut self, name: &str, value: Value) {
        if self.frames.is_empty() {
            self.frames.push(Vec::new());
        }
        let scopes = self.frames.last_mut().expect("call frame exists");
        if scopes.is_empty() {
            scopes.push(HashMap::new());
        }
        scopes
            .last_mut()
            .expect("block scope exists")
            .insert(name.to_string(), value);
    }

    fn eval(&mut self, expr: &Expr) -> Result<Value, String> {
        match expr {
            Expr::Str(text) => Ok(Value::Str(text.clone())),
            Expr::Int(number) => Ok(Value::Int(*number)),
            Expr::Bool(flag) => Ok(Value::Bool(*flag)),
            Expr::Var(name) => {
                // Locals are looked up in the innermost call frame only, so a
                // callee never reads a caller's block variable.
                if let Some(scopes) = self.frames.last() {
                    for scope in scopes.iter().rev() {
                        if let Some(value) = scope.get(name) {
                            return Ok(value.clone());
                        }
                    }
                }
                match self.state.get(name) {
                    Some(raw) => Ok(Value::from_state(raw)),
                    None => Err(format!(
                        "UnknownVariable: '{name}' is not a state variable of this app"
                    )),
                }
            }
            Expr::Unary { op, expr } => {
                let value = self.eval(expr)?;
                match op {
                    UnOp::Not => Ok(Value::Bool(!value.truthy())),
                    UnOp::Neg => match value {
                        Value::Int(number) => number
                            .checked_neg()
                            .map(Value::Int)
                            .ok_or_else(|| overflow_error("-")),
                        other => Err(format!(
                            "TypeError: unary '-' needs a number, got {}",
                            other.type_name()
                        )),
                    },
                }
            }
            Expr::Binary { op, left, right } => self.eval_binary(*op, left, right),
            Expr::Call { name, args } => self.eval_call(name, args),
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                if self.eval(cond)?.truthy() {
                    self.eval(then_expr)
                } else {
                    self.eval(else_expr)
                }
            }
        }
    }

    fn eval_binary(&mut self, op: BinOp, left: &Expr, right: &Expr) -> Result<Value, String> {
        // Short-circuit before evaluating the right-hand side.
        if op == BinOp::And || op == BinOp::Or {
            let l = self.eval(left)?.truthy();
            if op == BinOp::And && !l {
                return Ok(Value::Bool(false));
            }
            if op == BinOp::Or && l {
                return Ok(Value::Bool(true));
            }
            return Ok(Value::Bool(self.eval(right)?.truthy()));
        }

        let l = self.eval(left)?;
        let r = self.eval(right)?;
        match op {
            BinOp::Add => match (&l, &r) {
                (Value::Int(a), Value::Int(b)) => a
                    .checked_add(*b)
                    .map(Value::Int)
                    .ok_or_else(|| overflow_error("+")),
                _ => bounded_string(format!("{}{}", l.display(), r.display())),
            },
            BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                let (a, b) = match (&l, &r) {
                    (Value::Int(a), Value::Int(b)) => (*a, *b),
                    _ => {
                        return Err(format!(
                            "TypeError: arithmetic needs numbers, got {} and {}",
                            l.type_name(),
                            r.type_name()
                        ))
                    }
                };
                let result = match op {
                    BinOp::Sub => a.checked_sub(b),
                    BinOp::Mul => a.checked_mul(b),
                    BinOp::Div => {
                        if b == 0 {
                            return Err("DivideByZero: division by zero".to_string());
                        }
                        a.checked_div(b)
                    }
                    BinOp::Mod => {
                        if b == 0 {
                            return Err("DivideByZero: modulo by zero".to_string());
                        }
                        a.checked_rem(b)
                    }
                    _ => unreachable!("op is restricted to the arithmetic arms above"),
                };
                result
                    .map(Value::Int)
                    .ok_or_else(|| overflow_error(op.symbol()))
            }
            BinOp::Eq => Ok(Value::Bool(l == r)),
            BinOp::Ne => Ok(Value::Bool(l != r)),
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => match (&l, &r) {
                (Value::Int(a), Value::Int(b)) => Ok(Value::Bool(match op {
                    BinOp::Lt => a < b,
                    BinOp::Le => a <= b,
                    BinOp::Gt => a > b,
                    _ => a >= b,
                })),
                (Value::Str(a), Value::Str(b)) => Ok(Value::Bool(match op {
                    BinOp::Lt => a < b,
                    BinOp::Le => a <= b,
                    BinOp::Gt => a > b,
                    _ => a >= b,
                })),
                _ => Err(format!(
                    "TypeError: '{}' compares two {} values",
                    op.symbol(),
                    l.type_name()
                )),
            },
            BinOp::And | BinOp::Or => unreachable!("handled above"),
        }
    }

    fn eval_call(&mut self, name: &str, args: &[Expr]) -> Result<Value, String> {
        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            values.push(self.eval(arg)?);
        }
        let want = |n: usize| -> Result<(), String> {
            if values.len() == n {
                Ok(())
            } else {
                Err(format!(
                    "ArgumentError: {name}() takes {n} argument(s), got {}",
                    values.len()
                ))
            }
        };
        match name {
            "len" => {
                want(1)?;
                Ok(Value::Int(values[0].display().chars().count() as i64))
            }
            "int" => {
                want(1)?;
                let text = values[0].display();
                text.trim()
                    .parse::<i64>()
                    .map(Value::Int)
                    .map_err(|_| format!("ValueError: int('{}') is not a number", text))
            }
            "str" => {
                want(1)?;
                Ok(Value::Str(values[0].display()))
            }
            "upper" => {
                want(1)?;
                bounded_string(values[0].display().to_uppercase())
            }
            "lower" => {
                want(1)?;
                bounded_string(values[0].display().to_lowercase())
            }
            // Parser-generated for the `for ... in` desugaring. Both refuse
            // non-strings by name: arrays have no value in this runtime yet,
            // and a loop over one must say so instead of iterating nothing.
            "__for_len" => {
                want(1)?;
                match &values[0] {
                    Value::Str(text) => Ok(Value::Int(text.chars().count() as i64)),
                    other => Err(format!(
                        "TypeError: for-in over a {} is not supported by the subset runtime yet (only strings and ranges iterate)",
                        other.type_name()
                    )),
                }
            }
            "__char_at" => {
                want(2)?;
                match (&values[0], &values[1]) {
                    (Value::Str(text), Value::Int(index)) => text
                        .chars()
                        .nth(*index as usize)
                        .map(|c| Value::Str(c.to_string()))
                        .ok_or_else(|| {
                            "IndexError: string index out of bounds".to_string()
                        }),
                    _ => Err(
                        "TypeError: string iteration needs (string, integer)".to_string(),
                    ),
                }
            }
            "now" => {
                want(0)?;
                Ok(Value::Int(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0),
                ))
            }
            other => {
                // User-defined functions live in the app, not the VM.
                let function = self
                    .package
                    .program
                    .apps
                    .first()
                    .and_then(|app| app.functions.iter().find(|f| f.name == other))
                    .cloned();
                let Some(function) = function else {
                    return Err(format!("UnknownFunction: {other}()"));
                };
                if function.params.len() != values.len() {
                    return Err(format!(
                        "ArgumentError: {other}() takes {} argument(s), got {}",
                        function.params.len(),
                        values.len()
                    ));
                }
                if self.call_depth >= MAX_CALL_DEPTH {
                    return Err(format!(
                        "CallDepthExceeded: {other}() nested deeper than {MAX_CALL_DEPTH} calls"
                    ));
                }

                let mut params_scope = HashMap::new();
                for (param, value) in function.params.iter().zip(values) {
                    params_scope.insert(param.clone(), value);
                }
                self.call_depth += 1;
                // A new call frame: the callee's block scopes (and therefore
                // its `let` variables) are separate from the caller's.
                self.frames.push(vec![params_scope]);
                let result = self.exec_block(&function.body);
                self.frames.pop();
                self.call_depth -= 1;

                match result? {
                    Flow::Return(value) => Ok(value),
                    // A function without a `return` yields an empty string.
                    Flow::Next => Ok(Value::Str(String::new())),
                    // The parser rejects these outside a loop; a hand-built
                    // AST gets an error rather than a silent value.
                    Flow::Break | Flow::Continue => {
                        Err("BreakOutsideLoop: 'break'/'continue' outside a loop".to_string())
                    }
                }
            }
        }
    }

    /// Hit-tests a display coordinate against rendered `TouchTarget`s and dispatches the
    /// resulting event, returning the triggered target ID if one was hit.
    pub fn dispatch_touch_at(
        &mut self,
        targets: &[nilui::TouchTarget],
        x: i32,
        y: i32,
        action: &str,
    ) -> Option<String> {
        if let Some(target) = nilui::hit_test(targets, x, y) {
            let target_id = target.id.clone();
            self.dispatch_event(&target_id, action);
            Some(target_id)
        } else {
            None
        }
    }

    pub fn render_scene(&self) -> Result<String, String> {
        let app = self
            .primary_app()
            .ok_or("No app definition found in package")?;
        let root = app.root_ui.as_ref().ok_or("No root UI element defined")?;
        let mut out = String::new();
        self.render_element(root, 0, &mut out, 0)?;
        Ok(out)
    }

    fn render_element(
        &self,
        elem: &UIElement,
        indent: usize,
        out: &mut String,
        depth: usize,
    ) -> Result<(), String> {
        if depth > MAX_UI_RECURSION_DEPTH {
            return Err(format!(
                "Maximum UI tree depth of {MAX_UI_RECURSION_DEPTH} exceeded"
            ));
        }

        let pad = "  ".repeat(indent);
        out.push_str(&format!("{pad}<{}", elem.tag));
        if let Some(text) = &elem.text_content {
            let val = self.state.get(text).unwrap_or(text);
            out.push_str(&format!(" text=\"{val}\""));
        }
        for prop in &elem.properties {
            let val = self.state.get(&prop.value).unwrap_or(&prop.value);
            out.push_str(&format!(" {}=\"{val}\"", prop.name));
        }
        if elem.children.is_empty() {
            out.push_str(" />\n");
        } else {
            out.push_str(">\n");
            for child in &elem.children {
                self.render_element(child, indent + 1, out, depth + 1)?;
            }
            out.push_str(&format!("{pad}</{}>\n", elem.tag));
        }
        Ok(())
    }

    /// Converts the primary app's active UI tree into an Alap declarative component graph
    pub fn to_alap_component(&self) -> Result<alap::Component, String> {
        let app = self
            .primary_app()
            .ok_or("No app definition found in package")?;
        let root = app.root_ui.as_ref().ok_or("No root UI element defined")?;
        Self::element_to_alap(root, &self.state, 0)
    }

    fn element_to_alap(
        elem: &UIElement,
        state: &HashMap<String, String>,
        depth: usize,
    ) -> Result<alap::Component, String> {
        if depth > MAX_UI_RECURSION_DEPTH {
            return Err(format!(
                "Maximum UI tree depth of {MAX_UI_RECURSION_DEPTH} exceeded in Alap conversion"
            ));
        }

        let resolve_prop = |name: &str| -> Option<String> {
            elem.properties.iter().find(|p| p.name == name).map(|p| {
                state
                    .get(&p.value)
                    .cloned()
                    .unwrap_or_else(|| p.value.clone())
            })
        };

        match elem.tag.as_str() {
            "Text" => {
                let raw = elem
                    .text_content
                    .clone()
                    .or_else(|| resolve_prop("content"))
                    .or_else(|| resolve_prop("text"))
                    .unwrap_or_default();
                let content = state.get(&raw).cloned().unwrap_or(raw);
                let font_size = resolve_prop("font_size")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(16);
                let color = resolve_prop("color");
                Ok(alap::Component::Text {
                    content,
                    font_size,
                    color,
                    accessibility_label: resolve_prop("accessibility_label"),
                })
            }
            "Button" => {
                let label = elem
                    .text_content
                    .clone()
                    .or_else(|| resolve_prop("label"))
                    .or_else(|| resolve_prop("text"))
                    .unwrap_or_default();
                let id = resolve_prop("id").unwrap_or_else(|| {
                    if !label.is_empty() {
                        format!("btn_{}", label.to_lowercase().replace(' ', "_"))
                    } else {
                        "btn".into()
                    }
                });
                let enabled = resolve_prop("enabled")
                    .map(|v| v != "false")
                    .unwrap_or(true);
                Ok(alap::Component::Button {
                    id,
                    label,
                    enabled,
                    accessibility_label: resolve_prop("accessibility_label"),
                })
            }
            "Column" => {
                let mut children = Vec::with_capacity(elem.children.len());
                for c in &elem.children {
                    children.push(Self::element_to_alap(c, state, depth + 1)?);
                }
                let spacing = resolve_prop("spacing")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(8);
                Ok(alap::Component::Column {
                    children,
                    spacing,
                    alignment: alap::Alignment::Start,
                })
            }
            "Row" => {
                let mut children = Vec::with_capacity(elem.children.len());
                for c in &elem.children {
                    children.push(Self::element_to_alap(c, state, depth + 1)?);
                }
                let spacing = resolve_prop("spacing")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(8);
                Ok(alap::Component::Row {
                    children,
                    spacing,
                    alignment: alap::Alignment::Start,
                })
            }
            "Spacer" => {
                let size = resolve_prop("size")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(16);
                Ok(alap::Component::Spacer { size })
            }
            "Progress" => {
                let val = resolve_prop("value")
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(0.0);
                Ok(alap::Component::progress(val))
            }
            "Switch" => {
                let id = resolve_prop("id").unwrap_or_else(|| "switch".into());
                let checked = resolve_prop("checked")
                    .map(|v| v == "true")
                    .unwrap_or(false);
                Ok(alap::Component::Switch { id, checked })
            }
            "TextField" => {
                let id = resolve_prop("id").unwrap_or_else(|| "input".into());
                let value = resolve_prop("value").unwrap_or_default();
                let placeholder = resolve_prop("placeholder").unwrap_or_default();
                Ok(alap::Component::TextField {
                    id,
                    value,
                    placeholder,
                })
            }
            _ => {
                let mut children = Vec::with_capacity(elem.children.len());
                for c in &elem.children {
                    children.push(Self::element_to_alap(c, state, depth + 1)?);
                }
                Ok(alap::Component::Column {
                    children,
                    spacing: 4,
                    alignment: alap::Alignment::Start,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{Program, StateVar, UIProperty};

    fn make_test_vm() -> NilVM {
        let pkg = CompiledPackage::new(
            "CounterApp".into(),
            Program {
                imports: vec![],
                structs: vec![],
                components: vec![],
                apps: vec![AppDef {
                    name: "CounterApp".into(),
                    state_vars: vec![StateVar {
                        name: "count".into(),
                        var_type: "Int".into(),
                        initial_value: "0".into(),
                    }],
                    root_ui: Some(UIElement {
                        tag: "Column".into(),
                        text_content: None,
                        properties: vec![UIProperty {
                            name: "spacing".into(),
                            value: "12".into(),
                        }],
                        children: vec![
                            UIElement {
                                tag: "Text".into(),
                                text_content: Some("Current Count:".into()),
                                properties: vec![],
                                children: vec![],
                            },
                            UIElement {
                                tag: "Text".into(),
                                text_content: None,
                                properties: vec![UIProperty {
                                    name: "content".into(),
                                    value: "count".into(),
                                }],
                                children: vec![],
                            },
                            UIElement {
                                tag: "Button".into(),
                                text_content: Some("Increment".into()),
                                properties: vec![UIProperty {
                                    name: "id".into(),
                                    value: "inc_btn".into(),
                                }],
                                children: vec![],
                            },
                        ],
                    }),
                    natives: vec![],
                    handlers: vec![],
                    functions: vec![],
                }],
            },
        );
        NilVM::new(pkg)
    }

    #[test]
    fn test_vm_state_mutation_and_rendering() {
        let mut vm = make_test_vm();
        assert_eq!(vm.get_state("count"), Some("0"));

        let scene = vm.render_scene().expect("Render should succeed");
        assert!(scene.contains("Current Count:"));
        assert!(scene.contains("content=\"0\""));

        // Mutate state
        vm.update_state("count", "1");
        assert_eq!(vm.get_state("count"), Some("1"));

        let updated_scene = vm.render_scene().expect("Render should succeed");
        assert!(updated_scene.contains("content=\"1\""));
    }

    #[test]
    fn test_vm_to_alap_component_conversion() {
        let mut vm = make_test_vm();
        vm.update_state("count", "42");

        let comp = vm
            .to_alap_component()
            .expect("Alap conversion should succeed");
        assert_eq!(comp.node_count(), 4); // Column + Text + Text + Button

        if let alap::Component::Column {
            children, spacing, ..
        } = comp
        {
            assert_eq!(spacing, 12);
            assert_eq!(children.len(), 3);
            if let alap::Component::Text { ref content, .. } = children[1] {
                assert_eq!(content, "42");
            } else {
                panic!("Expected resolved text component with state '42'");
            }
        } else {
            panic!("Expected Column component");
        }
    }

    #[test]
    fn test_vm_recursion_depth_limit() {
        let mut deeply_nested = UIElement {
            tag: "Text".into(),
            text_content: Some("Leaf".into()),
            properties: vec![],
            children: vec![],
        };

        // Nest beyond MAX_UI_RECURSION_DEPTH (64)
        for _ in 0..70 {
            deeply_nested = UIElement {
                tag: "Column".into(),
                text_content: None,
                properties: vec![],
                children: vec![deeply_nested],
            };
        }

        let pkg = CompiledPackage::new(
            "OverdeepApp".into(),
            Program {
                imports: vec![],
                structs: vec![],
                components: vec![],
                apps: vec![AppDef {
                    name: "OverdeepApp".into(),
                    state_vars: vec![],
                    root_ui: Some(deeply_nested),
                    natives: vec![],
                    handlers: vec![],
                    functions: vec![],
                }],
            },
        );
        let vm = NilVM::new(pkg);
        assert!(vm.render_scene().is_err());
        assert!(vm.to_alap_component().is_err());
    }

    const NATIVE_NIL: &str = r#"
app NilSend {
    @State room: string = "!room:example.org"
    @State text: string = "hello"
    @State status: string = "ready"

    @Native send = "matrix.send" (room, text) -> status

    build() {
        Column {
            Text(status)
        }
    }
}
"#;

    fn native_vm(source: &str) -> NilVM {
        let bytes = crate::compile_source(source, "nilsend").expect("compile");
        crate::load_package(&bytes).expect("load")
    }

    #[test]
    fn native_declaration_is_compiled_into_the_package() {
        let vm = native_vm(NATIVE_NIL);
        let decls = vm.native_decls();
        assert_eq!(decls.len(), 1);
        assert_eq!(decls[0].name, "send");
        assert_eq!(decls[0].capability, "matrix.send");
        assert_eq!(decls[0].args, vec!["room", "text"]);
        assert_eq!(decls[0].result.as_deref(), Some("status"));
    }

    #[test]
    fn granted_native_call_passes_state_and_stores_the_result() {
        let mut vm = native_vm(NATIVE_NIL);
        let mut registry = NativeRegistry::new();
        let received = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = Arc::clone(&received);
        registry.register("matrix.send", move |args| {
            *seen.lock().unwrap() = args.to_vec();
            Ok("event:$sent".to_string())
        });
        vm.natives = registry;
        vm.grant_capability("network");

        let value = vm.invoke_native("send").expect("native call");
        assert_eq!(value, "event:$sent");
        assert_eq!(vm.get_state("status"), Some("event:$sent"));
        assert_eq!(
            *received.lock().unwrap(),
            vec!["!room:example.org".to_string(), "hello".to_string()]
        );
    }

    #[test]
    fn native_call_without_the_capability_is_denied_and_explained() {
        let mut vm = native_vm(NATIVE_NIL);
        let mut registry = NativeRegistry::new();
        registry.register("matrix.send", |_| Ok("should not run".to_string()));
        vm.natives = registry;

        let err = vm.invoke_native("send").expect_err("must be denied");
        assert!(err.contains("CapabilityDenied"), "{err}");
        // The failure is visible to the app's UI, not swallowed.
        let status = vm.get_state("status").unwrap_or_default();
        assert!(status.contains("CapabilityDenied"), "{status}");
    }

    #[test]
    fn native_call_without_a_host_binding_fails_instead_of_faking_success() {
        let mut vm = native_vm(NATIVE_NIL);
        vm.grant_capability("network");

        let err = vm.invoke_native("send").expect_err("must fail");
        assert!(err.contains("NoNativeBinding"), "{err}");
    }

    #[test]
    fn unknown_native_is_rejected() {
        let mut vm = native_vm(NATIVE_NIL);
        vm.grant_capability("network");
        let err = vm.invoke_native("missing").expect_err("must fail");
        assert!(err.contains("UnknownNative"), "{err}");
    }

    const HANDLER_NIL: &str = r#"
app Counter {
    @State count: string = "0"
    @State label: string = ""
    @State status: string = "idle"

    on increment {
        count = int(count) + 1
        label = "count-" + str(count)
    }

    on maybe {
        if int(count) >= 2 {
            status = "many"
        } else {
            status = "few"
        }
    }

    on boom {
        count = 1 / 0
    }

    build() {
        Column {
            Text(label)
        }
    }
}
"#;

    fn handler_vm() -> NilVM {
        let bytes = crate::compile_source(HANDLER_NIL, "counter").expect("compile");
        crate::load_package(&bytes).expect("load")
    }

    #[test]
    fn handlers_evaluate_expressions_and_write_state() {
        let mut vm = handler_vm();
        assert!(vm.dispatch_event("increment", "tap"));
        assert_eq!(vm.get_state("count"), Some("1"));
        assert_eq!(vm.get_state("label"), Some("count-1"));
        assert!(vm.dispatch_event("increment", "tap"));
        assert_eq!(vm.get_state("count"), Some("2"));
        assert_eq!(vm.last_error, None);
    }

    #[test]
    fn if_else_picks_the_branch_from_state() {
        let mut vm = handler_vm();
        assert!(vm.dispatch_event("maybe", "tap"));
        assert_eq!(vm.get_state("status"), Some("few"));
        vm.update_state("count", "5");
        assert!(vm.dispatch_event("maybe", "tap"));
        assert_eq!(vm.get_state("status"), Some("many"));
    }

    #[test]
    fn unknown_event_is_not_dispatched() {
        let mut vm = handler_vm();
        assert!(!vm.dispatch_event("nope", "tap"));
        assert!(vm.last_error.is_none());
    }

    /// A handler that starts and then fails must not look successful.
    #[test]
    fn runtime_errors_are_reported_not_swallowed() {
        let mut vm = handler_vm();
        assert!(!vm.dispatch_event("boom", "tap"));
        let reason = vm.last_error.clone().expect("error must be reported");
        assert!(reason.contains("DivideByZero"), "{reason}");
        // The assignment never happened.
        assert_eq!(vm.get_state("count"), Some("0"));
    }

    #[test]
    fn missing_state_variable_is_a_named_error() {
        let mut vm = handler_vm();
        vm.update_state("count", "not-a-number");
        assert!(!vm.dispatch_event("increment", "tap"));
        let reason = vm.last_error.clone().expect("error must be reported");
        assert!(reason.contains("ValueError"), "{reason}");
    }

    #[test]
    fn builtins_work_on_state_values() {
        let mut vm = handler_vm();
        vm.update_state("label", "AbC");
        assert!(vm.dispatch_event("increment", "tap"));
        assert_eq!(vm.get_state("label"), Some("count-1"));
        // `len`/`upper` are exercised through an expression update.
        vm.update_state("label", "AbC");
        let stmts = vec![Stmt::Assign {
            target: "label".into(),
            value: Expr::Binary {
                op: BinOp::Add,
                left: Box::new(Expr::Call {
                    name: "upper".into(),
                    args: vec![Expr::Var("label".into())],
                }),
                right: Box::new(Expr::Call {
                    name: "len".into(),
                    args: vec![Expr::Var("label".into())],
                }),
            },
        }];
        vm.steps_left = MAX_HANDLER_STEPS;
        vm.exec_block(&stmts).expect("builtins");
        assert_eq!(vm.get_state("label"), Some("ABC3"));
    }

    const LOOP_FUNC_NIL: &str = r#"
app Looper {
    @State total: string = "0"
    @State out: string = ""

    func double(n) {
        return int(n) * 2
    }

    func add(a, b) {
        total = int(total) + int(a) + int(b)
        a = 999
        return "ok"
    }

    on loop {
        total = "0"
        while int(total) < 5 {
            total = int(total) + 1
        }
        out = double(total)
    }

    on call_func {
        total = "0"
        out = add(2, 3)
    }

    on forever {
        while true {
            total = "spin"
        }
    }

    build() {
        Column {
            Text(out)
        }
    }
}
"#;

    fn loop_vm() -> NilVM {
        let bytes = crate::compile_source(LOOP_FUNC_NIL, "looper").expect("compile");
        crate::load_package(&bytes).expect("load")
    }

    #[test]
    fn while_loop_runs_until_the_condition_is_false() {
        let mut vm = loop_vm();
        assert!(vm.dispatch_event("loop", "tap"));
        assert_eq!(vm.get_state("total"), Some("5"));
        assert_eq!(vm.get_state("out"), Some("10"));
    }

    #[test]
    fn user_functions_take_arguments_and_return_values() {
        let mut vm = loop_vm();
        assert!(vm.dispatch_event("call_func", "tap"));
        // a + b are added to state by the function body...
        assert_eq!(vm.get_state("total"), Some("5"));
        // ...the call's return value lands in `out`...
        assert_eq!(vm.get_state("out"), Some("ok"));
    }

    #[test]
    fn a_parameter_is_local_to_the_call() {
        let mut vm = loop_vm();
        vm.dispatch_event("call_func", "tap");
        // `a = 999` inside add() must not leak a state variable named `a`.
        assert_eq!(vm.get_state("a"), None);
    }

    #[test]
    fn an_unbounded_loop_hits_the_statement_budget() {
        let mut vm = loop_vm();
        assert!(!vm.dispatch_event("forever", "tap"));
        let reason = vm.last_error.clone().expect("budget error");
        assert!(reason.contains("StatementBudgetExceeded"), "{reason}");
    }

    const FLOW_NIL: &str = r#"
app Flow {
    @State out: string = ""
    @State i: string = "0"

    func own_loop() {
        while true {
            break
        }
        return "done"
    }

    on break_inner {
        out = ""
        i = "0"
        while int(i) < 3 {
            i = int(i) + 1
            while true {
                out = out + "i"
                break
            }
            out = out + "-"
        }
    }

    on continue_skip {
        out = ""
        i = "0"
        while int(i) < 5 {
            i = int(i) + 1
            if int(i) % 2 == 0 {
                continue
            }
            out = out + str(i)
        }
    }

    on break_from_function {
        out = ""
        i = "0"
        while int(i) < 2 {
            i = int(i) + 1
            out = out + own_loop()
        }
    }

    on spin_continue {
        while true {
            continue
        }
    }

    on spin_empty {
        while true {
        }
    }

    build() {
        Column {
            Text(out)
        }
    }
}
"#;

    fn flow_vm() -> NilVM {
        let bytes = crate::compile_source(FLOW_NIL, "flow").expect("compile");
        crate::load_package(&bytes).expect("load")
    }

    #[test]
    fn break_exits_only_the_innermost_loop() {
        let mut vm = flow_vm();
        assert!(vm.dispatch_event("break_inner", "tap"));
        // One "i" per outer iteration, then a "-": the inner break did not
        // escape the outer loop.
        assert_eq!(vm.get_state("out"), Some("i-i-i-"));
    }

    #[test]
    fn continue_skips_to_the_next_iteration() {
        let mut vm = flow_vm();
        assert!(vm.dispatch_event("continue_skip", "tap"));
        assert_eq!(vm.get_state("out"), Some("135"));
    }

    #[test]
    fn break_in_a_called_function_does_not_break_the_caller_loop() {
        let mut vm = flow_vm();
        assert!(vm.dispatch_event("break_from_function", "tap"));
        // Two caller iterations, each running own_loop()'s own loop.
        assert_eq!(vm.get_state("out"), Some("donedone"));
    }

    #[test]
    fn a_continue_loop_still_hits_the_statement_budget() {
        let mut vm = flow_vm();
        assert!(!vm.dispatch_event("spin_continue", "tap"));
        let reason = vm.last_error.clone().expect("budget error");
        assert!(reason.contains("StatementBudgetExceeded"), "{reason}");
    }

    #[test]
    fn an_empty_while_still_hits_the_statement_budget() {
        let mut vm = flow_vm();
        assert!(!vm.dispatch_event("spin_empty", "tap"));
        let reason = vm.last_error.clone().expect("budget error");
        assert!(reason.contains("StatementBudgetExceeded"), "{reason}");
    }

    const LOCALS_NIL: &str = r#"
app Scopes {
    @State count: string = "0"
    @State status: string = "app"
    @State out: string = ""
    @State label: string = ""

    func read_state_status() {
        return status
    }

    func local_shadow() {
        let status = "function"
        return status
    }

    func recurse(n) {
        if int(n) <= 0 {
            return 0
        }
        let next = recurse(int(n) - 1)
        return int(n) + int(next)
    }

    on shadow {
        let status = "only-local"
        out = status
    }

    on declare_only {
        let status = "only-local"
        out = "declared"
    }

    on mutate_local {
        let count = "5"
        count = int(count) + 1
        out = count
    }

    on nested_assign {
        let count = "1"
        if true {
            count = int(count) + 1
        }
        out = count
    }

    on after_block {
        if true {
            let status = "block"
            out = status
        }
        label = status
    }

    on call_local {
        let status = "caller"
        out = local_shadow()
        label = status
    }

    on recursion {
        out = recurse(4)
    }

    on local_vs_state {
        let status = "local"
        out = status
        label = read_state_status()
    }

    build() {
        Column {
            Text(out)
        }
    }
}
"#;

    fn locals_vm() -> NilVM {
        let bytes = crate::compile_source(LOCALS_NIL, "scopes").expect("compile");
        crate::load_package(&bytes).expect("load")
    }

    #[test]
    fn a_local_shadows_state_inside_its_block_only() {
        let mut vm = locals_vm();
        assert!(vm.dispatch_event("shadow", "tap"));
        assert_eq!(vm.get_state("out"), Some("only-local"));
        // The app state variable of the same name was not written.
        assert_eq!(vm.get_state("status"), Some("app"));
    }

    #[test]
    fn assigning_to_a_local_does_not_write_state() {
        let mut vm = locals_vm();
        assert!(vm.dispatch_event("mutate_local", "tap"));
        assert_eq!(vm.get_state("out"), Some("6"));
        assert_eq!(vm.get_state("count"), Some("0"));
    }

    #[test]
    fn an_inner_block_updates_the_enclosing_local() {
        let mut vm = locals_vm();
        assert!(vm.dispatch_event("nested_assign", "tap"));
        assert_eq!(vm.get_state("out"), Some("2"));
        assert_eq!(vm.get_state("count"), Some("0"));
    }

    #[test]
    fn a_local_is_invisible_after_its_block_ends() {
        let mut vm = locals_vm();
        assert!(vm.dispatch_event("after_block", "tap"));
        assert_eq!(vm.get_state("out"), Some("block"));
        // Outside the block the name resolves to app state again.
        assert_eq!(vm.get_state("label"), Some("app"));
    }

    #[test]
    fn locals_are_isolated_between_caller_and_callee() {
        let mut vm = locals_vm();
        assert!(vm.dispatch_event("call_local", "tap"));
        // The callee's own `let` wins inside the callee...
        assert_eq!(vm.get_state("out"), Some("function"));
        // ...and the caller's local is unchanged by the call.
        assert_eq!(vm.get_state("label"), Some("caller"));
        assert_eq!(vm.get_state("status"), Some("app"));
    }

    #[test]
    fn a_callee_cannot_read_the_callers_local() {
        let mut vm = locals_vm();
        assert!(vm.dispatch_event("local_vs_state", "tap"));
        assert_eq!(vm.get_state("out"), Some("local"));
        // read_state_status() sees app state, not the caller's `let status`.
        assert_eq!(vm.get_state("label"), Some("app"));
    }

    #[test]
    fn local_variables_are_independent_per_recursive_call() {
        let mut vm = locals_vm();
        assert!(vm.dispatch_event("recursion", "tap"));
        assert_eq!(vm.get_state("out"), Some("10"));
    }

    #[test]
    fn locals_do_not_enter_persistent_state() {
        let mut vm = locals_vm();
        vm.grant_capability("storage.write");
        assert!(vm.dispatch_event("declare_only", "tap"));
        assert_eq!(vm.get_state("out"), Some("declared"));

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("state.json");
        vm.save_persistent_state(&path).expect("save state");
        let json = std::fs::read_to_string(&path).expect("read state");
        // The block-local value never reached `state`, so it cannot be saved.
        assert!(!json.contains("only-local"), "{json}");
        assert_eq!(vm.get_state("status"), Some("app"));
    }

    const DIAG_NIL: &str = "app Diag {\n    @State count: string = \"0\"\n    @State out: string = \"\"\n\n    on boom {\n        count = 1 / 0\n    }\n\n    on unknown {\n        out = missing\n    }\n\n    build() {\n        Column {\n            Text(out)\n        }\n    }\n}\n";

    fn diag_vm() -> NilVM {
        let bytes = crate::compile_source(DIAG_NIL, "diag").expect("compile");
        crate::load_package(&bytes).expect("load")
    }

    #[test]
    fn a_dispatch_error_names_the_failing_statement_position() {
        let mut vm = diag_vm();
        assert!(!vm.dispatch_event("boom", "tap"));
        let reason = vm.last_error.clone().expect("error");
        assert!(reason.contains("DivideByZero"), "{reason}");
        assert!(reason.contains("line 6, column 9"), "{reason}");
        assert!(reason.contains("near 'count'"), "{reason}");
    }

    #[test]
    fn an_unknown_variable_error_names_its_statement_position() {
        let mut vm = diag_vm();
        assert!(!vm.dispatch_event("unknown", "tap"));
        let reason = vm.last_error.clone().expect("error");
        assert!(reason.contains("UnknownVariable"), "{reason}");
        assert!(reason.contains("line 10, column 9"), "{reason}");
        assert!(reason.contains("near 'out'"), "{reason}");
    }

    /// Pins the VM half of the capability table's "callers" column: the legacy
    /// host-call path may execute storage writes only, never network/audio.
    #[test]
    fn the_legacy_host_call_only_runs_rows_that_allow_it() {
        let mut vm = make_test_vm();
        vm.grant_capability("network");
        vm.grant_capability("storage.read");
        vm.grant_capability("storage.write");
        vm.grant_capability("audio");

        assert_eq!(
            vm.invoke_host_call("db.write", "count=7"),
            Ok("storage:ok:count=7".into())
        );
        assert_eq!(vm.get_state("count"), Some("7"));

        for op in [
            "db.read",
            "storage.read",
            "net.fetch",
            "matrix.send",
            "audio.play",
        ] {
            let err = vm
                .invoke_host_call(op, "x")
                .expect_err("legacy path must not execute this row");
            assert!(err.contains("NoNativeBinding"), "{op}: {err}");
        }
        // Authorization still happens first, so an ungranted op reports the
        // capability, not a missing binding.
        vm.revoke_capability("network");
        let err = vm.invoke_host_call("net.fetch", "x").expect_err("denied");
        assert!(err.contains("CapabilityDenied"), "{err}");
    }

    fn handler_vm_with(states: &[(&str, &str)], body: &str) -> NilVM {
        let mut source = String::from("app Fuzz {\n");
        for (name, value) in states {
            source.push_str(&format!("    @State {name}: string = \"{value}\"\n"));
        }
        source.push_str(body);
        source.push_str("\n}\n");
        let bytes = crate::compile_source(&source, "fuzz").expect("compile");
        crate::load_package(&bytes).expect("load")
    }

    #[test]
    fn integer_overflow_is_a_typed_error_not_a_panic() {
        let mut vm = handler_vm_with(
            &[
                ("a", "9223372036854775807"),
                ("b", "2"),
                ("c", "-9223372036854775808"),
            ],
            "    on add {\n        a = a + b\n    }\n    on mul {\n        a = a * b\n    }\n    on div {\n        a = c / -1\n    }\n    on rem {\n        a = c % -1\n    }\n",
        );

        for event in ["add", "mul", "div", "rem"] {
            assert!(!vm.dispatch_event(event, "tap"), "{event} must fail");
            let reason = vm.last_error.clone().expect("typed error");
            assert!(reason.contains("Overflow"), "{event}: {reason}");
        }
        // The grammar does not spell unary minus before a name, so exercise
        // `-i64::MIN` through the same evaluator directly.
        let stmts = vec![Stmt::Assign {
            target: "a".into(),
            value: Expr::Unary {
                op: UnOp::Neg,
                expr: Box::new(Expr::Var("c".into())),
            },
        }];
        vm.steps_left = MAX_HANDLER_STEPS;
        let err = match vm.exec_block(&stmts) {
            Err(error) => error,
            Ok(_) => panic!("negating i64::MIN must fail"),
        };
        assert!(err.contains("Overflow"), "{err}");
        // The failed statements did not change state.
        assert_eq!(vm.get_state("a"), Some("9223372036854775807"));
    }

    #[test]
    fn a_runaway_string_concatenation_is_a_typed_error() {
        let mut vm = handler_vm_with(
            &[("s", "x")],
            "    on grow {\n        s = s + s\n        s = s + s\n        s = s + s\n    }\n",
        );
        // Force the value over the ceiling directly: the point is that the
        // check exists, not how many loop iterations it takes to get there.
        vm.update_state("s", &"x".repeat(MAX_VALUE_BYTES));
        assert!(!vm.dispatch_event("grow", "tap"));
        let reason = vm.last_error.clone().expect("typed error");
        assert!(reason.contains("ValueTooLarge"), "{reason}");
        // `upper` is bounded the same way.
        vm.update_state("s", &"ß".repeat(MAX_VALUE_BYTES / 2 + 1));
        let stmts = vec![Stmt::Assign {
            target: "s".into(),
            value: Expr::Call {
                name: "upper".into(),
                args: vec![Expr::Var("s".into())],
            },
        }];
        vm.steps_left = MAX_HANDLER_STEPS;
        let err = match vm.exec_block(&stmts) {
            Err(error) => error,
            Ok(_) => panic!("upper() must be bounded"),
        };
        assert!(err.contains("ValueTooLarge"), "{err}");
    }

    #[test]
    fn ternary_evaluates_only_the_taken_arm() {
        let mut vm = handler_vm_with(
            &[("out", "unset")],
            "    on pick {\n        out = 1 > 0 ? \"yes\" : 1 / 0\n    }\n    on pick_else {\n        out = 1 < 0 ? 1 / 0 : \"no\"\n    }\n",
        );
        assert!(vm.dispatch_event("pick", "tap"));
        assert_eq!(vm.get_state("out"), Some("yes"));
        assert!(vm.dispatch_event("pick_else", "tap"));
        assert_eq!(vm.get_state("out"), Some("no"));
    }

    #[test]
    fn for_range_counts_in_both_directions() {
        let mut vm = handler_vm_with(
            &[("total", "0")],
            "    on up {\n        for i in 0..5 {\n            total = int(total) + i\n        }\n    }\n    on down {\n        for i in 3..0 {\n            total = int(total) + i\n        }\n    }\n    on incl {\n        for i in 0..=4 {\n            total = int(total) + i\n        }\n    }\n",
        );
        assert!(vm.dispatch_event("up", "tap"));
        assert_eq!(vm.get_state("total"), Some("10"));
        vm.update_state("total", "0");
        assert!(vm.dispatch_event("down", "tap"));
        assert_eq!(vm.get_state("total"), Some("6"));
        vm.update_state("total", "0");
        assert!(vm.dispatch_event("incl", "tap"));
        assert_eq!(vm.get_state("total"), Some("10"));
    }

    #[test]
    fn for_over_a_string_yields_characters() {
        let mut vm = handler_vm_with(
            &[("out", "")],
            "    on chars {\n        for c in \"aBc\" {\n            out = out + c\n        }\n    }\n",
        );
        assert!(vm.dispatch_event("chars", "tap"));
        assert_eq!(vm.get_state("out"), Some("aBc"));
    }

    #[test]
    fn for_continue_still_advances_the_cursor() {
        // The increment runs before the body for exactly this reason: a
        // `continue` must not spin on the same element forever.
        let mut vm = handler_vm_with(
            &[("total", "0")],
            "    on odds {\n        for i in 0..6 {\n            if i % 2 == 0 {\n                continue\n            }\n            total = int(total) + i\n        }\n    }\n",
        );
        assert!(vm.dispatch_event("odds", "tap"));
        assert_eq!(vm.get_state("total"), Some("9"));
    }

    #[test]
    fn for_over_a_non_string_is_refused_by_name() {
        let mut vm = handler_vm_with(
            &[("n", "5"), ("out", "")],
            "    on bad {\n        for c in n {\n            out = out + c\n        }\n    }\n",
        );
        assert!(!vm.dispatch_event("bad", "tap"));
        let reason = vm.last_error.clone().expect("typed error");
        assert!(reason.contains("for-in over"), "{reason}");
    }
}
