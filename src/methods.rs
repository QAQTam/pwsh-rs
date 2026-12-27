use crate::value::{Value, ps_equals};

/// Returns true if `method` is natively implemented by `pwsh-rs` (pure Rust, zero .NET).
/// Unsupported methods fall back / report `method:.Foo()` during static preflight.
pub fn is_supported_method(method: &str) -> bool {
    matches!(
        method.to_ascii_lowercase().as_str(),
        "trim"
            | "trimstart"
            | "trimend"
            | "tolower"
            | "toupper"
            | "tolowerinvariant"
            | "toupperinvariant"
            | "replace"
            | "split"
            | "substring"
            | "startswith"
            | "endswith"
            | "contains"
            | "indexof"
            | "lastindexof"
            | "padleft"
            | "padright"
            | "tochararray"
            | "insert"
            | "remove"
            | "containskey"
            | "containsvalue"
            | "add"
            | "clear"
            | "clone"
            | "tostring"
            | "gettype"
            | "where"
            | "foreach"
    )
}

/// Returns true for methods that mutate a `Hashtable` in place when called on a `$var`.
pub fn is_mutating_hashtable_method(method: &str) -> bool {
    matches!(
        method.to_ascii_lowercase().as_str(),
        "add" | "remove" | "clear"
    )
}

/// Mutate a `Hashtable` variable in-place (`$h.Add('k', 1)`, `$h.Remove('k')`, `$h.Clear()`).
pub fn invoke_mutating_hashtable(
    target: &mut Value,
    method: &str,
    args: &[Value],
) -> Result<Value, String> {
    let Value::Hashtable(entries) = target else {
        return invoke_method(target, method, args);
    };
    match method.to_ascii_lowercase().as_str() {
        "add" => {
            if args.len() != 2 {
                return Err("Hashtable.Add expects 2 arguments".into());
            }
            let key = args[0].to_ps_string();
            if entries.iter().any(|(k, _)| k.eq_ignore_ascii_case(&key)) {
                return Err(format!("Item with key '{}' has already been added", key));
            }
            entries.push((key, args[1].clone()));
            Ok(Value::Null)
        }
        "remove" => {
            if args.len() != 1 {
                return Err("Hashtable.Remove expects 1 argument".into());
            }
            let key = args[0].to_ps_string();
            entries.retain(|(k, _)| !k.eq_ignore_ascii_case(&key));
            Ok(Value::Null)
        }
        "clear" => {
            entries.clear();
            Ok(Value::Null)
        }
        _ => unreachable!(),
    }
}

/// Invoke a pure-Rust built-in method on a `Value`.
pub fn invoke_method(target: &Value, method: &str, args: &[Value]) -> Result<Value, String> {
    let lower = method.to_ascii_lowercase();

    if lower == "tostring" {
        if let Value::Object(entries) = target {
            let is_error_record = entries.iter().any(|(k, _)| k.eq_ignore_ascii_case("ErrorType"))
                && entries
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("FullyQualifiedErrorId"))
                && entries.iter().any(|(k, _)| k.eq_ignore_ascii_case("Exception"));
            if is_error_record {
                return Ok(Value::String(target.get_property("Message").to_ps_string()));
            }
        }
        return Ok(Value::String(target.to_ps_string()));
    }
    if lower == "gettype" {
        let (name, full_name) = target.ps_type_info();
        return Ok(Value::Object(vec![
            ("Name".into(), Value::String(name.into())),
            ("FullName".into(), Value::String(full_name.into())),
            (
                "BaseType".into(),
                Value::String(
                    if matches!(target, Value::Array(_)) {
                        "System.Array"
                    } else {
                        "System.Object"
                    }
                    .into(),
                ),
            ),
        ]));
    }

    match target {
        Value::Hashtable(entries) => match lower.as_str() {
            "containskey" | "contains" => {
                let key = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                Ok(Value::Bool(
                    entries.iter().any(|(k, _)| k.eq_ignore_ascii_case(&key)),
                ))
            }
            "containsvalue" => {
                let needle = args.first().cloned().unwrap_or(Value::Null);
                Ok(Value::Bool(
                    entries.iter().any(|(_, v)| ps_equals(v, &needle, false)),
                ))
            }
            "clone" => Ok(Value::Hashtable(entries.clone())),
            _ => Err(format!("method invocation '.{}()'", method)),
        },
        Value::Array(items) => match lower.as_str() {
            "contains" => {
                let needle = args.first().cloned().unwrap_or(Value::Null);
                Ok(Value::Bool(
                    items.iter().any(|v| ps_equals(v, &needle, false)),
                ))
            }
            "indexof" => {
                let needle = args.first().cloned().unwrap_or(Value::Null);
                let idx = items
                    .iter()
                    .position(|v| ps_equals(v, &needle, false))
                    .map(|i| i as i64)
                    .unwrap_or(-1);
                Ok(Value::Int(idx))
            }
            "clone" => Ok(Value::Array(items.clone())),
            _ => Err(format!("method invocation '.{}()'", method)),
        },
        Value::String(s) => invoke_string_method(s, &lower, method, args),
        Value::RawBytes(b) => {
            let s = String::from_utf8_lossy(b);
            invoke_string_method(&s, &lower, method, args)
        }
        _ => Err(format!("method invocation '.{}()'", method)),
    }
}

