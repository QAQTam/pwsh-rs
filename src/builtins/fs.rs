use std::fs;
use std::path::{Path, PathBuf};

use crate::i18n;
use crate::value::{FsEntry, Value, make_fs_entry, make_fs_entry_from_meta};

use super::{
    BuiltinContext, BuiltinKind, BuiltinResult, EvalArg, eol, expand_wildcard_paths,
    flatten_eval_strings, has_wildcard, is_param, normalize_pipeline_input, resolve_flag,
    resolve_path, strip_verbatim_prefix, wildcard_match,
};

pub fn run(
    kind: BuiltinKind,
    invoker_name: &str,
    eval_args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let args = flatten_eval_strings(eval_args)?;
    match kind {
        BuiltinKind::GetLocation => run_get_location(ctx.cwd),
        BuiltinKind::SetLocation => run_set_location(&args, ctx.cwd),
        BuiltinKind::PushLocation => run_push_location(&args, ctx),
        BuiltinKind::PopLocation => run_pop_location(ctx),
        BuiltinKind::TestPath => run_test_path(eval_args, ctx.cwd),
        BuiltinKind::JoinPath => run_join_path(eval_args),
        BuiltinKind::SplitPath => run_split_path(&args),
        BuiltinKind::ResolvePath => run_resolve_path(eval_args, ctx.cwd),
        BuiltinKind::GetChildItem => run_get_child_item(eval_args, ctx.cwd),
        BuiltinKind::GetItem => run_get_item(eval_args, ctx.cwd, ctx.input),
        BuiltinKind::NewItem => run_new_item(invoker_name, &args, ctx.cwd),
        BuiltinKind::RemoveItem => run_remove_item(eval_args, ctx.cwd),
        BuiltinKind::CopyItem => run_copy_item(eval_args, ctx.cwd),
        BuiltinKind::MoveItem => run_move_item(eval_args, ctx.cwd),
        BuiltinKind::RenameItem => run_rename_item(&args, ctx.cwd),
        _ => unreachable!(),
    }
}

fn run_get_location(cwd: &Path) -> Result<BuiltinResult, String> {
    let display = strip_verbatim_prefix(cwd).to_string_lossy().into_owned();
    Ok(BuiltinResult::values(vec![Value::PathInfo(display)]))
}

fn extract_single_path(args: &[String]) -> Option<String> {
    if args.len() == 2 && is_param(&args[0], &["-path", "-literalpath"]) {
        Some(args[1].clone())
    } else {
        args.first().cloned()
    }
}

fn run_set_location(args: &[String], cwd: &mut PathBuf) -> Result<BuiltinResult, String> {
    let eol = eol();
    let target = match extract_single_path(args) {
        Some(p) => resolve_path(cwd, &p),
        None => cwd.clone(),
    };
    if target.is_dir() {
        let canon = fs::canonicalize(&target).unwrap_or(target);
        *cwd = strip_verbatim_prefix(&canon);
        Ok(BuiltinResult::empty(true))
    } else {
        Ok(BuiltinResult::error(format!(
            "{}{eol}",
            i18n::err_path_not_found("Set-Location", &target)
        )))
    }
}

fn run_push_location(
    args: &[String],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let prev = ctx.cwd.clone();
    if extract_single_path(args).is_none() {
        ctx.dir_stack.push(prev);
        return Ok(BuiltinResult::empty(true));
    }
    let res = run_set_location(args, ctx.cwd)?;
    if res.success {
        ctx.dir_stack.push(prev);
    }
    Ok(res)
}

fn run_pop_location(ctx: &mut BuiltinContext<'_>) -> Result<BuiltinResult, String> {
    if let Some(prev) = ctx.dir_stack.pop() {
        *ctx.cwd = prev;
    }
    Ok(BuiltinResult::empty(true))
}

fn matches_path_type(p: &Path, path_type: Option<&str>) -> Result<bool, String> {
    match path_type {
        None | Some("any") => Ok(p.exists()),
        Some("leaf") => Ok(p.is_file()),
        Some("container") => Ok(p.is_dir()),
        Some(other) => Err(format!("Test-Path unknown PathType '{}'", other)),
    }
}

fn run_test_path(eval_args: &[EvalArg], cwd: &Path) -> Result<BuiltinResult, String> {
    let mut paths: Vec<(String, bool)> = Vec::new();
    let mut path_type: Option<String> = None;
    let mut i = 0;
    while i < eval_args.len() {
        if let Some(a) = eval_args[i].as_str() {
            if is_param(&a, &["-path"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    paths.extend(list.into_iter().map(|p| (p, false)));
                }
                i += 2;
                continue;
            }
            if is_param(&a, &["-literalpath"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    paths.extend(list.into_iter().map(|p| (p, true)));
                }
                i += 2;
                continue;
            }
            if is_param(&a, &["-pathtype"]) && i + 1 < eval_args.len() {
                path_type = eval_args[i + 1].as_str().map(|s| s.to_ascii_lowercase());
                i += 2;
                continue;
            }
            if a.starts_with('-') {
                return Err(format!("Test-Path unsupported arg '{}'", a));
            }
        }
        if let Some(list) = eval_args[i].as_str_list() {
            paths.extend(list.into_iter().map(|p| (p, false)));
            i += 1;
        } else {
            return Err("Test-Path unsupported arg".into());
        }
    }
    if paths.is_empty() {
        return Err("Test-Path missing path".into());
    }

    let mut out = Vec::with_capacity(paths.len());
    for (p, is_literal) in paths {
        // Support PowerShell `Env:\VAR` provider syntax (char-boundary safe for multibyte paths)
        if let Some(rest) = p
            .get(..4)
            .filter(|pfx| pfx.eq_ignore_ascii_case("env:"))
            .and_then(|_| p.get(4..))
        {
            let var_name = rest.trim_start_matches(['\\', '/']);
            let exists = if var_name.is_empty() {
                true
            } else {
                std::env::var_os(var_name).is_some()
            };
            out.push(Value::Bool(exists));
            continue;
        }
        let exists = if !is_literal && has_wildcard(&p) {
            let mut any_hit = false;
            for cand in expand_wildcard_paths(cwd, &p, true) {
                if matches_path_type(&cand, path_type.as_deref())? {
                    any_hit = true;
                    break;
                }
            }
            any_hit
        } else {
            let full = resolve_path(cwd, &p);
            matches_path_type(&full, path_type.as_deref())?
        };
        out.push(Value::Bool(exists));
    }
    Ok(BuiltinResult::values(out))
}

