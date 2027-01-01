use crate::ast::{RedirStream, Word, WordPart};

#[derive(Debug, Clone, PartialEq)]
pub struct SpannedToken {
    pub kind: Token,
    /// True if preceded by horizontal whitespace (or start of input).
    pub spaced: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Word(Word),
    Pipe,                   // |
    AndAnd,                 // &&
    OrOr,                   // ||
    Semi,                   // ;
    Newline,                // \n
    Assign,                 // =
    AddAssign,              // +=
    SubAssign,              // -=
    QuestionQuestionAssign, // ??=
    PlusPlus,               // ++
    MinusMinus,             // --
    Ampersand,              // &
    LParen,                 // (
    RParen,                 // )
    LBrace,                 // {
    RBrace,                 // }
    LBracket,               // [
    RBracket,               // ]
    DollarLParen,           // $(
    AtLParen,               // @(
    AtLBrace,               // @{
    Comma,                  // ,
    Dot,                    // .
    DotDot,                 // ..
    QuestionDot,            // ?.
    QuestionLBracket,       // ?[
    Plus,                   // +
    Star,                   // *
    Slash,                  // /
    Percent,                // %
    Bang,                   // !
    Question,               // ?
    QuestionQuestion,       // ??
    Colon,                  // :
    ColonColon,             // ::
    /// Verbatim argument tail after `--%` stop-parsing marker.
    Verbatim(String),
    Redir {
        stream: RedirStream,
        append: bool,
        merge_to_success: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum LexOutcome {
    Tokens(Vec<SpannedToken>),
    Fallback(String),
}

pub fn tokenize(input: &str) -> LexOutcome {
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    let mut tokens = Vec::new();
    let mut saw_space = true;
    // Tracks whether the innermost `{` is a hashtable literal `@{` (`true`) vs script block (`false`).
    let mut brace_is_hashtable: Vec<bool> = Vec::new();
    // Tracks `[...]` attribute/type bracket nesting so `position=2` / `ErrorMessage="..."` split on `=`.
    let mut bracket_depth: usize = 0;

    while i < chars.len() {
        let ch = chars[i];

        // Horizontal whitespace
        if ch == ' ' || ch == '\t' {
            saw_space = true;
            i += 1;
            continue;
        }

        // Line continuation: backtick followed by newline
        if ch == '`' {
            if i + 1 < chars.len() && chars[i + 1] == '\n' {
                saw_space = true;
                i += 2;
                continue;
            }
            if i + 2 < chars.len() && chars[i + 1] == '\r' && chars[i + 2] == '\n' {
                saw_space = true;
                i += 3;
                continue;
            }
        }

        // Newlines
        if ch == '\r' || ch == '\n' {
            if ch == '\r' && i + 1 < chars.len() && chars[i + 1] == '\n' {
                i += 2;
            } else {
                i += 1;
            }
            tokens.push(SpannedToken {
                kind: Token::Newline,
                spaced: saw_space,
            });
            saw_space = true;
            continue;
        }

        // Comment (# ... until newline)
        if ch == '#' {
            while i < chars.len() && chars[i] != '\n' && chars[i] != '\r' {
                i += 1;
            }
            saw_space = true;
            continue;
        }

        // Block comment <# ... #>
        if ch == '<' && i + 1 < chars.len() && chars[i + 1] == '#' {
            i += 2;
            let mut closed = false;
            while i + 1 < chars.len() {
                if chars[i] == '#' && chars[i + 1] == '>' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return LexOutcome::Fallback("unterminated block comment <# ... #>".into());
            }
            saw_space = true;
            continue;
        }

        // Here-strings @" ... "@ and @' ... '@ (supporting Unicode smart quotes)
        if ch == '@'
            && i + 1 < chars.len()
            && (is_double_quote(chars[i + 1]) || is_single_quote(chars[i + 1]))
        {
            let spaced = saw_space;
            saw_space = false;
            match lex_here_string(&chars, i) {
                Ok((word, next_i)) => {
                    tokens.push(SpannedToken {
                        kind: Token::Word(word),
                        spaced,
                    });
                    i = next_i;
                    continue;
                }
                Err(reason) => return LexOutcome::Fallback(reason),
            }
        }

        let spaced = saw_space;
        saw_space = false;

        // Multi-char / structural punctuators
        if ch == '@' && i + 1 < chars.len() {
            if chars[i + 1] == '(' {
                tokens.push(SpannedToken {
                    kind: Token::AtLParen,
                    spaced,
                });
                i += 2;
                continue;
            }
            if chars[i + 1] == '{' {
                tokens.push(SpannedToken {
                    kind: Token::AtLBrace,
                    spaced,
                });
                brace_is_hashtable.push(true);
                i += 2;
                continue;
            }
        }

        if ch == '$' && i + 1 < chars.len() && chars[i + 1] == '(' {
            tokens.push(SpannedToken {
                kind: Token::DollarLParen,
                spaced,
            });
            i += 2;
            continue;
        }

        if ch == ';' {
            tokens.push(SpannedToken {
                kind: Token::Semi,
                spaced,
            });
            i += 1;
            continue;
        }
        if ch == '(' {
            tokens.push(SpannedToken {
                kind: Token::LParen,
                spaced,
            });
            i += 1;
            continue;
        }
        if ch == ')' {
            tokens.push(SpannedToken {
                kind: Token::RParen,
                spaced,
            });
            i += 1;
            continue;
        }
        if ch == '{' {
            tokens.push(SpannedToken {
                kind: Token::LBrace,
                spaced,
            });
            brace_is_hashtable.push(false);
            i += 1;
            continue;
        }
        if ch == '}' {
            tokens.push(SpannedToken {
                kind: Token::RBrace,
                spaced,
            });
            brace_is_hashtable.pop();
            i += 1;
            continue;
        }
        if ch == '[' {
            // Static member call `[Type]::Method` -> detect `::` later or parse cast in parser
            tokens.push(SpannedToken {
                kind: Token::LBracket,
                spaced,
            });
            bracket_depth += 1;
            i += 1;
            continue;
        }
        if ch == ']' {
            tokens.push(SpannedToken {
                kind: Token::RBracket,
                spaced,
            });
            bracket_depth = bracket_depth.saturating_sub(1);
            i += 1;
            continue;
        }
        // Static member access operator `::` (e.g. `[System.Math]::Sqrt(81)`, `$type::MaxValue`)
        if ch == ':' && i + 1 < chars.len() && chars[i + 1] == ':' {
            tokens.push(SpannedToken {
                kind: Token::ColonColon,
                spaced,
            });
            i += 2;
            continue;
        }
        if ch == ',' {
            tokens.push(SpannedToken {
                kind: Token::Comma,
                spaced,
            });
            i += 1;
            continue;
        }

        // Pipe / ||
        if ch == '|' {
            if i + 1 < chars.len() && chars[i + 1] == '|' {
                tokens.push(SpannedToken {
                    kind: Token::OrOr,
                    spaced,
                });
                i += 2;
            } else {
                tokens.push(SpannedToken {
                    kind: Token::Pipe,
                    spaced,
                });
                i += 1;
            }
            continue;
        }

        // && or &
        if ch == '&' {
            if i + 1 < chars.len() && chars[i + 1] == '&' {
                tokens.push(SpannedToken {
                    kind: Token::AndAnd,
                    spaced,
                });
                i += 2;
            } else {
                tokens.push(SpannedToken {
                    kind: Token::Ampersand,
                    spaced,
                });
                i += 1;
            }
            continue;
        }

        // Redirections: 2>&1, *>&1, 1>, 1>>, 2>, 2>>, *>, *>>, >, >>
        if let Some((tok, next_i)) = try_lex_redirection(&chars, i) {
            tokens.push(SpannedToken { kind: tok, spaced });
            i = next_i;
            continue;
        }

        // Stop-parsing token `--%` (reads verbatim until newline or unquoted `|` / `&&`)
        if spaced
            && i + 2 < chars.len()
            && is_dash(chars[i])
            && is_dash(chars[i + 1])
            && chars[i + 2] == '%'
            && (i + 3 >= chars.len() || matches!(chars[i + 3], ' ' | '\t' | '\r' | '\n'))
        {
            i += 3;
            while i < chars.len() && matches!(chars[i], ' ' | '\t') {
                i += 1;
            }
            let start = i;
            let mut in_quotes = false;
            while i < chars.len() {
                let c = chars[i];
                if c == '\r' || c == '\n' {
                    break;
                }
                if is_double_quote(c) {
                    in_quotes = !in_quotes;
                    i += 1;
                    continue;
                }
                if !in_quotes
                    && (c == '|' || (c == '&' && i + 1 < chars.len() && chars[i + 1] == '&'))
                {
                    break;
                }
                i += 1;
            }
            let mut end = i;
            while end > start && matches!(chars[end - 1], ' ' | '\t') {
                end -= 1;
            }
            if end > start {
                let raw: String = chars[start..end].iter().collect();
                tokens.push(SpannedToken {
                    kind: Token::Verbatim(raw),
                    spaced,
                });
            }
            continue;
        }

        // ++, --, +=, -=, =
        if ch == '+' && i + 1 < chars.len() && chars[i + 1] == '+' {
            tokens.push(SpannedToken {
                kind: Token::PlusPlus,
                spaced,
            });
            i += 2;
            continue;
        }
        if ch == '-' && i + 1 < chars.len() && chars[i + 1] == '-' {
            // Only lex `--` as MinusMinus when attached to a variable (e.g. `$i--` or `--$i`),
            // NOT GNU long flags like `--version` or `--color=auto`!
            let attached_after_var = !spaced
                && matches!(
                    tokens.last().map(|t| &t.kind),
                    Some(Token::Word(w)) if !w.quoted && matches!(w.parts.as_slice(), [WordPart::Var(_) | WordPart::ScopedVar(_, _)])
                );
            let before_var = i + 2 < chars.len() && chars[i + 2] == '$';
            if attached_after_var || before_var {
                tokens.push(SpannedToken {
                    kind: Token::MinusMinus,
                    spaced,
                });
                i += 2;
                continue;
            }
        }
        if ch == '+' && i + 1 < chars.len() && chars[i + 1] == '=' {
            tokens.push(SpannedToken {
                kind: Token::AddAssign,
                spaced,
            });
            i += 2;
            continue;
        }
        if ch == '-' && i + 1 < chars.len() && chars[i + 1] == '=' {
            tokens.push(SpannedToken {
                kind: Token::SubAssign,
                spaced,
            });
            i += 2;
            continue;
        }
        if ch == '=' {
            tokens.push(SpannedToken {
                kind: Token::Assign,
                spaced,
            });
            i += 1;
            continue;
        }

        // ??=, ??, ?., ?[, or standalone ? (Where-Object alias / ternary)
        if ch == '?' {
            if i + 2 < chars.len() && chars[i + 1] == '?' && chars[i + 2] == '=' {
                tokens.push(SpannedToken {
                    kind: Token::QuestionQuestionAssign,
                    spaced,
                });
                i += 3;
                continue;
            }
            if i + 1 < chars.len() && chars[i + 1] == '?' {
                tokens.push(SpannedToken {
                    kind: Token::QuestionQuestion,
                    spaced,
                });
                i += 2;
                continue;
            }
            if !spaced && is_member_target_prev(&tokens) && i + 1 < chars.len() {
                if chars[i + 1] == '.' {
                    tokens.push(SpannedToken {
                        kind: Token::QuestionDot,
                        spaced,
                    });
                    i += 2;
                    continue;
                }
                if chars[i + 1] == '[' {
                    tokens.push(SpannedToken {
                        kind: Token::QuestionLBracket,
                        spaced,
                    });
                    i += 2;
                    continue;
                }
            }
            if is_delim_or_end(&chars, i + 1)
                || (is_expr_prev(&tokens) && chars.get(i + 1) == Some(&'{'))
            {
                tokens.push(SpannedToken {
                    kind: Token::Question,
                    spaced,
                });
                i += 1;
                continue;
            }
        }

        // Standalone ':' (ternary operator) when preceded by whitespace (supports both ` : 2` and ` :2`)
        // or directly between script-block ternary branches `${cond}?{...}:{...}`.
        if ch == ':'
            && (spaced
                || (matches!(tokens.last().map(|t| &t.kind), Some(Token::RBrace))
                    && chars.get(i + 1) == Some(&'{')))
        {
            tokens.push(SpannedToken {
                kind: Token::Colon,
                spaced,
            });
            i += 1;
            continue;
        }

        // Standalone '!' (unary not)
        if ch == '!' {
            tokens.push(SpannedToken {
                kind: Token::Bang,
                spaced,
            });
            i += 1;
            continue;
        }

        // Standalone '+' / '*' / '%' / '/' when isolated or expression operator
        if ch == '+' && (is_delim_or_end(&chars, i + 1) || is_expr_prev(&tokens)) {
            tokens.push(SpannedToken {
                kind: Token::Plus,
                spaced,
            });
            i += 1;
            continue;
        }
        if ch == '*' && (is_delim_or_end(&chars, i + 1) || (!spaced && is_expr_prev(&tokens))) {
            tokens.push(SpannedToken {
                kind: Token::Star,
                spaced,
            });
            i += 1;
            continue;
        }
        if ch == '%' && (is_delim_or_end(&chars, i + 1) || (!spaced && is_expr_prev(&tokens))) {
            // Note: `%` is both modulo operator AND ForEach-Object alias! Parser disambiguates by mode.
            tokens.push(SpannedToken {
                kind: Token::Percent,
                spaced,
            });
            i += 1;
            continue;
        }
        if ch == '/' && (is_delim_or_end(&chars, i + 1) || (!spaced && is_expr_prev(&tokens))) {
            tokens.push(SpannedToken {
                kind: Token::Slash,
                spaced,
            });
            i += 1;
            continue;
        }

        // `..` range operator when attached after an expression or standalone between expressions
        if ch == '.' && i + 1 < chars.len() && chars[i + 1] == '.' {
            // Keep `..` as DotDot token (parser can also accept it as path word in command mode)
            if is_delim_or_end(&chars, i + 2)
                || chars[i + 2].is_ascii_digit()
                || matches!(chars[i + 2], '-' | '$' | '(' | '[' | '\'' | '"')
            {
                tokens.push(SpannedToken {
                    kind: Token::DotDot,
                    spaced,
                });
                i += 2;
                continue;
            }
        }

        // Member access `.` immediately after a variable, `)`, `]`, quote, or chained `.Prop`
        if ch == '.' && !spaced && is_member_target_prev(&tokens) {
            tokens.push(SpannedToken {
                kind: Token::Dot,
                spaced,
            });
            i += 1;
            continue;
        }

        // If immediately preceded by `.`, `?.`, or `::`, lex only a single identifier so chains like `[Encoding]::UTF8.GetBytes()` parse cleanly!
        if matches!(
            tokens.last().map(|t| &t.kind),
            Some(Token::Dot | Token::QuestionDot | Token::ColonColon)
        ) && !spaced
            && (ch.is_ascii_alphabetic() || ch == '_')
        {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            tokens.push(SpannedToken {
                kind: Token::Word(Word::literal(ident)),
                spaced: false,
            });
            continue;
        }

        // Binary `-` immediately attached after a variable, numeric literal, `)`, `]`, or chained member access
        // (e.g. `($b-$a)`, `1-$a`, `10-3`, `$b.Ticks-$a.Ticks`, `$a[1]-$a[0]`, `($b)-($a)`, `($k-1)`).
        // Keep bare command-mode words like `$dir-bar`, `$dir-1`, `Write-Output 1-$a`, `Write-Output 2026-01-01` intact.
        if ch == '-' && !spaced && is_subtract_target_prev(&tokens) {
            let next = chars.get(i + 1).copied();
            let after_non_num = matches!(
                tokens.last().map(|t| &t.kind),
                Some(Token::RParen | Token::RBracket)
            ) || is_chained_member_prev(&tokens);
            let after_var = matches!(
                tokens.last().map(|t| &t.kind),
                Some(Token::Word(w)) if is_bare_var_word(w)
            );
            let operand_in_expr_pos = is_operand_in_expr_opener_pos(&tokens);
            let is_sub_rhs = match next {
                Some('$' | '(' | '[') => after_non_num || after_var || operand_in_expr_pos,
                Some(c) if c.is_ascii_digit() && (after_non_num || operand_in_expr_pos) => true,
                _ => false,
            };
            if is_sub_rhs {
                tokens.push(SpannedToken {
                    kind: Token::Word(Word::literal("-")),
                    spaced: false,
                });
                i += 1;
                continue;
            }
        }

        // Quoted or unquoted word
        let split_eq = brace_is_hashtable.last().copied().unwrap_or(false) || bracket_depth > 0;
        let var_in_expr_pos = is_expr_opener_prev(&tokens);
        match lex_word(&chars, i, split_eq, var_in_expr_pos) {
            Ok((word, next_i)) => {
                tokens.push(SpannedToken {
                    kind: Token::Word(word),
                    spaced,
                });
                i = next_i;
            }
            Err(reason) => return LexOutcome::Fallback(reason),
        }
    }

    LexOutcome::Tokens(tokens)
}

fn is_delim_or_end(chars: &[char], idx: usize) -> bool {
    idx >= chars.len()
        || matches!(
            chars[idx],
            ' ' | '\t' | '\r' | '\n' | ';' | '|' | '&' | ')' | '}' | ']' | ','
        )
}

fn is_expr_prev(tokens: &[SpannedToken]) -> bool {
    matches!(
        tokens.last().map(|t| &t.kind),
        Some(
            Token::RParen
                | Token::RBracket
                | Token::Word(Word { quoted: true, .. })
                | Token::Word(Word { .. })
        )
    ) && matches!(
        tokens.last().map(|t| &t.kind),
        Some(Token::RParen | Token::RBracket) | Some(Token::Word(_))
    )
}

fn is_chained_member_prev(tokens: &[SpannedToken]) -> bool {
    tokens.len() >= 2
        && matches!(tokens.last().map(|t| &t.kind), Some(Token::Word(w)) if !w.quoted)
        && matches!(
            tokens[tokens.len() - 2].kind,
            Token::Dot | Token::QuestionDot | Token::ColonColon
        )
}

fn is_bare_var_word(w: &Word) -> bool {
    !w.quoted
        && matches!(
            w.parts.as_slice(),
            [WordPart::Var(_)
                | WordPart::ScopedVar(_, _)
                | WordPart::EnvVar(_)
                | WordPart::UsingVar(_)]
        )
}

fn is_numeric_literal_word(w: &Word) -> bool {
    if w.quoted {
        return false;
    }
    let Some(s) = w.as_simple_literal() else {
        return false;
    };
    let s = s.strip_suffix(['d', 'D']).unwrap_or(s);
    if s.is_empty() {
        return false;
    }
    let digits = s.strip_prefix('-').unwrap_or(s);
    digits.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && (digits.parse::<i64>().is_ok() || digits.parse::<f64>().is_ok())
}

fn is_subtract_target_prev(tokens: &[SpannedToken]) -> bool {
    match tokens.last().map(|t| &t.kind) {
        Some(Token::RParen | Token::RBracket) => true,
        Some(Token::Word(w)) => {
            is_bare_var_word(w) || is_numeric_literal_word(w) || is_chained_member_prev(tokens)
        }
        _ => false,
    }
}

fn is_expr_opener_prev(tokens: &[SpannedToken]) -> bool {
    let Some(last) = tokens.last() else {
        // Start of script / `$(...)` subexpression inside double-quoted string (e.g. `"k$($n-1)"`).
        return true;
    };
    matches!(
        &last.kind,
        Token::LParen
            | Token::DollarLParen
            | Token::AtLParen
            | Token::LBracket
            | Token::LBrace
            | Token::Semi
            | Token::Newline
            | Token::Assign
            | Token::AddAssign
            | Token::SubAssign
            | Token::QuestionQuestionAssign
            | Token::Plus
            | Token::Star
            | Token::Slash
            | Token::Percent
            | Token::Comma
            | Token::Question
            | Token::Colon
            | Token::QuestionQuestion
    ) || matches!(
        &last.kind,
        Token::Word(w)
            if !w.quoted
                && (w.as_simple_literal() == Some("-")
                    || w.as_simple_literal()
                        .is_some_and(|s| s.eq_ignore_ascii_case("return")))
    )
}

fn is_operand_in_expr_opener_pos(tokens: &[SpannedToken]) -> bool {
    !tokens.is_empty()
        && matches!(
            tokens.last().map(|t| &t.kind),
            Some(Token::Word(w)) if is_bare_var_word(w) || is_numeric_literal_word(w)
        )
        && is_expr_opener_prev(&tokens[..tokens.len() - 1])
}

fn is_member_target_prev(tokens: &[SpannedToken]) -> bool {
    match tokens.last().map(|t| &t.kind) {
        // `}` so `{ ... }.Method()` / `{ ... }.Invoke()` is member access, not a command.
        Some(Token::RParen | Token::RBracket | Token::RBrace) => true,
        Some(Token::Word(w)) => {
            if w.quoted
                || matches!(
                    w.parts.last(),
                    Some(
                        WordPart::Var(_)
                            | WordPart::ScopedVar(_, _)
                            | WordPart::EnvVar(_)
                            | WordPart::UsingVar(_)
                            | WordPart::SubExpr(_)
                    )
                )
            {
                return true;
            }
            // Chained member access: `... . Prop`, `... ?. Prop`, or `[Type]::Prop` followed by `.` / `?.`
            if tokens.len() >= 2
                && matches!(
                    tokens[tokens.len() - 2].kind,
                    Token::Dot | Token::QuestionDot | Token::ColonColon
                )
            {
                return true;
            }
            false
        }
        _ => false,
    }
}

fn try_lex_redirection(chars: &[char], i: usize) -> Option<(Token, usize)> {
    let ch = chars[i];
    if matches!(ch, '1' | '2' | '*') && i + 1 < chars.len() && chars[i + 1] == '>' {
        let stream = match ch {
            '1' => RedirStream::Success,
            '2' => RedirStream::Error,
            '*' => RedirStream::All,
            _ => unreachable!(),
        };
        if i + 3 < chars.len() && chars[i + 2] == '&' && chars[i + 3] == '1' {
            return Some((
                Token::Redir {
                    stream,
                    append: false,
                    merge_to_success: true,
                },
                i + 4,
            ));
        }
        if i + 2 < chars.len() && chars[i + 2] == '>' {
            return Some((
                Token::Redir {
                    stream,
                    append: true,
                    merge_to_success: false,
                },
                i + 3,
            ));
        }
        return Some((
            Token::Redir {
                stream,
                append: false,
                merge_to_success: false,
            },
            i + 2,
        ));
    }

    if ch == '>' {
        if i + 1 < chars.len() && chars[i + 1] == '>' {
            return Some((
                Token::Redir {
                    stream: RedirStream::Success,
                    append: true,
                    merge_to_success: false,
                },
                i + 2,
            ));
        }
        return Some((
            Token::Redir {
                stream: RedirStream::Success,
                append: false,
                merge_to_success: false,
            },
            i + 1,
        ));
    }

    None
}

fn is_single_quote(ch: char) -> bool {
    matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}')
}

fn is_double_quote(ch: char) -> bool {
    matches!(ch, '"' | '\u{201c}' | '\u{201d}' | '\u{201e}')
}

fn is_dash(ch: char) -> bool {
    matches!(ch, '-' | '\u{2013}' | '\u{2014}' | '\u{2015}')
}

fn lex_word(
    chars: &[char],
    mut i: usize,
    in_hashtable: bool,
    var_in_expr_pos: bool,
) -> Result<(Word, usize), String> {
    // Single-quoted literal string (including Unicode smart single quotes per CharTraits.cs)
    if is_single_quote(chars[i]) {
        i += 1;
        let mut buf = String::new();
        while i < chars.len() {
            if is_single_quote(chars[i]) {
                if i + 1 < chars.len() && is_single_quote(chars[i + 1]) {
                    buf.push('\'');
                    i += 2;
                } else {
                    i += 1;
                    return Ok((
                        Word {
                            parts: vec![WordPart::Literal(buf)],
                            quoted: true,
                            single_quoted: true,
                        },
                        i,
                    ));
                }
            } else {
                buf.push(chars[i]);
                i += 1;
            }
        }
        return Err("unterminated single-quoted string".into());
    }

    // Double-quoted expandable string (supports $var, $env:VAR, $(subexpr), and smart double quotes!)
    if is_double_quote(chars[i]) {
        i += 1;
        let mut parts = Vec::new();
        let mut buf = String::new();
        while i < chars.len() {
            let ch = chars[i];
            if is_double_quote(ch) {
                if i + 1 < chars.len() && is_double_quote(chars[i + 1]) {
                    buf.push('"');
                    i += 2;
                } else {
                    if !buf.is_empty() || parts.is_empty() {
                        parts.push(WordPart::Literal(buf));
                    }
                    i += 1;
                    return Ok((
                        Word {
                            parts,
                            quoted: true,
                            single_quoted: false,
                        },
                        i,
                    ));
                }
            } else if ch == '`' && i + 1 < chars.len() {
                if let Some((uc, next_i)) = try_decode_unicode_escape(chars, i + 1) {
                    buf.push(uc);
                    i = next_i;
                } else {
                    buf.push(decode_backtick_escape(chars[i + 1]));
                    i += 2;
                }
            } else if ch == '$' && i + 1 < chars.len() && chars[i + 1] == '(' {
                if !buf.is_empty() {
                    parts.push(WordPart::Literal(std::mem::take(&mut buf)));
                }
                let (inner_src, next_i) = extract_balanced_parens(chars, i + 2)?;
                match crate::parser::parse_script(&inner_src) {
                    crate::parser::ParseOutcome::Ast(script) => {
                        parts.push(WordPart::SubExpr(script));
                    }
                    crate::parser::ParseOutcome::Fallback(r) => return Err(r),
                }
                i = next_i;
            } else if ch == '$' {
                if let Some((part, next_i)) = try_lex_var(chars, i)? {
                    if !buf.is_empty() {
                        parts.push(WordPart::Literal(std::mem::take(&mut buf)));
                    }
                    parts.push(part);
                    i = next_i;
                } else {
                    buf.push('$');
                    i += 1;
                }
            } else {
                buf.push(ch);
                i += 1;
            }
        }
        return Err("unterminated double-quoted string".into());
    }

    // Bare variable token: lex cleanly as a single variable so `.prop` and `[idx]` following it become separate tokens!
    if chars[i] == '$' {
        if let Some((part, next_i)) = try_lex_var(chars, i)? {
            // If immediately followed by bare path chars like `$dir\file.txt`, continue lexing as compound word;
            // if followed by `.` or `[` or delimiter, stop here so `.` / `[` become member/index tokens!
            if next_i >= chars.len()
                || is_word_terminator(chars[next_i])
                || matches!(
                    chars[next_i],
                    '.' | '['
                        | ']'
                        | '('
                        | ')'
                        | '{'
                        | '}'
                        | ','
                        | '='
                        | '>'
                        | '+'
                        | '*'
                        | '%'
                        | '?'
                        | ':'
                )
                || (chars[next_i] == '-'
                    && next_i + 1 < chars.len()
                    && (matches!(chars[next_i + 1], '-' | '$' | '(' | '[')
                        || (var_in_expr_pos && chars[next_i + 1].is_ascii_digit())))
            {
                return Ok((
                    Word {
                        parts: vec![part],
                        quoted: false,
                        single_quoted: false,
                    },
                    next_i,
                ));
            }
        }
    }

    // Bare numeric literal before `..` (e.g. `1..5` or `-2..2`)
    if chars[i].is_ascii_digit()
        || (chars[i] == '-' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit())
    {
        let start = i;
        if chars[i] == '-' {
            i += 1;
        }
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
        // Check for float decimal (single `.` followed by digit, NOT `..`)
        if i + 1 < chars.len() && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
            i += 1;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
        }
        // Check for decimal literal suffix (`1.1d`, `5D`)
        if i < chars.len() && matches!(chars[i], 'd' | 'D') {
            i += 1;
        }
        // Stop cleanly if followed by `..`, operator, delimiter, or binary `-` in expression mode
        let sub_after_num = var_in_expr_pos
            && chars.get(i) == Some(&'-')
            && chars
                .get(i + 1)
                .is_some_and(|c| matches!(c, '$' | '(' | '[') || c.is_ascii_digit());
        if i >= chars.len()
            || is_word_terminator(chars[i])
            || (chars[i] == '.' && i + 1 < chars.len() && chars[i + 1] == '.')
            || matches!(
                chars[i],
                ')' | '}' | ']' | ',' | '>' | '+' | '*' | '/' | '%' | '=' | '?' | ':'
            )
            || sub_after_num
        {
            let s: String = chars[start..i].iter().collect();
            return Ok((Word::literal(s), i));
        }
        // Otherwise rewind and lex as general bare word (e.g. `2026-01-01` or `123abc`)
        i = start;
    }

