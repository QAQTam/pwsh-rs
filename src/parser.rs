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

    let mut p = Parser { tokens, pos: 0 };
    match p.parse_script_until(None) {
        Ok(script) => ParseOutcome::Ast(script),
        Err(reason) => ParseOutcome::Fallback(reason),
    }
}

struct Parser {
    tokens: Vec<SpannedToken>,
    pos: usize,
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
                        "break" => {
                            self.pos += 1;
                            return Ok(Statement::Break);
                        }
                        "continue" => {
                            self.pos += 1;
                            return Ok(Statement::Continue);
                        }
                        "for" | "do" | "switch" | "function" | "filter" | "class" | "enum"
                        | "try" | "catch" | "finally" | "throw" | "return" | "param" | "using"
                        | "trap" | "." => {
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

    fn parse_paren_expr(&mut self) -> Result<Expr, String> {
        self.expect(Token::LParen)?;
        self.skip_newlines();
        let e = self.parse_expr()?;
        self.skip_newlines();
        self.expect(Token::RParen)?;
        Ok(e)
    }

    fn parse_braced_script(&mut self) -> Result<Script, String> {
        self.expect(Token::LBrace)?;
        self.parse_script_until(Some(Token::RBrace))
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
        // Assignment: `$x = ...`, `$env:FOO = ...`, `$x += ...`, `$x -= ...`
        if let (Some(Token::Word(lhs)), Some(op_tok)) = (self.peek(), self.peek_n(1)) {
            let assign_op = match op_tok {
                Token::Assign => Some(AssignOp::Set),
                Token::AddAssign => Some(AssignOp::AddSet),
                Token::SubAssign => Some(AssignOp::SubSet),
                _ => None,
            };
            if let (Some(target), Some(op)) = (extract_assign_target(lhs), assign_op) {
                self.pos += 2; // consume lhs and op
                self.skip_newlines();
                let rhs = if self.starts_expression() {
                    let checkpoint = self.pos;
                    let expr = self.parse_expr()?;
                    // If followed by `|`, parse the whole RHS as a pipeline (e.g. `$x = 1..5 | Measure-Object`)
                    if matches!(self.peek(), Some(Token::Pipe)) {
                        self.pos = checkpoint;
                        AssignRhs::Pipeline(self.parse_pipeline()?)
                    } else {
                        AssignRhs::Expr(expr)
                    }
                } else {
                    AssignRhs::Pipeline(self.parse_pipeline()?)
                };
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

        // Expression mode vs Command mode
        if self.starts_expression() {
            let expr = self.parse_expr()?;
            let redirections = self.parse_redirections()?;
            if !self.at_element_end() {
                return Err(format!("unexpected trailing token {:?} after expression", self.peek()));
            }
            return Ok(PipelineElement {
                kind: ElementKind::Expr(expr),
                redirections,
            });
        }

        // Command mode: optional `&` call operator
        let call_operator = if matches!(self.peek(), Some(Token::Ampersand)) {
            self.pos += 1;
            true
        } else {
            false
        };

        let cmd_name = match self.next() {
            Some(SpannedToken { kind: Token::Word(w), .. }) => w,
            Some(SpannedToken { kind: Token::Question, .. }) => Word::literal("?"),
            Some(SpannedToken { kind: Token::Percent, .. }) => Word::literal("%"),
            Some(tok) => return Err(format!("unexpected command token {:?}", tok.kind)),
            None => return Err("unexpected end of script".into()),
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
                call_operator,
                name: cmd_name,
                args,
            }),
            redirections,
        })
    }