fn run_join_path(eval_args: &[EvalArg]) -> Result<BuiltinResult, String> {
    let mut base_paths: Vec<String> = Vec::new();
    let mut child_segments: Vec<String> = Vec::new();
    let mut has_base = false;

    let mut i = 0;
    while i < eval_args.len() {
        if let Some(a) = eval_args[i].as_str() {
            if is_param(&a, &["-path"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    base_paths.extend(list);
                    has_base = true;
                }
                i += 2;
                continue;
            }
            if is_param(&a, &["-childpath", "-additionalchildpath"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    child_segments.extend(list);
                }
                i += 2;
                continue;
            }
            if a.starts_with('-') {
                return Err(format!("Join-Path unsupported arg '{}'", a));
            }
        }

        if let Some(list) = eval_args[i].as_str_list() {
            if !has_base {
                base_paths.extend(list);
                has_base = true;
            } else {
                child_segments.extend(list);
            }
        }
        i += 1;
    }

    if base_paths.is_empty() {
        return Err("Join-Path missing arguments".into());
    }

    let sep = if cfg!(windows) { '\\' } else { '/' };
    let mut results = Vec::with_capacity(base_paths.len());
    for base in &base_paths {
        let mut joined = base.clone();
        for seg in &child_segments {
            let trimmed = seg.trim_start_matches(['\\', '/']);
            if !joined.ends_with(['\\', '/']) && !joined.is_empty() && !trimmed.is_empty() {
                joined.push(sep);
            }
            joined.push_str(trimmed);
        }
        results.push(Value::String(joined));
    }
    Ok(BuiltinResult::values(results))
}

fn run_split_path(args: &[String]) -> Result<BuiltinResult, String> {
    let mut path_arg: Option<String> = None;
    let mut mode = "parent";
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if is_param(a, &["-parent"]) {
            mode = "parent";
            i += 1;
        } else if is_param(a, &["-leaf"]) {
            mode = "leaf";
            i += 1;
        } else if is_param(a, &["-leafbase"]) {
            mode = "leafbase";
            i += 1;
        } else if is_param(a, &["-extension"]) {
            mode = "extension";
            i += 1;
        } else if is_param(a, &["-noqualifier"]) {
            mode = "noqualifier";
            i += 1;
        } else if is_param(a, &["-path", "-literalpath"]) && i + 1 < args.len() {
            path_arg = Some(args[i + 1].clone());
            i += 2;
        } else if !a.starts_with('-') && path_arg.is_none() {
            path_arg = Some(a.clone());
            i += 1;
        } else {
            return Err(format!("Split-Path unsupported arg '{}'", a));
        }
    }
    let Some(raw) = path_arg else {
        return Err("Split-Path missing path".into());
    };
    let p = Path::new(&raw);
    let result = match mode {
        "parent" => p
            .parent()
            .map(|par| par.to_string_lossy().into_owned())
            .unwrap_or_default(),
        "leaf" => p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        "leafbase" => p
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        "extension" => p
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default(),
        "noqualifier" => raw
            .split_once(':')
            .map(|(_, rest)| rest.to_string())
            .unwrap_or(raw),
        _ => unreachable!(),
    };
    Ok(BuiltinResult::values(vec![Value::String(result)]))
}

fn run_resolve_path(eval_args: &[EvalArg], cwd: &Path) -> Result<BuiltinResult, String> {
    let eol = eol();
    let mut paths: Vec<(String, bool)> = Vec::new();
    let mut relative = false;
    let mut relative_base: Option<String> = None;
    let mut _force = false;

    let mut i = 0;
    while i < eval_args.len() {
        if let Some(a) = eval_args[i].as_str() {
            if is_param(&a, &["-relative"]) {
                relative = true;
                i += 1;
                continue;
            }
            if is_param(&a, &["-force"]) {
                _force = true;
                i += 1;
                continue;
            }
            if is_param(&a, &["-relativebasepath"]) && i + 1 < eval_args.len() {
                relative_base = eval_args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&a, &["-path"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    paths.extend(list.into_iter().map(|p| (p, false)));
                }
                i += 2;
                continue;
            }
            if is_param(&a, &["-literalpath"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    paths.extend(list.into_iter().map(|p| (p, true)));
                }
                i += 2;
                continue;
            }
            if a.starts_with('-') {
                return Err(format!("Resolve-Path unsupported arg '{}'", a));
            }
        }
        if let Some(list) = eval_args[i].as_str_list() {
            paths.extend(list.into_iter().map(|p| (p, false)));
            i += 1;
        } else {
            return Err("Resolve-Path unsupported arg".into());
        }
    }
    if paths.is_empty() {
        return Err("Resolve-Path missing path".into());
    }

    // PowerShell 7.4+ (#19755): relative input paths resolve against `-RelativeBasePath` when provided.
    let base_dir = match relative_base {
        Some(ref rb) => resolve_path(cwd, rb),
        None => cwd.to_path_buf(),
    };
    let canon_base = fs::canonicalize(&base_dir)
        .map(|p| strip_verbatim_prefix(&p))
        .unwrap_or_else(|_| strip_verbatim_prefix(&base_dir));

    let mut out = Vec::new();
    let mut stderr = String::new();
    let mut all_ok = true;
    for (raw, is_literal) in paths {
        let targets = if !is_literal && has_wildcard(&raw) {
            let hits = expand_wildcard_paths(&base_dir, &raw, true);
            if hits.is_empty() {
                all_ok = false;
                stderr.push_str(&format!(
                    "{}{eol}",
                    i18n::err_path_not_found("Resolve-Path", &resolve_path(&base_dir, &raw))
                ));
                continue;
            }
            hits
        } else {
            vec![resolve_path(&base_dir, &raw)]
        };

        for full in targets {
            match fs::canonicalize(&full) {
                Ok(canon) => {
                    let clean_target = strip_verbatim_prefix(&canon);
                    if relative {
                        let rel = make_pwsh_relative_path(&canon_base, &clean_target);
                        out.push(Value::String(rel));
                    } else {
                        out.push(Value::PathInfo(clean_target.to_string_lossy().into_owned()));
                    }
                }
                Err(_) => {
                    all_ok = false;
                    stderr.push_str(&format!(
                        "{}{eol}",
                        i18n::err_path_not_found("Resolve-Path", &full)
                    ));
                }
            }
        }
    }
    Ok(BuiltinResult {
        values: out,
        stderr: stderr.into_bytes(),
        success: all_ok,
    })
}