    // General bare word (command names, file paths like `sub\note.txt`, flags like `-PathType`, `cmd.exe`, `/d`)
    let mut parts = Vec::new();
    let mut buf = String::new();
    let word_start = i;

    while i < chars.len() {
        let ch = chars[i];
        if is_word_terminator(ch) {
            break;
        }
        if matches!(ch, '>' | '{' | '}' | '(' | ')' | ',' | '[' | ']') {
            break;
        }
        // Stop before '=' inside hashtable literals so `@{Name='Alice';Age=30}` lexes cleanly!
        if in_hashtable && ch == '=' {
            break;
        }
        // Normalize leading Unicode dashes (– / — / ―) on unquoted flags/switches (CharTraits.cs)
        if (i == word_start || (i == word_start + 1 && is_dash(chars[word_start]))) && is_dash(ch) {
            buf.push('-');
            i += 1;
            continue;
        }
        if ch == '`' && i + 1 < chars.len() {
            if let Some((uc, next_i)) = try_decode_unicode_escape(chars, i + 1) {
                buf.push(uc);
                i = next_i;
            } else {
                buf.push(decode_backtick_escape(chars[i + 1]));
                i += 2;
            }
            continue;
        }
        if ch == '$' {
            if i + 1 < chars.len() && chars[i + 1] == '(' {
                return Err("inline subexpression in bare word".into());
            }
            if let Some((part, next_i)) = try_lex_var(chars, i)? {
                if !buf.is_empty() {
                    parts.push(WordPart::Literal(std::mem::take(&mut buf)));
                }
                parts.push(part);
                i = next_i;
                continue;
            }
        }
        buf.push(ch);
        i += 1;
    }