fn invoke_string_method(
    s: &str,
    lower: &str,
    orig_name: &str,
    args: &[Value],
) -> Result<Value, String> {
    match lower {
        "trim" => {
            if args.is_empty() {
                Ok(Value::String(s.trim().to_string()))
            } else {
                let trim_chars: Vec<char> = args
                    .iter()
                    .flat_map(|v| v.to_ps_string().chars().collect::<Vec<_>>())
                    .collect();
                Ok(Value::String(
                    s.trim_matches(trim_chars.as_slice()).to_string(),
                ))
            }
        }
        "trimstart" => {
            if args.is_empty() {
                Ok(Value::String(s.trim_start().to_string()))
            } else {
                let trim_chars: Vec<char> = args
                    .iter()
                    .flat_map(|v| v.to_ps_string().chars().collect::<Vec<_>>())
                    .collect();
                Ok(Value::String(
                    s.trim_start_matches(trim_chars.as_slice()).to_string(),
                ))
            }
        }
        "trimend" => {
            if args.is_empty() {
                Ok(Value::String(s.trim_end().to_string()))
            } else {
                let trim_chars: Vec<char> = args
                    .iter()
                    .flat_map(|v| v.to_ps_string().chars().collect::<Vec<_>>())
                    .collect();
                Ok(Value::String(
                    s.trim_end_matches(trim_chars.as_slice()).to_string(),
                ))
            }
        }
        "tolower" | "tolowerinvariant" => Ok(Value::String(s.to_lowercase())),
        "toupper" | "toupperinvariant" => Ok(Value::String(s.to_uppercase())),
        "replace" => {
            if args.len() != 2 {
                return Err("String.Replace expects 2 arguments".into());
            }
            let old = args[0].to_ps_string();
            let new = args[1].to_ps_string();
            if old.is_empty() {
                return Ok(Value::String(s.to_string()));
            }
            Ok(Value::String(s.replace(&old, &new)))
        }
        "split" => {
            if args.is_empty() {
                let parts: Vec<Value> = s
                    .split_whitespace()
                    .map(|p| Value::String(p.to_string()))
                    .collect();
                Ok(Value::Array(parts))
            } else {
                let sep = args[0].to_ps_string();
                let parts: Vec<Value> = if sep.is_empty() {
                    s.split_whitespace()
                        .map(|p| Value::String(p.to_string()))
                        .collect()
                } else if sep.chars().count() == 1 {
                    let ch = sep.chars().next().unwrap();
                    s.split(ch).map(|p| Value::String(p.to_string())).collect()
                } else {
                    s.split(&sep).map(|p| Value::String(p.to_string())).collect()
                };
                Ok(Value::Array(parts))
            }
        }
        "substring" => {
            let chars: Vec<char> = s.chars().collect();
            let start = args
                .first()
                .and_then(|v| v.to_i64())
                .ok_or("String.Substring missing start index")?;
            if start < 0 || (start as usize) > chars.len() {
                return Err("String.Substring startIndex out of range".into());
            }
            let start = start as usize;
            if let Some(len_val) = args.get(1) {
                let len = len_val
                    .to_i64()
                    .ok_or("String.Substring invalid length")?;
                if len < 0 || start + (len as usize) > chars.len() {
                    return Err("String.Substring length out of range".into());
                }
                Ok(Value::String(
                    chars[start..start + len as usize].iter().collect(),
                ))
            } else {
                Ok(Value::String(chars[start..].iter().collect()))
            }
        }
        "startswith" => {
            let prefix = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
            Ok(Value::Bool(s.starts_with(&prefix)))
        }
        "endswith" => {
            let suffix = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
            Ok(Value::Bool(s.ends_with(&suffix)))
        }
        "contains" => {
            let sub = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
            Ok(Value::Bool(s.contains(&sub)))
        }
        "indexof" => {
            let sub = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
            let start = args.get(1).and_then(|v| v.to_i64()).unwrap_or(0).max(0) as usize;
            let chars: Vec<char> = s.chars().collect();
            if start > chars.len() {
                return Ok(Value::Int(-1));
            }
            let tail: String = chars[start..].iter().collect();
            let idx = tail
                .find(&sub)
                .map(|byte_idx| {
                    (start + tail.get(..byte_idx).unwrap_or_default().chars().count()) as i64
                })
                .unwrap_or(-1);
            Ok(Value::Int(idx))
        }
        "lastindexof" => {
            let sub = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
            let idx = s
                .rfind(&sub)
                .map(|byte_idx| s.get(..byte_idx).unwrap_or_default().chars().count() as i64)
                .unwrap_or(-1);
            Ok(Value::Int(idx))
        }
        "padleft" => {
            let width = args.first().and_then(|v| v.to_i64()).unwrap_or(0).max(0) as usize;
            let pad = args
                .get(1)
                .and_then(|v| v.to_ps_string().chars().next())
                .unwrap_or(' ');
            let len = s.chars().count();
            if len >= width {
                Ok(Value::String(s.to_string()))
            } else {
                let mut out = String::with_capacity(width);
                for _ in 0..(width - len) {
                    out.push(pad);
                }
                out.push_str(s);
                Ok(Value::String(out))
            }
        }
        "padright" => {
            let width = args.first().and_then(|v| v.to_i64()).unwrap_or(0).max(0) as usize;
            let pad = args
                .get(1)
                .and_then(|v| v.to_ps_string().chars().next())
                .unwrap_or(' ');
            let len = s.chars().count();
            if len >= width {
                Ok(Value::String(s.to_string()))
            } else {
                let mut out = String::with_capacity(width);
                out.push_str(s);
                for _ in 0..(width - len) {
                    out.push(pad);
                }
                Ok(Value::String(out))
            }
        }
        "tochararray" => Ok(Value::Array(
            s.chars().map(|c| Value::String(c.to_string())).collect(),
        )),
        "insert" => {
            let start = args.first().and_then(|v| v.to_i64()).unwrap_or(0);
            let insert_str = args.get(1).map(|v| v.to_ps_string()).unwrap_or_default();
            let chars: Vec<char> = s.chars().collect();
            if start < 0 || (start as usize) > chars.len() {
                return Err("String.Insert startIndex out of range".into());
            }
            let idx = start as usize;
            let mut out: String = chars[..idx].iter().collect();
            out.push_str(&insert_str);
            out.extend(chars[idx..].iter());
            Ok(Value::String(out))
        }
        "remove" => {
            let start = args.first().and_then(|v| v.to_i64()).unwrap_or(0);
            let chars: Vec<char> = s.chars().collect();
            if start < 0 || (start as usize) > chars.len() {
                return Err("String.Remove startIndex out of range".into());
            }
            let idx = start as usize;
            if let Some(count_val) = args.get(1) {
                let count = count_val.to_i64().unwrap_or(0);
                if count < 0 || idx + (count as usize) > chars.len() {
                    return Err("String.Remove count out of range".into());
                }
                let mut out: String = chars[..idx].iter().collect();
                out.extend(chars[idx + count as usize..].iter());
                Ok(Value::String(out))
            } else {
                Ok(Value::String(chars[..idx].iter().collect()))
            }
        }
        _ => Err(format!("method invocation '.{}()'", orig_name)),
    }
}