fn make_pwsh_relative_path(base: &Path, target: &Path) -> String {
    use std::path::Component;

    let base_comps: Vec<Component<'_>> = base.components().collect();
    let target_comps: Vec<Component<'_>> = target.components().collect();

    // If drive prefixes differ on Windows, return absolute target path.
    if let (Some(Component::Prefix(bp)), Some(Component::Prefix(tp))) =
        (base_comps.first(), target_comps.first())
    {
        if !bp
            .as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&tp.as_os_str().to_string_lossy())
        {
            return target.to_string_lossy().into_owned();
        }
    }

    let mut common = 0usize;
    while common < base_comps.len() && common < target_comps.len() {
        let eq = if cfg!(windows) {
            base_comps[common]
                .as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&target_comps[common].as_os_str().to_string_lossy())
        } else {
            base_comps[common] == target_comps[common]
        };
        if !eq {
            break;
        }
        common += 1;
    }

    let sep = if cfg!(windows) { "\\" } else { "/" };
    let mut parts: Vec<String> = Vec::new();
    for _ in common..base_comps.len() {
        parts.push("..".into());
    }
    for comp in &target_comps[common..] {
        parts.push(comp.as_os_str().to_string_lossy().into_owned());
    }

    if parts.is_empty() {
        return ".".into();
    }
    let joined = parts.join(sep);
    if parts[0] == ".." || parts[0] == "." {
        joined
    } else {
        format!(".{}{}", sep, joined)
    }
}

fn run_get_item(
    eval_args: &[EvalArg],
    cwd: &Path,
    input: &[Value],
) -> Result<BuiltinResult, String> {
    let eol = eol();
    let mut paths: Vec<(String, bool)> = Vec::new();
    let mut i = 0;
    while i < eval_args.len() {
        if let Some(a) = eval_args[i].as_str() {
            if is_param(&a, &["-force"]) {
                i += 1;
                continue;
            }
            if is_param(&a, &["-path"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    paths.extend(list.into_iter().map(|p| (p, false)));
                }
                i += 2;
                continue;
            }
            if is_param(&a, &["-literalpath"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    paths.extend(list.into_iter().map(|p| (p, true)));
                }
                i += 2;
                continue;
            }
            if a.starts_with('-') {
                return Err(format!("Get-Item unsupported arg '{}'", a));
            }
        }
        if let Some(list) = eval_args[i].as_str_list() {
            paths.extend(list.into_iter().map(|p| (p, false)));
            i += 1;
        } else {
            return Err("Get-Item unsupported arg".into());
        }
    }
    if paths.is_empty() && !input.is_empty() {
        for item in normalize_pipeline_input(input) {
            match item {
                Value::Null => {}
                Value::FsEntry(f) => paths.push((f.path.to_string_lossy().into_owned(), true)),
                Value::PathInfo(p) => paths.push((p, true)),
                Value::Object(_) | Value::Hashtable(_) => {
                    let full = item.get_property("FullName");
                    let candidate = if !matches!(full, Value::Null) {
                        full.to_ps_string()
                    } else {
                        let psp = item.get_property("PSPath");
                        if !matches!(psp, Value::Null) {
                            psp.to_ps_string()
                        } else {
                            item.to_ps_string()
                        }
                    };
                    if !candidate.is_empty() {
                        paths.push((candidate, false));
                    }
                }
                other => {
                    let s = other.to_ps_string();
                    if !s.is_empty() {
                        paths.push((s, false));
                    }
                }
            }
        }
    }
    if paths.is_empty() {
        return Err("Get-Item missing path".into());
    }
    let mut out = Vec::new();
    let mut stderr = String::new();
    let mut all_ok = true;
    for (raw, is_literal) in paths {
        let targets = if !is_literal && has_wildcard(&raw) {
            expand_wildcard_paths(cwd, &raw, true)
        } else {
            let full = resolve_path(cwd, &raw);
            if !full.exists() {
                all_ok = false;
                stderr.push_str(&format!(
                    "{}{eol}",
                    i18n::err_path_not_found("Get-Item", &full)
                ));
                continue;
            }
            vec![full]
        };
        for full in targets {
            let canon = fs::canonicalize(&full).unwrap_or(full);
            let clean = strip_verbatim_prefix(&canon);
            let root = clean.parent().unwrap_or(cwd);
            if let Some(entry) = make_fs_entry(&clean, root) {
                out.push(Value::FsEntry(entry));
            }
        }
    }
    Ok(BuiltinResult {
        values: out,
        stderr: stderr.into_bytes(),
        success: all_ok,
    })
}

