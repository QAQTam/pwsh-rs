use regex::{Regex, RegexBuilder};

use crate::builtins::wildcard_match_case;
use crate::value::Value;

use super::{
    DotNetCtx, DotNetError, DotNetObject, DotNetRegistry, DotNetType, InvokeResult, wrap_obj,
};

pub fn register(reg: &mut DotNetRegistry) {
    reg.register(RegexType);
    reg.register(RegexOptionsType);
    reg.register(WildcardPatternType);
}

#[derive(Debug)]
struct MatchEvaluatorObj(crate::ast::Script);

impl DotNetObject for MatchEvaluatorObj {
    fn type_name(&self) -> &'static str {
        "System.Text.RegularExpressions.MatchEvaluator"
    }

    fn to_ps_string(&self) -> String {
        "System.Text.RegularExpressions.MatchEvaluator".into()
    }

    fn as_script_block(&self) -> Option<&crate::ast::Script> {
        Some(&self.0)
    }
}

pub fn wrap_match_evaluator(script: crate::ast::Script) -> Value {
    wrap_obj(MatchEvaluatorObj(script))
}

// --- [RegexOptions] bitflags ---

const OPT_NONE: i64 = 0;
const OPT_IGNORE_CASE: i64 = 1;
const OPT_MULTILINE: i64 = 2;
const OPT_EXPLICIT_CAPTURE: i64 = 4;
const OPT_COMPILED: i64 = 8;
const OPT_SINGLELINE: i64 = 16;
const OPT_IGNORE_WS: i64 = 32;
const OPT_RIGHT_TO_LEFT: i64 = 64;
const OPT_CULTURE_INVARIANT: i64 = 512;

struct RegexOptionsType;

impl DotNetType for RegexOptionsType {
    fn full_name(&self) -> &'static str {
        "System.Text.RegularExpressions.RegexOptions"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["regexoptions", "text.regularexpressions.regexoptions"]
    }

    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        let bits = match prop.to_ascii_lowercase().as_str() {
            "none" => OPT_NONE,
            "ignorecase" => OPT_IGNORE_CASE,
            "multiline" => OPT_MULTILINE,
            "explicitcapture" => OPT_EXPLICIT_CAPTURE,
            "compiled" => OPT_COMPILED,
            "singleline" => OPT_SINGLELINE,
            "ignorepatternwhitespace" => OPT_IGNORE_WS,
            "righttoleft" => OPT_RIGHT_TO_LEFT,
            "cultureinvariant" => OPT_CULTURE_INVARIANT,
            _ => {
                return Err(DotNetError::UnknownMember {
                    type_name: self.full_name().into(),
                    member: prop.into(),
                });
            }
        };
        Ok(Value::Int(bits))
    }
}

fn parse_regex_options(val: Option<&Value>) -> i64 {
    let Some(v) = val else {
        return OPT_NONE;
    };
    if let Some(n) = v.to_i64() {
        return n;
    }
    let mut bits = 0i64;
    for part in v.to_ps_string().split(',') {
        match part.trim().to_ascii_lowercase().as_str() {
            "ignorecase" => bits |= OPT_IGNORE_CASE,
            "multiline" => bits |= OPT_MULTILINE,
            "singleline" => bits |= OPT_SINGLELINE,
            "ignorepatternwhitespace" => bits |= OPT_IGNORE_WS,
            _ => {}
        }
    }
    bits
}

fn compile_regex(pattern: &str, opts: i64) -> Result<Regex, DotNetError> {
    RegexBuilder::new(pattern)
        .case_insensitive((opts & OPT_IGNORE_CASE) != 0)
        .multi_line((opts & OPT_MULTILINE) != 0)
        .dot_matches_new_line((opts & OPT_SINGLELINE) != 0)
        .ignore_whitespace((opts & OPT_IGNORE_WS) != 0)
        .build()
        .map_err(|e| DotNetError::arg(format!("Invalid regular expression '{}': {}", pattern, e)))
}

