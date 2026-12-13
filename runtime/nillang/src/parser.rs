// runtime/nillang/src/parser.rs — Parser for NilLang source files
use crate::ast::*;
use std::fmt;

/// A parse failure with the 1-based source position and the offending token.
///
/// The public API stays `Result`-shaped; this type only adds context to the
/// previous bare `String` message. `Display` renders
/// `message (line L, column C, near 'token')`, which is what `nilc` prints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
    pub line: usize,
    pub column: usize,
    pub token: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (line {}, column {}, near '{}')",
            self.message, self.line, self.column, self.token
        )
    }
}

impl std::error::Error for ParseError {}

impl From<ParseError> for String {
    fn from(error: ParseError) -> Self {
        error.to_string()
    }
}

pub type ParseResult<T> = Result<T, ParseError>;

pub struct Parser<'a> {
    input: &'a str,
    pos: usize,
    /// How many `while` blocks lexically enclose the statement being parsed.
    /// `break`/`continue` are only legal when this is non-zero, and a function
    /// body starts at zero so it cannot reach into its caller's loop.
    loop_depth: usize,
    /// Counter for parser-generated `for` desugaring names (`__for_i_0`, ...),
    /// so nested loops never share a cursor.
    for_counter: usize,
}

impl<'a> Parser<'a> {
    pub fn new(input: &'a str) -> Self {
        Self {
            input,
            pos: 0,
            loop_depth: 0,
            for_counter: 0,
        }
    }

    fn error<T>(&self, message: impl Into<String>) -> ParseResult<T> {
        Err(self.error_here(message))
    }

    fn error_here(&self, message: impl Into<String>) -> ParseError {
        self.error_at(self.pos, message)
    }

    fn error_at(&self, pos: usize, message: impl Into<String>) -> ParseError {
        let (line, column) = self.line_column(pos);
        ParseError {
            message: message.into(),
            line,
            column,
            token: self.token_at(pos),
        }
    }

    /// 1-based line/column of a byte offset. Columns count characters, not
    /// bytes, so UTF-8 source (the nilsend strings are Bengali) reports what a
    /// person sees.
    fn line_column(&self, pos: usize) -> (usize, usize) {
        let pos = pos.min(self.input.len());
        let mut line = 1;
        let mut column = 1;
        for c in self.input[..pos].chars() {
            if c == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
        }
        (line, column)
    }

    /// The token starting at `pos`: a word, a single punctuation character, or
    /// `end of file`.
    fn token_at(&self, pos: usize) -> String {
        let pos = pos.min(self.input.len());
        let rest = &self.input[pos..];
        let mut word = String::new();
        for c in rest.chars() {
            if c.is_alphanumeric() || c == '_' || c == '@' {
                word.push(c);
            } else {
                break;
            }
        }
        if !word.is_empty() {
            return word;
        }
        match rest.chars().next() {
            Some(c) => {
                if c == '"' {
                    let mut literal = String::from(c);
                    literal.extend(rest[c.len_utf8()..].chars().take_while(|ch| *ch != '"'));
                    if literal.len() > 1 {
                        literal.push('"');
                    }
                    literal
                } else {
                    c.to_string()
                }
            }
            None => "end of file".to_string(),
        }
    }

    fn skip_whitespace(&mut self) {
        while self.pos < self.input.len() {
            let rest = &self.input[self.pos..];
            if rest.starts_with("//") {
                if let Some(nl) = rest.find('\n') {
                    self.pos += nl + 1;
                } else {
                    self.pos = self.input.len();
                }
            } else if rest.starts_with("/*") {
                if let Some(end) = rest.find("*/") {
                    self.pos += end + 2;
                } else {
                    self.pos = self.input.len();
                }
            } else {
                let c = rest.chars().next().unwrap();
                if c.is_whitespace() {
                    self.pos += c.len_utf8();
                } else {
                    break;
                }
            }
        }
    }

    fn advance_char(&mut self) {
        if let Some(c) = self.input[self.pos..].chars().next() {
            self.pos += c.len_utf8();
        }
    }

    fn peek_char(&mut self) -> Option<char> {
        self.skip_whitespace();
        self.input[self.pos..].chars().next()
    }