fn run_get_child_item(eval_args: &[EvalArg], cwd: &Path) -> Result<BuiltinResult, String> {
    let eol = eol();

    let mut paths: Vec<(String, bool)> = Vec::new();
    let mut filter: Option<String> = None;
    let mut includes: Vec<String> = Vec::new();
    let mut excludes: Vec<String> = Vec::new();
    let mut name_only = false;
    let mut recurse = false;
    let mut files_only = false;
    let mut dirs_only = false;
    let mut force = false;
    let mut hidden_only = false;
    let mut attr_filter: Option<AttrFilter> = None;
    let mut max_depth: Option<usize> = None;
    let mut ea_mode = String::new();

    const GCI_ALL: &[&str] = &[
        "-name",
        "-recurse",
        "-file",
        "-directory",
        "-force",
        "-hidden",
        "-path",
        "-literalpath",
        "-filter",
        "-include",
        "-exclude",
        "-depth",
        "-attributes",
        "-erroraction",
        "-ea",
    ];
    let mut i = 0;
    while i < eval_args.len() {
        if let Some(a) = eval_args[i].as_str() {
            if a.starts_with('-') {
                if let Some(flag) = resolve_flag(&a, GCI_ALL) {
                    match flag {
                        "-name" => {
                            name_only = true;
                            i += 1;
                            continue;
                        }
                        "-recurse" => {
                            recurse = true;
                            i += 1;
                            continue;
                        }
                        "-file" => {
                            files_only = true;
                            i += 1;
                            continue;
                        }
                        "-directory" => {
                            dirs_only = true;
                            i += 1;
                            continue;
                        }
                        "-force" => {
                            force = true;
                            i += 1;
                            continue;
                        }
                        "-hidden" => {
                            hidden_only = true;
                            i += 1;
                            continue;
                        }
                        "-path" if i + 1 < eval_args.len() => {
                            if let Some(list) = eval_args[i + 1].as_str_list() {
                                paths.extend(list.into_iter().map(|p| (p, false)));
                            }
                            i += 2;
                            continue;
                        }
                        "-literalpath" if i + 1 < eval_args.len() => {
                            if let Some(list) = eval_args[i + 1].as_str_list() {
                                paths.extend(list.into_iter().map(|p| (p, true)));
                            }
                            i += 2;
                            continue;
                        }
                        "-filter" if i + 1 < eval_args.len() => {
                            filter = eval_args[i + 1].as_str();
                            i += 2;
                            continue;
                        }
                        "-include" if i + 1 < eval_args.len() => {
                            if let Some(list) = eval_args[i + 1].as_str_list() {
                                includes.extend(list);
                            }
                            i += 2;
                            continue;
                        }
                        "-exclude" if i + 1 < eval_args.len() => {
                            if let Some(list) = eval_args[i + 1].as_str_list() {
                                excludes.extend(list);
                            }
                            i += 2;
                            continue;
                        }
                        "-depth" if i + 1 < eval_args.len() => {
                            let raw_d = eval_args[i + 1].as_str().unwrap_or_default();
                            let d = raw_d
                                .parse::<usize>()
                                .map_err(|_| format!("invalid -Depth '{}'", raw_d))?;
                            max_depth = Some(d);
                            recurse = true;
                            i += 2;
                            continue;
                        }
                        "-attributes" if i + 1 < eval_args.len() => {
                            let raw_a = eval_args[i + 1].as_str().unwrap_or_default();
                            attr_filter = Some(parse_attr_filter(&raw_a)?);
                            i += 2;
                            continue;
                        }
                        "-erroraction" | "-ea" if i + 1 < eval_args.len() => {
                            ea_mode = eval_args[i + 1]
                                .as_str()
                                .unwrap_or_default()
                                .to_ascii_lowercase();
                            i += 2;
                            continue;
                        }
                        _ => {}
                    }
                }
                return Err(format!("Get-ChildItem unsupported arg '{}'", a));
            }
        }
        if let Some(list) = eval_args[i].as_str_list() {
            paths.extend(list.into_iter().map(|p| (p, false)));
            i += 1;
            continue;
        }
        return Err("Get-ChildItem unsupported argument".into());
    }

    if paths.is_empty() {
        paths.push((cwd.to_string_lossy().into_owned(), true));
    }

    let silent = matches!(ea_mode.as_str(), "silentlycontinue" | "ignore");
    let reveal_hidden = force || hidden_only || attr_filter.is_some();
    let mut collected = Vec::new();
    let mut stderr = String::new();
    let mut all_ok = true;

    for (p, is_literal) in paths {
        if !is_literal && has_wildcard(&p) {
            // PS7 semantics: `Get-ChildItem -Recurse *.rs` or `src/*.rs` searches recursively
            // under the non-wildcard parent directory with the leaf wildcard as filter.
            let p_obj = Path::new(&p);
            let parent_raw = p_obj.parent().unwrap_or_else(|| Path::new(""));
            let leaf = p_obj
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if recurse
                && !leaf.is_empty()
                && has_wildcard(&leaf)
                && !has_wildcard(&parent_raw.to_string_lossy())
            {
                let base_raw = if parent_raw.as_os_str().is_empty() {
                    cwd.to_path_buf()
                } else {
                    resolve_path(cwd, &parent_raw.to_string_lossy())
                };
                if !base_raw.exists() {
                    if !silent {
                        all_ok = false;
                        stderr.push_str(&format!(
                            "{}{eol}",
                            i18n::err_path_not_found("Get-ChildItem", &base_raw)
                        ));
                    }
                    continue;
                }
                let base = strip_verbatim_prefix(&fs::canonicalize(&base_raw).unwrap_or(base_raw));
                let eff_filter = filter.as_deref().unwrap_or(&leaf);
                collect_dir_entries(
                    &base,
                    &base,
                    0,
                    true,
                    max_depth,
                    reveal_hidden,
                    hidden_only,
                    attr_filter.as_ref(),
                    files_only,
                    dirs_only,
                    Some(eff_filter),
                    &includes,
                    &excludes,
                    &mut collected,
                );
                continue;
            }

            let matches = expand_wildcard_paths(cwd, &p, reveal_hidden);
            for m in matches {
                let canon = strip_verbatim_prefix(&fs::canonicalize(&m).unwrap_or(m));
                if let Some(entry) = make_fs_entry(&canon, canon.parent().unwrap_or(&canon)) {
                    let type_ok = (!files_only || !entry.is_dir) && (!dirs_only || entry.is_dir);
                    if type_ok
                        && matches_gci_filters(
                            &entry.file_name,
                            filter.as_deref(),
                            &includes,
                            &excludes,
                        )
                        && gci_attr_visible(&entry, hidden_only, attr_filter.as_ref())
                    {
                        collected.push(entry);
                    }
                }
            }
            continue;
        }

        let root_raw = resolve_path(cwd, &p);
        if !root_raw.exists() {
            if !silent {
                all_ok = false;
                stderr.push_str(&format!(
                    "{}{eol}",
                    i18n::err_path_not_found("Get-ChildItem", &root_raw)
                ));
            }
            continue;
        }

        let root = strip_verbatim_prefix(&fs::canonicalize(&root_raw).unwrap_or(root_raw));
        if root.is_file() {
            if let Some(entry) = make_fs_entry(&root, root.parent().unwrap_or(&root)) {
                if !dirs_only
                    && matches_gci_filters(
                        &entry.file_name,
                        filter.as_deref(),
                        &includes,
                        &excludes,
                    )
                    && gci_attr_visible(&entry, hidden_only, attr_filter.as_ref())
                {
                    collected.push(entry);
                }
            }
        } else {
            collect_dir_entries(
                &root,
                &root,
                0,
                recurse,
                max_depth,
                reveal_hidden,
                hidden_only,
                attr_filter.as_ref(),
                files_only,
                dirs_only,
                filter.as_deref(),
                &includes,
                &excludes,
                &mut collected,
            );
        }
    }

    let vals = if name_only {
        collected
            .into_iter()
            .map(|e| Value::String(e.rel_name))
            .collect()
    } else {
        collected.into_iter().map(Value::FsEntry).collect()
    };

    Ok(BuiltinResult {
        values: vals,
        stderr: stderr.into_bytes(),
        success: all_ok || silent,
    })
}

