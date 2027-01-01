use std::cmp::Ordering;

use regex::RegexBuilder;

use crate::ast::BinaryOp;
use crate::builtins::{EvalArg, wildcard_match_case};
use crate::value::{Value, ps_compare, ps_equals};

pub(super) fn eval_arg_to_value(arg: &EvalArg) -> Value {
    match arg {
        EvalArg::Value(v) => v.clone(),
        EvalArg::List(vals) => Value::Array(vals.clone()),
        EvalArg::ScriptBlock(s) => Value::ScriptBlock(s.clone()),
    }
}

/// PowerShell-compatible regex split supporting:
/// - `max == 0`: unlimited split
/// - `max > 0`: split from left into at most `max` substrings
/// - `max < 0`: split from right into at most `|max|` substrings
/// - Capturing groups in the regex are preserved in output (matching .NET `Regex.Split`).
pub(super) fn ps_regex_split(
    text: &str,
    re: &regex::Regex,
    max_substrings: i64,
    explicit_capture: bool,
) -> Vec<String> {
    if max_substrings == 1 || max_substrings == -1 {
        return vec![text.to_string()];
    }

    let caps: Vec<regex::Captures<'_>> = re.captures_iter(text).collect();
    if caps.is_empty() {
        return vec![text.to_string()];
    }

    let selected: &[regex::Captures<'_>] = if max_substrings > 1 {
        let limit = (max_substrings as usize).saturating_sub(1);
        &caps[..limit.min(caps.len())]
    } else if max_substrings < -1 {
        let limit = (max_substrings.unsigned_abs() as usize).saturating_sub(1);
        let start = caps.len().saturating_sub(limit);
        &caps[start..]
    } else {
        &caps[..]
    };

    let capture_names: Vec<Option<&str>> = re.capture_names().collect();
    let mut out = Vec::new();
    let mut last_end = 0usize;
    for cap in selected {
        let m = cap.get(0).unwrap();
        out.push(
            text.get(last_end..m.start())
                .unwrap_or_default()
                .to_string(),
        );
        for g in 1..cap.len() {
            if explicit_capture && capture_names.get(g).copied().flatten().is_none() {
                continue;
            }
            if let Some(gm) = cap.get(g) {
                out.push(gm.as_str().to_string());
            }
        }
        last_end = m.end();
    }
    out.push(text.get(last_end..).unwrap_or_default().to_string());
    out
}

pub(super) fn make_error_object(msg: String) -> Value {
    make_typed_error_object("System.Management.Automation.RuntimeException", msg)
}

pub(super) fn make_typed_error_object(type_name: &str, msg: String) -> Value {
    Value::Object(vec![
        ("Message".into(), Value::String(msg.clone())),
        ("ErrorType".into(), Value::String(type_name.into())),
        (
            "FullyQualifiedErrorId".into(),
            Value::String(type_name.into()),
        ),
        (
            "Exception".into(),
            crate::dotnet::collections::make_exception_value(type_name, msg),
        ),
    ])
}

pub(super) fn make_action_pref_stop_error(inner_type: &str, msg: String) -> Value {
    Value::Object(vec![
        ("Message".into(), Value::String(msg.clone())),
        ("ErrorType".into(), Value::String(inner_type.into())),
        (
            "FullyQualifiedErrorId".into(),
            Value::String(inner_type.into()),
        ),
        ("IsActionPreferenceStop".into(), Value::Bool(true)),
        (
            "Exception".into(),
            crate::dotnet::collections::make_exception_value(inner_type, msg),
        ),
    ])
}

pub(super) fn error_matches_catch_types(err: &Value, types: &[String]) -> bool {
    let msg = err
        .get_property("Message")
        .to_ps_string()
        .to_ascii_lowercase();
    let etype = err
        .get_property("ErrorType")
        .to_ps_string()
        .to_ascii_lowercase();
    let etype_short = etype.rsplit('.').next().unwrap_or(&etype);
    let is_ap_stop = err.get_property("IsActionPreferenceStop").is_truthy();
    for t in types {
        let lower = t.to_ascii_lowercase();
        let short = lower.rsplit('.').next().unwrap_or(&lower);
        if matches!(
            short,
            "exception" | "systemexception" | "runtimeexception" | "errorrecord" | "object"
        ) {
            return true;
        }
        if short == "actionpreferencestopexception" && is_ap_stop {
            return true;
        }
        if etype == lower || etype_short == short || msg.contains(short) {
            return true;
        }
        // Standard .NET exception inheritance hierarchy
        if short == "argumentexception"
            && matches!(
                etype_short,
                "argumentnullexception" | "argumentoutofrangeexception"
            )
        {
            return true;
        }
        if short == "ioexception"
            && matches!(
                etype_short,
                "filenotfoundexception" | "directorynotfoundexception"
            )
        {
            return true;
        }
    }
    false
}