    fn peek_word(&mut self) -> Option<&'a str> {
        self.skip_whitespace();
        let s = &self.input[self.pos..];
        let mut len = 0;
        for c in s.chars() {
            if c.is_alphanumeric() || c == '_' || c == '@' {
                len += c.len_utf8();
            } else {
                break;
            }
        }
        if len > 0 {
            Some(&s[..len])
        } else {
            None
        }
    }

    fn consume_char(&mut self, expected: char) -> bool {
        self.skip_whitespace();
        if let Some(c) = self.peek_char() {
            if c == expected {
                self.pos += c.len_utf8();
                return true;
            }
        }
        false
    }

    fn next_word(&mut self) -> Option<&'a str> {
        self.skip_whitespace();
        let word = self.peek_word()?;
        self.pos += word.len();
        Some(word)
    }

    fn parse_string_literal(&mut self) -> Option<String> {
        self.skip_whitespace();
        let rest = &self.input[self.pos..];
        if !rest.starts_with('"') {
            return None;
        }
        let after_quote = &rest[1..];
        let mut end = 0;
        let mut escaped = false;
        let mut out = String::new();
        for (i, c) in after_quote.char_indices() {
            if escaped {
                out.push(c);
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                end = i + 1;
                break;
            } else {
                out.push(c);
            }
        }
        if end > 0 {
            self.pos += 1 + end;
            Some(out)
        } else {
            None
        }
    }

    pub fn parse(&mut self) -> ParseResult<Program> {
        let mut program = Program {
            imports: Vec::new(),
            structs: Vec::new(),
            apps: Vec::new(),
            components: Vec::new(),
        };

        while self.pos < self.input.len() {
            self.skip_whitespace();
            if self.pos >= self.input.len() {
                break;
            }

            let word = match self.peek_word() {
                Some(w) => w,
                None => {
                    self.advance_char();
                    continue;
                }
            };

            match word {
                "import" => {
                    self.next_word();
                    let imp = self.parse_import()?;
                    program.imports.push(imp);
                }
                "struct" => {
                    self.next_word();
                    let st = self.parse_struct()?;
                    program.structs.push(st);
                }
                "app" => {
                    self.next_word();
                    let app = self.parse_app()?;
                    program.apps.push(app);
                }
                "component" => {
                    self.next_word();
                    let comp = self.parse_component()?;
                    program.components.push(comp);
                }
                _ => {
                    self.pos += word.len();
                }
            }
        }

        Ok(program)
    }

    fn parse_import(&mut self) -> ParseResult<ImportStmt> {
        let mut symbols = Vec::new();
        if self.consume_char('{') {
            while let Some(w) = self.next_word() {
                if w != "," && w != "}" {
                    symbols.push(w.to_string());
                }
                if self.consume_char('}') {
                    break;
                }
                self.consume_char(',');
            }
        }

        let from_word = self.next_word().unwrap_or("");
        if from_word != "from" {
            return self.error("Expected 'from' after import symbols");
        }

        let source = self.parse_string_literal().unwrap_or_default();
        Ok(ImportStmt { symbols, source })
    }

    fn parse_struct(&mut self) -> ParseResult<StructDef> {
        let name = self
            .next_word()
            .ok_or_else(|| self.error_here("Expected struct name"))?
            .to_string();
        if !self.consume_char('{') {
            return self.error("Expected '{' after struct name");
        }

        let mut fields = Vec::new();
        while self.pos < self.input.len() {
            self.skip_whitespace();
            if self.consume_char('}') {
                break;
            }
            let field_name = match self.next_word() {
                Some(w) => w.to_string(),
                None => break,
            };
            self.consume_char(':');
            let field_type = self.next_word().unwrap_or("any").to_string();
            fields.push(StructField {
                name: field_name,
                field_type,
            });
            self.consume_char(';');
        }

        Ok(StructDef { name, fields })
    }

    fn parse_app(&mut self) -> ParseResult<AppDef> {
        let name = self
            .next_word()
            .ok_or_else(|| self.error_here("Expected app name"))?
            .to_string();
        if !self.consume_char('{') {
            return self.error("Expected '{' after app name");
        }

        let mut state_vars = Vec::new();
        let mut root_ui = None;
        let mut natives = Vec::new();
        let mut handlers = Vec::new();
        let mut functions = Vec::new();

        while self.pos < self.input.len() {
            self.skip_whitespace();
            if self.consume_char('}') {
                break;
            }

            let word = match self.peek_word() {
                Some(w) => w,
                None => {
                    self.advance_char();
                    continue;
                }
            };

            if word == "@State" {
                self.next_word();
                let vname = self.next_word().unwrap_or("").to_string();
                self.consume_char(':');
                let vtype = self.next_word().unwrap_or("string").to_string();
                let mut vval = String::new();
                if self.consume_char('=') {
                    if let Some(s) = self.parse_string_literal() {
                        vval = s;
                    } else {
                        vval = self.next_word().unwrap_or("").to_string();
                    }
                }
                state_vars.push(StateVar {
                    name: vname,
                    var_type: vtype,
                    initial_value: vval,
                });
            } else if word == "@Native" {
                self.next_word();
                let native = self.parse_native_decl()?;
                natives.push(native);
            } else if word == "on" {
                self.next_word();
                let handler = self.parse_handler()?;
                handlers.push(handler);
            } else if word == "func" || word == "fn" {
                // `fn` is the canonical spelling (the Go implementation);
                // `func` remains accepted so existing packages keep parsing.
                self.next_word();
                let function = self.parse_func()?;
                functions.push(function);
            } else if word == "build" {
                self.next_word();
                if self.consume_char('(') {
                    self.consume_char(')');
                }
                if self.consume_char('{') {
                    if let Ok(ui) = self.parse_ui_element() {
                        root_ui = Some(ui);
                    }
                    while self.pos < self.input.len() {
                        self.skip_whitespace();
                        if self.peek_char() == Some('}') {
                            self.consume_char('}');
                            break;
                        }
                        self.advance_char();
                    }
                }
            } else {
                self.next_word();
            }
        }

        Ok(AppDef {
            name,
            state_vars,
            root_ui,
            natives,
            handlers,
            functions,
        })
    }

    fn parse_func(&mut self) -> ParseResult<FuncDef> {
        let name = self
            .next_word()
            .ok_or_else(|| self.error_here("Expected a function name after 'fn'"))?
            .to_string();
        let mut params = Vec::new();
        if self.consume_char('(') && !self.consume_char(')') {
            loop {
                let param = self
                    .next_word()
                    .ok_or_else(|| {
                        self.error_here(format!("Expected a parameter name in {name}()"))
                    })?
                    .to_string();
                params.push(param);
                if self.consume_char(',') {
                    continue;
                }
                if self.consume_char(')') {
                    break;
                }
                return self.error(format!("Expected ',' or ')' in {name}() parameters"));
            }
        }
        if !self.consume_char('{') {
            return self.error(format!("Expected '{{' after fn {name}()"));
        }
        // A function body has its own loop context: `break`/`continue` inside
        // it can only target a loop written in the function, never the loop of
        // a caller (and a bare one is a parse error, not a runtime surprise).
        let enclosing_loops = std::mem::take(&mut self.loop_depth);
        let body = self.parse_block();
        self.loop_depth = enclosing_loops;
        let body = body?;
        Ok(FuncDef { name, params, body })
    }

    // ─── Event handlers and statements ──────────────────────────────────────

    fn parse_handler(&mut self) -> ParseResult<Handler> {
        let event = self
            .next_word()
            .ok_or_else(|| self.error_here("Expected an event name after 'on'"))?
            .to_string();
        if !self.consume_char('{') {
            return self.error(format!("Expected '{{' after 'on {event}'"));
        }
        let enclosing_loops = std::mem::take(&mut self.loop_depth);
        let body = self.parse_block();
        self.loop_depth = enclosing_loops;
        let body = body?;
        Ok(Handler { event, body })
    }

    /// Parses statements until the matching `}` (consumed).
    fn parse_block(&mut self) -> ParseResult<Vec<Stmt>> {
        let mut stmts = Vec::new();
        loop {
            self.skip_whitespace();
            if self.pos >= self.input.len() {
                return self.error("Unterminated block (missing '}')");
            }
            if self.consume_char('}') {
                break;
            }
            stmts.push(self.parse_stmt()?);
        }
        Ok(stmts)
    }

    /// Parses one statement and records where it starts. The span wrapper is
    /// what lets a dispatch failure name a line/column without changing the
    /// shape of every statement variant.
    fn parse_stmt(&mut self) -> ParseResult<Stmt> {
        self.skip_whitespace();
        let start = self.pos;
        let (line, column) = self.line_column(start);
        let token = self.token_at(start);
        let stmt = self.parse_stmt_inner()?;
        Ok(Stmt::Spanned {
            span: Span {
                line,
                column,
                token,
            },
            stmt: Box::new(stmt),
        })
    }

    fn parse_stmt_inner(&mut self) -> ParseResult<Stmt> {
        self.skip_whitespace();
        let word = self.peek_word().unwrap_or("");

        if word == "if" {
            self.next_word();
            let cond = self.parse_expr()?;
            if !self.consume_char('{') {
                return self.error("Expected '{' after if condition");
            }
            let then_body = self.parse_block()?;
            let mut else_body = Vec::new();
            if self.peek_word() == Some("else") {
                self.next_word();
                if !self.consume_char('{') {
                    return self.error("Expected '{' after else");
                }
                else_body = self.parse_block()?;
            }
            return Ok(Stmt::If {
                cond,
                then_body,
                else_body,
            });
        }

        if word == "let" {
            self.next_word();
            let name = self
                .next_word()
                .ok_or_else(|| self.error_here("Expected a local variable name after 'let'"))?
                .to_string();
            if !self.consume_char('=') {
                return self.error(format!("Expected '=' after 'let {name}'"));
            }
            let value = self.parse_expr()?;
            self.consume_char(';');
            return Ok(Stmt::Let { name, value });
        }

        if word == "break" || word == "continue" {
            let start = self.pos;
            let keyword = word.to_string();
            self.next_word();
            self.consume_char(';');
            if self.loop_depth == 0 {
                return Err(self.error_at(start, format!("'{keyword}' outside a loop")));
            }
            return Ok(if keyword == "break" {
                Stmt::Break
            } else {
                Stmt::Continue
            });
        }

        if word == "native" {
            self.next_word();
            let name = self
                .next_word()
                .ok_or_else(|| self.error_here("Expected a native operation name after 'native'"))?
                .to_string();
            self.consume_char(';');
            return Ok(Stmt::NativeCall { name });
        }

        if word == "for" {
            return self.parse_for();
        }

        if word == "while" {
            self.next_word();
            let cond = self.parse_expr()?;
            if !self.consume_char('{') {
                return self.error("Expected '{' after while condition");
            }
            self.loop_depth += 1;
            let body = self.parse_block();
            self.loop_depth -= 1;
            let body = body?;
            return Ok(Stmt::While { cond, body });
        }

        if word == "return" {
            self.next_word();
            let value = self.parse_expr()?;
            self.consume_char(';');
            return Ok(Stmt::Return(value));
        }

        if word.is_empty() {
            return self.error("Expected a statement");
        }

        // Assignment: `<state> = <expr>`. `==` here would be a bare
        // expression statement, which the language does not have.
        let target = self.next_word().unwrap_or("").to_string();
        if self.peek_op("==") {
            return self.error("A statement cannot start with a comparison");
        }
        if !self.consume_char('=') {
            return self.error(format!("Expected '=' after '{target}'"));
        }
        let value = self.parse_expr()?;
        self.consume_char(';');
        Ok(Stmt::Assign { target, value })
    }

    // ─── Expressions (precedence climbing, lowest first) ────────────────────

    fn eat_op(&mut self, op: &str) -> bool {
        self.skip_whitespace();
        if self.input[self.pos..].starts_with(op) {
            self.pos += op.len();
            true
        } else {
            false
        }
    }

    fn peek_op(&mut self, op: &str) -> bool {
        self.skip_whitespace();
        self.input[self.pos..].starts_with(op)
    }

    pub(crate) fn parse_expr(&mut self) -> ParseResult<Expr> {
        self.parse_ternary()
    }

    fn parse_ternary(&mut self) -> ParseResult<Expr> {
        let cond = self.parse_or()?;
        if self.eat_op("?") {
            let then_expr = self.parse_expr()?;
            if !self.eat_op(":") {
                return self.error("Expected ':' in ternary expression");
            }
            let else_expr = self.parse_ternary()?;
            return Ok(Expr::Ternary {
                cond: Box::new(cond),
                then_expr: Box::new(then_expr),
                else_expr: Box::new(else_expr),
            });
        }
        Ok(cond)
    }

    fn parse_or(&mut self) -> ParseResult<Expr> {
        let mut left = self.parse_and()?;
        while self.eat_op("||") {
            let right = self.parse_and()?;
            left = Expr::Binary {
                op: BinOp::Or,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> ParseResult<Expr> {
        let mut left = self.parse_equality()?;
        while self.eat_op("&&") {
            let right = self.parse_equality()?;
            left = Expr::Binary {
                op: BinOp::And,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_equality(&mut self) -> ParseResult<Expr> {
        let mut left = self.parse_comparison()?;
        loop {
            let op = if self.eat_op("==") {
                BinOp::Eq
            } else if self.eat_op("!=") {
                BinOp::Ne
            } else {
                break;
            };
            let right = self.parse_comparison()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_comparison(&mut self) -> ParseResult<Expr> {
        let mut left = self.parse_additive()?;
        loop {
            let op = if self.eat_op("<=") {
                BinOp::Le
            } else if self.eat_op(">=") {
                BinOp::Ge
            } else if self.eat_op("<") {
                BinOp::Lt
            } else if self.eat_op(">") {
                BinOp::Gt
            } else {
                break;
            };
            let right = self.parse_additive()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_additive(&mut self) -> ParseResult<Expr> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = if self.eat_op("+") {
                BinOp::Add
            } else if self.eat_op("-") {
                BinOp::Sub
            } else {
                break;
            };
            let right = self.parse_multiplicative()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> ParseResult<Expr> {
        let mut left = self.parse_unary()?;
        loop {
            let op = if self.eat_op("*") {
                BinOp::Mul
            } else if self.eat_op("/") {
                BinOp::Div
            } else if self.eat_op("%") {
                BinOp::Mod
            } else {
                break;
            };
            let right = self.parse_unary()?;
            left = Expr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> ParseResult<Expr> {
        if self.eat_op("!") {
            return Ok(Expr::Unary {
                op: UnOp::Not,
                expr: Box::new(self.parse_unary()?),
            });
        }
        // A leading `-` is negation only when a digit follows; otherwise it is
        // a subtraction that the caller already consumed.
        {
            let save = self.pos;
            if self.eat_op("-") {
                self.skip_whitespace();
                if self.peek_char().is_some_and(|c| c.is_ascii_digit()) {
                    return Ok(Expr::Unary {
                        op: UnOp::Neg,
                        expr: Box::new(self.parse_unary()?),
                    });
                }
                self.pos = save;
            }
        }
        self.parse_primary()
    }

    /// Whether the string literal at the cursor contains a `\(` interpolation
    /// the subset runtime cannot evaluate. Scanned on the raw source because
    /// the literal parser has already unescaped it away by then.
    fn string_literal_has_interpolation(&mut self) -> bool {
        self.skip_whitespace();
        let rest = &self.input[self.pos..];
        if !rest.starts_with('"') {
            return false;
        }
        let mut escaped = false;
        for c in rest[1..].chars() {
            if escaped {
                if c == '(' {
                    return true;
                }
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                break;
            }
        }
        false
    }

    fn parse_primary(&mut self) -> ParseResult<Expr> {
        self.skip_whitespace();
        // Constructs the subset runtime has no values for are refused by
        // name here, rather than failing later with a generic parse error
        // that reads like a typo in the program.
        if self.peek_char() == Some('[') {
            return self.error("array literals are not supported by the subset runtime yet");
        }
        if self.peek_char() == Some('{') {
            return self.error("hash literals are not supported by the subset runtime yet");
        }
        if self.string_literal_has_interpolation() {
            return self.error("string interpolation is not supported by the subset runtime yet");
        }
        let expr = self.parse_primary_inner()?;
        self.skip_whitespace();
        if self.peek_char() == Some('[') {
            return self.error("indexing is not supported by the subset runtime yet");
        }
        if self.peek_char() == Some('.') && !self.input[self.pos..].starts_with("..") {
            return self.error("member access is not supported by the subset runtime yet");
        }
        Ok(expr)
    }

    fn parse_primary_inner(&mut self) -> ParseResult<Expr> {
        self.skip_whitespace();
        if let Some(text) = self.parse_string_literal() {
            return Ok(Expr::Str(text));
        }

        if let Some(c) = self.peek_char() {
            if c.is_ascii_digit() {
                let start = self.pos;
                while self.input[self.pos..]
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_digit())
                {
                    self.pos += 1;
                }
                let raw = &self.input[start..self.pos];
                let value = raw
                    .parse::<i64>()
                    .map_err(|e| self.error_here(format!("Invalid integer '{raw}': {e}")))?;
                return Ok(Expr::Int(value));
            }
        }

        if self.consume_char('(') {
            let inner = self.parse_expr()?;
            if !self.consume_char(')') {
                return self.error("Expected ')'");
            }
            return Ok(inner);
        }

        let name = self
            .next_word()
            .ok_or_else(|| self.error_here("Expected an expression"))?
            .to_string();
        if name == "true" {
            return Ok(Expr::Bool(true));
        }
        if name == "false" {
            return Ok(Expr::Bool(false));
        }

        if self.consume_char('(') {
            let mut args = Vec::new();
            if !self.consume_char(')') {
                loop {
                    args.push(self.parse_expr()?);
                    if self.consume_char(',') {
                        continue;
                    }
                    if self.consume_char(')') {
                        break;
                    }
                    return self.error(format!("Expected ',' or ')' in {name}() arguments"));
                }
            }
            return Ok(Expr::Call { name, args });
        }

        Ok(Expr::Var(name))
    }

    /// Parses a `for` loop by desugaring it into a `while`, the same lowering
    /// the canonical implementation uses: a range counts a cursor up or down
    /// by the sign of its span, and a string iterates its characters by
    /// index. The increment runs before the body, after the per-iteration
    /// bindings, so `continue` still advances the cursor. Arrays have no
    /// value in this runtime yet; `__for_len` refuses them by name at run
    /// time instead of the loop quietly doing nothing.
    fn parse_for(&mut self) -> ParseResult<Stmt> {
        self.next_word(); // `for`
        let var = self
            .next_word()
            .ok_or_else(|| self.error_here("Expected a loop variable after 'for'"))?
            .to_string();
        let mut index_var: Option<String> = None;
        if self.consume_char(',') {
            index_var = Some(
                self.next_word()
                    .ok_or_else(|| self.error_here("Expected an index variable after ',' in for"))?
                    .to_string(),
            );
        }
        if self.next_word() != Some("in") {
            return self.error("Expected 'in' after the for loop variable");
        }
        let first = self.parse_expr()?;
        let inclusive = if self.eat_op("..=") {
            Some(true)
        } else if self.eat_op("..") {
            Some(false)
        } else {
            None
        };
        let range_end = match inclusive {
            Some(_) => Some(self.parse_expr()?),
            None => None,
        };
        if !self.consume_char('{') {
            return self.error("Expected '{' after for iterable");
        }

        self.for_counter += 1;
        let id = self.for_counter;
        let cursor = format!("__for_i_{id}");
        let mut setup: Vec<Stmt> = Vec::new();
        let mut pre_body: Vec<Stmt> = Vec::new();
        let cond: Expr;
        let increment: Stmt;

        if let Some(end) = range_end {
            let inclusive = inclusive.unwrap_or(false);
            let start_name = format!("__for_start_{id}");
            let end_name = format!("__for_end_{id}");
            let step_name = format!("__for_step_{id}");
            setup.push(Stmt::Let {
                name: start_name.clone(),
                value: first,
            });
            setup.push(Stmt::Let {
                name: end_name.clone(),
                value: end,
            });
            setup.push(Stmt::Let {
                name: step_name.clone(),
                value: Expr::Ternary {
                    cond: Box::new(Expr::Binary {
                        op: BinOp::Ge,
                        left: Box::new(Expr::Var(end_name.clone())),
                        right: Box::new(Expr::Var(start_name.clone())),
                    }),
                    then_expr: Box::new(Expr::Int(1)),
                    else_expr: Box::new(Expr::Int(-1)),
                },
            });
            setup.push(Stmt::Let {
                name: cursor.clone(),
                value: Expr::Var(start_name),
            });
            let ascending = Expr::Binary {
                op: if inclusive { BinOp::Le } else { BinOp::Lt },
                left: Box::new(Expr::Var(cursor.clone())),
                right: Box::new(Expr::Var(end_name.clone())),
            };
            let descending = Expr::Binary {
                op: if inclusive { BinOp::Ge } else { BinOp::Gt },
                left: Box::new(Expr::Var(cursor.clone())),
                right: Box::new(Expr::Var(end_name.clone())),
            };
            cond = Expr::Ternary {
                cond: Box::new(Expr::Binary {
                    op: BinOp::Eq,
                    left: Box::new(Expr::Var(step_name.clone())),
                    right: Box::new(Expr::Int(1)),
                }),
                then_expr: Box::new(ascending),
                else_expr: Box::new(descending),
            };
            if let Some(index) = &index_var {
                pre_body.push(Stmt::Let {
                    name: index.clone(),
                    value: Expr::Var(cursor.clone()),
                });
            }
            pre_body.push(Stmt::Let {
                name: var.clone(),
                value: Expr::Var(cursor.clone()),
            });
            increment = Stmt::Assign {
                target: cursor.clone(),
                value: Expr::Binary {
                    op: BinOp::Add,
                    left: Box::new(Expr::Var(cursor)),
                    right: Box::new(Expr::Var(step_name)),
                },
            };
        } else {
            let coll = format!("__for_coll_{id}");
            setup.push(Stmt::Let {
                name: coll.clone(),
                value: first,
            });
            setup.push(Stmt::Let {
                name: cursor.clone(),
                value: Expr::Int(0),
            });
            cond = Expr::Binary {
                op: BinOp::Lt,
                left: Box::new(Expr::Var(cursor.clone())),
                right: Box::new(Expr::Call {
                    name: "__for_len".to_string(),
                    args: vec![Expr::Var(coll.clone())],
                }),
            };
            if let Some(index) = &index_var {
                pre_body.push(Stmt::Let {
                    name: index.clone(),
                    value: Expr::Var(cursor.clone()),
                });
            }
            pre_body.push(Stmt::Let {
                name: var.clone(),
                value: Expr::Call {
                    name: "__char_at".to_string(),
                    args: vec![Expr::Var(coll), Expr::Var(cursor.clone())],
                },
            });
            increment = Stmt::Assign {
                target: cursor.clone(),
                value: Expr::Binary {
                    op: BinOp::Add,
                    left: Box::new(Expr::Var(cursor)),
                    right: Box::new(Expr::Int(1)),
                },
            };
        }

        self.loop_depth += 1;
        let body = self.parse_block();
        self.loop_depth -= 1;
        let mut loop_body = pre_body;
        loop_body.push(increment);
        loop_body.extend(body?);
        setup.push(Stmt::While {
            cond,
            body: loop_body,
        });
        Ok(Stmt::Block(setup))
    }

    /// Parses `@Native <name> = "<host.op>" (<arg>, ...) -> <result>`.
    ///
    /// The trailing `-> <result>` is optional: an app may declare a fire-and-
    /// forget operation.
    fn parse_native_decl(&mut self) -> ParseResult<NativeDecl> {
        let name = self
            .next_word()
            .ok_or_else(|| self.error_here("Expected native operation name after @Native"))?
            .to_string();
        if !self.consume_char('=') {
            return self.error(format!("Expected '=' after @Native {name}"));
        }
        let capability = self.parse_string_literal().ok_or_else(|| {
            self.error_here(format!("Expected a capability string for @Native {name}"))
        })?;

        let mut args = Vec::new();
        if self.consume_char('(') {
            while let Some(arg) = self.next_word() {
                args.push(arg.to_string());
                if !self.consume_char(',') {
                    break;
                }
            }
            if !self.consume_char(')') {
                return self.error(format!("Expected ')' closing @Native {name} arguments"));
            }
        }

        let mut result = None;
        if self.consume_char('-') {
            self.consume_char('>');
            result = self.next_word().map(|word| word.to_string());
        }
        self.consume_char(';');

        Ok(NativeDecl {
            name,
            capability,
            args,
            result,
        })
    }

    fn parse_component(&mut self) -> ParseResult<ComponentDef> {
        let name = self
            .next_word()
            .ok_or_else(|| self.error_here("Expected component name"))?
            .to_string();
        if !self.consume_char('{') {
            return self.error("Expected '{' after component name");
        }

        let mut props = Vec::new();
        let mut root_ui = None;

        while self.pos < self.input.len() {
            self.skip_whitespace();
            if self.consume_char('}') {
                break;
            }

            let word = match self.peek_word() {
                Some(w) => w,
                None => {
                    self.advance_char();
                    continue;
                }
            };

            if word == "prop" {
                self.next_word();
                let pname = self.next_word().unwrap_or("").to_string();
                self.consume_char(':');
                let ptype = self.next_word().unwrap_or("any").to_string();
                props.push(StructField {
                    name: pname,
                    field_type: ptype,
                });
            } else if word == "build" {
                self.next_word();
                if self.consume_char('(') {
                    self.consume_char(')');
                }
                if self.consume_char('{') {
                    if let Ok(ui) = self.parse_ui_element() {
                        root_ui = Some(ui);
                    }
                    while self.pos < self.input.len() {
                        self.skip_whitespace();
                        if self.peek_char() == Some('}') {
                            self.consume_char('}');
                            break;
                        }
                        self.advance_char();
                    }
                }
            } else {
                self.next_word();
            }
        }

        Ok(ComponentDef {
            name,
            props,
            root_ui,
        })
    }

    fn parse_ui_element(&mut self) -> ParseResult<UIElement> {
        self.skip_whitespace();
        let tag = self
            .next_word()
            .ok_or_else(|| self.error_here("Expected UI element tag"))?
            .to_string();
        let mut text_content = None;

        if self.consume_char('(') {
            if let Some(s) = self.parse_string_literal() {
                text_content = Some(s);
            }
            self.consume_char(')');
        }

        let mut properties = Vec::new();
        let mut children = Vec::new();

        if self.consume_char('{') {
            while self.pos < self.input.len() {
                self.skip_whitespace();
                if self.consume_char('}') {
                    break;
                }

                // Check if it's a child UI element or property
                let word = match self.peek_word() {
                    Some(w) => w,
                    None => {
                        self.advance_char();
                        continue;
                    }
                };

                // Common declarative tags
                if [
                    "Column", "Row", "Stack", "Text", "Button", "Input", "Progress", "WebView",
                    "LazyList",
                ]
                .contains(&word)
                {
                    if let Ok(child) = self.parse_ui_element() {
                        children.push(child);
                    }
                } else {
                    let prop_name = self.next_word().unwrap_or("").to_string();
                    if self.consume_char(':') {
                        let val = if let Some(s) = self.parse_string_literal() {
                            s
                        } else {
                            self.next_word().unwrap_or("").to_string()
                        };
                        properties.push(UIProperty {
                            name: prop_name,
                            value: val,
                        });
                    }
                }
            }
        }

        Ok(UIElement {
            tag,
            text_content,
            properties,
            children,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(source: &str) -> ParseResult<Program> {
        Parser::new(source).parse()
    }

    fn contains_let(stmts: &[Stmt]) -> bool {
        stmts.iter().any(|stmt| match stmt {
            Stmt::Let { .. } => true,
            Stmt::Spanned { stmt, .. } => contains_let(std::slice::from_ref(stmt)),
            Stmt::If {
                then_body,
                else_body,
                ..
            } => contains_let(then_body) || contains_let(else_body),
            Stmt::While { body, .. } => contains_let(body),
            _ => false,
        })
    }

    fn contains_break(stmts: &[Stmt]) -> bool {
        stmts.iter().any(|stmt| match stmt {
            Stmt::Break => true,
            Stmt::Spanned { stmt, .. } => contains_break(std::slice::from_ref(stmt)),
            Stmt::If {
                then_body,
                else_body,
                ..
            } => contains_break(then_body) || contains_break(else_body),
            Stmt::While { body, .. } => contains_break(body),
            _ => false,
        })
    }

    #[test]
    fn break_outside_a_loop_is_a_parse_error_with_position() {
        let source = "app A {\n    on tick {\n        break\n    }\n}\n";
        let error = parse(source).expect_err("break outside a loop must not parse");
        assert_eq!(error.line, 3);
        assert_eq!(error.column, 9);
        assert_eq!(error.token, "break");
        assert!(error.message.contains("outside a loop"), "{error}");
        assert!(error.to_string().contains("line 3, column 9"), "{error}");
    }

    #[test]
    fn continue_outside_a_loop_is_a_parse_error_with_position() {
        let source = "app A {\n    on tick {\n        continue\n    }\n}\n";
        let error = parse(source).expect_err("continue outside a loop must not parse");
        assert_eq!(error.line, 3);
        assert_eq!(error.column, 9);
        assert_eq!(error.token, "continue");
        assert!(error.message.contains("outside a loop"), "{error}");
    }

    #[test]
    fn break_inside_an_if_nested_in_a_loop_parses() {
        let source = "app A {\n    on tick {\n        while true {\n            if true {\n                break\n            }\n        }\n    }\n}\n";
        let program = parse(source).expect("nested break is legal");
        let body = &program.apps[0].handlers[0].body;
        assert!(contains_break(body));
    }

    #[test]
    fn a_function_body_has_its_own_loop_context() {
        let with_own_loop = "app A {\n    func f() {\n        while true {\n            break\n        }\n    }\n}\n";
        assert!(parse(with_own_loop).is_ok());

        let without_loop = "app A {\n    func f() {\n        break\n    }\n}\n";
        let error = parse(without_loop).expect_err("a function body starts outside a loop");
        assert_eq!(error.line, 3);
        assert_eq!(error.column, 9);
        assert_eq!(error.token, "break");
    }

    #[test]
    fn let_parses_as_a_statement() {
        let source = "app A {\n    on tick {\n        let n = 1\n        n = n + 1\n    }\n}\n";
        let program = parse(source).expect("let is part of the grammar");
        let body = &program.apps[0].handlers[0].body;
        assert!(contains_let(body));
    }

    #[test]
    fn fn_is_an_alias_for_func() {
        // `fn` is the canonical spelling; existing `func` packages keep
        // parsing. Both must reach the same FuncDef shape.
        let canonical = "app A {\n    fn add(a, b) {\n        return a + b\n    }\n}\n";
        let program = parse(canonical).expect("fn parses");
        assert_eq!(program.apps[0].functions.len(), 1);
        assert_eq!(program.apps[0].functions[0].name, "add");
        assert_eq!(program.apps[0].functions[0].params, vec!["a", "b"]);
    }

    #[test]
    fn ternary_parses() {
        let source = "app A {\n    on tick {\n        let n = 1 > 0 ? 10 : 20\n    }\n}\n";
        assert!(parse(source).is_ok());
    }

    #[test]
    fn for_range_and_string_parse() {
        let range = "app A {\n    on tick {\n        for i in 0..3 {\n            total = total + i\n        }\n    }\n}\n";
        assert!(parse(range).is_ok());
        let inclusive = "app A {\n    on tick {\n        for i in 3..=1 {\n            total = total + i\n        }\n    }\n}\n";
        assert!(parse(inclusive).is_ok());
        let text = "app A {\n    on tick {\n        for c in \"ab\" {\n            out = out + c\n        }\n    }\n}\n";
        assert!(parse(text).is_ok());
    }

    #[test]
    fn unsupported_constructs_are_refused_by_name() {
        let array = "app A {\n    on tick {\n        let xs = [1, 2]\n    }\n}\n";
        let error = parse(array).expect_err("array literals must be refused");
        assert!(
            error.message.contains("array literals are not supported"),
            "{error}"
        );

        let hash = "app A {\n    on tick {\n        let h = {\"a\": 1}\n    }\n}\n";
        let error = parse(hash).expect_err("hash literals must be refused");
        assert!(
            error.message.contains("hash literals are not supported"),
            "{error}"
        );

        let member = "app A {\n    on tick {\n        let y = x.field\n    }\n}\n";
        let error = parse(member).expect_err("member access must be refused");
        assert!(
            error.message.contains("member access is not supported"),
            "{error}"
        );

        let indexed = "app A {\n    on tick {\n        let y = xs[0]\n    }\n}\n";
        let error = parse(indexed).expect_err("indexing must be refused");
        assert!(
            error.message.contains("indexing is not supported"),
            "{error}"
        );

        let interp = "app A {\n    on tick {\n        let s = \"v=\\(x)\"\n    }\n}\n";
        let error = parse(interp).expect_err("interpolation must be refused");
        assert!(
            error
                .message
                .contains("string interpolation is not supported"),
            "{error}"
        );
    }
}