struct AttrTerm {
    mask: u32,
    want: bool,
}

struct AttrFilter {
    groups: Vec<Vec<AttrTerm>>,
}

fn attr_bit(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "readonly" | "r" => Some(0x1),
        "hidden" | "h" => Some(0x2),
        "system" | "s" => Some(0x4),
        "directory" | "d" => Some(0x10),
        "archive" | "a" => Some(0x20),
        "device" => Some(0x40),
        "normal" | "n" => Some(0x80),
        "temporary" | "t" => Some(0x100),
        "sparsefile" => Some(0x200),
        "reparsepoint" | "l" => Some(0x400),
        "compressed" | "c" => Some(0x800),
        "offline" | "o" => Some(0x1000),
        "notcontentindexed" | "i" => Some(0x2000),
        "encrypted" | "e" => Some(0x4000),
        _ => None,
    }
}

fn parse_attr_filter(raw: &str) -> Result<AttrFilter, String> {
    let mut groups = Vec::new();
    for group_src in raw.split(',') {
        let mut rest = group_src.trim();
        let mut terms = Vec::new();
        while !rest.is_empty() {
            rest = rest.trim_start_matches(|c: char| c == '+' || c.is_whitespace());
            if rest.is_empty() {
                break;
            }
            let neg = rest.starts_with('!');
            if neg {
                rest = &rest[1..];
                rest = rest.trim_start();
            }
            let end = rest
                .find(|c: char| c == '+' || c.is_whitespace())
                .unwrap_or(rest.len());
            let name = &rest[..end];
            if name.is_empty() {
                return Err(format!("Get-ChildItem invalid -Attributes '{raw}'"));
            }
            let mask = attr_bit(name).ok_or_else(|| {
                format!("Get-ChildItem unknown attribute '{name}' in -Attributes '{raw}'")
            })?;
            terms.push(AttrTerm { mask, want: !neg });
            rest = &rest[end..];
        }
        if !terms.is_empty() {
            groups.push(terms);
        }
    }
    if groups.is_empty() {
        return Err(format!("Get-ChildItem invalid -Attributes '{raw}'"));
    }
    Ok(AttrFilter { groups })
}

impl AttrFilter {
    fn matches(&self, attrs: u32) -> bool {
        self.groups.iter().any(|group| {
            group.iter().all(|term| {
                if term.mask == 0x80 {
                    let normal = attrs == 0 || attrs == 0x80;
                    return normal == term.want;
                }
                ((attrs & term.mask) != 0) == term.want
            })
        })
    }
}

fn entry_attr_bits(entry: &FsEntry) -> u32 {
    let mut attrs = entry.attrs;
    #[cfg(not(windows))]
    if entry.file_name.starts_with('.') {
        attrs |= 0x2;
    }
    if entry.is_dir {
        attrs |= 0x10;
    }
    attrs
}