fn build_match_value(text: &str, caps: Option<regex::Captures<'_>>) -> Value {
    let Some(caps) = caps else {
        return Value::Object(vec![
            ("Success".into(), Value::Bool(false)),
            ("Value".into(), Value::String(String::new())),
            ("Index".into(), Value::Int(0)),
            ("Length".into(), Value::Int(0)),
            ("Groups".into(), Value::Array(Vec::new())),
        ]);
    };
    let m0 = caps.get(0).unwrap();
    let val_str = m0.as_str().to_string();
    let char_index = text
        .get(..m0.start())
        .unwrap_or_default()
        .encode_utf16()
        .count() as i64;
    let char_len = val_str.encode_utf16().count() as i64;
    let groups: Vec<Value> = (0..caps.len())
        .map(|i| {
            let (g_str, g_index, g_success) = match caps.get(i) {
                Some(m) => (
                    m.as_str().to_string(),
                    text.get(..m.start())
                        .unwrap_or_default()
                        .encode_utf16()
                        .count() as i64,
                    true,
                ),
                None => (String::new(), 0, false),
            };
            let g_len = g_str.encode_utf16().count() as i64;
            Value::Object(vec![
                ("Value".into(), Value::String(g_str)),
                ("Index".into(), Value::Int(g_index)),
                ("Length".into(), Value::Int(g_len)),
                ("Success".into(), Value::Bool(g_success)),
            ])
        })
        .collect();
    Value::Object(vec![
        ("Success".into(), Value::Bool(true)),
        ("Value".into(), Value::String(val_str)),
        ("Index".into(), Value::Int(char_index)),
        ("Length".into(), Value::Int(char_len)),
        ("Groups".into(), Value::Array(groups)),
    ])
}

// --- [regex] / [System.Text.RegularExpressions.Regex] ---

#[derive(Debug)]
struct RegexObj {
    pattern: String,
    opts: i64,
    re: Regex,
}

impl DotNetObject for RegexObj {
    fn type_name(&self) -> &'static str {
        "System.Text.RegularExpressions.Regex"
    }

    fn to_ps_string(&self) -> String {
        self.pattern.clone()
    }

    fn get_prop(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "options" => Value::Int(self.opts),
            "righttoleft" => Value::Bool((self.opts & OPT_RIGHT_TO_LEFT) != 0),
            _ => Value::Null,
        }
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<InvokeResult, DotNetError> {
        let input = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
        match method.to_ascii_lowercase().as_str() {
            "ismatch" => Ok(InvokeResult::Value(Value::Bool(self.re.is_match(&input)))),
            "match" => Ok(InvokeResult::Value(build_match_value(
                &input,
                self.re.captures(&input),
            ))),
            "matches" => {
                let hits: Vec<Value> = self
                    .re
                    .captures_iter(&input)
                    .map(|c| build_match_value(&input, Some(c)))
                    .collect();
                Ok(InvokeResult::Value(Value::Array(hits)))
            }
            "replace" => {
                let repl = args.get(1).map(|v| v.to_ps_string()).unwrap_or_default();
                let res = self.re.replace_all(&input, repl.as_str()).into_owned();
                Ok(InvokeResult::Value(Value::String(res)))
            }
            "split" => {
                let parts: Vec<Value> = self
                    .re
                    .split(&input)
                    .map(|s| Value::String(s.to_string()))
                    .collect();
                Ok(InvokeResult::Value(Value::Array(parts)))
            }
            "getgroupnames" => {
                let names: Vec<Value> = self
                    .re
                    .capture_names()
                    .enumerate()
                    .map(|(i, n)| Value::String(n.map(str::to_string).unwrap_or_else(|| i.to_string())))
                    .collect();
                Ok(InvokeResult::Value(Value::Array(names)))
            }
            "tostring" => Ok(InvokeResult::Value(Value::String(self.pattern.clone()))),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.type_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

struct RegexType;

impl DotNetType for RegexType {
    fn full_name(&self) -> &'static str {
        "System.Text.RegularExpressions.Regex"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["regex", "text.regularexpressions.regex"]
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "new" => self.construct(args, ctx),
            "escape" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                Ok(Value::String(regex::escape(&s)))
            }
            "unescape" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let mut out = String::with_capacity(s.len());
                let mut chars = s.chars().peekable();
                while let Some(c) = chars.next() {
                    if c == '\\' {
                        match chars.next() {
                            Some('n') => out.push('\n'),
                            Some('r') => out.push('\r'),
                            Some('t') => out.push('\t'),
                            Some('f') => out.push('\x0c'),
                            Some('v') => out.push('\x0b'),
                            Some(other) => out.push(other),
                            None => out.push('\\'),
                        }
                    } else {
                        out.push(c);
                    }
                }
                Ok(Value::String(out))
            }
            "ismatch" => {
                let input = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let pat = args.get(1).map(|v| v.to_ps_string()).unwrap_or_default();
                let opts = parse_regex_options(args.get(2));
                let re = compile_regex(&pat, opts)?;
                Ok(Value::Bool(re.is_match(&input)))
            }
            "match" => {
                let input = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let pat = args.get(1).map(|v| v.to_ps_string()).unwrap_or_default();
                let opts = parse_regex_options(args.get(2));
                let re = compile_regex(&pat, opts)?;
                Ok(build_match_value(&input, re.captures(&input)))
            }
            "matches" => {
                let input = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let pat = args.get(1).map(|v| v.to_ps_string()).unwrap_or_default();
                let opts = parse_regex_options(args.get(2));
                let re = compile_regex(&pat, opts)?;
                let hits: Vec<Value> = re
                    .captures_iter(&input)
                    .map(|c| build_match_value(&input, Some(c)))
                    .collect();
                Ok(Value::Array(hits))
            }
            "replace" => {
                let input = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let pat = args.get(1).map(|v| v.to_ps_string()).unwrap_or_default();
                let repl = args.get(2).map(|v| v.to_ps_string()).unwrap_or_default();
                let opts = parse_regex_options(args.get(3));
                let re = compile_regex(&pat, opts)?;
                Ok(Value::String(re.replace_all(&input, repl.as_str()).into_owned()))
            }
            "split" => {
                let input = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let pat = args.get(1).map(|v| v.to_ps_string()).unwrap_or_default();
                let opts = parse_regex_options(args.get(2));
                let re = compile_regex(&pat, opts)?;
                let parts: Vec<Value> = re
                    .split(&input)
                    .map(|s| Value::String(s.to_string()))
                    .collect();
                Ok(Value::Array(parts))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        let pattern = args
            .first()
            .map(|v| v.to_ps_string())
            .ok_or_else(|| DotNetError::arg("Regex::new expects a pattern"))?;
        let opts = parse_regex_options(args.get(1));
        let re = compile_regex(&pattern, opts)?;
        Ok(wrap_obj(RegexObj { pattern, opts, re }))
    }
}