    if !buf.is_empty() || parts.is_empty() {
        parts.push(WordPart::Literal(buf));
    }

    Ok((
        Word {
            parts,
            quoted: false,
            single_quoted: false,
        },
        i,
    ))
}

fn extract_balanced_parens(chars: &[char], mut i: usize) -> Result<(String, usize), String> {
    let mut depth = 1usize;
    let mut out = String::new();
    let mut in_single = false;
    let mut in_double = false;

    while i < chars.len() {
        let ch = chars[i];
        if in_single {
            out.push(ch);
            if ch == '\'' {
                if i + 1 < chars.len() && chars[i + 1] == '\'' {
                    out.push('\'');
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            out.push(ch);
            if ch == '`' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if ch == '"' {
                in_double = false;
            }
            i += 1;
            continue;
        }
        match ch {
            '\'' => {
                in_single = true;
                out.push(ch);
            }
            '"' => {
                in_double = true;
                out.push(ch);
            }
            '(' => {
                depth += 1;
                out.push(ch);
            }
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Ok((out, i + 1));
                }
                out.push(ch);
            }
            _ => out.push(ch),
        }
        i += 1;
    }
    Err("unterminated $(...) subexpression in double-quoted string".into())
}

fn try_lex_var(chars: &[char], i: usize) -> Result<Option<(WordPart, usize)>, String> {
    if i + 1 >= chars.len() {
        return Ok(None);
    }
    let next = chars[i + 1];

    if next == '?' {
        return Ok(Some((WordPart::Var("?".into()), i + 2)));
    }
    if next == '$' || next == '^' {
        return Err(format!("automatic variable ${}", next));
    }

    if next == '{' {
        let mut j = i + 2;
        let mut name = String::new();
        while j < chars.len() && chars[j] != '}' {
            name.push(chars[j]);
            j += 1;
        }
        if j >= chars.len() {
            return Err("unterminated braced variable".into());
        }
        return classify_var_name(&name).map(|p| Some((p, j + 1)));
    }

    if !is_var_char(next) {
        return Ok(None);
    }

    let mut j = i + 1;
    let mut name = String::new();
    while j < chars.len() && is_var_char(chars[j]) {
        name.push(chars[j]);
        j += 1;
    }

    if j < chars.len() && chars[j] == ':' {
        let scope = name.to_ascii_lowercase();
        let mut k = j + 1;
        let mut rest = String::new();
        while k < chars.len() && is_var_char(chars[k]) {
            rest.push(chars[k]);
            k += 1;
        }
        if rest.is_empty() {
            // In PowerShell, `$name:` followed by non-identifier char is `$name` + literal `:`
            return Ok(Some((WordPart::Var(name), j)));
        }
        if scope == "env" {
            return Ok(Some((WordPart::EnvVar(rest), k)));
        }
        if scope == "using" {
            return Ok(Some((WordPart::UsingVar(rest), k)));
        }
        if let Some(vs) = parse_var_scope(&scope) {
            return Ok(Some((WordPart::ScopedVar(vs, rest), k)));
        }
        return Err(format!("unsupported variable scope '${}:{}'", scope, rest));
    }

    Ok(Some((WordPart::Var(name), j)))
}