pub(super) fn set_object_property(obj: &mut Value, prop: &str, new_val: Value) {
    match obj {
        Value::Object(entries) => {
            if let Some((_, slot)) = entries
                .iter_mut()
                .find(|(k, _)| k.eq_ignore_ascii_case(prop))
            {
                *slot = new_val;
            } else {
                entries.push((prop.to_string(), new_val));
            }
        }
        Value::Hashtable(ht) => {
            ht.insert(prop.to_string(), new_val);
        }
        Value::DotNetObj(inner) => {
            if let Ok(mut guard) = inner.lock() {
                let _ = guard.set_prop(prop, new_val);
            }
        }
        _ => {}
    }
}

pub(super) fn set_container_index(container: &mut Value, idx: &Value, new_val: Value) {
    match container {
        Value::Hashtable(ht) => {
            ht.insert(idx.to_ps_string(), new_val);
        }
        Value::Object(entries) => {
            let key = idx.to_ps_string();
            if let Some((_, slot)) = entries
                .iter_mut()
                .find(|(k, _)| k.eq_ignore_ascii_case(&key))
            {
                *slot = new_val;
            } else {
                entries.push((key, new_val));
            }
        }
        Value::Array(items) => {
            if let Some(i) = idx.to_i64() {
                let len = items.len() as i64;
                let pos = if i < 0 { len + i } else { i };
                if pos >= 0 && pos < len {
                    items[pos as usize] = new_val;
                }
            }
        }
        Value::DotNetObj(inner) => {
            if let Ok(mut guard) = inner.lock() {
                let _ = guard.set_index(idx, new_val);
            }
        }
        _ => {}
    }
}

pub(super) fn make_regex_match_object(full_text: &str, caps: &regex::Captures<'_>) -> Value {
    let m0 = caps.get(0).unwrap();
    let val_str = m0.as_str().to_string();
    let char_index = full_text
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
                    full_text
                        .get(..m.start())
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
        ("Value".into(), Value::String(val_str)),
        ("Index".into(), Value::Int(char_index)),
        ("Length".into(), Value::Int(char_len)),
        ("Success".into(), Value::Bool(true)),
        ("Groups".into(), Value::Array(groups)),
    ])
}

pub(super) enum IsTypeError {
    /// RHS cannot be converted to `[type]` (a string that is not a type name, a number, ...).
    Convert { shown: String, from_type: String },
    /// RHS is a type literal whose name does not resolve.
    TypeNotFound { name: String },
    /// RHS is `$null`.
    RequiresType,
}

pub(super) fn ps_is_type(val: &Value, type_val: &Value) -> Result<bool, IsTypeError> {
    let name = type_operand_name(type_val)?;
    Ok(value_is_named_type(val, &name))
}

fn type_operand_name(type_val: &Value) -> Result<String, IsTypeError> {
    match type_val {
        Value::Null => Err(IsTypeError::RequiresType),
        Value::Type(name) => {
            if is_known_type_name(name) {
                Ok(name.clone())
            } else {
                Err(IsTypeError::TypeNotFound { name: name.clone() })
            }
        }
        Value::String(s) => {
            if is_known_type_name(s) {
                Ok(s.clone())
            } else {
                Err(IsTypeError::Convert {
                    shown: s.clone(),
                    from_type: "System.String".into(),
                })
            }
        }
        other => Err(IsTypeError::Convert {
            shown: other.to_ps_string(),
            from_type: other.ps_type_info().1.into(),
        }),
    }
}

/// Language types plus anything the .NET registry can construct.
/// A single unknown identifier (`foo`) is not a type. Dotted names we do not
/// host (`System.Widget`) are not either. `System.Diagnostics.Process` is
/// recognized because `Get-Process` already surfaces that type name.
fn is_known_type_name(name: &str) -> bool {
    let raw = name.trim();
    if raw.is_empty() {
        return false;
    }
    if let Some(elem) = raw.strip_suffix("[]") {
        if !elem.is_empty() && is_known_type_name(elem) {
            return true;
        }
    }
    if crate::dotnet::registry().resolve(raw).is_some() {
        return true;
    }
    let lower = raw.to_ascii_lowercase();
    let short = lower.rsplit('.').next().unwrap_or(&lower);
    is_language_type_name(short)
}