fn gci_attr_visible(entry: &FsEntry, hidden_only: bool, filter: Option<&AttrFilter>) -> bool {
    let attrs = entry_attr_bits(entry);
    if hidden_only && (attrs & 0x2) == 0 {
        return false;
    }
    if let Some(filter) = filter {
        if !filter.matches(attrs) {
            return false;
        }
    }
    true
}

fn matches_gci_filters(
    name: &str,
    filter: Option<&str>,
    includes: &[String],
    excludes: &[String],
) -> bool {
    if let Some(f) = filter {
        if !wildcard_match(f, name) {
            return false;
        }
    }
    if !includes.is_empty() && !includes.iter().any(|p| wildcard_match(p, name)) {
        return false;
    }
    if !excludes.is_empty() && excludes.iter().any(|p| wildcard_match(p, name)) {
        return false;
    }
    true
}

fn cmp_file_name(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        a.bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
    } else {
        a.to_lowercase().cmp(&b.to_lowercase())
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_dir_entries(
    root: &Path,
    dir: &Path,
    depth: usize,
    recurse: bool,
    max_depth: Option<usize>,
    reveal_hidden: bool,
    hidden_only: bool,
    attr_filter: Option<&AttrFilter>,
    files_only: bool,
    dirs_only: bool,
    filter: Option<&str>,
    includes: &[String],
    excludes: &[String],
    out: &mut Vec<FsEntry>,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };

    let will_recurse = recurse && max_depth.is_none_or(|md| depth < md);
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut child_dirs = Vec::new();

    for item in rd.flatten() {
        let name_os = item.file_name();
        let name_cow = name_os.to_string_lossy();
        let name = name_cow.as_ref();

        #[cfg(not(windows))]
        if !reveal_hidden && name.starts_with('.') {
            continue;
        }

        let Ok(meta) = item.metadata() else {
            continue;
        };

        #[cfg(windows)]
        if !reveal_hidden
            && crate::platform::is_hidden_or_system_attrs(
                std::os::windows::fs::MetadataExt::file_attributes(&meta),
            )
        {
            continue;
        }

        let is_dir = meta.is_dir();
        let excluded =
            is_dir && !excludes.is_empty() && excludes.iter().any(|p| wildcard_match(p, name));
        let want_out = if is_dir {
            !files_only && matches_gci_filters(name, filter, includes, excludes)
        } else {
            !dirs_only && matches_gci_filters(name, filter, includes, excludes)
        };
        let need_path = want_out || (is_dir && will_recurse && !excluded);
        if !need_path {
            continue;
        }

        let path = item.path();
        if is_dir && will_recurse && !excluded {
            child_dirs.push(path.clone());
        }
        if !want_out {
            continue;
        }
        let Some(entry) = make_fs_entry_from_meta(&path, root, &meta) else {
            continue;
        };
        if !gci_attr_visible(&entry, hidden_only, attr_filter) {
            continue;
        }
        if is_dir {
            dirs.push(entry);
        } else {
            files.push(entry);
        }
    }

    dirs.sort_by(|a, b| cmp_file_name(&a.file_name, &b.file_name));
    files.sort_by(|a, b| cmp_file_name(&a.file_name, &b.file_name));
    child_dirs.sort_by(|a, b| {
        let an = a
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        let bn = b
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        cmp_file_name(&an, &bn)
    });

    out.extend(dirs);
    out.extend(files);

    if recurse && max_depth.is_none_or(|md| depth < md) {
        for sub in child_dirs {
            collect_dir_entries(
                root,
                &sub,
                depth + 1,
                recurse,
                max_depth,
                reveal_hidden,
                hidden_only,
                attr_filter,
                files_only,
                dirs_only,
                filter,
                includes,
                excludes,
                out,
            );
        }
    }
}

fn run_new_item(invoker_name: &str, args: &[String], cwd: &Path) -> Result<BuiltinResult, String> {
    let eol = eol();
    let is_mkdir =
        invoker_name.eq_ignore_ascii_case("mkdir") || invoker_name.eq_ignore_ascii_case("md");

    let mut path_arg: Option<String> = None;
    let mut name_arg: Option<String> = None;
    let mut item_type: Option<String> = if is_mkdir {
        Some("directory".into())
    } else {
        None
    };
    let mut value_arg: Option<String> = None;
    let mut force = false;

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if is_param(a, &["-force"]) {
            force = true;
            i += 1;
        } else if is_param(a, &["-path"]) && i + 1 < args.len() {
            path_arg = Some(args[i + 1].clone());
            i += 2;
        } else if is_param(a, &["-name"]) && i + 1 < args.len() {
            name_arg = Some(args[i + 1].clone());
            i += 2;
        } else if is_param(a, &["-itemtype", "-type"]) && i + 1 < args.len() {
            item_type = Some(args[i + 1].to_ascii_lowercase());
            i += 2;
        } else if is_param(a, &["-value"]) && i + 1 < args.len() {
            value_arg = Some(args[i + 1].clone());
            i += 2;
        } else if !a.starts_with('-') && path_arg.is_none() {
            path_arg = Some(a.clone());
            i += 1;
        } else {
            return Err(format!("New-Item unsupported arg '{}'", a));
        }
    }

    let target_raw = match (path_arg, name_arg) {
        (Some(p), Some(n)) => resolve_path(cwd, &p).join(n),
        (Some(p), None) => resolve_path(cwd, &p),
        (None, Some(n)) => resolve_path(cwd, &n),
        (None, None) => return Err("New-Item missing target path".into()),
    };

    let kind = item_type.as_deref().unwrap_or("file");
    match kind {
        "directory" | "dir" | "d" => {
            if target_raw.exists() && !force {
                return Ok(BuiltinResult::error(format!(
                    "{}{eol}",
                    i18n::err_item_exists("New-Item", &target_raw)
                )));
            }
            fs::create_dir_all(&target_raw).map_err(|e| e.to_string())?;
        }
        "file" | "f" => {
            if target_raw.exists() && !force {
                return Ok(BuiltinResult::error(format!(
                    "{}{eol}",
                    i18n::err_item_exists("New-Item", &target_raw)
                )));
            }
            if force {
                if let Some(parent) = target_raw.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
            }
            let content = value_arg.unwrap_or_default();
            fs::write(&target_raw, content.as_bytes()).map_err(|e| e.to_string())?;
        }
        other => return Err(format!("New-Item unsupported ItemType '{}'", other)),
    }

    let canon = strip_verbatim_prefix(&fs::canonicalize(&target_raw).unwrap_or(target_raw));
    let mut vals = Vec::new();
    if let Some(e) = make_fs_entry(&canon, canon.parent().unwrap_or(&canon)) {
        vals.push(Value::FsEntry(e));
    }
    Ok(BuiltinResult::values(vals))
}

