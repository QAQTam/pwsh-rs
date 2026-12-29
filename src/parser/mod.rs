mod expr;
mod tables;

use tables::{
    expr_to_assign_target, is_assignable_expr, parse_ps_decimal, parse_ps_int, resolve_cast_type,
    token_to_assign_op,
};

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
            }) if !w.quoted
                && w.as_simple_literal()
                    .is_some_and(|s| s.eq_ignore_ascii_case("in")) => {}
            _ => return Err("expected 'in' in foreach".into()),
        }

        let checkpoint = self.pos;
        let iterable = if self.starts_expression() {
            let expr = self.parse_expr()?;
            self.skip_newlines();
            if matches!(self.peek(), Some(Token::Pipe)) {
                self.pos = checkpoint;
                let pipe = self.parse_pipeline()?;
                Expr::Paren(Box::new(Chain {
                    first: pipe,
                    rest: Vec::new(),
                }))
            } else {
                expr
            }
        } else {
            let pipe = self.parse_pipeline()?;
            Expr::Paren(Box::new(Chain {
                first: pipe,
                rest: Vec::new(),
            }))
        };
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
            }) if !w.quoted => match w
                .as_simple_literal()
                .map(|s| s.to_ascii_lowercase())
                .as_deref()
            {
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
                if !w.quoted
                    && w.as_simple_literal()
                        .is_some_and(|s| s.eq_ignore_ascii_case("default"))
                {
                    self.pos += 1;
                    SwitchPattern::Default
                } else if !w.quoted && !self.starts_expression() {
                    let word = match self.next() {
                        Some(SpannedToken {
                            kind: Token::Word(w),
                            ..
                        }) => w,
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
            if !w.quoted
                && w.as_simple_literal()
                    .is_some_and(|s| s.eq_ignore_ascii_case("finally"))
            {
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

    /// If the upcoming tokens are one or more PowerShell attribute blocks (`[CmdletBinding(...)]`,
    /// `[OutputType([string])]`, etc.) followed immediately by `param(...)`, consume the attribute
    /// blocks, returning `(true, has_cmdlet_binding, default_parameter_set_name)` positioned on
    /// `param`. Otherwise restore `self.pos` and return `(false, false, None)`.
    fn try_parse_param_attributes(&mut self) -> (bool, bool, Option<String>) {
        if !matches!(self.peek(), Some(Token::LBracket)) {
            return (false, false, None);
        }
        let saved = self.pos;
        let mut skipped_any = false;
        let mut has_cmdlet_binding = false;
        let mut default_param_set: Option<String> = None;
        while matches!(self.peek(), Some(Token::LBracket)) {
            let attr_start = self.pos;
            self.pos += 1; // consume `[`
            let attr_name = match self.peek() {
                Some(Token::Word(w)) if !w.quoted => {
                    w.as_simple_literal().unwrap_or("").to_string()
                }
                _ => String::new(),
            };
            self.pos = attr_start + 1;
            let mut bracket_depth = 1usize;
            let mut saw_paren = false;
            let mut paren_tokens: Vec<Token> = Vec::new();
            let mut in_top_paren = false;
            let mut paren_depth = 0usize;
            while let Some(tok) = self.next() {
                match tok.kind {
                    Token::LBracket => {
                        bracket_depth += 1;
                        if in_top_paren {
                            paren_tokens.push(Token::LBracket);
                        }
                    }
                    Token::RBracket => {
                        bracket_depth -= 1;
                        if bracket_depth == 0 {
                            break;
                        }
                        if in_top_paren {
                            paren_tokens.push(Token::RBracket);
                        }
                    }
                    Token::LParen => {
                        saw_paren = true;
                        paren_depth += 1;
                        if paren_depth == 1 && bracket_depth == 1 {
                            in_top_paren = true;
                        } else if in_top_paren {
                            paren_tokens.push(Token::LParen);
                        }
                    }
                    Token::RParen => {
                        if in_top_paren && paren_depth == 1 && bracket_depth == 1 {
                            in_top_paren = false;
                        } else if in_top_paren {
                            paren_tokens.push(Token::RParen);
                        }
                        paren_depth = paren_depth.saturating_sub(1);
                    }
                    other => {
                        if in_top_paren {
                            paren_tokens.push(other);
                        }
                    }
                }
            }
            if bracket_depth != 0 || !saw_paren {
                self.pos = saved;
                return (false, false, None);
            }
            let attr_lower = attr_name.to_ascii_lowercase();
            let attr_short = attr_lower.rsplit('.').next().unwrap_or(&attr_lower);
            if attr_short == "cmdletbinding" {
                has_cmdlet_binding = true;
                parse_cmdlet_binding_attr_tokens(&paren_tokens, &mut default_param_set);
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
                    return (true, has_cmdlet_binding, default_param_set);
                }
            }
        }
        self.pos = saved;
        (false, false, None)
    }

    fn try_skip_param_attributes(&mut self) -> bool {
        self.try_parse_param_attributes().0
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
            let mut mandatory = false;
            let mut position: Option<usize> = None;
            let mut value_from_pipeline = false;
            let mut value_from_pipeline_by_property_name = false;
            let mut value_from_remaining_args = false;
            let mut allow_null = false;
            let mut allow_empty_string = false;
            let mut allow_empty_collection = false;
            let mut parameter_set_name: Option<String> = None;
            let mut aliases: Vec<String> = Vec::new();
            let mut validate_set: Option<Vec<String>> = None;
            let mut validate_set_ignore_case = true;
            let mut validate_set_error_message: Option<String> = None;
            let mut validate_not_null_or_empty = false;
            let mut validate_range: Option<(f64, f64)> = None;
            let mut validate_pattern: Option<(String, Option<String>)> = None;
            let mut validate_script: Option<(Script, String, Option<String>)> = None;

            // Optional attributes like `[Parameter(...)]`, `[Alias(...)]`, `[ValidateSet(...)]`,
            // `[ValidateNotNullOrEmpty()]`, `[ValidateRange(...)]`, `[AllowNull()]`,
            // `[AllowEmptyString()]`, `[AllowEmptyCollection()]`, and type casts like `[int]`, `[switch]`.
            while matches!(self.peek(), Some(Token::LBracket)) {
                let save = self.pos;
                self.pos += 1;
                let attr_name = match self.next() {
                    Some(SpannedToken {
                        kind: Token::Word(w),
                        ..
                    }) if !w.quoted => w.as_simple_literal().unwrap_or("").to_string(),
                    _ => return Err("complex parameter attribute '[...]'".into()),
                };
                if matches!(self.peek(), Some(Token::LParen)) {
                    let attr_lower = attr_name.to_ascii_lowercase();
                    let attr_short = attr_lower.rsplit('.').next().unwrap_or(&attr_lower);
                    if attr_short == "validatescript" {
                        self.pos += 1; // consume '('
                        self.skip_newlines();
                        if matches!(self.peek(), Some(Token::LBrace)) {
                            let body_start = self.pos + 1;
                            let script = self.parse_braced_script()?;
                            let body_end = self.pos.saturating_sub(1);
                            let script_text = format_spanned_tokens(
                                self.tokens.get(body_start..body_end).unwrap_or(&[]),
                            );
                            self.skip_newlines();
                            let mut err_msg = None;
                            while matches!(self.peek(), Some(Token::Comma)) {
                                self.pos += 1;
                                self.skip_newlines();
                                let mut rest_tokens = Vec::new();
                                while !matches!(
                                    self.peek(),
                                    Some(Token::Comma | Token::RParen) | None
                                ) {
                                    if let Some(t) = self.next() {
                                        rest_tokens.push(t.kind);
                                    }
                                }
                                let trimmed = trim_attr_newlines(&rest_tokens);
                                if trimmed.len() >= 3
                                    && matches!(trimmed.get(1), Some(Token::Assign))
                                {
                                    if let Token::Word(w) = &trimmed[0] {
                                        if w.as_simple_literal()
                                            .is_some_and(|k| k.eq_ignore_ascii_case("errormessage"))
                                        {
                                            err_msg = extract_attr_literal(&trimmed[2..]);
                                        }
                                    }
                                }
                            }
                            self.expect(Token::RParen)?;
                            self.expect(Token::RBracket)?;
                            self.skip_newlines();
                            validate_script = Some((script, script_text, err_msg));
                            continue;
                        }
                    }
                    let attr_tokens = self.collect_paren_tokens()?;
                    self.expect(Token::RBracket)?;
                    self.skip_newlines();

                    match attr_short {
                        "parameter" => {
                            parse_parameter_attr_tokens(
                                &attr_tokens,
                                &mut mandatory,
                                &mut position,
                                &mut value_from_pipeline,
                                &mut value_from_pipeline_by_property_name,
                                &mut value_from_remaining_args,
                                &mut parameter_set_name,
                            );
                        }
                        "allownull" => {
                            allow_null = true;
                        }
                        "allowemptystring" => {
                            allow_empty_string = true;
                        }
                        "allowemptycollection" => {
                            allow_empty_collection = true;
                        }
                        "alias" => {
                            for item in split_attr_args(&attr_tokens) {
                                if let Some(s) = extract_attr_literal(&item) {
                                    aliases.push(s);
                                }
                            }
                        }
                        "validateset" => {
                            let mut allowed = Vec::new();
                            for item in split_attr_args(&attr_tokens) {
                                let trimmed = trim_attr_newlines(item);
                                if trimmed.len() >= 3
                                    && matches!(trimmed.get(1), Some(Token::Assign))
                                {
                                    if let Token::Word(w) = &trimmed[0] {
                                        if let Some(k) = w.as_simple_literal() {
                                            if k.eq_ignore_ascii_case("ignorecase") {
                                                validate_set_ignore_case =
                                                    extract_attr_bool(&trimmed[2..])
                                                        .unwrap_or(true);
                                            } else if k.eq_ignore_ascii_case("errormessage") {
                                                validate_set_error_message =
                                                    extract_attr_literal(&trimmed[2..]);
                                            }
                                        }
                                    }
                                    continue;
                                }
                                if let Some(s) = extract_attr_literal(trimmed) {
                                    allowed.push(s);
                                }
                            }
                            if !allowed.is_empty() {
                                validate_set = Some(allowed);
                            }
                        }
                        "validatenotnullorempty" => {
                            validate_not_null_or_empty = true;
                        }
                        "validaterange" => {
                            let items = split_attr_args(&attr_tokens);
                            if items.len() == 2 {
                                if let (Some(lo), Some(hi)) = (
                                    extract_attr_number(&items[0]),
                                    extract_attr_number(&items[1]),
                                ) {
                                    validate_range = Some((lo, hi));
                                }
                            }
                        }
                        "validatepattern" => {
                            let mut pattern: Option<String> = None;
                            let mut err_msg: Option<String> = None;
                            for item in split_attr_args(&attr_tokens) {
                                let trimmed = trim_attr_newlines(item);
                                if trimmed.len() >= 3
                                    && matches!(trimmed.get(1), Some(Token::Assign))
                                {
                                    if let Token::Word(w) = &trimmed[0] {
                                        if w.as_simple_literal()
                                            .is_some_and(|k| k.eq_ignore_ascii_case("errormessage"))
                                        {
                                            err_msg = extract_attr_literal(&trimmed[2..]);
                                        }
                                    }
                                    continue;
                                }
                                if pattern.is_none() {
                                    pattern = extract_attr_literal(trimmed);
                                }
                            }
                            if let Some(pat) = pattern {
                                validate_pattern = Some((pat, err_msg));
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                self.pos = save;
                let full_type = self.parse_type_name()?;
                self.skip_newlines();

                let ft_lower = full_type.to_ascii_lowercase();
                let ft_short = ft_lower.rsplit('.').next().unwrap_or(&ft_lower);
                if ft_short == "switch" || ft_short == "switchparameter" {
                    is_switch = true;
                } else if ft_short == "allownull" || ft_short == "allownullattribute" {
                    allow_null = true;
                } else if ft_short == "allowemptystring" || ft_short == "allowemptystringattribute"
                {
                    allow_empty_string = true;
                } else if ft_short == "allowemptycollection"
                    || ft_short == "allowemptycollectionattribute"
                {
                    allow_empty_collection = true;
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
                mandatory,
                position,
                value_from_pipeline,
                value_from_pipeline_by_property_name,
                value_from_remaining_args,
                allow_null,
                allow_empty_string,
                allow_empty_collection,
                parameter_set_name,
                aliases,
                validate_set,
                validate_set_ignore_case,
                validate_set_error_message,
                validate_not_null_or_empty,
                validate_range,
                validate_pattern,
                validate_script,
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

    fn collect_paren_tokens(&mut self) -> Result<Vec<Token>, String> {
        self.expect(Token::LParen)?;
        let mut depth = 1usize;
        let mut inner = Vec::new();
        while let Some(tok) = self.next() {
            match tok.kind {
                Token::LParen => {
                    depth += 1;
                    inner.push(Token::LParen);
                }
                Token::RParen => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(inner);
                    }
                    inner.push(Token::RParen);
                }
                other => inner.push(other),
            }
        }
        Err("unterminated attribute argument list '(...)'".into())
    }

    fn is_named_block_start(&self) -> Option<&'static str> {
        if let Some(Token::Word(w)) = self.peek() {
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
                    while matches!(self.peek_n(k), Some(Token::Newline)) {
                        k += 1;
                    }
                    if matches!(self.peek_n(k), Some(Token::LBrace)) {
                        return Some(kind);
                    }
                }
            }
        }
        None
    }

    fn parse_named_blocks(
        &mut self,
    ) -> Result<
        (
            Option<Script>,
            Option<Script>,
            Option<Script>,
            Option<Script>,
        ),
        String,
    > {
        let mut begin = None;
        let mut process = None;
        let mut end = None;
        let mut clean = None;

        while !matches!(self.peek(), Some(Token::RBrace) | None) {
            let Some(kind) = self.is_named_block_start() else {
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
        Ok((begin, process, end, clean))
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

        // Optional inner `[CmdletBinding(...)] param(...)` block
        let (has_attr_param, cmdlet_binding, default_parameter_set_name) =
            self.try_parse_param_attributes();
        if has_attr_param {
            params = self.parse_param_block()?;
            self.skip_separators();
        } else if let Some(Token::Word(w)) = self.peek() {
            if !w.quoted
                && w.as_simple_literal()
                    .is_some_and(|s| s.eq_ignore_ascii_case("param"))
            {
                params = self.parse_param_block()?;
                self.skip_separators();
            }
        }

        // Check for PS 7.3 named blocks: `begin {}`, `process {}`, `end {}`, `clean {}`
        if self.is_named_block_start().is_some() {
            let (begin, process, end, clean) = self.parse_named_blocks()?;
            return Ok(Statement::Function(FunctionDef {
                name,
                cmdlet_binding,
                default_parameter_set_name,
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
            cmdlet_binding,
            default_parameter_set_name,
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
        self.skip_separators();

        // Optional leading `[CmdletBinding()] param(...)` / `param(...)` followed by named blocks
        let mut statements = Vec::new();
        let checkpoint = self.pos;
        if self.try_skip_param_attributes() {
            match self.parse_param_block() {
                Ok(params) => {
                    statements.push(Statement::Param(params));
                    self.skip_separators();
                }
                Err(e) => {
                    self.allow_comma = prev;
                    return Err(e);
                }
            }
        } else if let Some(Token::Word(w)) = self.peek() {
            if !w.quoted
                && w.as_simple_literal()
                    .is_some_and(|s| s.eq_ignore_ascii_case("param"))
            {
                match self.parse_param_block() {
                    Ok(params) => {
                        statements.push(Statement::Param(params));
                        self.skip_separators();
                    }
                    Err(e) => {
                        self.allow_comma = prev;
                        return Err(e);
                    }
                }
            }
        }

        if self.is_named_block_start().is_some() {
            let res = self.parse_named_blocks();
            self.allow_comma = prev;
            let (begin, process, end, clean) = res?;
            statements.push(Statement::NamedBlocks {
                begin,
                process,
                end,
                clean,
            });
            return Ok(Script { statements });
        }

        // No named blocks: rewind to original start and parse normal script body
        self.pos = checkpoint;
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
            if !w.quoted
                && w.as_simple_literal()
                    .is_some_and(|s| s.eq_ignore_ascii_case("exit"))
            {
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
                Some(SpannedToken {
                    kind: Token::Word(w),
                    ..
                }) => CommandTarget::Word(w),
                Some(SpannedToken {
                    kind: Token::Question,
                    ..
                }) => CommandTarget::Word(Word::literal("?")),
                Some(SpannedToken {
                    kind: Token::Percent,
                    ..
                }) => CommandTarget::Word(Word::literal("%")),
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
                // Argument mode keeps `List[string]` / `foo[$x]` / `Int32[]` as one expandable
                // argument. Only a variable or quoted string (`$x[0]`, `"abc"[0]`) is an index.
                let bare_bracket_arg = self.peek().is_some_and(|t| match t {
                    Token::Word(w) => !word_is_index_target(w),
                    _ => false,
                }) && matches!(self.peek_n(1), Some(Token::LBracket))
                    && self.tokens.get(self.pos + 1).is_some_and(|t| !t.spaced);
                if bare_bracket_arg {
                    return self.parse_attached_bracket_argument();
                }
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

    /// `New-Object System.Collections.Generic.List[string]` is one argument, not an index.
    /// `$x` inside the brackets still expands (`foo[$x]` → `foo[1]`).
    fn parse_attached_bracket_argument(&mut self) -> Result<CommandArg, String> {
        let Some(SpannedToken {
            kind: Token::Word(w),
            ..
        }) = self.next()
        else {
            return Err("expected command argument".into());
        };
        let mut parts = w.parts;
        loop {
            let Some(sp) = self.peek_spanned() else {
                break;
            };
            if sp.spaced {
                break;
            }
            match sp.kind.clone() {
                Token::LBracket => push_arg_lit(&mut parts, "["),
                Token::RBracket => push_arg_lit(&mut parts, "]"),
                Token::Dot => push_arg_lit(&mut parts, "."),
                Token::DotDot => push_arg_lit(&mut parts, ".."),
                Token::QuestionDot => push_arg_lit(&mut parts, "?."),
                Token::QuestionLBracket => push_arg_lit(&mut parts, "?["),
                Token::Plus => push_arg_lit(&mut parts, "+"),
                Token::Star => push_arg_lit(&mut parts, "*"),
                Token::Slash => push_arg_lit(&mut parts, "/"),
                Token::Percent => push_arg_lit(&mut parts, "%"),
                Token::Bang => push_arg_lit(&mut parts, "!"),
                Token::Question => push_arg_lit(&mut parts, "?"),
                Token::QuestionQuestion => push_arg_lit(&mut parts, "??"),
                Token::Colon => push_arg_lit(&mut parts, ":"),
                Token::ColonColon => push_arg_lit(&mut parts, "::"),
                Token::PlusPlus => push_arg_lit(&mut parts, "++"),
                Token::MinusMinus => push_arg_lit(&mut parts, "--"),
                Token::Word(next) => {
                    append_arg_parts(&mut parts, &next.parts);
                    self.pos += 1;
                    continue;
                }
                _ => break,
            }
            self.pos += 1;
        }
        Ok(CommandArg::Word(Word {
            parts,
            quoted: false,
            single_quoted: false,
        }))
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
                        WordPart::Var(_)
                        | WordPart::ScopedVar(_, _)
                        | WordPart::EnvVar(_)
                        | WordPart::UsingVar(_) => {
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
                                && (parse_ps_int(s).is_some()
                                    || s.parse::<f64>().is_ok()
                                    || parse_ps_decimal(s).is_some())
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

fn split_attr_args(tokens: &[Token]) -> Vec<&[Token]> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    for (i, tok) in tokens.iter().enumerate() {
        match tok {
            Token::LParen | Token::LBracket | Token::LBrace => depth += 1,
            Token::RParen | Token::RBracket | Token::RBrace => depth = depth.saturating_sub(1),
            Token::Comma if depth == 0 => {
                if start < i {
                    parts.push(&tokens[start..i]);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < tokens.len() {
        parts.push(&tokens[start..]);
    }
    parts
}

fn trim_attr_newlines(tokens: &[Token]) -> &[Token] {
    let mut start = 0usize;
    let mut end = tokens.len();
    while start < end && matches!(tokens[start], Token::Newline) {
        start += 1;
    }
    while end > start && matches!(tokens[end - 1], Token::Newline) {
        end -= 1;
    }
    &tokens[start..end]
}

fn extract_attr_literal(tokens: &[Token]) -> Option<String> {
    let trimmed = trim_attr_newlines(tokens);
    match trimmed {
        [Token::Word(w)] => w.as_simple_literal().map(String::from),
        _ => None,
    }
}

fn extract_attr_bool(tokens: &[Token]) -> Option<bool> {
    let trimmed = trim_attr_newlines(tokens);
    match trimmed {
        [Token::Word(w)] => match w.parts.as_slice() {
            [WordPart::Var(v)] => match v.to_ascii_lowercase().as_str() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            },
            [WordPart::Literal(s)] => match s.to_ascii_lowercase().as_str() {
                "true" | "1" => Some(true),
                "false" | "0" => Some(false),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

fn extract_attr_number(tokens: &[Token]) -> Option<f64> {
    let trimmed = trim_attr_newlines(tokens);
    match trimmed {
        [Token::Word(w)] => w.as_simple_literal()?.trim().parse::<f64>().ok(),
        [Token::Plus, Token::Word(w)] => w.as_simple_literal()?.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn format_spanned_tokens(tokens: &[SpannedToken]) -> String {
    let mut out = String::new();
    for (idx, st) in tokens.iter().enumerate() {
        if idx > 0 && st.spaced && !out.is_empty() {
            out.push(' ');
        }
        match &st.kind {
            Token::Word(w) => {
                for part in &w.parts {
                    match part {
                        WordPart::Literal(s) => out.push_str(s),
                        WordPart::Var(v) => {
                            out.push('$');
                            out.push_str(v);
                        }
                        _ => {}
                    }
                }
            }
            Token::Plus => out.push('+'),
            Token::Star => out.push('*'),
            Token::Slash => out.push('/'),
            Token::Percent => out.push('%'),
            Token::Assign => out.push('='),
            Token::Comma => out.push(','),
            Token::LParen => out.push('('),
            Token::RParen => out.push(')'),
            Token::LBracket => out.push('['),
            Token::RBracket => out.push(']'),
            Token::Pipe => out.push('|'),
            _ => {}
        }
    }
    out.trim().to_string()
}

fn parse_cmdlet_binding_attr_tokens(tokens: &[Token], default_parameter_set: &mut Option<String>) {
    for raw_item in split_attr_args(tokens) {
        let item = trim_attr_newlines(raw_item);
        if item.len() < 3 || !matches!(item.get(1), Some(Token::Assign)) {
            continue;
        }
        let Token::Word(name_word) = &item[0] else {
            continue;
        };
        let Some(key) = name_word.as_simple_literal() else {
            continue;
        };
        if key.eq_ignore_ascii_case("defaultparametersetname") {
            if let Some(s) = extract_attr_literal(&item[2..]) {
                if !s.is_empty() {
                    *default_parameter_set = Some(s);
                }
            }
        }
    }
}

fn parse_parameter_attr_tokens(
    tokens: &[Token],
    mandatory: &mut bool,
    position: &mut Option<usize>,
    value_from_pipeline: &mut bool,
    value_from_pipeline_by_property_name: &mut bool,
    value_from_remaining_args: &mut bool,
    parameter_set_name: &mut Option<String>,
) {
    for raw_item in split_attr_args(tokens) {
        let item = trim_attr_newlines(raw_item);
        if item.is_empty() {
            continue;
        }
        let Token::Word(name_word) = &item[0] else {
            continue;
        };
        let Some(key) = name_word.as_simple_literal() else {
            continue;
        };
        let key_lower = key.to_ascii_lowercase();
        let val_tokens = if matches!(item.get(1), Some(Token::Assign)) {
            Some(&item[2..])
        } else {
            None
        };
        match key_lower.as_str() {
            "mandatory" => {
                *mandatory = val_tokens.and_then(extract_attr_bool).unwrap_or(true);
            }
            "position" => {
                if let Some(n) = val_tokens.and_then(extract_attr_number) {
                    if n >= 0.0 && n.is_finite() {
                        *position = Some(n as usize);
                    }
                }
            }
            "valuefrompipeline" => {
                *value_from_pipeline = val_tokens.and_then(extract_attr_bool).unwrap_or(true);
            }
            "valuefrompipelinebypropertyname" => {
                *value_from_pipeline_by_property_name =
                    val_tokens.and_then(extract_attr_bool).unwrap_or(true);
            }
            "valuefromremainingarguments" => {
                *value_from_remaining_args = val_tokens.and_then(extract_attr_bool).unwrap_or(true);
            }
            "parametersetname" => {
                if let Some(s) = val_tokens.and_then(extract_attr_literal) {
                    if !s.is_empty() {
                        *parameter_set_name = Some(s);
                    }
                }
            }
            _ => {}
        }
    }
}

fn word_is_index_target(w: &Word) -> bool {
    if w.quoted {
        return true;
    }
    w.parts.len() == 1
        && matches!(
            w.parts.first(),
            Some(
                WordPart::Var(_)
                    | WordPart::ScopedVar(_, _)
                    | WordPart::EnvVar(_)
                    | WordPart::UsingVar(_)
                    | WordPart::SubExpr(_)
            )
        )
}

fn push_arg_lit(parts: &mut Vec<WordPart>, text: &str) {
    if let Some(WordPart::Literal(buf)) = parts.last_mut() {
        buf.push_str(text);
    } else {
        parts.push(WordPart::Literal(text.to_string()));
    }
}

fn append_arg_parts(parts: &mut Vec<WordPart>, extra: &[WordPart]) {
    for part in extra {
        match part {
            WordPart::Literal(s) => push_arg_lit(parts, s),
            other => parts.push(other.clone()),
        }
    }
}
