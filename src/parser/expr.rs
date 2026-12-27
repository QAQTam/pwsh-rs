use crate::ast::*;
use crate::lexer::{SpannedToken, Token};

use super::Parser;
use super::tables::{parse_comparison_op, parse_ps_decimal, parse_ps_int, resolve_cast_type};

impl Parser {
    pub(super) fn parse_expr(&mut self) -> Result<Expr, String> {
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

    pub(super) fn parse_unary(&mut self) -> Result<Expr, String> {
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
                            scope: VarScope::Unqualified,
                            var_name: v,
                            delta: 1,
                        });
                    }
                    Expr::ScopedVar(scope, v) => {
                        return Ok(Expr::PrefixStep {
                            scope,
                            var_name: v,
                            delta: 1,
                        });
                    }
                    Expr::Member { target, property } => match *target {
                        Expr::Var(v) => {
                            return Ok(Expr::MemberStep {
                                scope: VarScope::Unqualified,
                                var_name: v,
                                property,
                                delta: 1,
                                prefix: true,
                            });
                        }
                        Expr::ScopedVar(scope, v) => {
                            return Ok(Expr::MemberStep {
                                scope,
                                var_name: v,
                                property,
                                delta: 1,
                                prefix: true,
                            });
                        }
                        _ => {}
                    },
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
                            scope: VarScope::Unqualified,
                            var_name: v,
                            delta: -1,
                        });
                    }
                    Expr::ScopedVar(scope, v) => {
                        return Ok(Expr::PrefixStep {
                            scope,
                            var_name: v,
                            delta: -1,
                        });
                    }
                    Expr::Member { target, property } => match *target {
                        Expr::Var(v) => {
                            return Ok(Expr::MemberStep {
                                scope: VarScope::Unqualified,
                                var_name: v,
                                property,
                                delta: -1,
                                prefix: true,
                            });
                        }
                        Expr::ScopedVar(scope, v) => {
                            return Ok(Expr::MemberStep {
                                scope,
                                var_name: v,
                                property,
                                delta: -1,
                                prefix: true,
                            });
                        }
                        _ => {}
                    },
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
    pub(super) fn parse_type_name(&mut self) -> Result<String, String> {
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
                    Some(WordPart::Var(_) | WordPart::ScopedVar(_, _) | WordPart::EnvVar(_) | WordPart::UsingVar(_) | WordPart::SubExpr(_))
                )
            }
            _ => false,
        }
    }

    pub(super) fn parse_postfix(&mut self) -> Result<Expr, String> {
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
                            scope: VarScope::Unqualified,
                            var_name: v,
                            delta: 1,
                        };
                    }
                    Expr::ScopedVar(scope, v) => {
                        self.pos += 1;
                        expr = Expr::PostfixStep {
                            scope,
                            var_name: v,
                            delta: 1,
                        };
                    }
                    Expr::Member { target, property }
                        if matches!(*target, Expr::Var(_) | Expr::ScopedVar(_, _)) =>
                    {
                        let (scope, v) = match *target {
                            Expr::Var(v) => (VarScope::Unqualified, v),
                            Expr::ScopedVar(s, v) => (s, v),
                            _ => unreachable!(),
                        };
                        self.pos += 1;
                        expr = Expr::MemberStep {
                            scope,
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
                            scope: VarScope::Unqualified,
                            var_name: v,
                            delta: -1,
                        };
                    }
                    Expr::ScopedVar(scope, v) => {
                        self.pos += 1;
                        expr = Expr::PostfixStep {
                            scope,
                            var_name: v,
                            delta: -1,
                        };
                    }
                    Expr::Member { target, property }
                        if matches!(*target, Expr::Var(_) | Expr::ScopedVar(_, _)) =>
                    {
                        let (scope, v) = match *target {
                            Expr::Var(v) => (VarScope::Unqualified, v),
                            Expr::ScopedVar(s, v) => (s, v),
                            _ => unreachable!(),
                        };
                        self.pos += 1;
                        expr = Expr::MemberStep {
                            scope,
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
                if matches!(
                    self.peek_spanned(),
                    Some(SpannedToken {
                        kind: Token::LParen,
                        spaced: false
                    })
                ) {
                    let args = self.parse_method_args()?;
                    return Ok(Expr::DynamicMethodCall {
                        target: Box::new(target),
                        method: Box::new(prop_expr),
                        args,
                        null_conditional,
                    });
                }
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
                        WordPart::ScopedVar(s, v) => Expr::ScopedVar(*s, v.clone()),
                        WordPart::EnvVar(e) => Expr::EnvVar(e.clone()),
                        WordPart::UsingVar(u) => Expr::UsingVar(u.clone()),
                        _ => Expr::String(w),
                    }
                } else {
                    Expr::String(w)
                };
                if matches!(
                    self.peek_spanned(),
                    Some(SpannedToken {
                        kind: Token::LParen,
                        spaced: false
                    })
                ) {
                    let args = self.parse_method_args()?;
                    return Ok(Expr::DynamicMethodCall {
                        target: Box::new(target),
                        method: Box::new(prop_expr),
                        args,
                        null_conditional,
                    });
                }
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
                        WordPart::ScopedVar(s, v) => {
                            return Ok(Expr::ScopedVar(*s, v.clone()));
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
                            if let Some(f) = parse_ps_decimal(s) {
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
            let starts_control_stmt = matches!(
                self.peek(),
                Some(Token::Word(w)) if !w.quoted && w.as_simple_literal().is_some_and(|s| {
                    let l = s.to_ascii_lowercase();
                    matches!(l.as_str(), "if" | "for" | "while" | "do" | "switch" | "try")
                        || (l == "foreach" && matches!(self.peek_n(1), Some(Token::LParen)))
                })
            );
            let val = if starts_control_stmt {
                let stmt = self.parse_statement()?;
                Expr::SubExpr(Script {
                    statements: vec![stmt],
                })
            } else if self.starts_expression() {
                let checkpoint = self.pos;
                let expr = self.parse_expr()?;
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
            entries.push((key, val));
            self.skip_separators();
        }

        self.expect(Token::RBrace)?;
        Ok(Expr::Hashtable(entries))
    }

}