fn classify_var_name(name: &str) -> Result<WordPart, String> {
    if let Some((scope, rest)) = name.split_once(':') {
        if scope.eq_ignore_ascii_case("env") {
            return Ok(WordPart::EnvVar(rest.to_string()));
        }
        if scope.eq_ignore_ascii_case("using") {
            return Ok(WordPart::UsingVar(rest.to_string()));
        }
        if let Some(vs) = parse_var_scope(&scope.to_ascii_lowercase()) {
            return Ok(WordPart::ScopedVar(vs, rest.to_string()));
        }
        return Err(format!("unsupported braced variable scope '{}'", scope));
    }
    Ok(WordPart::Var(name.to_string()))
}

fn parse_var_scope(scope: &str) -> Option<crate::ast::VarScope> {
    match scope {
        "local" => Some(crate::ast::VarScope::Local),
        "script" => Some(crate::ast::VarScope::Script),
        "private" => Some(crate::ast::VarScope::Private),
        "global" => Some(crate::ast::VarScope::Global),
        _ => None,
    }
}

fn is_var_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn is_word_terminator(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\r' | '\n' | ';' | '|' | '&')
}

fn try_decode_unicode_escape(chars: &[char], idx: usize) -> Option<(char, usize)> {
    if chars.get(idx) != Some(&'u') || chars.get(idx + 1) != Some(&'{') {
        return None;
    }
    let mut k = idx + 2;
    let mut val = 0u32;
    let mut digits = 0usize;
    while k < chars.len() && chars[k] != '}' {
        let d = chars[k].to_digit(16)?;
        digits += 1;
        if digits > 6 {
            return None;
        }
        val = (val << 4) | d;
        k += 1;
    }
    if digits == 0 || chars.get(k) != Some(&'}') {
        return None;
    }
    let ch = char::from_u32(val)?;
    Some((ch, k + 1))
}

