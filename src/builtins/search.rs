use std::fs;
use std::io::BufRead;
use std::path::{Path, PathBuf};

use regex::RegexBuilder;

use crate::i18n;
use crate::value::{MatchInfo, Value};

use super::{
    BuiltinContext, BuiltinResult, EvalArg, eol, expand_wildcard_paths, has_wildcard,
    input_to_lines, is_param, resolve_path,
};

pub fn run(eval_args: &[EvalArg], ctx: &mut BuiltinContext<'_>) -> Result<BuiltinResult, String> {
    let eol = eol();

    let mut pattern: Option<String> = None;
    let mut path_args: Vec<String> = Vec::new();
    let mut literal_path = false;
    let mut case_sensitive = false;
    let mut simple_match = false;
    let mut list_only = false;
    let mut quiet = false;
    let mut not_match = false;
    let mut context: Option<(usize, usize)> = None;

    let mut i = 0;
    while i < eval_args.len() {
        if let Some(a) = eval_args[i].as_str() {
            if is_param(&a, &["-casesensitive"]) {
                case_sensitive = true;
                i += 1;
                continue;
            }
            if is_param(&a, &["-simplematch"]) {
                simple_match = true;
                i += 1;
                continue;
            }
            if is_param(&a, &["-list"]) {
                list_only = true;
                i += 1;
                continue;
            }
            if is_param(&a, &["-quiet"]) {
                quiet = true;
                i += 1;
                continue;
            }
            if is_param(&a, &["-notmatch"]) {
                not_match = true;
                i += 1;
                continue;
            }
            if is_param(&a, &["-pattern"]) && i + 1 < eval_args.len() {
                pattern = eval_args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&a, &["-path"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    path_args.extend(list);
                }
                i += 2;
                continue;
            }
            if is_param(&a, &["-literalpath"]) && i + 1 < eval_args.len() {
                if let Some(list) = eval_args[i + 1].as_str_list() {
                    path_args.extend(list);
                }
                literal_path = true;
                i += 2;
                continue;
            }
            if is_param(&a, &["-context"]) && i + 1 < eval_args.len() {
                let nums = eval_args[i + 1]
                    .as_str_list()
                    .ok_or("Select-String invalid -Context")?;
                let parsed: Result<Vec<usize>, _> =
                    nums.iter().map(|s| s.trim().parse::<usize>()).collect();
                let parsed = parsed.map_err(|_| "Select-String invalid -Context number")?;
                context = match parsed.as_slice() {
                    [both] => Some((*both, *both)),
                    [pre, post, ..] => Some((*pre, *post)),
                    [] => return Err("Select-String missing -Context value".into()),
                };
                i += 2;
                continue;
            }
            if a.starts_with('-') {
                return Err(format!("Select-String unsupported arg '{}'", a));
            }
        }
        if pattern.is_none() {
            pattern = eval_args[i].as_str();
        } else if let Some(list) = eval_args[i].as_str_list() {
            path_args.extend(list);
        } else {
            return Err("Select-String unsupported positional argument".into());
        }
        i += 1;
    }

    let Some(pat) = pattern else {
        return Err("Select-String missing -Pattern".into());
    };

    let regex = if !simple_match {
        Some(
            RegexBuilder::new(&pat)
                .case_insensitive(!case_sensitive)
                .build()
                .map_err(|e| format!("Select-String regex '{}': {}", pat, e))?,
        )
    } else {
        None
    };

    let matches_line = |line: &str| -> bool {
        let raw_hit = if let Some(ref re) = regex {
            re.is_match(line)
        } else if case_sensitive {
            line.contains(&pat)
        } else {
            line.to_lowercase().contains(&pat.to_lowercase())
        };
        if not_match { !raw_hit } else { raw_hit }
    };

    let build_match = |path: Option<String>, lines: &[String], idx: usize| -> Value {
        let (has_context, pre_context, post_context) = match context {
            Some((pre, post)) => {
                let pre_start = idx.saturating_sub(pre);
                let pre_vec = lines[pre_start..idx].to_vec();
                let post_end = (idx + 1 + post).min(lines.len());
                let post_vec = lines[idx + 1..post_end].to_vec();
                (true, pre_vec, post_vec)
            }
            None => (false, Vec::new(), Vec::new()),
        };
        Value::MatchInfo(MatchInfo {
            path,
            line_number: idx + 1,
            line: lines[idx].clone(),
            pre_context,
            post_context,
            has_context,
        })
    };

    // Mode 1: Pipe input when no -Path was provided
    if path_args.is_empty() {
        let lines = input_to_lines(ctx.input);
        let mut hits = Vec::new();
        for idx in 0..lines.len() {
            if matches_line(&lines[idx]) {
                hits.push(build_match(None, &lines, idx));
                if list_only || quiet {
                    break;
                }
            }
        }

        if quiet {
            return Ok(BuiltinResult::values(vec![Value::Bool(!hits.is_empty())]));
        }
        return Ok(BuiltinResult::values(hits));
    }

    // Mode 2: File path(s)
    let mut files = Vec::new();
    for raw_path in &path_args {
        let expanded = expand_target_files(ctx.cwd, raw_path, literal_path)?;
        if expanded.is_empty() {
            let full = resolve_path(ctx.cwd, raw_path);
            return Ok(BuiltinResult::error(format!(
                "{}{eol}",
                i18n::err_path_not_found("Select-String", &full)
            )));
        }
        files.extend(expanded);
    }

    let mut hits: Vec<Value> = Vec::new();
    for (display_path, full_path) in files {
        if context.is_none() {
            let file = match fs::File::open(&full_path) {
                Ok(f) => f,
                Err(e) => {
                    return Ok(BuiltinResult::error(format!(
                        "{}{eol}",
                        i18n::err_cannot_read_file("Select-String", &full_path, &e)
                    )));
                }
            };
            let reader = std::io::BufReader::new(file);
            for (idx, line_res) in reader.lines().enumerate() {
                let line = match line_res {
                    Ok(line) => line,
                    Err(e) => {
                        return Ok(BuiltinResult::error(format!(
                            "{}{eol}",
                            i18n::err_cannot_read_file("Select-String", &full_path, &e)
                        )));
                    }
                };
                if matches_line(&line) {
                    hits.push(Value::MatchInfo(MatchInfo {
                        path: Some(display_path.clone()),
                        line_number: idx + 1,
                        line,
                        pre_context: Vec::new(),
                        post_context: Vec::new(),
                        has_context: false,
                    }));
                    if list_only || quiet {
                        break;
                    }
                }
            }
            if quiet && !hits.is_empty() {
                break;
            }
            continue;
        }

        let content = match fs::read_to_string(&full_path) {
            Ok(c) => c,
            Err(e) => {
                return Ok(BuiltinResult::error(format!(
                    "{}{eol}",
                    i18n::err_cannot_read_file("Select-String", &full_path, &e)
                )));
            }
        };

        let lines: Vec<String> = content.lines().map(String::from).collect();
        for idx in 0..lines.len() {
            if matches_line(&lines[idx]) {
                hits.push(build_match(Some(display_path.clone()), &lines, idx));
                if list_only || quiet {
                    break;
                }
            }
        }
        if quiet && !hits.is_empty() {
            break;
        }
    }

    if quiet {
        return Ok(BuiltinResult::values(vec![Value::Bool(!hits.is_empty())]));
    }

    Ok(BuiltinResult::values(hits))
}

fn expand_target_files(
    cwd: &Path,
    raw_path: &str,
    literal: bool,
) -> Result<Vec<(String, PathBuf)>, String> {
    if !literal && has_wildcard(raw_path) {
        let mut matches = Vec::new();
        for path in expand_wildcard_paths(cwd, raw_path, true) {
            if path.is_file() {
                let rel = path
                    .strip_prefix(cwd)
                    .map(|r| r.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| path.to_string_lossy().into_owned());
                matches.push((rel, path));
            }
        }
        matches.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        return Ok(matches);
    }

    let full = resolve_path(cwd, raw_path);
    if !full.exists() {
        return Ok(Vec::new());
    }
    let display = full
        .strip_prefix(cwd)
        .map(|r| r.to_string_lossy().into_owned())
        .unwrap_or_else(|_| full.to_string_lossy().into_owned());
    Ok(vec![(display, full)])
}
