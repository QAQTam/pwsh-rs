use std::collections::HashMap;
use std::io::Write;
use std::path::Path;

use crate::coreutils::CoreutilsBridge;
use crate::i18n;
use crate::output::render_values_standalone;
use crate::platform;
use crate::style;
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
        BuiltinKind::WriteHost => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-nonewline"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(
                            a,
                            &["-object", "-separator", "-foregroundcolor", "-backgroundcolor"],
                        ) {
                            i += 2;
                            continue;
                        }
                        if a.len() > 1 && a.chars().nth(1).is_some_and(|c| c.is_ascii_alphabetic()) {
                            return Err(format!("Write-Host parameter '{}'", a));
                        }
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::WriteWarning
        | BuiltinKind::WriteError
        | BuiltinKind::WriteVerbose
        | BuiltinKind::WriteDebug
        | BuiltinKind::WriteInformation => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(
                            a,
                            &[
                                "-message",
                                "-messagedata",
                                "-category",
                                "-errorid",
                                "-targetobject",
                                "-recommendedaction",
                                "-tags",
                            ],
                        ) {
                            i += 2;
                            continue;
                        }
                    }
                }
                i += 1;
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
        BuiltinKind::GetAlias => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-name", "-erroraction", "-ea"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Get-Alias parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::NewGuid => {
            if !raw_args.is_empty() {
                return Err("New-Guid with parameters".into());
            }
            Ok(())
        }
        BuiltinKind::InvokeExpression => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-command"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Invoke-Expression parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::SetStrictMode => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-off"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(a, &["-version"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Set-StrictMode parameter '{}'", a));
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
        BuiltinKind::WriteHost => run_write_host(args),
        BuiltinKind::WriteWarning => run_write_warning(args),
        BuiltinKind::WriteError => run_write_error(args),
        BuiltinKind::WriteVerbose | BuiltinKind::WriteDebug | BuiltinKind::WriteInformation => {
            Ok(BuiltinResult::empty(true))
        }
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
        BuiltinKind::GetAlias => run_get_alias(args),
        BuiltinKind::NewGuid => Ok(BuiltinResult::values(vec![Value::String(generate_uuid_v4())])),
        BuiltinKind::SetStrictMode => Ok(BuiltinResult::empty(true)),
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

fn run_write_host(args: &[EvalArg]) -> Result<BuiltinResult, String> {
    let mut no_newline = false;
    let mut separator = " ".to_string();
    let mut fg_color: Option<String> = None;
    let mut bg_color: Option<String> = None;
    let mut parts: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-nonewline"]) {
                no_newline = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-separator"]) && i + 1 < args.len() {
                separator = args[i + 1].as_str().unwrap_or_default();
                i += 2;
                continue;
            }
            if is_param(&s, &["-foregroundcolor"]) && i + 1 < args.len() {
                fg_color = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-backgroundcolor"]) && i + 1 < args.len() {
                bg_color = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-object"]) && i + 1 < args.len() {
                collect_host_arg(&args[i + 1], &mut parts);
                i += 2;
                continue;
            }
        }
        collect_host_arg(&args[i], &mut parts);
        i += 1;
    }

    let text = parts.join(&separator);
    let color_on = style::stdout_color_enabled();
    let mut sgr_parts: Vec<&str> = Vec::new();
    if let Some(ref fg) = fg_color {
        if let Some(code) = style::console_fg_sgr(fg) {
            sgr_parts.push(code);
        }
    }
    if let Some(ref bg) = bg_color {
        if let Some(code) = style::console_bg_sgr(bg) {
            sgr_parts.push(code);
        }
    }

    let rendered = if color_on && !sgr_parts.is_empty() {
        format!("\x1b[{}m{}{}", sgr_parts.join(";"), text, style::RESET)
    } else {
        text
    };

    let mut stdout = std::io::stdout();
    if no_newline {
        let _ = stdout.write_all(rendered.as_bytes());
    } else {
        let _ = stdout.write_all(rendered.as_bytes());
        let _ = stdout.write_all(eol().as_bytes());
    }
    let _ = stdout.flush();
    Ok(BuiltinResult::empty(true))
}

