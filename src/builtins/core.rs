use std::collections::HashMap;

use crate::output::render_values_standalone;
use crate::platform;
use crate::value::{Value, flatten_into_stream};

use super::{BuiltinContext, BuiltinKind, BuiltinResult, EvalArg, is_param, normalize_pipeline_input};

pub fn preflight(kind: BuiltinKind, raw_args: &[Option<String>]) -> Result<(), String> {
    match kind {
        BuiltinKind::WriteOutput => {
            for a in raw_args.iter().flatten() {
                if a.starts_with('-') && !a.eq_ignore_ascii_case("-noenumerate") {
                    if a.eq_ignore_ascii_case("-inputobject") {
                        continue;
                    }
                    if a.len() > 1 && a.chars().nth(1).is_some_and(|c| c.is_ascii_alphabetic()) {
                        return Err(format!("Write-Output parameter '{}'", a));
                    }
                }
            }
            Ok(())
        }
        BuiltinKind::OutNull => {
            if !raw_args.is_empty() {
                return Err("Out-Null with parameters".into());
            }
            Ok(())
        }
        BuiltinKind::OutString => {
            for a in raw_args.iter().flatten() {
                if a.starts_with('-') && !is_param(a, &["-stream"]) {
                    return Err(format!("Out-String parameter '{}'", a));
                }
            }
            Ok(())
        }
        BuiltinKind::JoinString => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-singlequote", "-doublequote"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(
                            a,
                            &["-separator", "-property", "-outputprefix", "-outputsuffix"],
                        ) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Join-String parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::RefreshEnv => {
            for a in raw_args.iter().flatten() {
                if !is_param(a, &["-quiet", "-q"]) {
                    return Err(format!("refreshenv parameter '{}'", a));
                }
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
    match kind {
        BuiltinKind::OutNull => Ok(BuiltinResult::empty(true)),
        BuiltinKind::WriteOutput => {
            let mut out = Vec::new();
            let mut i = 0;
            while i < args.len() {
                if let Some(s) = args[i].as_str() {
                    if s.eq_ignore_ascii_case("-inputobject") {
                        i += 1;
                        if i < args.len() {
                            push_eval_arg(&args[i], &mut out);
                        }
                        i += 1;
                        continue;
                    }
                }
                push_eval_arg(&args[i], &mut out);
                i += 1;
            }
            Ok(BuiltinResult::values(out))
        }
        BuiltinKind::OutString => {
            let mut stream = false;
            for a in args {
                if let Some(s) = a.as_str() {
                    if is_param(&s, &["-stream"]) {
                        stream = true;
                    }
                }
            }
            let rendered = String::from_utf8_lossy(&render_values_standalone(ctx.input)).into_owned();
            if stream {
                let lines = rendered
                    .lines()
                    .map(|l| Value::String(l.to_string()))
                    .collect();
                Ok(BuiltinResult::values(lines))
            } else {
                Ok(BuiltinResult::values(vec![Value::String(rendered)]))
            }
        }
        BuiltinKind::JoinString => {
            let mut sep = String::new();
            let mut prop: Option<String> = None;
            let mut prefix = String::new();
            let mut suffix = String::new();
            let mut single_quote = false;
            let mut double_quote = false;

            let mut i = 0;
            while i < args.len() {
                if let Some(s) = args[i].as_str() {
                    if is_param(&s, &["-singlequote"]) {
                        single_quote = true;
                        i += 1;
                        continue;
                    }
                    if is_param(&s, &["-doublequote"]) {
                        double_quote = true;
                        i += 1;
                        continue;
                    }
                    if is_param(&s, &["-separator"]) && i + 1 < args.len() {
                        sep = args[i + 1].as_str().unwrap_or_default();
                        i += 2;
                        continue;
                    }
                    if is_param(&s, &["-property"]) && i + 1 < args.len() {
                        prop = args[i + 1].as_str();
                        i += 2;
                        continue;
                    }
                    if is_param(&s, &["-outputprefix"]) && i + 1 < args.len() {
                        prefix = args[i + 1].as_str().unwrap_or_default();
                        i += 2;
                        continue;
                    }
                    if is_param(&s, &["-outputsuffix"]) && i + 1 < args.len() {
                        suffix = args[i + 1].as_str().unwrap_or_default();
                        i += 2;
                        continue;
                    }
                }
                i += 1;
            }

            let items = normalize_pipeline_input(ctx.input);
            let pieces: Vec<String> = items
                .iter()
                .map(|v| {
                    let raw = match &prop {
                        Some(p) => v.get_property(p).to_ps_string(),
                        None => v.to_ps_string(),
                    };
                    if single_quote {
                        format!("'{}'", raw)
                    } else if double_quote {
                        format!("\"{}\"", raw)
                    } else {
                        raw
                    }
                })
                .collect();
            let joined = format!("{}{}{}", prefix, pieces.join(&sep), suffix);
            Ok(BuiltinResult::values(vec![Value::String(joined)]))
        }
        _ => unreachable!(),
    }
}

fn push_eval_arg(arg: &EvalArg, out: &mut Vec<Value>) {
    match arg {
        EvalArg::Value(v) => flatten_into_stream(v.clone(), out),
        EvalArg::List(vals) => {
            for v in vals {
                flatten_into_stream(v.clone(), out);
            }
        }
        EvalArg::ScriptBlock(_) => {}
    }
}

pub fn run_refresh_env(
    args: &[EvalArg],
    env_map: &mut HashMap<String, (String, String)>,
) -> Result<BuiltinResult, String> {
    let mut quiet = false;
    for a in args {
        if let Some(s) = a.as_str() {
            if is_param(&s, &["-quiet", "-q"]) {
                quiet = true;
            } else {
                return Err(format!("refreshenv parameter '{}'", s));
            }
        }
    }

    match platform::refresh_env_from_registry(env_map) {
        Ok(stats) => {
            if quiet {
                Ok(BuiltinResult::empty(true))
            } else {
                let msg = format!(
                    "Refreshed environment variables from Windows Registry (loaded {}, updated {}, added {}).",
                    stats.total_loaded, stats.updated, stats.added
                );
                Ok(BuiltinResult::values(vec![Value::String(msg)]))
            }
        }
        Err(e) => Ok(BuiltinResult::error(format!("refreshenv: {}\n", e))),
    }
}