/// PowerShell `-f` composite string formatting (`"{0:D4} - {1,-8}" -f 7, "ok"`).
pub fn format_ps_string(template: &str, args: &[Value]) -> Result<String, String> {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::with_capacity(template.len() + 16);
    let mut i = 0;

    while i < chars.len() {
        match chars[i] {
            '{' => {
                if i + 1 < chars.len() && chars[i + 1] == '{' {
                    out.push('{');
                    i += 2;
                    continue;
                }
                let start = i + 1;
                let mut end = start;
                while end < chars.len() && chars[end] != '}' {
                    end += 1;
                }
                if end >= chars.len() {
                    return Err("invalid -f format string: unclosed '{'".into());
                }
                let spec: String = chars[start..end].iter().collect();
                let formatted = format_placeholder(&spec, args)?;
                out.push_str(&formatted);
                i = end + 1;
            }
            '}' => {
                if i + 1 < chars.len() && chars[i + 1] == '}' {
                    out.push('}');
                    i += 2;
                    continue;
                }
                return Err("invalid -f format string: unexpected '}'".into());
            }
            ch => {
                out.push(ch);
                i += 1;
            }
        }
    }

    Ok(out)
}

fn format_placeholder(spec: &str, args: &[Value]) -> Result<String, String> {
    let (idx_and_align, fmt) = match spec.split_once(':') {
        Some((a, b)) => (a, Some(b)),
        None => (spec, None),
    };
    let (idx_str, align_opt) = match idx_and_align.split_once(',') {
        Some((a, b)) => (a.trim(), Some(b.trim())),
        None => (idx_and_align.trim(), None),
    };

    let idx: usize = idx_str
        .parse()
        .map_err(|_| format!("invalid -f placeholder index '{}'", idx_str))?;
    let val = args
        .get(idx)
        .ok_or_else(|| format!("-f index {} out of range (args={})", idx, args.len()))?;

    let rendered = match fmt {
        None | Some("") => val.to_ps_string(),
        Some(f) => apply_format_spec(val, f),
    };

    if let Some(align_s) = align_opt {
        let align: isize = align_s
            .parse()
            .map_err(|_| format!("invalid -f alignment '{}'", align_s))?;
        let width = align.unsigned_abs();
        let len = rendered.chars().count();
        if len < width {
            let pad = " ".repeat(width - len);
            if align < 0 {
                return Ok(format!("{}{}", rendered, pad));
            } else {
                return Ok(format!("{}{}", pad, rendered));
            }
        }
    }

    Ok(rendered)
}

