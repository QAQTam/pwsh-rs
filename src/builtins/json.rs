use crate::i18n;
use crate::value::{Value, flatten_into_stream};

use super::{
    BuiltinContext, BuiltinKind, BuiltinResult, EvalArg, eol, input_to_lines, is_param,
    normalize_pipeline_input,
};

pub fn preflight(kind: BuiltinKind, raw_args: &[Option<String>]) -> Result<(), String> {
    match kind {
        BuiltinKind::ConvertFromJson => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-noenumerate", "-ashashtable"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(a, &["-inputobject", "-depth"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("ConvertFrom-Json parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::ConvertToJson => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-compress", "-asarray"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(a, &["-depth", "-inputobject"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("ConvertTo-Json parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        _ => unreachable!(),
    }
}

pub fn run(
    kind: BuiltinKind,
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let eol = eol();

    match kind {
        BuiltinKind::ConvertFromJson => {
            let mut no_enumerate = false;
            let mut as_hashtable = false;
            let mut input_arg: Option<String> = None;

            let mut i = 0;
            while i < args.len() {
                if let Some(s) = args[i].as_str() {
                    if is_param(&s, &["-noenumerate"]) {
                        no_enumerate = true;
                        i += 1;
                        continue;
                    }
                    if is_param(&s, &["-ashashtable"]) {
                        as_hashtable = true;
                        i += 1;
                        continue;
                    }
                    if is_param(&s, &["-depth"]) && i + 1 < args.len() {
                        i += 2;
                        continue;
                    }
                    if is_param(&s, &["-inputobject"]) && i + 1 < args.len() {
                        input_arg = args[i + 1].as_str();
                        i += 2;
                        continue;
                    }
                    if !s.starts_with('-') && input_arg.is_none() {
                        input_arg = Some(s);
                        i += 1;
                        continue;
                    }
                    return Err(format!("ConvertFrom-Json unsupported arg '{}'", s));
                }
                i += 1;
            }

            let raw_json = match input_arg {
                Some(s) => s,
                None => input_to_lines(ctx.input).join("\n"),
            };

            if raw_json.trim().is_empty() {
                return Ok(BuiltinResult::empty(true));
            }

            let parsed: serde_json::Value = match serde_json::from_str(&raw_json) {
                Ok(v) => v,
                Err(e) => {
                    return Ok(BuiltinResult::error(format!(
                        "{}{eol}",
                        i18n::err_json_parse(&e)
                    )));
                }
            };

            let val = if as_hashtable {
                Value::from_json_value_as_hashtable(parsed)
            } else {
                Value::from_json_value(parsed)
            };
            if no_enumerate {
                Ok(BuiltinResult::values(vec![val]))
            } else {
                let mut out = Vec::new();
                flatten_into_stream(val, &mut out);
                Ok(BuiltinResult::values(out))
            }
        }
        BuiltinKind::ConvertToJson => {
            let mut compress = false;
            let mut as_array = false;
            let mut depth: usize = 2; // PowerShell default depth is 2
            let mut input_arg: Option<Value> = None;

            let mut i = 0;
            while i < args.len() {
                if let Some(s) = args[i].as_str() {
                    if is_param(&s, &["-compress"]) {
                        compress = true;
                        i += 1;
                        continue;
                    }
                    if is_param(&s, &["-asarray"]) {
                        as_array = true;
                        i += 1;
                        continue;
                    }
                    if is_param(&s, &["-depth"]) && i + 1 < args.len() {
                        depth = args[i + 1]
                            .as_str()
                            .and_then(|x| x.parse().ok())
                            .ok_or("ConvertTo-Json invalid -Depth")?;
                        i += 2;
                        continue;
                    }
                    if is_param(&s, &["-inputobject"]) && i + 1 < args.len() {
                        if let EvalArg::Value(v) = &args[i + 1] {
                            input_arg = Some(v.clone());
                        }
                        i += 2;
                        continue;
                    }
                    if s.starts_with('-') {
                        return Err(format!("ConvertTo-Json unsupported arg '{}'", s));
                    }
                }
                if input_arg.is_none() {
                    if let EvalArg::Value(v) = &args[i] {
                        input_arg = Some(v.clone());
                    }
                }
                i += 1;
            }

            let target_val = if let Some(v) = input_arg {
                if as_array {
                    Value::Array(vec![v])
                } else {
                    v
                }
            } else {
                let items = normalize_pipeline_input(ctx.input);
                if as_array {
                    Value::Array(items)
                } else {
                    match items.len() {
                        0 => return Ok(BuiltinResult::empty(true)),
                        1 => items.into_iter().next().unwrap(),
                        _ => Value::Array(items),
                    }
                }
            };

            let jv = target_val.to_json_value(depth);
            let mut serialized = if compress {
                serde_json::to_string(&jv).map_err(|e| e.to_string())?
            } else {
                serde_json::to_string_pretty(&jv).map_err(|e| e.to_string())?
            };

            if cfg!(windows) {
                serialized = serialized.replace('\n', "\r\n");
            }

            Ok(BuiltinResult::values(vec![Value::String(serialized)]))
        }
        _ => unreachable!(),
    }
}