fn is_language_type_name(short: &str) -> bool {
    matches!(
        short,
        "object"
            | "int"
            | "int32"
            | "int64"
            | "long"
            | "byte"
            | "sbyte"
            | "int16"
            | "uint32"
            | "uint64"
            | "double"
            | "float"
            | "single"
            | "decimal"
            | "string"
            | "char"
            | "bool"
            | "boolean"
            | "array"
            | "object[]"
            | "int[]"
            | "int32[]"
            | "string[]"
            | "byte[]"
            | "hashtable"
            | "idictionary"
            | "ordereddictionary"
            | "pscustomobject"
            | "psobject"
            | "scriptblock"
            | "type"
            | "runtimetype"
            | "fileinfo"
            | "directoryinfo"
            | "filesysteminfo"
            | "pathinfo"
            | "matchinfo"
            | "process"
    )
}

fn value_is_named_type(val: &Value, type_name: &str) -> bool {
    let raw = type_name.trim().to_ascii_lowercase();
    let short = raw.rsplit('.').next().unwrap_or(&raw);
    if let Value::DotNetObj(obj) = val {
        if let Ok(guard) = obj.lock() {
            if guard.is_automation_null() {
                return false;
            }
            if short == "object" {
                return true;
            }
            return guard.is_instance_of(&raw);
        }
    }
    match short {
        "object" => !val.is_null(),
        "int" | "int32" | "int64" | "long" | "byte" | "sbyte" | "int16" | "uint32" | "uint64" => {
            matches!(val, Value::Int(_))
        }
        "double" | "float" | "single" | "decimal" => matches!(val, Value::Float(_)),
        "string" => matches!(val, Value::String(_)),
        "char" => matches!(val, Value::String(s) if s.chars().count() == 1),
        "bool" | "boolean" => matches!(val, Value::Bool(_)),
        "array" | "object[]" | "int[]" | "int32[]" | "string[]" => matches!(val, Value::Array(_)),
        "hashtable" | "idictionary" | "ordereddictionary" => matches!(val, Value::Hashtable(_)),
        "pscustomobject" | "psobject" => matches!(val, Value::Object(_)),
        "scriptblock" => matches!(val, Value::ScriptBlock(_)),
        "type" | "runtimetype" => matches!(val, Value::Type(_)),
        "fileinfo" => matches!(val, Value::FsEntry(e) if !e.is_dir),
        "directoryinfo" => matches!(val, Value::FsEntry(e) if e.is_dir),
        "filesysteminfo" => matches!(val, Value::FsEntry(_)),
        _ => {
            let (s, f) = val.ps_type_info();
            s.eq_ignore_ascii_case(short) || f.eq_ignore_ascii_case(&raw)
        }
    }
}

pub(super) fn is_type_error_record(err: IsTypeError) -> Value {
    let (fqid, msg) = match err {
        IsTypeError::RequiresType => (
            "IsOperatorRequiresType",
            "The right operand of '-is' must be a type.".to_string(),
        ),
        IsTypeError::TypeNotFound { name } => {
            ("TypeNotFound", format!("Unable to find type [{name}]."))
        }
        IsTypeError::Convert { shown, from_type } => (
            "RuntimeException",
            format!(
                "Cannot convert the \"{shown}\" value of type \"{from_type}\" to type \"System.Type\"."
            ),
        ),
    };
    let mut obj = make_typed_error_object("System.Management.Automation.RuntimeException", msg);
    if let Value::Object(entries) = &mut obj {
        if let Some((_, slot)) = entries
            .iter_mut()
            .find(|(k, _)| k == "FullyQualifiedErrorId")
        {
            *slot = Value::String(fqid.to_string());
        }
    }
    obj
}

/// PowerShell appends `,CommandName` to a terminating error's id when a cmdlet
/// surfaces it. `Invoke-Expression` is what the `-is` type tests observe.
pub(super) fn qualify_command_error_id(err: &mut Value, command: &str) {
    let Value::Object(entries) = err else {
        return;
    };
    let Some((_, slot)) = entries
        .iter_mut()
        .find(|(k, _)| k == "FullyQualifiedErrorId")
    else {
        return;
    };
    let Value::String(id) = slot else {
        return;
    };
    if id.is_empty() || id.contains(',') {
        return;
    }
    id.push(',');
    id.push_str(command);
}

pub(super) fn collapse_values(mut vals: Vec<Value>) -> Value {
    match vals.len() {
        0 => Value::Null,
        1 => vals.pop().unwrap(),
        _ => Value::Array(vals),
    }
}