fn apply_format_spec(val: &Value, spec: &str) -> String {
    let mut chars = spec.chars();
    let first = chars.next().unwrap_or(' ');
    let prec_str = chars.as_str();
    let prec: Option<usize> = if prec_str.is_empty() {
        None
    } else {
        prec_str.parse().ok()
    };

    match first {
        'd' | 'D' => {
            if let Some(n) = val.to_i64() {
                let width = prec.unwrap_or(0);
                if n < 0 {
                    format!("-{:0>width$}", n.unsigned_abs(), width = width)
                } else {
                    format!("{:0>width$}", n, width = width)
                }
            } else {
                val.to_ps_string()
            }
        }
        'x' => {
            if let Some(n) = val.to_i64() {
                let width = prec.unwrap_or(0);
                format!("{:0>width$x}", n, width = width)
            } else {
                val.to_ps_string()
            }
        }
        'X' => {
            if let Some(n) = val.to_i64() {
                let width = prec.unwrap_or(0);
                format!("{:0>width$X}", n, width = width)
            } else {
                val.to_ps_string()
            }
        }
        'f' | 'F' => {
            if let Some(f) = val.to_f64() {
                let p = prec.unwrap_or(2);
                format!("{:.prec$}", f, prec = p)
            } else {
                val.to_ps_string()
            }
        }
        'n' | 'N' => {
            if let Some(f) = val.to_f64() {
                let p = prec.unwrap_or(2);
                let raw = format!("{:.prec$}", f, prec = p);
                insert_thousands_sep(&raw)
            } else {
                val.to_ps_string()
            }
        }
        '0' if spec.chars().all(|c| c == '0') => {
            if let Some(n) = val.to_i64() {
                let width = spec.len();
                if n < 0 {
                    format!("-{:0>width$}", n.unsigned_abs(), width = width)
                } else {
                    format!("{:0>width$}", n, width = width)
                }
            } else {
                val.to_ps_string()
            }
        }
        _ => val.to_ps_string(),
    }
}

fn insert_thousands_sep(num_str: &str) -> String {
    let (neg, rest) = match num_str.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, num_str),
    };
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (rest, None),
    };
    let mut grouped = String::with_capacity(int_part.len() + int_part.len() / 3);
    for (idx, ch) in int_part.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    let int_out: String = grouped.chars().rev().collect();
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    out.push_str(&int_out);
    if let Some(f) = frac_part {
        out.push('.');
        out.push_str(f);
    }
    out
}
