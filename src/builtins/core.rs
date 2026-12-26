use std::collections::HashMap;
use std::path::Path;

use crate::coreutils::CoreutilsBridge;
use crate::i18n;
use crate::output::render_values_standalone;
use crate::platform;
use crate::value::{Value, flatten_into_stream};

use super::{
    BuiltinContext, BuiltinKind, BuiltinResult, EvalArg, eol, is_param, normalize_pipeline_input,
    resolve_builtin,
};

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
        BuiltinKind::GetCommand => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-name", "-erroraction", "-ea"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Get-Command parameter '{}'", a));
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
                let msg = i18n::refreshenv_summary(stats.total_loaded, stats.updated, stats.added);
                Ok(BuiltinResult::values(vec![Value::String(msg)]))
            }
        }
        Err(e) => Ok(BuiltinResult::error(format!("refreshenv: {}\n", e))),
    }
}

pub fn run_get_command(
    args: &[EvalArg],
    cwd: &Path,
    env_map: &HashMap<String, (String, String)>,
    coreutils: &mut CoreutilsBridge,
) -> Result<BuiltinResult, String> {
    let eol = eol();
    let mut names: Vec<String> = Vec::new();
    let mut silent = false;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-name"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    names.extend(list);
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-erroraction", "-ea"]) && i + 1 < args.len() {
                if let Some(mode) = args[i + 1].as_str() {
                    silent = matches!(
                        mode.to_ascii_lowercase().as_str(),
                        "silentlycontinue" | "ignore"
                    );
                }
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("Get-Command parameter '{}'", s));
            }
        }
        if let Some(list) = args[i].as_str_list() {
            names.extend(list);
        }
        i += 1;
    }

    if names.is_empty() {
        return Err("Get-Command without name".into());
    }

    let path_env = env_map.get("PATH").map(|(_, v)| v.as_str());
    let mut results = Vec::new();
    let mut errors = String::new();
    let mut all_ok = true;

    for name in names {
        if let Some(builtin) = resolve_builtin(&name) {
            let prefer_cu = CoreutilsBridge::is_overlapped_alias(&name)
                && CoreutilsBridge::prefer_coreutils(env_map);
            if prefer_cu {
                if let Some(m) = coreutils.resolve(&name, cwd, env_map) {
                    results.push(make_cmd_info(
                        "Application",
                        &name,
                        &format!("{} ({})", m.binary.display(), m.prefix_args.join(" ")),
                    ));
                    continue;
                }
            }
            let canonical = canonical_builtin_name(builtin);
            let is_alias = !name.eq_ignore_ascii_case(canonical);
            let (cmd_type, source) = if is_alias {
                ("Alias", format!("{} -> {}", name, canonical))
            } else {
                ("Cmdlet", "pwsh-rs".to_string())
            };
            results.push(make_cmd_info(cmd_type, canonical, &source));
        } else if let Some(exe) = platform::resolve_executable(&name, cwd, path_env) {
            let file_name = exe
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| name.clone());
            results.push(make_cmd_info(
                "Application",
                &file_name,
                &exe.to_string_lossy(),
            ));
        } else if let Some(m) = coreutils.resolve(&name, cwd, env_map) {
            let detail = if m.prefix_args.is_empty() {
                m.binary.to_string_lossy().into_owned()
            } else {
                format!("{} ({})", m.binary.display(), m.prefix_args.join(" "))
            };
            results.push(make_cmd_info("Application", &name, &detail));
        } else {
            all_ok = false;
            if !silent {
                errors.push_str(&i18n::err_command_not_found_gcm(&name));
                errors.push_str(eol);
            }
        }
    }

    Ok(BuiltinResult {
        values: results,
        stderr: errors.into_bytes(),
        success: all_ok || silent,
    })
}

fn make_cmd_info(cmd_type: &str, name: &str, source: &str) -> Value {
    Value::Object(vec![
        ("CommandType".into(), Value::String(cmd_type.into())),
        ("Name".into(), Value::String(name.into())),
        ("Source".into(), Value::String(source.into())),
    ])
}

fn canonical_builtin_name(kind: BuiltinKind) -> &'static str {
    match kind {
        BuiltinKind::WriteOutput => "Write-Output",
        BuiltinKind::OutNull => "Out-Null",
        BuiltinKind::OutString => "Out-String",
        BuiltinKind::JoinString => "Join-String",
        BuiltinKind::RefreshEnv => "refreshenv",
        BuiltinKind::GetCommand => "Get-Command",
        BuiltinKind::GetContent => "Get-Content",
        BuiltinKind::SetContent => "Set-Content",
        BuiltinKind::AddContent => "Add-Content",
        BuiltinKind::ClearContent => "Clear-Content",
        BuiltinKind::GetLocation => "Get-Location",
        BuiltinKind::SetLocation => "Set-Location",
        BuiltinKind::PushLocation => "Push-Location",
        BuiltinKind::PopLocation => "Pop-Location",
        BuiltinKind::TestPath => "Test-Path",
        BuiltinKind::JoinPath => "Join-Path",
        BuiltinKind::SplitPath => "Split-Path",
        BuiltinKind::ResolvePath => "Resolve-Path",
        BuiltinKind::GetChildItem => "Get-ChildItem",
        BuiltinKind::GetItem => "Get-Item",
        BuiltinKind::NewItem => "New-Item",
        BuiltinKind::RemoveItem => "Remove-Item",
        BuiltinKind::CopyItem => "Copy-Item",
        BuiltinKind::MoveItem => "Move-Item",
        BuiltinKind::RenameItem => "Rename-Item",
        BuiltinKind::SelectString => "Select-String",
        BuiltinKind::WhereObject => "Where-Object",
        BuiltinKind::ForEachObject => "ForEach-Object",
        BuiltinKind::SelectObject => "Select-Object",
        BuiltinKind::SortObject => "Sort-Object",
        BuiltinKind::MeasureObject => "Measure-Object",
        BuiltinKind::ConvertFromJson => "ConvertFrom-Json",
        BuiltinKind::ConvertToJson => "ConvertTo-Json",
        BuiltinKind::GetDate => "Get-Date",
        BuiltinKind::GetFileHash => "Get-FileHash",
        BuiltinKind::StartSleep => "Start-Sleep",
        BuiltinKind::MeasureCommand => "Measure-Command",
        BuiltinKind::ConvertFromCsv => "ConvertFrom-Csv",
        BuiltinKind::ConvertToCsv => "ConvertTo-Csv",
        BuiltinKind::GroupObject => "Group-Object",
        BuiltinKind::TeeObject => "Tee-Object",
    }
}