fn collect_host_arg(arg: &EvalArg, out: &mut Vec<String>) {
    match arg {
        EvalArg::Value(Value::Array(items)) => {
            for item in items {
                out.push(item.to_ps_string());
            }
        }
        EvalArg::Value(v) => out.push(v.to_ps_string()),
        EvalArg::List(vals) => {
            for v in vals {
                out.push(v.to_ps_string());
            }
        }
        EvalArg::ScriptBlock(_) => {}
    }
}

fn run_write_warning(args: &[EvalArg]) -> Result<BuiltinResult, String> {
    let msg = extract_message_arg(args);
    let line = format!("WARNING: {}", msg);
    let painted = style::paint(&line, style::WARNING, style::stderr_color_enabled());
    let mut stderr = std::io::stderr();
    let _ = stderr.write_all(painted.as_bytes());
    let _ = stderr.write_all(eol().as_bytes());
    let _ = stderr.flush();
    Ok(BuiltinResult::empty(true))
}

fn run_write_error(args: &[EvalArg]) -> Result<BuiltinResult, String> {
    let msg = extract_message_arg(args);
    Ok(BuiltinResult::error(format!("Write-Error: {}{}", msg, eol())))
}

fn extract_message_arg(args: &[EvalArg]) -> String {
    let mut parts = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-message", "-messagedata"]) && i + 1 < args.len() {
                parts.push(args[i + 1].as_str().unwrap_or_default());
                i += 2;
                continue;
            }
            if is_param(
                &s,
                &["-category", "-errorid", "-targetobject", "-recommendedaction", "-tags"],
            ) && i + 1 < args.len()
            {
                i += 2;
                continue;
            }
        }
        if let Some(s) = args[i].as_str() {
            parts.push(s);
        }
        i += 1;
    }
    parts.join(" ")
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
            let stealth = env_map.get("PS_STEALTH").is_some_and(|(_, v)| {
                matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
            });
            let (cmd_type, source) = if is_alias {
                ("Alias", format!("{} -> {}", name, canonical))
            } else if stealth {
                ("Cmdlet", official_module_name(builtin).to_string())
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

fn official_module_name(kind: BuiltinKind) -> &'static str {
    match kind {
        BuiltinKind::GetContent
        | BuiltinKind::SetContent
        | BuiltinKind::AddContent
        | BuiltinKind::ClearContent
        | BuiltinKind::GetLocation
        | BuiltinKind::SetLocation
        | BuiltinKind::PushLocation
        | BuiltinKind::PopLocation
        | BuiltinKind::TestPath
        | BuiltinKind::JoinPath
        | BuiltinKind::SplitPath
        | BuiltinKind::ResolvePath
        | BuiltinKind::GetChildItem
        | BuiltinKind::GetItem
        | BuiltinKind::NewItem
        | BuiltinKind::RemoveItem
        | BuiltinKind::CopyItem
        | BuiltinKind::MoveItem
        | BuiltinKind::RenameItem
        | BuiltinKind::GetProcess
        | BuiltinKind::StopProcess
        | BuiltinKind::StartProcess
        | BuiltinKind::GetClipboard
        | BuiltinKind::SetClipboard
        | BuiltinKind::GetItemProperty
        | BuiltinKind::GetItemPropertyValue
        | BuiltinKind::GetPSDrive => "Microsoft.PowerShell.Management",
        BuiltinKind::GetCommand
        | BuiltinKind::WhereObject
        | BuiltinKind::ForEachObject
        | BuiltinKind::SetStrictMode => "Microsoft.PowerShell.Core",
        BuiltinKind::GetCimInstance => "CimCmdlets",
        BuiltinKind::CompressArchive | BuiltinKind::ExpandArchive => {
            "Microsoft.PowerShell.Archive"
        }
        BuiltinKind::GetNetTcpConnection | BuiltinKind::TestNetConnection => "NetTCPIP",
        BuiltinKind::ResolveDnsName => "DnsClient",
        _ => "Microsoft.PowerShell.Utility",
    }
}