fn run_remove_item(eval_args: &[EvalArg], cwd: &Path) -> Result<BuiltinResult, String> {
    let eol = eol();
    let mut paths: Vec<(String, bool)> = Vec::new();
    let mut recurse = false;
    let mut silent = false;
    let mut i = 0;
    while i < eval_args.len() {
        if let Some(a) = eval_args[i].as_str() {
            if is_param(&a, &["-recurse"]) {
                recurse = true;
                i += 1;
                continue;
            }
            if is_param(&a, &["-force"]) {
                i += 1;
                continue;
            }
            if is_param(&a, &["-path"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    paths.extend(list.into_iter().map(|p| (p, false)));
                }
                i += 2;
                continue;
            }
            if is_param(&a, &["-literalpath"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    paths.extend(list.into_iter().map(|p| (p, true)));
                }
                i += 2;
                continue;
            }
            if is_param(&a, &["-erroraction", "-ea"]) && i + 1 < eval_args.len() {
                if let Some(mode) = eval_args[i + 1].as_str() {
                    silent = matches!(
                        mode.to_ascii_lowercase().as_str(),
                        "silentlycontinue" | "ignore"
                    );
                }
                i += 2;
                continue;
            }
            if a.starts_with('-') {
                return Err(format!("Remove-Item unsupported arg '{}'", a));
            }
        }
        if let Some(list) = eval_args[i].as_str_list() {
            paths.extend(list.into_iter().map(|p| (p, false)));
            i += 1;
        } else {
            return Err("Remove-Item unsupported arg".into());
        }
    }
    if paths.is_empty() {
        return Err("Remove-Item missing path".into());
    }
    let mut errors = String::new();
    let mut all_ok = true;
    for (raw, is_literal) in paths {
        let targets = if !is_literal && has_wildcard(&raw) {
            expand_wildcard_paths(cwd, &raw, true)
        } else {
            let full = resolve_path(cwd, &raw);
            if !full.exists() {
                if !silent {
                    all_ok = false;
                    errors.push_str(&format!(
                        "{}{eol}",
                        i18n::err_path_not_found("Remove-Item", &full)
                    ));
                }
                continue;
            }
            vec![full]
        };
        for full in targets {
            let res = if full.is_dir() {
                if recurse {
                    fs::remove_dir_all(&full)
                } else {
                    fs::remove_dir(&full)
                }
            } else {
                fs::remove_file(&full)
            };
            if let Err(e) = res {
                if !silent {
                    all_ok = false;
                    errors.push_str(&format!("Remove-Item: {e}{eol}"));
                }
            }
        }
    }
    Ok(BuiltinResult {
        values: Vec::new(),
        stderr: errors.into_bytes(),
        success: all_ok || silent,
    })
}

fn run_copy_item(eval_args: &[EvalArg], cwd: &Path) -> Result<BuiltinResult, String> {
    let eol = eol();
    let mut sources: Vec<(String, bool)> = Vec::new();
    let mut dst_arg: Option<String> = None;
    let mut recurse = false;

    let mut i = 0;
    while i < eval_args.len() {
        if let Some(a) = eval_args[i].as_str() {
            if is_param(&a, &["-recurse"]) {
                recurse = true;
                i += 1;
                continue;
            }
            if is_param(&a, &["-force"]) {
                i += 1;
                continue;
            }
            if is_param(&a, &["-path"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    sources.extend(list.into_iter().map(|p| (p, false)));
                }
                i += 2;
                continue;
            }
            if is_param(&a, &["-literalpath"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    sources.extend(list.into_iter().map(|p| (p, true)));
                }
                i += 2;
                continue;
            }
            if is_param(&a, &["-destination"]) && i + 1 < eval_args.len() {
                dst_arg = eval_args[i + 1].as_str();
                i += 2;
                continue;
            }
            if a.starts_with('-') {
                return Err(format!("Copy-Item unsupported arg '{}'", a));
            }
        }
        if sources.is_empty() {
            if let Some(list) = eval_args[i].as_str_list() {
                sources.extend(list.into_iter().map(|p| (p, false)));
                i += 1;
                continue;
            }
        } else if dst_arg.is_none() {
            dst_arg = eval_args[i].as_str();
            i += 1;
            continue;
        }
        return Err("Copy-Item too many positional args".into());
    }

    let Some(dst_raw) = dst_arg else {
        return Err("Copy-Item missing source or destination".into());
    };
    if sources.is_empty() {
        return Err("Copy-Item missing source or destination".into());
    }
    let dst = resolve_path(cwd, &dst_raw);
    let mut expanded_srcs = Vec::new();
    for (src_raw, is_literal) in sources {
        if !is_literal && has_wildcard(&src_raw) {
            expanded_srcs.extend(expand_wildcard_paths(cwd, &src_raw, true));
        } else {
            let src = resolve_path(cwd, &src_raw);
            if !src.exists() {
                return Ok(BuiltinResult::error(format!(
                    "{}{eol}",
                    i18n::err_path_not_found("Copy-Item", &src)
                )));
            }
            expanded_srcs.push(src);
        }
    }
    if expanded_srcs.len() > 1 && !dst.is_dir() {
        return Ok(BuiltinResult::error(format!(
            "Copy-Item: Destination '{}' must be an existing directory when copying multiple items.{eol}",
            dst.display()
        )));
    }
    for src in expanded_srcs {
        let final_dst = if dst.is_dir() {
            dst.join(src.file_name().unwrap())
        } else {
            dst.clone()
        };
        if src.is_file() {
            fs::copy(&src, &final_dst).map_err(|e| e.to_string())?;
        } else if src.is_dir() {
            copy_dir(&src, &final_dst, recurse).map_err(|e| e.to_string())?;
        }
    }

    Ok(BuiltinResult::empty(true))
}