fn decode_backtick_escape(ch: char) -> char {
    match ch {
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        '0' => '\0',
        'a' => '\x07',
        'b' => '\x08',
        'f' => '\x0C',
        'v' => '\x0B',
        other => other,
    }
}

/// Lex PowerShell here-strings: `@'\n...\n'@` (verbatim) and `@"\n...\n"@` (expandable).
fn lex_here_string(chars: &[char], start: usize) -> Result<(Word, usize), String> {
    let single = is_single_quote(chars[start + 1]);
    let mut i = start + 2;

    // Only horizontal whitespace allowed before the opening newline
    while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
        i += 1;
    }
    if i < chars.len() && chars[i] == '\r' && i + 1 < chars.len() && chars[i + 1] == '\n' {
        i += 2;
    } else if i < chars.len() && chars[i] == '\n' {
        i += 1;
    } else {
        return Err("invalid here-string header".into());
    }

    // Collect body lines until a line starting at column 0 with matching quote + `@`
    let mut body_chars: Vec<char> = Vec::new();
    let mut at_line_start = true;
    let mut closed = false;

    while i < chars.len() {
        let closing_quote = if single {
            is_single_quote(chars[i])
        } else {
            is_double_quote(chars[i])
        };
        if at_line_start && closing_quote && i + 1 < chars.len() && chars[i + 1] == '@' {
            // Strip the single trailing newline immediately preceding the closing `'@` / `"@`
            if body_chars.last() == Some(&'\n') {
                body_chars.pop();
                if body_chars.last() == Some(&'\r') {
                    body_chars.pop();
                }
            }
            i += 2;
            closed = true;
            break;
        }
        let ch = chars[i];
        body_chars.push(ch);
        at_line_start = ch == '\n';
        i += 1;
    }

    if !closed {
        return Err("unterminated here-string".into());
    }

    if single {
        let s: String = body_chars.into_iter().collect();
        return Ok((
            Word {
                parts: vec![WordPart::Literal(s)],
                quoted: true,
                single_quoted: true,
            },
            i,
        ));
    }

    // Expandable double-quoted here-string: parse `$var`, `$env:VAR`, `$(subexpr)`, and backtick escapes
    let mut parts = Vec::new();
    let mut buf = String::new();
    let mut j = 0;
    while j < body_chars.len() {
        let ch = body_chars[j];
        if ch == '`' && j + 1 < body_chars.len() {
            if let Some((uc, next_j)) = try_decode_unicode_escape(&body_chars, j + 1) {
                buf.push(uc);
                j = next_j;
            } else {
                buf.push(decode_backtick_escape(body_chars[j + 1]));
                j += 2;
            }
        } else if ch == '$' && j + 1 < body_chars.len() && body_chars[j + 1] == '(' {
            if !buf.is_empty() {
                parts.push(WordPart::Literal(std::mem::take(&mut buf)));
            }
            let (inner_src, next_j) = extract_balanced_parens(&body_chars, j + 2)?;
            match crate::parser::parse_script(&inner_src) {
                crate::parser::ParseOutcome::Ast(script) => {
                    parts.push(WordPart::SubExpr(script));
                }
                crate::parser::ParseOutcome::Fallback(r) => return Err(r),
            }
            j = next_j;
        } else if ch == '$' {
            if let Some((part, next_j)) = try_lex_var(&body_chars, j)? {
                if !buf.is_empty() {
                    parts.push(WordPart::Literal(std::mem::take(&mut buf)));
                }
                parts.push(part);
                j = next_j;
            } else {
                buf.push('$');
                j += 1;
            }
        } else {
            buf.push(ch);
            j += 1;
        }
    }
    if !buf.is_empty() || parts.is_empty() {
        parts.push(WordPart::Literal(buf));
    }

    Ok((
        Word {
            parts,
            quoted: true,
            single_quoted: false,
        },
        i,
    ))
}