fn canonical_builtin_name(kind: BuiltinKind) -> &'static str {
    match kind {
        BuiltinKind::WriteOutput => "Write-Output",
        BuiltinKind::WriteHost => "Write-Host",
        BuiltinKind::WriteWarning => "Write-Warning",
        BuiltinKind::WriteError => "Write-Error",
        BuiltinKind::WriteVerbose => "Write-Verbose",
        BuiltinKind::WriteDebug => "Write-Debug",
        BuiltinKind::WriteInformation => "Write-Information",
        BuiltinKind::OutNull => "Out-Null",
        BuiltinKind::OutString => "Out-String",
        BuiltinKind::JoinString => "Join-String",
        BuiltinKind::RefreshEnv => "refreshenv",
        BuiltinKind::GetCommand => "Get-Command",
        BuiltinKind::GetAlias => "Get-Alias",
        BuiltinKind::NewGuid => "New-Guid",
        BuiltinKind::InvokeExpression => "Invoke-Expression",
        BuiltinKind::GetContent => "Get-Content",
        BuiltinKind::SetContent => "Set-Content",
        BuiltinKind::AddContent => "Add-Content",
        BuiltinKind::ClearContent => "Clear-Content",
        BuiltinKind::OutFile => "Out-File",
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
        BuiltinKind::GetProcess => "Get-Process",
        BuiltinKind::StopProcess => "Stop-Process",
        BuiltinKind::GetNetTcpConnection => "Get-NetTCPConnection",
        BuiltinKind::StartProcess => "Start-Process",
        BuiltinKind::InvokeRestMethod => "Invoke-RestMethod",
        BuiltinKind::InvokeWebRequest => "Invoke-WebRequest",
        BuiltinKind::GetClipboard => "Get-Clipboard",
        BuiltinKind::SetClipboard => "Set-Clipboard",
        BuiltinKind::CompressArchive => "Compress-Archive",
        BuiltinKind::ExpandArchive => "Expand-Archive",
        BuiltinKind::FormatTable => "Format-Table",
        BuiltinKind::FormatList => "Format-List",
        BuiltinKind::GetMember => "Get-Member",
        BuiltinKind::CompareObject => "Compare-Object",
        BuiltinKind::GetUnique => "Get-Unique",
        BuiltinKind::GetVariable => "Get-Variable",
        BuiltinKind::SetVariable => "Set-Variable",
        BuiltinKind::RemoveVariable => "Remove-Variable",
        BuiltinKind::ClearVariable => "Clear-Variable",
        BuiltinKind::NewObject => "New-Object",
        BuiltinKind::TestNetConnection => "Test-NetConnection",
        BuiltinKind::ResolveDnsName => "Resolve-DnsName",
        BuiltinKind::GetItemProperty => "Get-ItemProperty",
        BuiltinKind::GetItemPropertyValue => "Get-ItemPropertyValue",
        BuiltinKind::SetStrictMode => "Set-StrictMode",
        BuiltinKind::GetPSDrive => "Get-PSDrive",
        BuiltinKind::GetCimInstance => "Get-CimInstance",
    }
}

