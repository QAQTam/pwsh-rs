use std::fs::{self, OpenOptions};
use std::io::Write;

use crate::value::Value;

use super::{
    BuiltinContext, BuiltinKind, BuiltinResult, EvalArg, eol, flatten_eval_strings, input_to_lines,
    is_param, resolve_path,
};

pub fn preflight(kind: BuiltinKind, raw_args: &[Option<String>]) -> Result<(), String> {
    match kind {
        BuiltinKind::GetContent => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-raw"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(
                            a,
                            &[
                                "-path",
                                "-literalpath",
                                "-totalcount",
                                "-head",
                                "-first",
                                "-tail",
                                "-last",
                            ],
                        ) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Get-Content parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::SetContent | BuiltinKind::AddContent => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-nonewline"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(a, &["-path", "-literalpath", "-value"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Content cmdlet parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::ClearContent => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-path", "-literalpath"]) {
                            i += 2;
                            continue;
                        }
                        if is_param(a, &["-force"]) {
                            i += 1;
                            continue;
                        }
                        return Err(format!("Clear-Content parameter '{}'", a));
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
    eval_args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let eol = eol();
    let args = flatten_eval_strings(eval_args)?;

    match kind {
        BuiltinKind::GetContent => {
            let mut path_arg: Option<String> = None;
            let mut raw = false;
            let mut head: Option<usize> = None;
            let mut tail: Option<usize> = None;

            let mut i = 0;
            while i < args.len() {
                let a = &args[i];
                if is_param(a, &["-raw"]) {
                    raw = true;
                    i += 1;
                } else if is_param(a, &["-path", "-literalpath"]) && i + 1 < args.len() {
                    path_arg = Some(args[i + 1].clone());
                    i += 2;
                } else if is_param(a, &["-totalcount", "-head", "-first"]) && i + 1 < args.len() {
                    let n = args[i + 1]
                        .parse::<isize>()
                        .map_err(|_| format!("invalid TotalCount '{}'", args[i + 1]))?;
                    if n < 0 {
                        return Err("negative TotalCount".into());
                    }
                    head = Some(n as usize);
                    i += 2;
                } else if is_param(a, &["-tail", "-last"]) && i + 1 < args.len() {
                    let n = args[i + 1]
                        .parse::<isize>()
                        .map_err(|_| format!("invalid Tail '{}'", args[i + 1]))?;
                    if n < 0 {
                        return Err("negative Tail".into());
                    }
                    tail = Some(n as usize);
                    i += 2;
                } else if !a.starts_with('-') && path_arg.is_none() {
                    path_arg = Some(a.clone());
                    i += 1;
                } else {
                    return Err(format!("Get-Content unsupported arg '{}'", a));
                }
            }

            if raw && (head.is_some() || tail.is_some()) {
                return Err("Get-Content -Raw combined with -TotalCount/-Tail".into());
            }
            if head.is_some() && tail.is_some() {
                return Err("Get-Content -TotalCount combined with -Tail".into());
            }

            let Some(p) = path_arg else {
                return Err("Get-Content missing path".into());
            };
            if p.contains('*') || p.contains('?') {
                return Err("Get-Content wildcard".into());
            }
            let full = resolve_path(ctx.cwd, &p);
            match fs::read_to_string(&full) {
                Ok(content) => {
                    if raw {
                        if content.is_empty() {
                            Ok(BuiltinResult::empty(true))
                        } else {
                            Ok(BuiltinResult::values(vec![Value::String(content)]))
                        }
                    } else {
                        let lines: Vec<&str> = content.lines().collect();
                        let selected: &[&str] = if let Some(h) = head {
                            &lines[..h.min(lines.len())]
                        } else if let Some(t) = tail {
                            let start = lines.len().saturating_sub(t);
                            &lines[start..]
                        } else {
                            &lines[..]
                        };
                        let vals = selected
                            .iter()
                            .map(|l| Value::String((*l).to_string()))
                            .collect();
                        Ok(BuiltinResult::values(vals))
                    }
                }
                Err(e) => Ok(BuiltinResult::error(format!(
                    "Get-Content: Cannot find path '{}' ({e}).{eol}",
                    full.display()
                ))),
            }
        }
        BuiltinKind::SetContent | BuiltinKind::AddContent => {
            let append = matches!(kind, BuiltinKind::AddContent);
            let mut path_arg: Option<String> = None;
            let mut value_arg: Option<String> = None;
            let mut no_newline = false;
            let mut i = 0;
            while i < args.len() {
                let a = &args[i];
                if is_param(a, &["-nonewline"]) {
                    no_newline = true;
                    i += 1;
                } else if is_param(a, &["-path", "-literalpath"]) && i + 1 < args.len() {
                    path_arg = Some(args[i + 1].clone());
                    i += 2;
                } else if is_param(a, &["-value"]) && i + 1 < args.len() {
                    value_arg = Some(args[i + 1].clone());
                    i += 2;
                } else if !a.starts_with('-') {
                    if path_arg.is_none() {
                        path_arg = Some(a.clone());
                    } else if value_arg.is_none() {
                        value_arg = Some(a.clone());
                    } else {
                        return Err("Content cmdlet too many positional args".into());
                    }
                    i += 1;
                } else {
                    return Err(format!("Content cmdlet unsupported arg '{}'", a));
                }
            }
            let Some(p) = path_arg else {
                return Err("Content cmdlet missing path".into());
            };
            let full = resolve_path(ctx.cwd, &p);
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .append(append)
                .truncate(!append)
                .open(&full)
                .map_err(|e| format!("failed opening '{}': {}", full.display(), e))?;

            if let Some(val) = value_arg {
                file.write_all(val.as_bytes()).map_err(|e| e.to_string())?;
                if !no_newline {
                    file.write_all(eol.as_bytes()).map_err(|e| e.to_string())?;
                }
            } else if !ctx.input.is_empty() {
                let lines = input_to_lines(ctx.input);
                if no_newline {
                    file.write_all(lines.join("").as_bytes())
                        .map_err(|e| e.to_string())?;
                } else {
                    for line in lines {
                        file.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
                        file.write_all(eol.as_bytes()).map_err(|e| e.to_string())?;
                    }
                }
            }

            Ok(BuiltinResult::empty(true))
        }
        BuiltinKind::ClearContent => {
            let mut path_arg: Option<String> = None;
            let mut i = 0;
            while i < args.len() {
                let a = &args[i];
                if is_param(a, &["-force"]) {
                    i += 1;
                } else if is_param(a, &["-path", "-literalpath"]) && i + 1 < args.len() {
                    path_arg = Some(args[i + 1].clone());
                    i += 2;
                } else if !a.starts_with('-') && path_arg.is_none() {
                    path_arg = Some(a.clone());
                    i += 1;
                } else {
                    return Err(format!("Clear-Content unsupported arg '{}'", a));
                }
            }
            let Some(p) = path_arg else {
                return Err("Clear-Content missing path".into());
            };
            let full = resolve_path(ctx.cwd, &p);
            if !full.exists() {
                return Ok(BuiltinResult::error(format!(
                    "Clear-Content: Cannot find path '{}' because it does not exist.{eol}",
                    full.display()
                )));
            }
            fs::write(&full, b"").map_err(|e| e.to_string())?;
            Ok(BuiltinResult::empty(true))
        }
        _ => unreachable!(),
    }
}