fn copy_dir(src: &Path, dst: &Path, recurse: bool) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    if !recurse {
        return Ok(());
    }
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let p = entry.path();
        let target = dst.join(entry.file_name());
        if p.is_dir() {
            copy_dir(&p, &target, true)?;
        } else {
            fs::copy(&p, &target)?;
        }
    }
    Ok(())
}

fn run_move_item(eval_args: &[EvalArg], cwd: &Path) -> Result<BuiltinResult, String> {
    let eol = eol();
    let mut sources: Vec<(String, bool)> = Vec::new();
    let mut dst_arg: Option<String> = None;

    let mut i = 0;
    while i < eval_args.len() {
        if let Some(a) = eval_args[i].as_str() {
            if is_param(&a, &["-force"]) {
                i += 1;
                continue;
            }
            if is_param(&a, &["-path"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    sources.extend(list.into_iter().map(|p| (p, false)));
                }
                i += 2;
                continue;
            }
            if is_param(&a, &["-literalpath"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    sources.extend(list.into_iter().map(|p| (p, true)));
                }
                i += 2;
                continue;
            }
            if is_param(&a, &["-destination"]) && i + 1 < eval_args.len() {
                dst_arg = eval_args[i + 1].as_str();
                i += 2;
                continue;
            }
            if a.starts_with('-') {
                return Err(format!("Move-Item unsupported arg '{}'", a));
            }
        }
        if sources.is_empty() {
            if let Some(list) = eval_args[i].as_str_list() {
                sources.extend(list.into_iter().map(|p| (p, false)));
                i += 1;
                continue;
            }
        } else if dst_arg.is_none() {
            dst_arg = eval_args[i].as_str();
            i += 1;
            continue;
        }
        return Err("Move-Item too many positional args".into());
    }

    let Some(dst_raw) = dst_arg else {
        return Err("Move-Item missing source or destination".into());
    };
    if sources.is_empty() {
        return Err("Move-Item missing source or destination".into());
    }
    let dst = resolve_path(cwd, &dst_raw);
    let mut expanded_srcs = Vec::new();
    for (src_raw, is_literal) in sources {
        if !is_literal && has_wildcard(&src_raw) {
            expanded_srcs.extend(expand_wildcard_paths(cwd, &src_raw, true));
        } else {
            let src = resolve_path(cwd, &src_raw);
            if !src.exists() {
                return Ok(BuiltinResult::error(format!(
                    "{}{eol}",
                    i18n::err_path_not_found("Move-Item", &src)
                )));
            }
            expanded_srcs.push(src);
        }
    }
    if expanded_srcs.len() > 1 && !dst.is_dir() {
        return Ok(BuiltinResult::error(format!(
            "Move-Item: Destination '{}' must be an existing directory when moving multiple items.{eol}",
            dst.display()
        )));
    }
    for src in expanded_srcs {
        let final_dst = if dst.is_dir() {
            dst.join(src.file_name().unwrap())
        } else {
            dst.clone()
        };
        fs::rename(&src, &final_dst).map_err(|e| e.to_string())?;
    }
    Ok(BuiltinResult::empty(true))
}

fn run_rename_item(args: &[String], cwd: &Path) -> Result<BuiltinResult, String> {
    let eol = eol();
    let mut path_arg: Option<String> = None;
    let mut new_name: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if is_param(a, &["-force"]) {
            i += 1;
        } else if is_param(a, &["-path", "-literalpath"]) && i + 1 < args.len() {
            path_arg = Some(args[i + 1].clone());
            i += 2;
        } else if is_param(a, &["-newname"]) && i + 1 < args.len() {
            new_name = Some(args[i + 1].clone());
            i += 2;
        } else if !a.starts_with('-') {
            if path_arg.is_none() {
                path_arg = Some(a.clone());
            } else if new_name.is_none() {
                new_name = Some(a.clone());
            } else {
                return Err("Rename-Item too many positional args".into());
            }
            i += 1;
        } else {
            return Err(format!("Rename-Item unsupported arg '{}'", a));
        }
    }

    let (Some(src_raw), Some(new_raw)) = (path_arg, new_name) else {
        return Err("Rename-Item missing path or newname".into());
    };
    let src = resolve_path(cwd, &src_raw);
    if !src.exists() {
        return Ok(BuiltinResult::error(format!(
            "{}{eol}",
            i18n::err_path_not_found("Rename-Item", &src)
        )));
    }
    let parent = src.parent().unwrap_or(cwd);
    let dst = parent.join(new_raw);
    fs::rename(&src, &dst).map_err(|e| e.to_string())?;
    Ok(BuiltinResult::empty(true))
}