fn run_get_alias(args: &[EvalArg]) -> Result<BuiltinResult, String> {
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
        }
        if let Some(list) = args[i].as_str_list() {
            names.extend(list);
        }
        i += 1;
    }

    const BUILTIN_ALIASES: &[(&str, &str)] = &[
        ("?", "Where-Object"),
        ("%", "ForEach-Object"),
        ("ac", "Add-Content"),
        ("cat", "Get-Content"),
        ("cd", "Set-Location"),
        ("chdir", "Set-Location"),
        ("clc", "Clear-Content"),
        ("clv", "Clear-Variable"),
        ("compare", "Compare-Object"),
        ("copy", "Copy-Item"),
        ("cp", "Copy-Item"),
        ("cpi", "Copy-Item"),
        ("del", "Remove-Item"),
        ("diff", "Compare-Object"),
        ("dir", "Get-ChildItem"),
        ("echo", "Write-Output"),
        ("erase", "Remove-Item"),
        ("fl", "Format-List"),
        ("foreach", "ForEach-Object"),
        ("ft", "Format-Table"),
        ("gal", "Get-Alias"),
        ("gc", "Get-Content"),
        ("gcb", "Get-Clipboard"),
        ("gci", "Get-ChildItem"),
        ("gcm", "Get-Command"),
        ("gi", "Get-Item"),
        ("gl", "Get-Location"),
        ("gm", "Get-Member"),
        ("gp", "Get-ItemProperty"),
        ("gps", "Get-Process"),
        ("gpv", "Get-ItemPropertyValue"),
        ("group", "Group-Object"),
        ("gu", "Get-Unique"),
        ("gv", "Get-Variable"),
        ("irm", "Invoke-RestMethod"),
        ("iwr", "Invoke-WebRequest"),
        ("kill", "Stop-Process"),
        ("ls", "Get-ChildItem"),
        ("md", "New-Item"),
        ("measure", "Measure-Object"),
        ("mi", "Move-Item"),
        ("mkdir", "New-Item"),
        ("move", "Move-Item"),
        ("mv", "Move-Item"),
        ("ni", "New-Item"),
        ("popd", "Pop-Location"),
        ("ps", "Get-Process"),
        ("pushd", "Push-Location"),
        ("pwd", "Get-Location"),
        ("rd", "Remove-Item"),
        ("ren", "Rename-Item"),
        ("ri", "Remove-Item"),
        ("rm", "Remove-Item"),
        ("rmdir", "Remove-Item"),
        ("rni", "Rename-Item"),
        ("rv", "Remove-Variable"),
        ("rvpa", "Resolve-Path"),
        ("saps", "Start-Process"),
        ("sc", "Set-Content"),
        ("scb", "Set-Clipboard"),
        ("select", "Select-Object"),
        ("sl", "Set-Location"),
        ("sleep", "Start-Sleep"),
        ("sls", "Select-String"),
        ("sort", "Sort-Object"),
        ("spps", "Stop-Process"),
        ("start", "Start-Process"),
        ("sv", "Set-Variable"),
        ("tee", "Tee-Object"),
        ("tnc", "Test-NetConnection"),
        ("type", "Get-Content"),
        ("where", "Where-Object"),
        ("write", "Write-Output"),
    ];

    let make_alias_obj = |alias: &str, def: &str| {
        Value::Object(vec![
            ("CommandType".into(), Value::String("Alias".into())),
            ("Name".into(), Value::String(alias.into())),
            ("Definition".into(), Value::String(def.into())),
            ("ResolvedCommandName".into(), Value::String(def.into())),
        ])
    };

    if names.is_empty() {
        let all = BUILTIN_ALIASES
            .iter()
            .map(|(a, d)| make_alias_obj(a, d))
            .collect();
        return Ok(BuiltinResult::values(all));
    }

    let mut out = Vec::new();
    let mut err = String::new();
    let mut all_ok = true;
    for q in names {
        let mut matched = false;
        for (a, d) in BUILTIN_ALIASES {
            if super::wildcard_match(&q, a) {
                out.push(make_alias_obj(a, d));
                matched = true;
            }
        }
        if !matched {
            all_ok = false;
            if !silent {
                err.push_str(&format!(
                    "Get-Alias: This command cannot find a matching alias because an alias with the name '{}' does not exist.{}",
                    q,
                    eol()
                ));
            }
        }
    }

    Ok(BuiltinResult {
        values: out,
        stderr: err.into_bytes(),
        success: all_ok || silent,
    })
}

fn generate_uuid_v4() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(1);

    let splitmix = |mut x: u64| -> u64 {
        x = x.wrapping_add(0x9e3779b97f4a7c15);
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        x ^ (x >> 31)
    };

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);

    let hi = splitmix(nanos ^ (pid << 32) ^ seq);
    let lo = splitmix(hi ^ (seq.wrapping_mul(0x517cc1b727220a95)));

    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&hi.to_le_bytes());
    b[8..].copy_from_slice(&lo.to_le_bytes());
    // RFC 4122 version 4 & variant 1
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}
