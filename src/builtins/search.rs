use std::fs;
use std::path::{Path, PathBuf};

use regex::RegexBuilder;

use crate::value::{MatchInfo, Value};

use super::{
    BuiltinContext, BuiltinResult, EvalArg, eol, flatten_eval_strings, input_to_lines, is_param,
    resolve_path, wildcard_match,
};

pub fn preflight(raw_args: &[Option<String>]) -> Result<(), String> {
    let mut i = 0;
    while i < raw_args.len() {
        if let Some(a) = &raw_args[i] {
            if a.starts_with('-') {
                if is_param(
                    a,
                    &[
                        "-casesensitive",
                        "-simplematch",
                        "-list",
                        "-quiet",
                        "-notmatch",
                    ],
                ) {
                    i += 1;
                    continue;
                }
                if is_param(a, &["-pattern", "-path", "-literalpath"]) {
                    i += 2;
                    continue;
                }
                return Err(format!("Select-String parameter '{}'", a));
            }
        }
        i += 1;
    }
    Ok(())
}

pub fn run(eval_args: &[EvalArg], ctx: &mut BuiltinContext<'_>) -> Result<BuiltinResult, String> {
    let eol = eol();
    let args = flatten_eval_strings(eval_args)?;

    let mut pattern: Option<String> = None;
    let mut path_arg: Option<String> = None;
    let mut literal_path = false;
    let mut case_sensitive = false;
    let mut simple_match = false;
    let mut list_only = false;
    let mut quiet = false;
    let mut not_match = false;

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if is_param(a, &["-casesensitive"]) {
            case_sensitive = true;
            i += 1;
        } else if is_param(a, &["-simplematch"]) {
            simple_match = true;
            i += 1;
        } else if is_param(a, &["-list"]) {
            list_only = true;
            i += 1;
        } else if is_param(a, &["-quiet"]) {
            quiet = true;
            i += 1;
        } else if is_param(a, &["-notmatch"]) {
            not_match = true;
            i += 1;
        } else if is_param(a, &["-pattern"]) && i + 1 < args.len() {
            pattern = Some(args[i + 1].clone());
            i += 2;
        } else if is_param(a, &["-path"]) && i + 1 < args.len() {
            path_arg = Some(args[i + 1].clone());
            i += 2;
        } else if is_param(a, &["-literalpath"]) && i + 1 < args.len() {
            path_arg = Some(args[i + 1].clone());
            literal_path = true;
            i += 2;
        } else if !a.starts_with('-') {
            if pattern.is_none() {
                pattern = Some(a.clone());
            } else if path_arg.is_none() {
                path_arg = Some(a.clone());
            } else {
                return Err("Select-String too many positional args".into());
            }
            i += 1;
        } else {
            return Err(format!("Select-String unsupported arg '{}'", a));
        }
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

    // Mode 1: Pipe input when no -Path was provided
    if path_arg.is_none() {
        let lines = input_to_lines(ctx.input);
        let mut hits = Vec::new();
        for (idx, line) in lines.into_iter().enumerate() {
            if matches_line(&line) {
                hits.push(Value::MatchInfo(MatchInfo {
                    path: None,
                    line_number: idx + 1,
                    line,
                }));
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

    // Mode 2: File path
    let raw_path = path_arg.unwrap();
    let files = expand_target_files(ctx.cwd, &raw_path, literal_path)?;
    if files.is_empty() {
        let full = resolve_path(ctx.cwd, &raw_path);
        return Ok(BuiltinResult::error(format!(
            "Select-String: Cannot find path '{}' because it does not exist.{eol}",
            full.display()
        )));
    }

    let mut hits: Vec<Value> = Vec::new();
    for (display_path, full_path) in files {
        let content = match fs::read_to_string(&full_path) {
            Ok(c) => c,
            Err(e) => {
                return Ok(BuiltinResult::error(format!(
                    "Select-String: The file '{}' cannot be read: {e}{eol}",
                    full_path.display()
                )));
            }
        };

        for (idx, line) in content.lines().enumerate() {
            if matches_line(line) {
                hits.push(Value::MatchInfo(MatchInfo {
                    path: Some(display_path.clone()),
                    line_number: idx + 1,
                    line: line.to_string(),
                }));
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
    if !literal && (raw_path.contains('*') || raw_path.contains('?')) {
        let p = Path::new(raw_path);
        let parent_raw = p.parent().unwrap_or_else(|| Path::new(""));
        if parent_raw.to_string_lossy().contains('*') || parent_raw.to_string_lossy().contains('?')
        {
            return Err("Select-String wildcard in parent directory".into());
        }
        let file_pat = p
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "Select-String invalid wildcard path".to_string())?;

        let dir = if parent_raw.as_os_str().is_empty() {
            cwd.to_path_buf()
        } else {
            resolve_path(cwd, &parent_raw.to_string_lossy())
        };

        let mut matches = Vec::new();
        if let Ok(rd) = fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if path.is_file() {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if wildcard_match(file_pat, &name) {
                        let rel = path
                            .strip_prefix(cwd)
                            .map(|r| r.to_string_lossy().into_owned())
                            .unwrap_or_else(|_| path.to_string_lossy().into_owned());
                        matches.push((rel, path));
                    }
                }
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
