use crate::ast::*;
use crate::lexer::{LexOutcome, SpannedToken, Token, tokenize};

#[derive(Debug, Clone, PartialEq)]
pub enum ParseOutcome {
    Ast(Script),
    Fallback(String),
}

pub fn parse_script(input: &str) -> ParseOutcome {
    let tokens = match tokenize(input) {
        LexOutcome::Tokens(t) => t,
        LexOutcome::Fallback(r) => return ParseOutcome::Fallback(r),
    };

    let mut p = Parser {
        tokens,
        pos: 0,
        allow_comma: true,
    };
    match p.parse_script_until(None) {
        Ok(script) => ParseOutcome::Ast(script),
        Err(reason) => ParseOutcome::Fallback(reason),
    }
}

struct Parser {
    tokens: Vec<SpannedToken>,
    pos: usize,
    allow_comma: bool,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos).map(|t| &t.kind)
    }

    fn peek_spanned(&self) -> Option<&SpannedToken> {
        self.tokens.get(self.pos)
    }

    fn peek_n(&self, n: usize) -> Option<&Token> {
        self.tokens.get(self.pos + n).map(|t| &t.kind)
    }

    fn next(&mut self) -> Option<SpannedToken> {
        if self.pos < self.tokens.len() {
            let tok = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(tok)
        } else {
            None
        }
    }

    fn skip_separators(&mut self) {
        while matches!(self.peek(), Some(Token::Semi | Token::Newline)) {
            self.pos += 1;
        }
    }

    fn skip_newlines(&mut self) {
        while matches!(self.peek(), Some(Token::Newline)) {
            self.pos += 1;
        }
    }

    fn parse_script_until(&mut self, end_tok: Option<Token>) -> Result<Script, String> {
        let mut statements = Vec::new();
        self.skip_separators();

        while let Some(tok) = self.peek() {
            if let Some(ref end) = end_tok {
                if tok == end {
                    break;
                }
            }
            let stmt = self.parse_statement()?;
            statements.push(stmt);
            self.skip_separators();
        }

        if let Some(ref end) = end_tok {
            match self.peek() {
                Some(tok) if tok == end => {
                    self.pos += 1;
                }
                _ => return Err(format!("expected closing token {:?}", end)),
            }
        }

        Ok(Script { statements })
    }

    fn parse_statement(&mut self) -> Result<Statement, String> {
        // Support script-level attributes before `param(...)`, e.g. `[CmdletBinding()] param(...)`
        if self.try_skip_param_attributes() {
            return Ok(Statement::Param(self.parse_param_block()?));
        }

        if let Some(Token::Word(w)) = self.peek() {
            if !w.quoted {
                if let Some(lit) = w.as_simple_literal() {
                    match lit.to_ascii_lowercase().as_str() {
                        "if" => return self.parse_if(),
                        "foreach" => {
                            // `foreach ($x in ...)` is control flow; `foreach { ... }` or `foreach Name` is ForEach-Object alias!
                            if matches!(self.peek_n(1), Some(Token::LParen)) {
                                return self.parse_foreach();
                            }
                        }
                        "while" => return self.parse_while(),
                        "for" => return self.parse_for(),
                        "do" => return self.parse_do(),
                        "switch" => return self.parse_switch(),
                        "try" => return self.parse_try(),
                        "trap" => return self.parse_trap(),
                        "throw" => return self.parse_throw(),
                        "return" => return self.parse_return(),
                        "param" => return Ok(Statement::Param(self.parse_param_block()?)),
                        "function" => return self.parse_function(),
                        "break" => {
                            self.pos += 1;
                            return Ok(Statement::Break);
                        }
                        "continue" => {
                            self.pos += 1;
                            return Ok(Statement::Continue);
                        }
                        "filter" | "class" | "enum" | "using" => {
                            return Err(format!("keyword '{}' delegated to pwsh", lit));
                        }
                        _ => {}
                    }
                }
            }
        }

        Ok(Statement::Chain(self.parse_chain()?))
    }

    fn parse_if(&mut self) -> Result<Statement, String> {
        self.pos += 1; // consume 'if'
        let mut branches = Vec::new();

        let cond = self.parse_paren_expr()?;
        self.skip_newlines();
        let body = self.parse_braced_script()?;
        branches.push((cond, body));

        loop {
            self.skip_newlines();
            if let Some(Token::Word(w)) = self.peek() {
                if !w.quoted {
                    if let Some(lit) = w.as_simple_literal() {
                        if lit.eq_ignore_ascii_case("elseif") {
                            self.pos += 1;
                            let c = self.parse_paren_expr()?;
                            self.skip_newlines();
                            let b = self.parse_braced_script()?;
                            branches.push((c, b));
                            continue;
                        }
                        if lit.eq_ignore_ascii_case("else") {
                            self.pos += 1;
                            self.skip_newlines();
                            let else_body = self.parse_braced_script()?;
                            return Ok(Statement::If {
                                branches,
                                else_branch: Some(else_body),
                            });
                        }
                    }
                }
            }
            break;
        }

        Ok(Statement::If {
            branches,
            else_branch: None,
        })
    }

    fn parse_foreach(&mut self) -> Result<Statement, String> {
        self.pos += 1; // consume 'foreach'
        self.expect(Token::LParen)?;
        self.skip_newlines();

        let var_name = match self.next() {
            Some(SpannedToken {
                kind: Token::Word(w),
                ..
            }) if !w.quoted && w.parts.len() == 1 => match &w.parts[0] {
                WordPart::Var(v) => v.clone(),
                _ => return Err("expected loop variable in foreach".into()),
            },
            _ => return Err("expected loop variable in foreach".into()),
        };

        match self.next() {
            Some(SpannedToken {
                kind: Token::Word(w),
                ..
            }) if !w.quoted && w.as_simple_literal().is_some_and(|s| s.eq_ignore_ascii_case("in")) => {}
            _ => return Err("expected 'in' in foreach".into()),
        }

        let iterable = self.parse_expr()?;
        self.skip_newlines();
        self.expect(Token::RParen)?;
        self.skip_newlines();
        let body = self.parse_braced_script()?;

        Ok(Statement::ForEach {
            var_name,
            iterable,
            body,
        })
    }

    fn parse_while(&mut self) -> Result<Statement, String> {
        self.pos += 1; // consume 'while'
        let cond = self.parse_paren_expr()?;
        self.skip_newlines();
        let body = self.parse_braced_script()?;
        Ok(Statement::While { cond, body })
    }

    fn parse_for(&mut self) -> Result<Statement, String> {
        self.pos += 1; // consume 'for'
        self.expect(Token::LParen)?;
        self.skip_newlines();

        let init = if matches!(self.peek(), Some(Token::Semi)) {
            None
        } else {
            Some(Box::new(Statement::Chain(self.parse_chain()?)))
        };
        self.expect(Token::Semi)?;
        self.skip_newlines();

        let cond = if matches!(self.peek(), Some(Token::Semi)) {
            None
        } else {
            Some(self.parse_expr()?)
        };
        self.expect(Token::Semi)?;
        self.skip_newlines();

        let step = if matches!(self.peek(), Some(Token::RParen)) {
            None
        } else {
            Some(Box::new(Statement::Chain(self.parse_chain()?)))
        };
        self.skip_newlines();
        self.expect(Token::RParen)?;
        self.skip_newlines();
        let body = self.parse_braced_script()?;

        Ok(Statement::For {
            init,
            cond,
            step,
            body,
        })
    }

    fn parse_do(&mut self) -> Result<Statement, String> {
        self.pos += 1; // consume 'do'
        self.skip_newlines();
        let body = self.parse_braced_script()?;
        self.skip_newlines();
        let is_until = match self.next() {
            Some(SpannedToken {
                kind: Token::Word(w),
                ..
            }) if !w.quoted => match w.as_simple_literal().map(|s| s.to_ascii_lowercase()).as_deref() {
                Some("while") => false,
                Some("until") => true,
                _ => return Err("expected 'while' or 'until' after 'do { ... }'".into()),
            },
            _ => return Err("expected 'while' or 'until' after 'do { ... }'".into()),
        };
        self.skip_newlines();
        let cond = self.parse_paren_expr()?;
        Ok(Statement::Do {
            body,
            cond,
            is_until,
        })
    }

    fn parse_switch(&mut self) -> Result<Statement, String> {
        self.pos += 1; // consume 'switch'
        let mut regex = false;
        let mut wildcard = false;
        let mut case_sensitive = false;
        let mut file = false;

        while let Some(Token::Word(w)) = self.peek() {
            if !w.quoted {
                if let Some(lit) = w.as_simple_literal() {
                    match lit.to_ascii_lowercase().as_str() {
                        "-regex" => {
                            regex = true;
                            self.pos += 1;
                            continue;
                        }
                        "-wildcard" => {
                            wildcard = true;
                            self.pos += 1;
                            continue;
                        }
                        "-casesensitive" => {
                            case_sensitive = true;
                            self.pos += 1;
                            continue;
                        }
                        "-exact" => {
                            self.pos += 1;
                            continue;
                        }
                        "-file" => {
                            file = true;
                            self.pos += 1;
                            continue;
                        }
                        other if other.starts_with('-') => {
                            return Err(format!("switch parameter '{}'", lit));
                        }
                        _ => {}
                    }
                }
            }
            break;
        }

        let expr = if file && !matches!(self.peek(), Some(Token::LParen)) {
            self.parse_postfix()?
        } else {
            self.parse_paren_expr()?
        };
        self.skip_newlines();
        self.expect(Token::LBrace)?;
        self.skip_separators();

        let mut clauses = Vec::new();
        while !matches!(self.peek(), Some(Token::RBrace) | None) {
            let pattern = if let Some(Token::Word(w)) = self.peek() {
                if !w.quoted && w.as_simple_literal().is_some_and(|s| s.eq_ignore_ascii_case("default")) {
                    self.pos += 1;
                    SwitchPattern::Default
                } else if !w.quoted && !self.starts_expression() {
                    let word = match self.next() {
                        Some(SpannedToken { kind: Token::Word(w), .. }) => w,
                        _ => unreachable!(),
                    };
                    SwitchPattern::Value(Expr::String(word))
                } else {
                    SwitchPattern::Value(self.parse_expr()?)
                }
            } else {
                SwitchPattern::Value(self.parse_expr()?)
            };

            self.skip_newlines();
            let body = self.parse_braced_script()?;
            clauses.push((pattern, body));
            self.skip_separators();
        }
        self.expect(Token::RBrace)?;

        Ok(Statement::Switch {
            regex,
            wildcard,
            case_sensitive,
            file,
            expr,
            clauses,
        })
    }

    fn parse_try(&mut self) -> Result<Statement, String> {
        self.pos += 1; // consume 'try'
        self.skip_newlines();
        let try_body = self.parse_braced_script()?;

        let mut catches = Vec::new();
        let mut finally_body = None;

        loop {
            self.skip_newlines();
            let is_catch = matches!(
                self.peek(),
                Some(Token::Word(w))
                    if !w.quoted
                        && w.as_simple_literal()
                            .is_some_and(|s| s.eq_ignore_ascii_case("catch"))
            );
            if !is_catch {
                break;
            }
            self.pos += 1;
            self.skip_newlines();
            let mut types = Vec::new();
            while matches!(self.peek(), Some(Token::LBracket)) {
                let tname = self.parse_type_name()?;
                types.push(tname);
                self.skip_newlines();
                if matches!(self.peek(), Some(Token::Comma)) {
                    self.pos += 1;
                    self.skip_newlines();
                }
            }
            let body = self.parse_braced_script()?;
            catches.push(CatchClause { types, body });
        }

        self.skip_newlines();
        if let Some(Token::Word(w)) = self.peek() {
            if !w.quoted && w.as_simple_literal().is_some_and(|s| s.eq_ignore_ascii_case("finally")) {
                self.pos += 1;
                self.skip_newlines();
                finally_body = Some(self.parse_braced_script()?);
            }
        }

        if catches.is_empty() && finally_body.is_none() {
            return Err("try statement requires catch or finally block".into());
        }

        Ok(Statement::Try {
            try_body,
            catches,
            finally_body,
        })
    }

    fn parse_trap(&mut self) -> Result<Statement, String> {
        self.pos += 1; // consume 'trap'
        self.skip_newlines();
        let mut types = Vec::new();
        while matches!(self.peek(), Some(Token::LBracket)) {
            types.push(self.parse_type_name()?);
            self.skip_newlines();
        }
        let body = self.parse_braced_script()?;
        Ok(Statement::Trap { types, body })
    }

    fn parse_throw(&mut self) -> Result<Statement, String> {
        self.pos += 1; // consume 'throw'
        if self.at_element_end() {
            Ok(Statement::Throw(None))
        } else {
            Ok(Statement::Throw(Some(self.parse_expr()?)))
        }
    }

    fn parse_return(&mut self) -> Result<Statement, String> {
        self.pos += 1; // consume 'return'
        if self.at_element_end() {
            Ok(Statement::Return(None))
        } else {
            let checkpoint = self.pos;
            if self.starts_expression() {
                let expr = self.parse_expr()?;
                if matches!(self.peek(), Some(Token::Pipe)) {
                    self.pos = checkpoint;
                    let pipe = self.parse_pipeline()?;
                    Ok(Statement::Return(Some(Expr::Paren(Box::new(Chain {
                        first: pipe,
                        rest: Vec::new(),
                    })))))
                } else {
                    Ok(Statement::Return(Some(expr)))
                }
            } else {
                let pipe = self.parse_pipeline()?;
                Ok(Statement::Return(Some(Expr::Paren(Box::new(Chain {
                    first: pipe,
                    rest: Vec::new(),
                })))))
            }
        }
    }

    /// If the upcoming tokens are one or more PowerShell attribute blocks (`[CmdletBinding()]`,
    /// `[OutputType([string])]`, etc.) followed immediately by `param(...)`, skip the attribute
    /// blocks so the parser is positioned right on `param` and return `true`. Otherwise restore
    /// `self.pos` and return `false`.
    fn try_skip_param_attributes(&mut self) -> bool {
        if !matches!(self.peek(), Some(Token::LBracket)) {
            return false;
        }
        let saved = self.pos;
        let mut skipped_any = false;
        while matches!(self.peek(), Some(Token::LBracket)) {
            self.pos += 1; // consume `[`
            let mut bracket_depth = 1usize;
            let mut saw_paren = false;
            while let Some(tok) = self.next() {
                match tok.kind {
                    Token::LBracket => bracket_depth += 1,
                    Token::RBracket => {
                        bracket_depth -= 1;
                        if bracket_depth == 0 {
                            break;
                        }
                    }
                    Token::LParen => saw_paren = true,
                    _ => {}
                }
            }
            if bracket_depth != 0 || !saw_paren {
                self.pos = saved;
                return false;
            }
            skipped_any = true;
            self.skip_newlines();
        }

        if skipped_any {
            if let Some(Token::Word(w)) = self.peek() {
                if !w.quoted
                    && w.as_simple_literal()
                        .is_some_and(|s| s.eq_ignore_ascii_case("param"))
                {
                    return true;
                }
            }
        }
        self.pos = saved;
        false
    }

    fn parse_param_block(&mut self) -> Result<Vec<ParamDef>, String> {
        self.pos += 1; // consume 'param'
        self.skip_newlines();
        self.parse_param_list()
    }

    fn parse_param_list(&mut self) -> Result<Vec<ParamDef>, String> {
        self.expect(Token::LParen)?;
        self.skip_newlines();

        let mut params = Vec::new();
        while !matches!(self.peek(), Some(Token::RParen) | None) {
            let mut cast: Option<CastType> = None;
            let mut is_switch = false;

            // Optional attributes like `[Parameter(...)]` and type casts like `[int]`, `[switch]`, `[object[]]`
            while matches!(self.peek(), Some(Token::LBracket)) {
                let save = self.pos;
                self.pos += 1;
                let _type_word = match self.next() {
                    Some(SpannedToken {
                        kind: Token::Word(w),
                        ..
                    }) if !w.quoted => w.as_simple_literal().unwrap_or("").to_string(),
                    _ => return Err("complex parameter attribute '[...]'".into()),
                };
                // Skip optional attribute arguments e.g. `[Parameter(Mandatory)]`
                if matches!(self.peek(), Some(Token::LParen)) {
                    let mut depth = 0usize;
                    while let Some(tok) = self.next() {
                        match tok.kind {
                            Token::LParen => depth += 1,
                            Token::RParen => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    self.expect(Token::RBracket)?;
                    self.skip_newlines();
                    continue;
                }
                self.pos = save;
                let full_type = self.parse_type_name()?;
                self.skip_newlines();

                if full_type.eq_ignore_ascii_case("switch") {
                    is_switch = true;
                } else if let Some(ct) = resolve_cast_type(&full_type) {
                    cast = Some(ct);
                }
            }

            let name = match self.next() {
                Some(SpannedToken {
                    kind: Token::Word(w),
                    ..
                }) if !w.quoted && w.parts.len() == 1 => match &w.parts[0] {
                    WordPart::Var(v) => v.clone(),
                    _ => return Err("expected parameter variable '$name'".into()),
                },
                _ => return Err("expected parameter variable '$name'".into()),
            };

            self.skip_newlines();
            let default = if matches!(self.peek(), Some(Token::Assign)) {
                self.pos += 1;
                self.skip_newlines();
                let prev = self.allow_comma;
                self.allow_comma = false;
                let expr = self.parse_expr();
                self.allow_comma = prev;
                Some(expr?)
            } else {
                None
            };

            params.push(ParamDef {
                name,
                cast,
                is_switch,
                default,
            });

            self.skip_newlines();
            if matches!(self.peek(), Some(Token::Comma)) {
                self.pos += 1;
                self.skip_newlines();
            } else {
                break;
            }
        }

        self.expect(Token::RParen)?;
        Ok(params)
    }

    fn parse_function(&mut self) -> Result<Statement, String> {
        self.pos += 1; // consume 'function'
        self.skip_newlines();

        let name = match self.next() {
            Some(SpannedToken {
                kind: Token::Word(w),
                ..
            }) if !w.quoted => w
                .as_simple_literal()
                .ok_or_else(|| "dynamic function name".to_string())?
                .to_string(),
            _ => return Err("expected function name".into()),
        };

        self.skip_newlines();
        let mut params = if matches!(self.peek(), Some(Token::LParen)) {
            self.parse_param_list()?
        } else {
            Vec::new()
        };

        self.skip_newlines();
        self.expect(Token::LBrace)?;
        self.skip_separators();

        // Optional inner `[CmdletBinding()] param(...)` block
        if self.try_skip_param_attributes() {
            params = self.parse_param_block()?;
            self.skip_separators();
        } else if let Some(Token::Word(w)) = self.peek() {
            if !w.quoted && w.as_simple_literal().is_some_and(|s| s.eq_ignore_ascii_case("param")) {
                params = self.parse_param_block()?;
                self.skip_separators();
            }
        }

        // Check for PS 7.3 named blocks: `begin {}`, `process {}`, `end {}`, `clean {}`
        let is_named_block_start = |p: &Parser| -> Option<&'static str> {
            if let Some(Token::Word(w)) = p.peek() {
                if !w.quoted {
                    if let Some(lit) = w.as_simple_literal() {
                        let lower = lit.to_ascii_lowercase();
                        let kind = match lower.as_str() {
                            "begin" => "begin",
                            "process" => "process",
                            "end" => "end",
                            "clean" => "clean",
                            _ => return None,
                        };
                        let mut k = 1;
                        while matches!(p.peek_n(k), Some(Token::Newline)) {
                            k += 1;
                        }
                        if matches!(p.peek_n(k), Some(Token::LBrace)) {
                            return Some(kind);
                        }
                    }
                }
            }
            None
        };

        if is_named_block_start(self).is_some() {
            let mut begin = None;
            let mut process = None;
            let mut end = None;
            let mut clean = None;

            while !matches!(self.peek(), Some(Token::RBrace) | None) {
                let Some(kind) = is_named_block_start(self) else {
                    return Err("unexpected statement outside begin/process/end/clean block".into());
                };
                self.pos += 1;
                self.skip_newlines();
                let blk = self.parse_braced_script()?;
                match kind {
                    "begin" => begin = Some(blk),
                    "process" => process = Some(blk),
                    "end" => end = Some(blk),
                    "clean" => clean = Some(blk),
                    _ => unreachable!(),
                }
                self.skip_separators();
            }
            self.expect(Token::RBrace)?;

            return Ok(Statement::Function(FunctionDef {
                name,
                params,
                begin,
                process,
                end,
                clean,
                body: None,
            }));
        }

        let body = self.parse_script_until(Some(Token::RBrace))?;
        Ok(Statement::Function(FunctionDef {
            name,
            params,
            begin: None,
            process: None,
            end: None,
            clean: None,
            body: Some(body),
        }))
    }

    fn parse_paren_expr(&mut self) -> Result<Expr, String> {
        self.expect(Token::LParen)?;
        self.skip_newlines();
        let prev = self.allow_comma;
        self.allow_comma = true;
        let chain = self.parse_chain();
        self.allow_comma = prev;
        let chain = chain?;
        self.skip_newlines();
        self.expect(Token::RParen)?;
        Ok(Expr::Paren(Box::new(chain)))
    }

    fn parse_braced_script(&mut self) -> Result<Script, String> {
        self.expect(Token::LBrace)?;
        let prev = self.allow_comma;
        self.allow_comma = true;
        let res = self.parse_script_until(Some(Token::RBrace));
        self.allow_comma = prev;
        res
    }

    fn expect(&mut self, expected: Token) -> Result<(), String> {
        match self.next() {
            Some(tok) if tok.kind == expected => Ok(()),
            other => Err(format!("expected {:?}, got {:?}", expected, other)),
        }
    }

    fn parse_chain(&mut self) -> Result<Chain, String> {
        let first = self.parse_pipeline()?;
        let mut rest = Vec::new();

        loop {
            let op = match self.peek() {
                Some(Token::AndAnd) => ChainOp::And,
                Some(Token::OrOr) => ChainOp::Or,
                _ => break,
            };
            self.pos += 1;
            self.skip_newlines();
            let rhs = self.parse_pipeline()?;
            rest.push((op, rhs));
        }

        Ok(Chain { first, rest })
    }

    fn parse_pipeline(&mut self) -> Result<Pipeline, String> {
        let mut elements = Vec::new();
        elements.push(self.parse_element()?);

        while matches!(self.peek(), Some(Token::Pipe)) {
            self.pos += 1;
            self.skip_newlines();
            elements.push(self.parse_element()?);
        }

        Ok(Pipeline { elements })
    }

    fn parse_element(&mut self) -> Result<PipelineElement, String> {
        // `exit [expr]`
        if let Some(Token::Word(w)) = self.peek() {
            if !w.quoted && w.as_simple_literal().is_some_and(|s| s.eq_ignore_ascii_case("exit")) {
                self.pos += 1;
                let code = if self.at_element_end() {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                return Ok(PipelineElement {
                    kind: ElementKind::Exit { code },
                    redirections: Vec::new(),
                });
            }
        }

        // Expression mode (including all assignment forms: `$x = ...`, `[int]$x = ...`,
        // `[Console]::OutputEncoding = ...`, `$obj.Prop = ...`, `$ht['k'] = ...`, `$a, $b = 1, 2`,
        // and right-associative chained assignments `$a = [Console]::OutputEncoding = ...`)
        if self.starts_expression() {
            let expr = self.parse_expr()?;
            if let Some(op) = self.peek().and_then(token_to_assign_op) {
                if is_assignable_expr(&expr) {
                    let target = expr_to_assign_target(expr).unwrap();
                    self.pos += 1;
                    self.skip_newlines();
                    let rhs = self.parse_assign_rhs()?;
                    return Ok(PipelineElement {
                        kind: ElementKind::Assign {
                            target,
                            op,
                            value: rhs,
                        },
                        redirections: Vec::new(),
                    });
                }
            }
            let redirections = self.parse_redirections()?;
            if !self.at_element_end() {
                return Err(format!(
                    "unexpected trailing token {:?} after expression",
                    self.peek()
                ));
            }
            return Ok(PipelineElement {
                kind: ElementKind::Expr(expr),
                redirections,
            });
        }

        // Command mode: optional `&` (call) or `.` (dot-source) invocation operator
        let invoke_mode = if matches!(self.peek(), Some(Token::Ampersand)) {
            self.pos += 1;
            InvokeMode::Call
        } else if matches!(
            self.peek(),
            Some(Token::Word(w)) if !w.quoted && w.as_simple_literal() == Some(".")
        ) && !self.peek_n(1).is_none_or(|t| {
            matches!(
                t,
                Token::Semi | Token::Newline | Token::Pipe | Token::RParen | Token::RBrace
            )
        }) {
            self.pos += 1;
            InvokeMode::DotSource
        } else {
            InvokeMode::Normal
        };

        let target = match self.peek() {
            Some(Token::LBrace) if invoke_mode != InvokeMode::Normal => {
                CommandTarget::ScriptBlock(self.parse_braced_script()?)
            }
            Some(Token::LParen | Token::DollarLParen) if invoke_mode != InvokeMode::Normal => {
                CommandTarget::Expr(self.parse_postfix()?)
            }
            _ => match self.next() {
                Some(SpannedToken { kind: Token::Word(w), .. }) => CommandTarget::Word(w),
                Some(SpannedToken { kind: Token::Question, .. }) => {
                    CommandTarget::Word(Word::literal("?"))
                }
                Some(SpannedToken { kind: Token::Percent, .. }) => {
                    CommandTarget::Word(Word::literal("%"))
                }
                Some(tok) => return Err(format!("unexpected command token {:?}", tok.kind)),
                None => return Err("unexpected end of script".into()),
            },
        };

        let mut args = Vec::new();
        let mut redirections = Vec::new();

        while !self.at_element_end() {
            match self.peek() {
                Some(Token::Redir { .. }) => {
                    redirections.push(self.parse_one_redirection()?);
                }
                Some(Token::Ampersand) => {
                    return Err("background job operator '&'".into());
                }
                _ => {
                    let arg = self.parse_command_arg()?;
                    // Comma-separated argument list e.g. `Select-Object Name, Length`
                    if matches!(self.peek(), Some(Token::Comma)) {
                        let mut list = vec![arg];
                        while matches!(self.peek(), Some(Token::Comma)) {
                            self.pos += 1;
                            self.skip_newlines();
                            list.push(self.parse_command_arg()?);
                        }
                        args.push(CommandArg::List(list));
                    } else {
                        args.push(arg);
                    }
                }
            }
        }

        Ok(PipelineElement {
            kind: ElementKind::Command(CommandNode {
                invoke_mode,
                target,
                args,
            }),
            redirections,
        })
    }

    fn parse_assign_rhs(&mut self) -> Result<AssignRhs, String> {
        let starts_control_stmt = matches!(
            self.peek(),
            Some(Token::Word(w)) if !w.quoted && w.as_simple_literal().is_some_and(|s| {
                let l = s.to_ascii_lowercase();
                matches!(l.as_str(), "if" | "for" | "while" | "do" | "switch" | "try")
                    || (l == "foreach" && matches!(self.peek_n(1), Some(Token::LParen)))
            })
        );
        if starts_control_stmt {
            return Ok(AssignRhs::Statement(Box::new(self.parse_statement()?)));
        }
        if self.starts_expression() {
            let checkpoint = self.pos;
            let expr = self.parse_expr()?;
            // Support right-associative chained assignments:
            // `$OutputEncoding = [Console]::InputEncoding = [Console]::OutputEncoding = [UTF8Encoding]::new()`
            if let Some(op) = self.peek().and_then(token_to_assign_op) {
                if is_assignable_expr(&expr) {
                    let target = expr_to_assign_target(expr).unwrap();
                    self.pos += 1;
                    self.skip_newlines();
                    let inner_rhs = self.parse_assign_rhs()?;
                    return Ok(AssignRhs::NestedAssign {
                        target: Box::new(target),
                        op,
                        value: Box::new(inner_rhs),
                    });
                }
            }
            // If followed by `|`, parse the whole RHS as a pipeline (e.g. `$x = 1..5 | Measure-Object`)
            if matches!(self.peek(), Some(Token::Pipe)) {
                self.pos = checkpoint;
                return Ok(AssignRhs::Pipeline(self.parse_pipeline()?));
            }
            return Ok(AssignRhs::Expr(expr));
        }
        Ok(AssignRhs::Pipeline(self.parse_pipeline()?))
    }

    fn parse_command_arg(&mut self) -> Result<CommandArg, String> {
        match self.peek() {
            Some(Token::Verbatim(_)) => {
                if let Some(SpannedToken {
                    kind: Token::Verbatim(raw),
                    ..
                }) = self.next()
                {
                    Ok(CommandArg::Verbatim(raw))
                } else {
                    unreachable!()
                }
            }
            Some(Token::LBrace) => {
                let script = self.parse_braced_script()?;
                Ok(CommandArg::ScriptBlock(script))
            }
            Some(Token::LParen | Token::DollarLParen | Token::AtLParen | Token::AtLBrace) => {
                let expr = self.parse_postfix()?;
                Ok(CommandArg::Expr(expr))
            }
            Some(Token::LBracket) => {
                // Allow type literals (`Should -BeOfType [int]`) or casts (`Write-Output [int]42`) as command args
                let prev = self.allow_comma;
                self.allow_comma = false;
                let expr = self.parse_unary();
                self.allow_comma = prev;
                Ok(CommandArg::Expr(expr?))
            }
            Some(Token::Word(_)) => {
                // If it's a variable/quoted string followed immediately by `.`, `?.`, `[`, `?[`, or `::`, parse as Expr!
                if matches!(
                    self.peek_n(1),
                    Some(
                        Token::Dot
                            | Token::QuestionDot
                            | Token::LBracket
                            | Token::QuestionLBracket
                            | Token::ColonColon
                    )
                ) && self.tokens.get(self.pos + 1).is_some_and(|t| !t.spaced)
                {
                    let expr = self.parse_postfix()?;
                    return Ok(CommandArg::Expr(expr));
                }
                if let Some(SpannedToken {
                    kind: Token::Word(w),
                    ..
                }) = self.next()
                {
                    if !w.quoted && !w.single_quoted {
                        if let Some(lit) = w.as_simple_literal() {
                            if let Some(var) = lit.strip_prefix('@') {
                                if !var.is_empty()
                                    && var
                                        .chars()
                                        .next()
                                        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                                    && var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                                {
                                    return Ok(CommandArg::Splat(var.to_string()));
                                }
                            }
                        }
                    }
                    Ok(CommandArg::Word(w))
                } else {
                    unreachable!()
                }
            }
            Some(Token::DotDot) => {
                self.pos += 1;
                Ok(CommandArg::Word(Word::literal("..")))
            }
            Some(Token::Dot) => {
                self.pos += 1;
                Ok(CommandArg::Word(Word::literal(".")))
            }
            Some(Token::Star) => {
                self.pos += 1;
                Ok(CommandArg::Word(Word::literal("*")))
            }
            Some(Token::Slash) => {
                self.pos += 1;
                Ok(CommandArg::Word(Word::literal("/")))
            }
            Some(Token::Plus) => {
                self.pos += 1;
                Ok(CommandArg::Word(Word::literal("+")))
            }
            Some(Token::Percent) => {
                self.pos += 1;
                Ok(CommandArg::Word(Word::literal("%")))
            }
            Some(Token::Question) => {
                self.pos += 1;
                Ok(CommandArg::Word(Word::literal("?")))
            }
            Some(Token::Colon) => {
                self.pos += 1;
                Ok(CommandArg::Word(Word::literal(":")))
            }
            Some(tok) => Err(format!("unsupported command argument token {:?}", tok)),
            None => Err("unexpected end of command arguments".into()),
        }
    }

    fn starts_expression(&self) -> bool {
        match self.peek() {
            Some(
                Token::LParen
                | Token::DollarLParen
                | Token::AtLParen
                | Token::AtLBrace
                | Token::LBracket
                | Token::LBrace
                | Token::Bang
                | Token::Plus
                | Token::PlusPlus
                | Token::MinusMinus,
            ) => true,
            Some(Token::Word(w)) => {
                if w.quoted {
                    return true;
                }
                if w.parts.len() == 1 {
                    match &w.parts[0] {
                        WordPart::Var(_) | WordPart::EnvVar(_) | WordPart::UsingVar(_) => {
                            return true;
                        }
                        WordPart::Literal(s) => {
                            if s.eq_ignore_ascii_case("-not")
                                || s.eq_ignore_ascii_case("-bnot")
                                || s.eq_ignore_ascii_case("-split")
                            {
                                return true;
                            }
                            if !s.is_empty()
                                && (parse_ps_int(s).is_some() || s.parse::<f64>().is_ok())
                            {
                                return true;
                            }
                        }
                        WordPart::SubExpr(_) => return true,
                    }
                }
                false
            }
            _ => false,
        }
    }

    // --- Recursive Descent Expression Parser (PowerShell precedence) ---

    fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_ternary()
    }

    fn parse_ternary(&mut self) -> Result<Expr, String> {
        let cond = self.parse_logical_or()?;
        if matches!(self.peek(), Some(Token::Question)) {
            self.pos += 1;
            self.skip_newlines();
            let then_expr = self.parse_logical_or()?;
            self.skip_newlines();
            self.expect(Token::Colon)?;
            self.skip_newlines();
            let else_expr = self.parse_ternary()?;
            return Ok(Expr::Ternary {
                cond: Box::new(cond),
                then_expr: Box::new(then_expr),
                else_expr: Box::new(else_expr),
            });
        }
        Ok(cond)
    }

    fn parse_logical_or(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_logical_and()?;
        while let Some(op) = self.peek_word_op(|s| match s {
            "-or" => Some(BinaryOp::Or),
            "-xor" => Some(BinaryOp::Xor),
            "-bor" => Some(BinaryOp::BitOr),
            "-bxor" => Some(BinaryOp::BitXor),
            _ => None,
        }) {
            self.pos += 1;
            self.skip_newlines();
            let rhs = self.parse_logical_and()?;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_logical_and(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_comparison()?;
        while let Some(op) = self.peek_word_op(|s| match s {
            "-and" => Some(BinaryOp::And),
            "-band" => Some(BinaryOp::BitAnd),
            _ => None,
        }) {
            self.pos += 1;
            self.skip_newlines();
            let rhs = self.parse_comparison()?;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_comparison(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_null_coalesce()?;
        while let Some(op) = self.peek_word_op(parse_comparison_op) {
            self.pos += 1;
            self.skip_newlines();
            let rhs = self.parse_null_coalesce()?;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    /// PowerShell 7: `??` binds tighter than comparisons (`-eq`) and logical/bitwise ops (`-and`/`-band`).
    fn parse_null_coalesce(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_additive()?;
        while matches!(self.peek(), Some(Token::QuestionQuestion)) {
            self.pos += 1;
            self.skip_newlines();
            let rhs = self.parse_additive()?;
            lhs = Expr::Binary {
                op: BinaryOp::NullCoalesce,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_additive(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_multiplicative()?;
        loop {
            let op = match self.peek() {
                Some(Token::Plus) => Some(BinaryOp::Add),
                Some(Token::Word(w))
                    if !w.quoted && w.as_simple_literal() == Some("-") =>
                {
                    Some(BinaryOp::Sub)
                }
                _ => None,
            };
            let Some(op) = op else { break };
            self.pos += 1;
            self.skip_newlines();
            let rhs = self.parse_multiplicative()?;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_format()?;
        loop {
            let op = match self.peek() {
                Some(Token::Star) => Some(BinaryOp::Mul),
                Some(Token::Slash) => Some(BinaryOp::Div),
                Some(Token::Percent) => Some(BinaryOp::Mod),
                _ => None,
            };
            let Some(op) = op else { break };
            self.pos += 1;
            self.skip_newlines();
            let rhs = self.parse_format()?;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_format(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_comma()?;
        while self.peek_word_op(|s| (s == "-f").then_some(BinaryOp::Format)).is_some() {
            self.pos += 1;
            self.skip_newlines();
            let rhs = self.parse_comma()?;
            lhs = Expr::Binary {
                op: BinaryOp::Format,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_comma(&mut self) -> Result<Expr, String> {
        let first = self.parse_range()?;
        if !self.allow_comma || !matches!(self.peek(), Some(Token::Comma)) {
            return Ok(first);
        }
        let mut items = vec![first];
        while matches!(self.peek(), Some(Token::Comma)) {
            self.pos += 1;
            self.skip_newlines();
            items.push(self.parse_range()?);
        }
        Ok(Expr::ArrayLiteral(items))
    }

    fn parse_range(&mut self) -> Result<Expr, String> {
        let lhs = self.parse_unary()?;
        if matches!(self.peek(), Some(Token::DotDot)) {
            self.pos += 1;
            let rhs = self.parse_unary()?;
            return Ok(Expr::Binary {
                op: BinaryOp::Range,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            });
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.peek() {
            Some(Token::Bang) => {
                self.pos += 1;
                let e = self.parse_unary()?;
                return Ok(Expr::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(e),
                });
            }
            Some(Token::Plus) => {
                self.pos += 1;
                let e = self.parse_unary()?;
                return Ok(Expr::Unary {
                    op: UnaryOp::Pos,
                    expr: Box::new(e),
                });
            }
            Some(Token::PlusPlus) => {
                self.pos += 1;
                let e = self.parse_postfix()?;
                match e {
                    Expr::Var(v) => {
                        return Ok(Expr::PrefixStep {
                            var_name: v,
                            delta: 1,
                        });
                    }
                    Expr::Member { target, property } => {
                        if let Expr::Var(v) = *target {
                            return Ok(Expr::MemberStep {
                                var_name: v,
                                property,
                                delta: 1,
                                prefix: true,
                            });
                        }
                    }
                    _ => {}
                }
                return Err("prefix '++' requires a variable".into());
            }
            Some(Token::MinusMinus) => {
                self.pos += 1;
                let e = self.parse_postfix()?;
                match e {
                    Expr::Var(v) => {
                        return Ok(Expr::PrefixStep {
                            var_name: v,
                            delta: -1,
                        });
                    }
                    Expr::Member { target, property } => {
                        if let Expr::Var(v) = *target {
                            return Ok(Expr::MemberStep {
                                var_name: v,
                                property,
                                delta: -1,
                                prefix: true,
                            });
                        }
                    }
                    _ => {}
                }
                return Err("prefix '--' requires a variable".into());
            }
            Some(Token::Word(w))
                if !w.quoted
                    && w.as_simple_literal()
                        .is_some_and(|s| s.eq_ignore_ascii_case("-not")) =>
            {
                self.pos += 1;
                let e = self.parse_unary()?;
                return Ok(Expr::Unary {
                    op: UnaryOp::Not,
                    expr: Box::new(e),
                });
            }
            Some(Token::Word(w))
                if !w.quoted
                    && w.as_simple_literal()
                        .is_some_and(|s| s.eq_ignore_ascii_case("-bnot")) =>
            {
                self.pos += 1;
                let e = self.parse_unary()?;
                return Ok(Expr::Unary {
                    op: UnaryOp::BitNot,
                    expr: Box::new(e),
                });
            }
            Some(Token::Word(w))
                if !w.quoted
                    && w.as_simple_literal()
                        .is_some_and(|s| s.eq_ignore_ascii_case("-split")) =>
            {
                self.pos += 1;
                let e = self.parse_unary()?;
                return Ok(Expr::Unary {
                    op: UnaryOp::Split,
                    expr: Box::new(e),
                });
            }
            Some(Token::Word(w)) if !w.quoted && w.as_simple_literal() == Some("-") => {
                self.pos += 1;
                let e = self.parse_unary()?;
                return Ok(Expr::Unary {
                    op: UnaryOp::Neg,
                    expr: Box::new(e),
                });
            }
            Some(Token::LBracket) => {
                // Type literal (`[int]`, `[object[]]`, `[System.String]`),
                // static member access (`[System.Math]::Sqrt(81)`, `[Encoding]::UTF8.GetBytes('a')`),
                // type metadata (`[int].FullName`), or type cast (`[int]$x`, `[object[]](1,2)`)
                let type_word = self.parse_type_name()?;
                if self.starts_cast_operand() {
                    let e = self.parse_unary()?;
                    if let Some(cast) = resolve_cast_type(&type_word) {
                        return Ok(Expr::Cast {
                            type_name: cast,
                            expr: Box::new(e),
                        });
                    }
                    return Ok(Expr::DynamicCast {
                        type_name: type_word,
                        expr: Box::new(e),
                    });
                }
                return self.parse_postfix_from(Expr::TypeLiteral(type_word));
            }
            _ => {}
        }

        self.parse_postfix()
    }

    /// Parse `[TypeName]`, `[Namespace.TypeName]`, `[TypeName[]]`, `[System.Object[]]`, or generic `[List[int]]`.
    fn parse_type_name(&mut self) -> Result<String, String> {
        self.expect(Token::LBracket)?;
        let mut full = String::new();
        while let Some(tok) = self.peek() {
            match tok {
                Token::RBracket => {
                    self.pos += 1;
                    if full.is_empty() {
                        return Err("empty type literal '[]'".into());
                    }
                    return Ok(full);
                }
                Token::LBracket => {
                    // Array rank specifier `[]` OR nested generic type parameter `[int]`
                    if matches!(self.peek_n(1), Some(Token::RBracket)) {
                        self.pos += 2;
                        full.push_str("[]");
                    } else {
                        let inner = self.parse_type_name()?;
                        full.push('[');
                        full.push_str(&inner);
                        full.push(']');
                    }
                }
                Token::Dot => {
                    self.pos += 1;
                    full.push('.');
                }
                Token::Plus => {
                    // Nested .NET type syntax e.g. `[System.Environment+SpecialFolder]`
                    self.pos += 1;
                    full.push('+');
                }
                Token::Comma => {
                    self.pos += 1;
                    full.push(',');
                }
                Token::Word(w) if !w.quoted => {
                    let s = w
                        .as_simple_literal()
                        .ok_or_else(|| "dynamic type literal '[...]'".to_string())?
                        .to_string();
                    self.pos += 1;
                    full.push_str(&s);
                }
                other => return Err(format!("complex type literal token {:?}", other)),
            }
        }
        Err("unterminated type literal '[...]'".into())
    }

    /// True if the next token after `[Type]` begins a cast target expression (e.g. `[int]$x`, `[object[]](1,2)`).
    fn starts_cast_operand(&self) -> bool {
        match self.peek() {
            Some(
                Token::LParen
                | Token::DollarLParen
                | Token::AtLParen
                | Token::AtLBrace
                | Token::LBracket
                | Token::LBrace
                | Token::Bang
                | Token::Plus
                | Token::PlusPlus
                | Token::MinusMinus,
            ) => true,
            Some(Token::Word(w)) => {
                if w.quoted {
                    return true;
                }
                if let Some(lit) = w.as_simple_literal() {
                    let lower = lit.to_ascii_lowercase();
                    // Binary operators after a type literal like `$x -is [int] -and ...` do NOT start a cast operand
                    if lower.starts_with('-')
                        && lower != "-"
                        && lower != "-not"
                        && lower != "-bnot"
                    {
                        return false;
                    }
                    return parse_ps_int(lit).is_some()
                        || lit.parse::<f64>().is_ok()
                        || lower == "-"
                        || lower == "-not"
                        || lower == "-bnot";
                }
                // Variables `$x`, `$env:X`, `$using:X`
                matches!(
                    w.parts.first(),
                    Some(WordPart::Var(_) | WordPart::EnvVar(_) | WordPart::UsingVar(_) | WordPart::SubExpr(_))
                )
            }
            _ => false,
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let expr = self.parse_primary()?;
        self.parse_postfix_from(expr)
    }

    fn parse_postfix_from(&mut self, mut expr: Expr) -> Result<Expr, String> {
        loop {
            match self.peek_spanned() {
                Some(SpannedToken {
                    kind: Token::ColonColon,
                    spaced: false,
                }) => {
                    self.pos += 1;
                    expr = self.parse_static_member_suffix(expr)?;
                }
                Some(SpannedToken {
                    kind: Token::Dot,
                    spaced: false,
                }) => {
                    self.pos += 1;
                    expr = self.parse_member_suffix(expr, false)?;
                }
                Some(SpannedToken {
                    kind: Token::QuestionDot,
                    spaced: false,
                }) => {
                    self.pos += 1;
                    expr = self.parse_member_suffix(expr, true)?;
                }
                Some(SpannedToken {
                    kind: Token::LBracket,
                    spaced: false,
                }) => {
                    self.pos += 1;
                    let prev = self.allow_comma;
                    self.allow_comma = true;
                    let idx = self.parse_expr();
                    self.allow_comma = prev;
                    let idx = idx?;
                    self.expect(Token::RBracket)?;
                    expr = Expr::Index {
                        target: Box::new(expr),
                        index: Box::new(idx),
                    };
                }
                Some(SpannedToken {
                    kind: Token::QuestionLBracket,
                    spaced: false,
                }) => {
                    self.pos += 1;
                    let prev = self.allow_comma;
                    self.allow_comma = true;
                    let idx = self.parse_expr();
                    self.allow_comma = prev;
                    let idx = idx?;
                    self.expect(Token::RBracket)?;
                    expr = Expr::NullIndex {
                        target: Box::new(expr),
                        index: Box::new(idx),
                    };
                }
                Some(SpannedToken {
                    kind: Token::PlusPlus,
                    spaced: false,
                }) => match expr {
                    Expr::Var(v) => {
                        self.pos += 1;
                        expr = Expr::PostfixStep {
                            var_name: v,
                            delta: 1,
                        };
                    }
                    Expr::Member { target, property } if matches!(*target, Expr::Var(_)) => {
                        let Expr::Var(v) = *target else { unreachable!() };
                        self.pos += 1;
                        expr = Expr::MemberStep {
                            var_name: v,
                            property,
                            delta: 1,
                            prefix: false,
                        };
                    }
                    _ => break,
                },
                Some(SpannedToken {
                    kind: Token::MinusMinus,
                    spaced: false,
                }) => match expr {
                    Expr::Var(v) => {
                        self.pos += 1;
                        expr = Expr::PostfixStep {
                            var_name: v,
                            delta: -1,
                        };
                    }
                    Expr::Member { target, property } if matches!(*target, Expr::Var(_)) => {
                        let Expr::Var(v) = *target else { unreachable!() };
                        self.pos += 1;
                        expr = Expr::MemberStep {
                            var_name: v,
                            property,
                            delta: -1,
                            prefix: false,
                        };
                    }
                    _ => break,
                },
                _ => break,
            }
        }

        Ok(expr)
    }

    fn parse_static_member_suffix(&mut self, target: Expr) -> Result<Expr, String> {
        let name = match self.next() {
            Some(SpannedToken {
                kind: Token::Word(w),
                ..
            }) => w
                .as_simple_literal()
                .ok_or_else(|| "dynamic .NET static member access '::'".to_string())?
                .to_string(),
            other => {
                return Err(format!(
                    "expected static member name after '::', got {:?}",
                    other
                ));
            }
        };
        if matches!(
            self.peek_spanned(),
            Some(SpannedToken {
                kind: Token::LParen,
                spaced: false
            })
        ) {
            let args = self.parse_method_args()?;
            Ok(Expr::StaticMethodCall {
                target: Box::new(target),
                method: name,
                args,
            })
        } else {
            Ok(Expr::StaticMember {
                target: Box::new(target),
                property: name,
            })
        }
    }

    fn parse_member_suffix(&mut self, target: Expr, null_conditional: bool) -> Result<Expr, String> {
        match self.peek() {
            Some(Token::LParen) => {
                let prop_expr = self.parse_paren_expr()?;
                Ok(Expr::DynamicMember {
                    target: Box::new(target),
                    property: Box::new(prop_expr),
                    null_conditional,
                })
            }
            Some(Token::Word(_)) => {
                let w = match self.next() {
                    Some(SpannedToken {
                        kind: Token::Word(w),
                        ..
                    }) => w,
                    _ => unreachable!(),
                };
                if !w.quoted {
                    if let Some(prop) = w.as_simple_literal() {
                        let prop = prop.to_string();
                        if matches!(
                            self.peek_spanned(),
                            Some(SpannedToken {
                                kind: Token::LParen,
                                spaced: false
                            })
                        ) {
                            let args = self.parse_method_args()?;
                            return Ok(Expr::MethodCall {
                                target: Box::new(target),
                                method: prop,
                                args,
                                null_conditional,
                            });
                        }
                        return Ok(if null_conditional {
                            Expr::NullMember {
                                target: Box::new(target),
                                property: prop,
                            }
                        } else {
                            Expr::Member {
                                target: Box::new(target),
                                property: prop,
                            }
                        });
                    }
                }
                // Dynamic property: `$obj.$prop`, `$obj."$prop"`, `$obj.'Prop Name'`
                let prop_expr = if !w.quoted && w.parts.len() == 1 {
                    match &w.parts[0] {
                        WordPart::Var(v) => Expr::Var(v.clone()),
                        WordPart::EnvVar(e) => Expr::EnvVar(e.clone()),
                        WordPart::UsingVar(u) => Expr::UsingVar(u.clone()),
                        _ => Expr::String(w),
                    }
                } else {
                    Expr::String(w)
                };
                Ok(Expr::DynamicMember {
                    target: Box::new(target),
                    property: Box::new(prop_expr),
                    null_conditional,
                })
            }
            _ => Err(format!(
                "expected property name after '{}'",
                if null_conditional { "?." } else { "." }
            )),
        }
    }

    fn parse_method_args(&mut self) -> Result<Vec<Expr>, String> {
        self.expect(Token::LParen)?;
        self.skip_newlines();
        let mut args = Vec::new();
        while !matches!(self.peek(), Some(Token::RParen) | None) {
            let prev = self.allow_comma;
            self.allow_comma = false;
            let arg = self.parse_expr();
            self.allow_comma = prev;
            args.push(arg?);
            self.skip_newlines();
            if matches!(self.peek(), Some(Token::Comma)) {
                self.pos += 1;
                self.skip_newlines();
            } else {
                break;
            }
        }
        self.expect(Token::RParen)?;
        Ok(args)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Some(SpannedToken {
                kind: Token::LParen,
                ..
            }) => {
                self.skip_newlines();
                let prev = self.allow_comma;
                self.allow_comma = true;
                let chain = self.parse_chain();
                self.allow_comma = prev;
                let chain = chain?;
                self.skip_newlines();
                self.expect(Token::RParen)?;
                Ok(Expr::Paren(Box::new(chain)))
            }
            Some(SpannedToken {
                kind: Token::DollarLParen,
                ..
            }) => {
                let prev = self.allow_comma;
                self.allow_comma = true;
                let script = self.parse_script_until(Some(Token::RParen));
                self.allow_comma = prev;
                Ok(Expr::SubExpr(script?))
            }
            Some(SpannedToken {
                kind: Token::AtLParen,
                ..
            }) => {
                let prev = self.allow_comma;
                self.allow_comma = true;
                let script = self.parse_script_until(Some(Token::RParen));
                self.allow_comma = prev;
                Ok(Expr::ArraySubExpr(script?))
            }
            Some(SpannedToken {
                kind: Token::AtLBrace,
                ..
            }) => self.parse_hashtable(),
            Some(SpannedToken {
                kind: Token::LBrace,
                ..
            }) => {
                let script = self.parse_script_until(Some(Token::RBrace))?;
                Ok(Expr::ScriptBlock(script))
            }
            Some(SpannedToken {
                kind: Token::Word(w),
                ..
            }) => {
                if w.quoted {
                    return Ok(Expr::String(w));
                }
                if w.parts.len() == 1 {
                    match &w.parts[0] {
                        WordPart::Var(v) => {
                            let lower = v.to_ascii_lowercase();
                            return Ok(match lower.as_str() {
                                "null" => Expr::Null,
                                "true" => Expr::Bool(true),
                                "false" => Expr::Bool(false),
                                _ => Expr::Var(v.clone()),
                            });
                        }
                        WordPart::EnvVar(e) => return Ok(Expr::EnvVar(e.clone())),
                        WordPart::UsingVar(u) => return Ok(Expr::UsingVar(u.clone())),
                        WordPart::Literal(s) => {
                            if let Some(n) = parse_ps_int(s) {
                                return Ok(Expr::Int(n));
                            }
                            if let Ok(f) = s.parse::<f64>() {
                                return Ok(Expr::Float(f));
                            }
                            return Ok(Expr::String(w));
                        }
                        WordPart::SubExpr(_) => return Ok(Expr::String(w)),
                    }
                }
                Ok(Expr::String(w))
            }
            other => Err(format!("unexpected expression token {:?}", other)),
        }
    }

    fn parse_hashtable(&mut self) -> Result<Expr, String> {
        let mut entries = Vec::new();
        self.skip_separators();

        while !matches!(self.peek(), Some(Token::RBrace) | None) {
            let key = match self.next() {
                Some(SpannedToken {
                    kind: Token::Word(w),
                    ..
                }) => w
                    .as_simple_literal()
                    .ok_or_else(|| "dynamic hashtable key".to_string())?
                    .to_string(),
                other => return Err(format!("expected hashtable key, got {:?}", other)),
            };
            self.expect(Token::Assign)?;
            self.skip_newlines();
            let val = self.parse_expr()?;
            entries.push((key, val));
            self.skip_separators();
        }

        self.expect(Token::RBrace)?;
        Ok(Expr::Hashtable(entries))
    }

    fn peek_word_op<F>(&self, f: F) -> Option<BinaryOp>
    where
        F: Fn(&str) -> Option<BinaryOp>,
    {
        if let Some(Token::Word(w)) = self.peek() {
            if !w.quoted {
                if let Some(lit) = w.as_simple_literal() {
                    let lower = lit.to_ascii_lowercase();
                    return f(&lower);
                }
            }
        }
        None
    }

    fn parse_redirections(&mut self) -> Result<Vec<Redirection>, String> {
        let mut out = Vec::new();
        while matches!(self.peek(), Some(Token::Redir { .. })) {
            out.push(self.parse_one_redirection()?);
        }
        Ok(out)
    }

    fn parse_one_redirection(&mut self) -> Result<Redirection, String> {
        let (stream, append, merge_to_success) = match self.next() {
            Some(SpannedToken {
                kind:
                    Token::Redir {
                        stream,
                        append,
                        merge_to_success,
                    },
                ..
            }) => (stream, append, merge_to_success),
            _ => return Err("expected redirection token".into()),
        };

        if merge_to_success {
            return Ok(Redirection {
                stream,
                target: RedirTarget::MergeToSuccess,
            });
        }

        let target_word = match self.next() {
            Some(SpannedToken {
                kind: Token::Word(w),
                ..
            }) => w,
            _ => return Err("missing redirection target".into()),
        };

        let target = if target_word.is_null_var() {
            RedirTarget::Null
        } else {
            RedirTarget::File {
                path: target_word,
                append,
            }
        };

        Ok(Redirection { stream, target })
    }

    fn at_element_end(&self) -> bool {
        matches!(
            self.peek(),
            None | Some(
                Token::Pipe
                    | Token::AndAnd
                    | Token::OrOr
                    | Token::Semi
                    | Token::Newline
                    | Token::RParen
                    | Token::RBrace
            )
        )
    }
}

fn parse_comparison_op(s: &str) -> Option<BinaryOp> {
    match s {
        "-eq" | "-ieq" => Some(BinaryOp::Eq(false)),
        "-ceq" => Some(BinaryOp::Eq(true)),
        "-ne" | "-ine" => Some(BinaryOp::Ne(false)),
        "-cne" => Some(BinaryOp::Ne(true)),
        "-gt" | "-igt" => Some(BinaryOp::Gt(false)),
        "-cgt" => Some(BinaryOp::Gt(true)),
        "-ge" | "-ige" => Some(BinaryOp::Ge(false)),
        "-cge" => Some(BinaryOp::Ge(true)),
        "-lt" | "-ilt" => Some(BinaryOp::Lt(false)),
        "-clt" => Some(BinaryOp::Lt(true)),
        "-le" | "-ile" => Some(BinaryOp::Le(false)),
        "-cle" => Some(BinaryOp::Le(true)),
        "-like" | "-ilike" => Some(BinaryOp::Like(false)),
        "-clike" => Some(BinaryOp::Like(true)),
        "-notlike" | "-inotlike" => Some(BinaryOp::NotLike(false)),
        "-cnotlike" => Some(BinaryOp::NotLike(true)),
        "-match" | "-imatch" => Some(BinaryOp::Match(false)),
        "-cmatch" => Some(BinaryOp::Match(true)),
        "-notmatch" | "-inotmatch" => Some(BinaryOp::NotMatch(false)),
        "-cnotmatch" => Some(BinaryOp::NotMatch(true)),
        "-contains" | "-icontains" => Some(BinaryOp::Contains(false)),
        "-ccontains" => Some(BinaryOp::Contains(true)),
        "-notcontains" | "-inotcontains" => Some(BinaryOp::NotContains(false)),
        "-cnotcontains" => Some(BinaryOp::NotContains(true)),
        "-in" | "-iin" => Some(BinaryOp::In(false)),
        "-cin" => Some(BinaryOp::In(true)),
        "-notin" | "-inotin" => Some(BinaryOp::NotIn(false)),
        "-cnotin" => Some(BinaryOp::NotIn(true)),
        "-replace" | "-ireplace" => Some(BinaryOp::Replace(false)),
        "-creplace" => Some(BinaryOp::Replace(true)),
        "-split" | "-isplit" => Some(BinaryOp::Split(false)),
        "-csplit" => Some(BinaryOp::Split(true)),
        "-join" => Some(BinaryOp::Join),
        "-shl" => Some(BinaryOp::Shl),
        "-shr" => Some(BinaryOp::Shr),
        "-is" => Some(BinaryOp::Is),
        "-isnot" => Some(BinaryOp::IsNot),
        "-as" => Some(BinaryOp::As),
        _ => None,
    }
}

fn resolve_cast_type(name: &str) -> Option<CastType> {
    match name.to_ascii_lowercase().as_str() {
        "int" | "int32" | "int64" | "long" | "int16" | "short" | "uint16" | "uint32"
        | "uint64" | "sbyte" | "system.int32" | "system.int64" => Some(CastType::Int),
        "byte" | "system.byte" => Some(CastType::Byte),
        "double" | "float" | "single" | "decimal" | "system.double" => Some(CastType::Double),
        "string" | "system.string" => Some(CastType::String),
        "bool" | "boolean" | "system.boolean" => Some(CastType::Bool),
        "char" | "system.char" => Some(CastType::Char),
        "void" | "system.void" => Some(CastType::Void),
        "pscustomobject" | "psobject" | "system.management.automation.pscustomobject"
        | "system.management.automation.psobject" => Some(CastType::PSCustomObject),
        "ordered" => Some(CastType::Ordered),
        "hashtable" | "system.collections.hashtable" => Some(CastType::Hashtable),
        "array" | "system.array" => Some(CastType::Array),
        "object[]" | "system.object[]" => Some(CastType::ObjectArray),
        "int[]" | "int32[]" | "int64[]" | "system.int32[]" => Some(CastType::IntArray),
        "string[]" | "system.string[]" => Some(CastType::StringArray),
        "object" | "system.object" => Some(CastType::Object),
        "version" | "system.version" | "semver"
        | "system.management.automation.semanticversion" => Some(CastType::Version),
        _ => None,
    }
}

fn parse_ps_int(s: &str) -> Option<i64> {
    if let Ok(n) = s.parse::<i64>() {
        return Some(n);
    }
    let lower = s.to_ascii_lowercase();
    let (mult, base_str): (i64, &str) = if let Some(b) = lower.strip_suffix("kb") {
        (1024, b)
    } else if let Some(b) = lower.strip_suffix("mb") {
        (1024 * 1024, b)
    } else if let Some(b) = lower.strip_suffix("gb") {
        (1024 * 1024 * 1024, b)
    } else {
        (1, lower.as_str())
    };
    if mult != 1 {
        if let Ok(n) = base_str.parse::<i64>() {
            return n.checked_mul(mult);
        }
    }
    let (neg, body) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let unsigned = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        u64::from_str_radix(&hex.replace('_', ""), 16).ok()?
    } else if let Some(bin) = body.strip_prefix("0b").or_else(|| body.strip_prefix("0B")) {
        u64::from_str_radix(&bin.replace('_', ""), 2).ok()?
    } else {
        return None;
    };
    let signed = unsigned as i64;
    Some(if neg { signed.wrapping_neg() } else { signed })
}

fn token_to_assign_op(t: &Token) -> Option<AssignOp> {
    match t {
        Token::Assign => Some(AssignOp::Set),
        Token::AddAssign => Some(AssignOp::AddSet),
        Token::SubAssign => Some(AssignOp::SubSet),
        Token::QuestionQuestionAssign => Some(AssignOp::NullCoalesceSet),
        _ => None,
    }
}

fn is_assignable_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Var(_) | Expr::EnvVar(_) | Expr::StaticMember { .. } => true,
        Expr::Cast { expr, .. } => matches!(expr.as_ref(), Expr::Var(_)),
        Expr::Member { target, .. } | Expr::Index { target, .. } => {
            matches!(target.as_ref(), Expr::Var(_))
        }
        Expr::ArrayLiteral(items) => !items.is_empty() && items.iter().all(is_assignable_expr),
        _ => false,
    }
}

fn expr_to_assign_target(expr: Expr) -> Option<AssignTarget> {
    match expr {
        Expr::Var(name) => Some(AssignTarget::Var(name)),
        Expr::EnvVar(name) => Some(AssignTarget::Env(name)),
        Expr::Cast { type_name, expr } => match *expr {
            Expr::Var(name) => Some(AssignTarget::TypedVar {
                cast: type_name,
                name,
            }),
            _ => None,
        },
        Expr::Member { target, property } => match *target {
            Expr::Var(var_name) => Some(AssignTarget::Member { var_name, property }),
            _ => None,
        },
        Expr::Index { target, index } => match *target {
            Expr::Var(var_name) => Some(AssignTarget::Index {
                var_name,
                index: *index,
            }),
            _ => None,
        },
        Expr::StaticMember { target, property } => Some(AssignTarget::StaticMember {
            target: *target,
            property,
        }),
        Expr::ArrayLiteral(items) => {
            let mut targets = Vec::with_capacity(items.len());
            for item in items {
                targets.push(expr_to_assign_target(item)?);
            }
            Some(AssignTarget::Multi(targets))
        }
        _ => None,
    }
}