    fn parse_command_arg(&mut self) -> Result<CommandArg, String> {
        match self.peek() {
            Some(Token::LBrace) => {
                let script = self.parse_braced_script()?;
                Ok(CommandArg::ScriptBlock(script))
            }
            Some(Token::LParen | Token::DollarLParen | Token::AtLParen | Token::AtLBrace) => {
                let expr = self.parse_postfix()?;
                Ok(CommandArg::Expr(expr))
            }
            Some(Token::Word(_)) => {
                // If it's a variable followed immediately by `.` or `[` (e.g. `echo $_.Name` or `echo $a[-1]`), parse as Expr!
                if matches!(self.peek_n(1), Some(Token::Dot | Token::LBracket))
                    && self.tokens.get(self.pos + 1).is_some_and(|t| !t.spaced)
                {
                    let expr = self.parse_postfix()?;
                    return Ok(CommandArg::Expr(expr));
                }
                if let Some(SpannedToken {
                    kind: Token::Word(w),
                    ..
                }) = self.next()
                {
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
                | Token::Plus,
            ) => true,
            Some(Token::Word(w)) => {
                if w.quoted {
                    return true;
                }
                if w.parts.len() == 1 {
                    match &w.parts[0] {
                        WordPart::Var(_) | WordPart::EnvVar(_) => return true,
                        WordPart::Literal(s) => {
                            if s.eq_ignore_ascii_case("-not") {
                                return true;
                            }
                            if !s.is_empty() && (s.parse::<i64>().is_ok() || s.parse::<f64>().is_ok())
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
        let cond = self.parse_null_coalesce()?;
        if matches!(self.peek(), Some(Token::Question)) {
            self.pos += 1;
            self.skip_newlines();
            let then_expr = self.parse_null_coalesce()?;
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

    fn parse_null_coalesce(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_logical_or()?;
        while matches!(self.peek(), Some(Token::QuestionQuestion)) {
            self.pos += 1;
            self.skip_newlines();
            let rhs = self.parse_logical_or()?;
            lhs = Expr::Binary {
                op: BinaryOp::NullCoalesce,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_logical_or(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_logical_and()?;
        while let Some(op) = self.peek_word_op(|s| match s {
            "-or" => Some(BinaryOp::Or),
            "-xor" => Some(BinaryOp::Xor),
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
        while self
            .peek_word_op(|s| (s == "-and").then_some(BinaryOp::And))
            .is_some()
        {
            self.pos += 1;
            self.skip_newlines();
            let rhs = self.parse_comparison()?;
            lhs = Expr::Binary {
                op: BinaryOp::And,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_comparison(&mut self) -> Result<Expr, String> {
        let mut lhs = self.parse_additive()?;
        while let Some(op) = self.peek_word_op(parse_comparison_op) {
            self.pos += 1;
            self.skip_newlines();
            let rhs = self.parse_additive()?;
            lhs = Expr::Binary {
                op,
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
        let mut lhs = self.parse_comma()?;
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
            let rhs = self.parse_comma()?;
            lhs = Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_comma(&mut self) -> Result<Expr, String> {
        let first = self.parse_range()?;
        if !matches!(self.peek(), Some(Token::Comma)) {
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
            Some(Token::Word(w)) if !w.quoted && w.as_simple_literal().is_some_and(|s| s.eq_ignore_ascii_case("-not")) => {
                self.pos += 1;
                let e = self.parse_unary()?;
                return Ok(Expr::Unary {
                    op: UnaryOp::Not,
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
                // Type cast like `[int]`, `[string]`, `[bool]`, `[double]`, `[PSCustomObject]`
                self.pos += 1;
                let type_word = match self.next() {
                    Some(SpannedToken { kind: Token::Word(w), .. }) if !w.quoted => {
                        w.as_simple_literal().unwrap_or("").to_string()
                    }
                    _ => return Err("complex type literal '[...]'".into()),
                };
                self.expect(Token::RBracket)?;
                let cast = match type_word.to_ascii_lowercase().as_str() {
                    "int" | "int32" | "int64" | "long" => CastType::Int,
                    "double" | "float" => CastType::Double,
                    "string" => CastType::String,
                    "bool" => CastType::Bool,
                    "pscustomobject" => CastType::PSCustomObject,
                    other => return Err(format!("unsupported type cast '[{}]'", other)),
                };
                let e = self.parse_unary()?;
                return Ok(Expr::Cast {
                    type_name: cast,
                    expr: Box::new(e),
                });
            }
            _ => {}
        }

        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut expr = self.parse_primary()?;

        loop {
            match self.peek_spanned() {
                Some(SpannedToken {
                    kind: Token::Dot,
                    spaced: false,
                }) => {
                    self.pos += 1;
                    let prop = match self.next() {
                        Some(SpannedToken {
                            kind: Token::Word(w),
                            ..
                        }) if !w.quoted => w
                            .as_simple_literal()
                            .ok_or_else(|| "dynamic property access".to_string())?
                            .to_string(),
                        _ => return Err("expected property name after '.'".into()),
                    };
                    // Method invocation `$x.Foo(...)` -> fallback to pwsh
                    if matches!(self.peek_spanned(), Some(SpannedToken { kind: Token::LParen, spaced: false })) {
                        return Err(format!("method invocation '.{}()'", prop));
                    }
                    expr = Expr::Member {
                        target: Box::new(expr),
                        property: prop,
                    };
                }
                Some(SpannedToken {
                    kind: Token::LBracket,
                    spaced: false,
                }) => {
                    self.pos += 1;
                    let idx = self.parse_expr()?;
                    self.expect(Token::RBracket)?;
                    expr = Expr::Index {
                        target: Box::new(expr),
                        index: Box::new(idx),
                    };
                }
                _ => break,
            }
        }

        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.next() {
            Some(SpannedToken {
                kind: Token::LParen,
                ..
            }) => {
                self.skip_newlines();
                let chain = self.parse_chain()?;
                self.skip_newlines();
                self.expect(Token::RParen)?;
                Ok(Expr::Paren(Box::new(chain)))
            }
            Some(SpannedToken {
                kind: Token::DollarLParen,
                ..
            }) => {
                let script = self.parse_script_until(Some(Token::RParen))?;
                Ok(Expr::SubExpr(script))
            }
            Some(SpannedToken {
                kind: Token::AtLParen,
                ..
            }) => {
                let script = self.parse_script_until(Some(Token::RParen))?;
                Ok(Expr::ArraySubExpr(script))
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
                        WordPart::Literal(s) => {
                            if let Ok(n) = s.parse::<i64>() {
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
        _ => None,
    }
}

fn extract_assign_target(word: &Word) -> Option<AssignTarget> {
    if word.quoted || word.parts.len() != 1 {
        return None;
    }
    match &word.parts[0] {
        WordPart::EnvVar(name) => Some(AssignTarget::Env(name.clone())),
        WordPart::Var(name) => Some(AssignTarget::Var(name.clone())),
        WordPart::Literal(_) | WordPart::SubExpr(_) => None,
    }
}