pub(super) fn eval_add(lhs: &Value, rhs: &Value) -> Result<Value, String> {
    match (lhs, rhs) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(a + b)),
        (Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 + b)),
        (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a + *b as f64)),
        (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a + b)),
        (Value::String(a), b) => Ok(Value::String(format!("{}{}", a, b.to_ps_string()))),
        (Value::Array(a), Value::Array(b)) => {
            let mut combined = a.clone();
            combined.extend(b.iter().cloned());
            Ok(Value::Array(combined))
        }
        (Value::Array(a), b) => {
            let mut combined = a.clone();
            combined.push(b.clone());
            Ok(Value::Array(combined))
        }
        (Value::Null, b) => Ok(b.clone()),
        (a, Value::Null) => Ok(a.clone()),
        _ => match (lhs.to_f64(), rhs.to_f64()) {
            (Some(a), Some(b)) => Ok(Value::Float(a + b)),
            _ => Ok(Value::String(format!(
                "{}{}",
                lhs.to_ps_string(),
                rhs.to_ps_string()
            ))),
        },
    }
}

pub(super) fn eval_sub(lhs: &Value, rhs: &Value) -> Result<Value, String> {
    match (lhs, rhs) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(a - b)),
        (Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 - b)),
        (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a - *b as f64)),
        (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a - b)),
        _ => match (lhs.to_f64(), rhs.to_f64()) {
            (Some(a), Some(b)) => Ok(Value::Float(a - b)),
            _ => Err("invalid operands for '-'".into()),
        },
    }
}

pub(super) fn eval_mul(lhs: &Value, rhs: &Value) -> Result<Value, String> {
    match (lhs, rhs) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(a * b)),
        (Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 * b)),
        (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a * *b as f64)),
        (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a * b)),
        (Value::String(s), r) => {
            let count = r.to_i64().unwrap_or(0).max(0) as usize;
            Ok(Value::String(s.repeat(count)))
        }
        (Value::Array(arr), r) => {
            let count = r.to_i64().unwrap_or(0).max(0) as usize;
            let mut out = Vec::with_capacity(arr.len() * count);
            for _ in 0..count {
                out.extend(arr.iter().cloned());
            }
            Ok(Value::Array(out))
        }
        _ => match (lhs.to_f64(), rhs.to_f64()) {
            (Some(a), Some(b)) => Ok(Value::Float(a * b)),
            _ => Err("invalid operands for '*'".into()),
        },
    }
}

pub(super) fn eval_comparison_op(op: BinaryOp, lhs: &Value, rhs: &Value) -> Result<Value, String> {
    if let Value::Array(items) = lhs {
        let mut kept = Vec::new();
        for item in items {
            if eval_scalar_cmp(op, item, rhs)? {
                kept.push(item.clone());
            }
        }
        return Ok(Value::Array(kept));
    }
    Ok(Value::Bool(eval_scalar_cmp(op, lhs, rhs)?))
}

pub(super) fn eval_scalar_cmp(op: BinaryOp, lhs: &Value, rhs: &Value) -> Result<bool, String> {
    match op {
        BinaryOp::Eq(cs) => Ok(ps_equals(lhs, rhs, cs)),
        BinaryOp::Ne(cs) => Ok(!ps_equals(lhs, rhs, cs)),
        BinaryOp::Gt(cs) => Ok(ps_compare(lhs, rhs, cs) == Some(Ordering::Greater)),
        BinaryOp::Ge(cs) => Ok(matches!(
            ps_compare(lhs, rhs, cs),
            Some(Ordering::Greater | Ordering::Equal)
        )),
        BinaryOp::Lt(cs) => Ok(ps_compare(lhs, rhs, cs) == Some(Ordering::Less)),
        BinaryOp::Le(cs) => Ok(matches!(
            ps_compare(lhs, rhs, cs),
            Some(Ordering::Less | Ordering::Equal)
        )),
        BinaryOp::Like(cs) => Ok(wildcard_match_case(
            &rhs.to_ps_string(),
            &lhs.to_ps_string(),
            cs,
        )),
        BinaryOp::NotLike(cs) => Ok(!wildcard_match_case(
            &rhs.to_ps_string(),
            &lhs.to_ps_string(),
            cs,
        )),
        BinaryOp::Match(cs) | BinaryOp::NotMatch(cs) => {
            let pat = rhs.to_ps_string();
            let re = RegexBuilder::new(&pat)
                .case_insensitive(!cs)
                .build()
                .map_err(|e| format!("invalid regex '{}': {}", pat, e))?;
            let hit = re.is_match(&lhs.to_ps_string());
            Ok(if matches!(op, BinaryOp::NotMatch(_)) {
                !hit
            } else {
                hit
            })
        }
        _ => Err(format!("unsupported comparison op {:?}", op)),
    }
}