// --- [WildcardPattern] / [System.Management.Automation.WildcardPattern] ---

#[derive(Debug)]
struct WildcardPatternObj {
    pattern: String,
    case_sensitive: bool,
}

impl DotNetObject for WildcardPatternObj {
    fn type_name(&self) -> &'static str {
        "System.Management.Automation.WildcardPattern"
    }

    fn to_ps_string(&self) -> String {
        self.pattern.clone()
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<InvokeResult, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "ismatch" => {
                let input = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                Ok(InvokeResult::Value(Value::Bool(wildcard_match_case(
                    &self.pattern,
                    &input,
                    self.case_sensitive,
                ))))
            }
            "tostring" => Ok(InvokeResult::Value(Value::String(self.pattern.clone()))),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.type_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

struct WildcardPatternType;

impl DotNetType for WildcardPatternType {
    fn full_name(&self) -> &'static str {
        "System.Management.Automation.WildcardPattern"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["wildcardpattern", "management.automation.wildcardpattern"]
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "new" => self.construct(args, ctx),
            "escape" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let mut out = String::with_capacity(s.len());
                for ch in s.chars() {
                    if matches!(ch, '*' | '?' | '[' | ']' | '`') {
                        out.push('`');
                    }
                    out.push(ch);
                }
                Ok(Value::String(out))
            }
            "unescape" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let mut out = String::with_capacity(s.len());
                let mut chars = s.chars().peekable();
                while let Some(c) = chars.next() {
                    if c == '`' {
                        if let Some(next) = chars.next() {
                            out.push(next);
                        }
                    } else {
                        out.push(c);
                    }
                }
                Ok(Value::String(out))
            }
            "containswildcardcharacters" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                Ok(Value::Bool(
                    s.chars().any(|c| matches!(c, '*' | '?' | '[' | ']')),
                ))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        let pattern = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
        let case_sensitive = args
            .get(1)
            .is_some_and(|v| !v.to_ps_string().to_ascii_lowercase().contains("ignorecase"));
        Ok(wrap_obj(WildcardPatternObj {
            pattern,
            case_sensitive,
        }))
    }
}
