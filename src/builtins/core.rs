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
        BuiltinKind::ClearHost => {
            use std::io::IsTerminal;
            if std::io::stdout().is_terminal() {
                print!("\x1b[2J\x1b[H");
                let _ = std::io::stdout().flush();
            }
            Ok(BuiltinResult::empty(true))
        }
        BuiltinKind::WriteOutput => {
            let mut no_enumerate = false;
            let mut pending: Vec<&EvalArg> = Vec::new();
            let mut i = 0;
            while i < args.len() {
                if let Some(s) = args[i].as_str() {
                    if is_param(&s, &["-noenumerate"]) {
                        no_enumerate = true;
                        i += 1;
                        continue;
                    }
                    if s.eq_ignore_ascii_case("-inputobject") {
                        i += 1;
                        if i < args.len() {
                            pending.push(&args[i]);
                        }
                        i += 1;
                        continue;
                    }
                }
                pending.push(&args[i]);
                i += 1;
            }
            let mut out = Vec::new();
            for arg in pending {
                if no_enumerate {
                    match arg {
                        EvalArg::Value(v) => out.push(v.clone()),
                        EvalArg::List(vals) => out.push(Value::Array(vals.clone())),
                        EvalArg::ScriptBlock(_) => {}
                    }
                } else {
                    push_eval_arg(arg, &mut out);
                }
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
            let rendered =
                String::from_utf8_lossy(&render_values_standalone(ctx.input)).into_owned();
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
        BuiltinKind::GetAlias => run_get_alias(args, &SessionAliasMap::new()),
        BuiltinKind::NewGuid => Ok(BuiltinResult::values(vec![Value::String(
            generate_uuid_v4(),
        )])),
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
    Ok(BuiltinResult::error(format!(
        "Write-Error: {}{}",
        msg,
        eol()
    )))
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
                &[
                    "-category",
                    "-errorid",
                    "-targetobject",
                    "-recommendedaction",
                    "-tags",
                ],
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
            if is_param(&s, &["-name"]) {
                if i + 1 >= args.len() {
                    return Ok(BuiltinResult::error(format!(
                        "Get-Command: Missing an argument for parameter 'Name'. Specify a parameter of type 'System.String[]' and try again.{eol}"
                    )));
                }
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
    super::metadata::spec_for(kind).module
}

fn canonical_builtin_name(kind: BuiltinKind) -> &'static str {
    super::metadata::spec_for(kind).name
}

#[derive(Debug, Clone)]
pub struct SessionAlias {
    pub name: String,
    pub definition: Option<String>,
}

pub type SessionAliasMap = HashMap<String, SessionAlias>;

pub fn run_get_alias(args: &[EvalArg], session: &SessionAliasMap) -> Result<BuiltinResult, String> {
    let eol = eol();
    let mut names: Vec<String> = Vec::new();
    let mut silent = false;
    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-name"]) {
                if i + 1 >= args.len() {
                    return Ok(BuiltinResult::error(format!(
                        "Get-Alias: Missing an argument for parameter 'Name'. Specify a parameter of type 'System.String[]' and try again.{eol}"
                    )));
                }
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

    let merged = merged_aliases(session);

    if names.is_empty() {
        let all = merged.iter().map(|(a, d)| make_alias_obj(a, d)).collect();
        return Ok(BuiltinResult::values(all));
    }

    let mut out = Vec::new();
    let mut err = String::new();
    let mut all_ok = true;
    for q in names {
        let mut matched = false;
        for (a, d) in &merged {
            if super::wildcard_match(&q, a) {
                out.push(make_alias_obj(a, d));
                matched = true;
            }
        }
        if !matched {
            all_ok = false;
            if !silent {
                err.push_str(&format!(
                    "Get-Alias: This command cannot find a matching alias because an alias with the name '{}' does not exist.{eol}",
                    q,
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

fn make_alias_obj(alias: &str, def: &str) -> Value {
    Value::Object(vec![
        ("CommandType".into(), Value::String("Alias".into())),
        ("Name".into(), Value::String(alias.into())),
        ("Definition".into(), Value::String(def.into())),
        ("ResolvedCommandName".into(), Value::String(def.into())),
    ])
}

fn merged_aliases(session: &SessionAliasMap) -> Vec<(String, String)> {
    let mut map: HashMap<String, (String, String)> = HashMap::new();
    for (alias, def) in super::metadata::all_aliases() {
        map.insert(
            (*alias).to_ascii_lowercase(),
            ((*alias).to_string(), (*def).to_string()),
        );
    }
    for (key, entry) in session {
        match &entry.definition {
            Some(def) => {
                map.insert(key.clone(), (entry.name.clone(), def.clone()));
            }
            None => {
                map.remove(key);
            }
        }
    }
    let mut all: Vec<(String, String)> = map.into_values().collect();
    all.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
    all
}

pub fn builtin_alias_only(name: &str) -> bool {
    super::metadata::resolve_spec(name).is_some_and(|spec| !spec.name.eq_ignore_ascii_case(name))
}

pub fn run_alias_mutation(
    kind: BuiltinKind,
    args: &[EvalArg],
    session: &mut SessionAliasMap,
) -> Result<BuiltinResult, String> {
    let removing = matches!(kind, BuiltinKind::RemoveAlias);
    let creating = matches!(kind, BuiltinKind::NewAlias);
    let cmd = if removing {
        "Remove-Alias"
    } else if creating {
        "New-Alias"
    } else {
        "Set-Alias"
    };
    let eol = eol();
    let mut name: Option<String> = None;
    let mut value: Option<String> = None;
    let mut force = false;
    let mut pass_thru = false;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            let lower = s.to_ascii_lowercase();
            if matches!(lower.as_str(), "-force") {
                force = true;
                i += 1;
                continue;
            }
            if matches!(lower.as_str(), "-passthru") {
                pass_thru = true;
                i += 1;
                continue;
            }
            if matches!(
                lower.as_str(),
                "-name" | "-value" | "-scope" | "-option" | "-description"
            ) && i + 1 < args.len()
            {
                let next = args[i + 1].as_str();
                match lower.as_str() {
                    "-name" => name = next,
                    "-value" => value = next,
                    _ => {}
                }
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                i += 1;
                continue;
            }
            if name.is_none() {
                name = Some(s);
            } else if value.is_none() && !removing {
                value = Some(s);
            }
        }
        i += 1;
    }

    let Some(name) = name.filter(|n| !n.is_empty()) else {
        return Ok(BuiltinResult::error(format!(
            "{cmd}: Missing an argument for parameter 'Name'.{eol}"
        )));
    };
    let key = name.to_ascii_lowercase();
    if removing {
        let exists = session.get(&key).is_some_and(|a| a.definition.is_some())
            || (session.get(&key).is_none() && builtin_alias_only(&name));
        if !exists {
            if session.get(&key).is_some_and(|a| a.definition.is_none()) {
                return Ok(BuiltinResult::error(format!(
                    "{cmd}: Cannot find alias '{name}' because it does not exist.{eol}"
                )));
            }
            return Ok(BuiltinResult::error(format!(
                "{cmd}: Cannot find alias '{name}' because it does not exist.{eol}"
            )));
        }
        session.insert(
            key,
            SessionAlias {
                name: name.clone(),
                definition: None,
            },
        );
        return Ok(BuiltinResult::empty(true));
    }

    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Ok(BuiltinResult::error(format!(
            "{cmd}: Missing an argument for parameter 'Value'.{eol}"
        )));
    };
    let already = session
        .get(&key)
        .map(|a| a.definition.is_some())
        .unwrap_or_else(|| builtin_alias_only(&name));
    if creating && already && !force {
        return Ok(BuiltinResult::error(format!(
            "{cmd}: The alias is not allowed because an alias with the name '{name}' already exists.{eol}"
        )));
    }
    session.insert(
        key,
        SessionAlias {
            name: name.clone(),
            definition: Some(value.clone()),
        },
    );
    if pass_thru {
        Ok(BuiltinResult::values(vec![make_alias_obj(&name, &value)]))
    } else {
        Ok(BuiltinResult::empty(true))
    }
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
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15]
    )
}
