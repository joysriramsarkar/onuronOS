// runtime/nillang/src/parser.rs — Parser for NilLang source files
use crate::ast::*;

pub struct Parser<'a> {
    input: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    pub fn new(input: &'a str) -> Self {
        Self { input, pos: 0 }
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

    pub fn parse(&mut self) -> Result<Program, String> {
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

    fn parse_import(&mut self) -> Result<ImportStmt, String> {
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
            return Err("Expected 'from' after import symbols".to_string());
        }

        let source = self.parse_string_literal().unwrap_or_default();
        Ok(ImportStmt { symbols, source })
    }

    fn parse_struct(&mut self) -> Result<StructDef, String> {
        let name = self.next_word().ok_or("Expected struct name")?.to_string();
        if !self.consume_char('{') {
            return Err("Expected '{' after struct name".to_string());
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

    fn parse_app(&mut self) -> Result<AppDef, String> {
        let name = self.next_word().ok_or("Expected app name")?.to_string();
        if !self.consume_char('{') {
            return Err("Expected '{' after app name".to_string());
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
            } else if word == "func" {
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

    fn parse_func(&mut self) -> Result<FuncDef, String> {
        let name = self
            .next_word()
            .ok_or("Expected a function name after 'func'")?
            .to_string();
        let mut params = Vec::new();
        if self.consume_char('(') {
            if !self.consume_char(')') {
                loop {
                    let param = self
                        .next_word()
                        .ok_or_else(|| format!("Expected a parameter name in {name}()"))?
                        .to_string();
                    params.push(param);
                    if self.consume_char(',') {
                        continue;
                    }
                    if self.consume_char(')') {
                        break;
                    }
                    return Err(format!("Expected ',' or ')' in {name}() parameters"));
                }
            }
        }
        if !self.consume_char('{') {
            return Err(format!("Expected '{{' after func {name}()"));
        }
        let body = self.parse_block()?;
        Ok(FuncDef { name, params, body })
    }

    // ─── Event handlers and statements ──────────────────────────────────────

    fn parse_handler(&mut self) -> Result<Handler, String> {
        let event = self
            .next_word()
            .ok_or("Expected an event name after 'on'")?
            .to_string();
        if !self.consume_char('{') {
            return Err(format!("Expected '{{' after 'on {event}'"));
        }
        let body = self.parse_block()?;
        Ok(Handler { event, body })
    }

    /// Parses statements until the matching `}` (consumed).
    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        let mut stmts = Vec::new();
        loop {
            self.skip_whitespace();
            if self.pos >= self.input.len() {
                return Err("Unterminated block (missing '}')".to_string());
            }
            if self.consume_char('}') {
                break;
            }
            stmts.push(self.parse_stmt()?);
        }
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<Stmt, String> {
        self.skip_whitespace();
        let word = self.peek_word().unwrap_or("");

        if word == "if" {
            self.next_word();
            let cond = self.parse_expr()?;
            if !self.consume_char('{') {
                return Err("Expected '{' after if condition".to_string());
            }
            let then_body = self.parse_block()?;
            let mut else_body = Vec::new();
            if self.peek_word() == Some("else") {
                self.next_word();
                if !self.consume_char('{') {
                    return Err("Expected '{' after else".to_string());
                }
                else_body = self.parse_block()?;
            }
            return Ok(Stmt::If {
                cond,
                then_body,
                else_body,
            });
        }

        if word == "native" {
            self.next_word();
            let name = self
                .next_word()
                .ok_or("Expected a native operation name after 'native'")?
                .to_string();
            self.consume_char(';');
            return Ok(Stmt::NativeCall { name });
        }

        if word == "while" {
            self.next_word();
            let cond = self.parse_expr()?;
            if !self.consume_char('{') {
                return Err("Expected '{' after while condition".to_string());
            }
            let body = self.parse_block()?;
            return Ok(Stmt::While { cond, body });
        }

        if word == "return" {
            self.next_word();
            let value = self.parse_expr()?;
            self.consume_char(';');
            return Ok(Stmt::Return(value));
        }

        if word.is_empty() {
            return Err("Expected a statement".to_string());
        }

        // Assignment: `<state> = <expr>`. `==` here would be a bare
        // expression statement, which the language does not have.
        let target = self.next_word().unwrap_or("").to_string();
        if self.peek_op("==") {
            return Err("A statement cannot start with a comparison".to_string());
        }
        if !self.consume_char('=') {
            return Err(format!("Expected '=' after '{target}'"));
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

    pub(crate) fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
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

    fn parse_and(&mut self) -> Result<Expr, String> {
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

    fn parse_equality(&mut self) -> Result<Expr, String> {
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

    fn parse_comparison(&mut self) -> Result<Expr, String> {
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

    fn parse_additive(&mut self) -> Result<Expr, String> {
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

    fn parse_multiplicative(&mut self) -> Result<Expr, String> {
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

    fn parse_unary(&mut self) -> Result<Expr, String> {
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

    fn parse_primary(&mut self) -> Result<Expr, String> {
        self.skip_whitespace();
        if let Some(text) = self.parse_string_literal() {
            return Ok(Expr::Str(text));
        }

        if let Some(c) = self.peek_char() {
            if c.is_ascii_digit() {
                let start = self.pos;
                while self
                    .input[self.pos..]
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_digit())
                {
                    self.pos += 1;
                }
                let raw = &self.input[start..self.pos];
                let value = raw
                    .parse::<i64>()
                    .map_err(|e| format!("Invalid integer '{raw}': {e}"))?;
                return Ok(Expr::Int(value));
            }
        }

        if self.consume_char('(') {
            let inner = self.parse_expr()?;
            if !self.consume_char(')') {
                return Err("Expected ')'".to_string());
            }
            return Ok(inner);
        }

        let name = self
            .next_word()
            .ok_or("Expected an expression")?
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
                    return Err(format!("Expected ',' or ')' in {name}() arguments"));
                }
            }
            return Ok(Expr::Call { name, args });
        }

        Ok(Expr::Var(name))
    }

    /// Parses `@Native <name> = "<host.op>" (<arg>, ...) -> <result>`.
    ///
    /// The trailing `-> <result>` is optional: an app may declare a fire-and-
    /// forget operation.
    fn parse_native_decl(&mut self) -> Result<NativeDecl, String> {
        let name = self
            .next_word()
            .ok_or("Expected native operation name after @Native")?
            .to_string();
        if !self.consume_char('=') {
            return Err(format!("Expected '=' after @Native {name}"));
        }
        let capability = self
            .parse_string_literal()
            .ok_or_else(|| format!("Expected a capability string for @Native {name}"))?;

        let mut args = Vec::new();
        if self.consume_char('(') {
            while let Some(arg) = self.next_word() {
                args.push(arg.to_string());
                if !self.consume_char(',') {
                    break;
                }
            }
            if !self.consume_char(')') {
                return Err(format!("Expected ')' closing @Native {name} arguments"));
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

    fn parse_component(&mut self) -> Result<ComponentDef, String> {
        let name = self
            .next_word()
            .ok_or("Expected component name")?
            .to_string();
        if !self.consume_char('{') {
            return Err("Expected '{' after component name".to_string());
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

    fn parse_ui_element(&mut self) -> Result<UIElement, String> {
        self.skip_whitespace();
        let tag = self
            .next_word()
            .ok_or("Expected UI element tag")?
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
