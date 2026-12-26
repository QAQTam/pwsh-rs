pub mod content;
pub mod core;
pub mod fs;
pub mod json;
pub mod pipeline;
pub mod search;
pub mod utility;

use std::path::{Path, PathBuf};

use crate::ast::Script;
use crate::value::Value;

/// Evaluated argument passed to a built-in cmdlet.
#[derive(Debug, Clone)]
pub enum EvalArg {
    Value(Value),
    List(Vec<Value>),
    ScriptBlock(Script),
}

impl EvalArg {
    pub fn as_str(&self) -> Option<String> {
        match self {
            EvalArg::Value(v) => Some(v.to_ps_string()),
            _ => None,
        }
    }

    pub fn as_str_list(&self) -> Option<Vec<String>> {
        match self {
            EvalArg::Value(Value::Array(arr)) => {
                Some(arr.iter().map(|v| v.to_ps_string()).collect())
            }
            EvalArg::Value(v) => Some(vec![v.to_ps_string()]),
            EvalArg::List(vals) => Some(vals.iter().map(|v| v.to_ps_string()).collect()),
            EvalArg::ScriptBlock(_) => None,
        }
    }
}

/// Callback interface allowing cmdlets like Where-Object / ForEach-Object / Measure-Command / Tee-Object
/// to run ScriptBlocks (sequentially or in parallel) and bind variables.
pub trait ScriptBlockRunner {
    fn eval_block_with_item(&mut self, block: &Script, item: &Value) -> Result<Vec<Value>, String>;
    fn run_parallel(
        &mut self,
        block: &Script,
        items: &[Value],
        throttle: usize,
    ) -> Result<Vec<Value>, String>;
    fn set_var(&mut self, name: &str, value: Value);
}

/// Execution context passed to built-in cmdlets.
pub struct BuiltinContext<'a> {
    pub cwd: &'a mut PathBuf,
    pub dir_stack: &'a mut Vec<PathBuf>,
    pub input: &'a [Value],
}

/// Result of running a built-in command over a Value stream.
#[derive(Debug)]
pub struct BuiltinResult {
    pub values: Vec<Value>,
    pub stderr: Vec<u8>,
    pub success: bool,
}

impl BuiltinResult {
    pub fn values(values: Vec<Value>) -> Self {
        Self {
            values,
            stderr: Vec::new(),
            success: true,
        }
    }

    pub fn empty(success: bool) -> Self {
        Self {
            values: Vec::new(),
            stderr: Vec::new(),
            success,
        }
    }

    pub fn error(msg: String) -> Self {
        Self {
            values: Vec::new(),
            stderr: msg.into_bytes(),
            success: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinKind {
    // Core
    WriteOutput,
    OutNull,
    OutString,
    JoinString,
    RefreshEnv,
    GetCommand,
    GetAlias,
    NewGuid,
    InvokeExpression,
    // Content
    GetContent,
    SetContent,
    AddContent,
    ClearContent,
    // Filesystem & Location
    GetLocation,
    SetLocation,
    PushLocation,
    PopLocation,
    TestPath,
    JoinPath,
    SplitPath,
    ResolvePath,
    GetChildItem,
    GetItem,
    NewItem,
    RemoveItem,
    CopyItem,
    MoveItem,
    RenameItem,
    // Search
    SelectString,
    // Pipeline object processing (Tier 3)
    WhereObject,
    ForEachObject,
    SelectObject,
    SortObject,
    MeasureObject,
    // JSON (Tier 3)
    ConvertFromJson,
    ConvertToJson,
    // Modern Utility & Data (Tier 6)
    GetDate,
    GetFileHash,
    StartSleep,
    MeasureCommand,
    ConvertFromCsv,
    ConvertToCsv,
    GroupObject,
    TeeObject,
}

/// Resolve built-in name or standard PowerShell alias (case-insensitive).
pub fn resolve_builtin(name: &str) -> Option<BuiltinKind> {
    match name.to_ascii_lowercase().as_str() {
        // Core
        "write-output" | "echo" | "write" => Some(BuiltinKind::WriteOutput),
        "out-null" => Some(BuiltinKind::OutNull),
        "out-string" => Some(BuiltinKind::OutString),
        "join-string" => Some(BuiltinKind::JoinString),
        "refreshenv" | "update-environment" => Some(BuiltinKind::RefreshEnv),
        "get-command" | "gcm" => Some(BuiltinKind::GetCommand),
        "get-alias" | "gal" => Some(BuiltinKind::GetAlias),
        "new-guid" => Some(BuiltinKind::NewGuid),
        "invoke-expression" | "iex" => Some(BuiltinKind::InvokeExpression),
        // Content
        "get-content" | "cat" | "gc" | "type" => Some(BuiltinKind::GetContent),
        "set-content" | "sc" => Some(BuiltinKind::SetContent),
        "add-content" | "ac" => Some(BuiltinKind::AddContent),
        "clear-content" | "clc" => Some(BuiltinKind::ClearContent),
        // Location
        "get-location" | "pwd" | "gl" => Some(BuiltinKind::GetLocation),
        "set-location" | "cd" | "chdir" | "sl" => Some(BuiltinKind::SetLocation),
        "push-location" | "pushd" => Some(BuiltinKind::PushLocation),
        "pop-location" | "popd" => Some(BuiltinKind::PopLocation),
        // Paths
        "test-path" => Some(BuiltinKind::TestPath),
        "join-path" => Some(BuiltinKind::JoinPath),
        "split-path" => Some(BuiltinKind::SplitPath),
        "resolve-path" | "rvpa" => Some(BuiltinKind::ResolvePath),
        // Filesystem items
        "get-childitem" | "ls" | "dir" | "gci" => Some(BuiltinKind::GetChildItem),
        "get-item" | "gi" => Some(BuiltinKind::GetItem),
        "new-item" | "ni" | "mkdir" | "md" => Some(BuiltinKind::NewItem),
        "remove-item" | "rm" | "ri" | "del" | "erase" | "rd" | "rmdir" => {
            Some(BuiltinKind::RemoveItem)
        }
        "copy-item" | "cp" | "cpi" | "copy" => Some(BuiltinKind::CopyItem),
        "move-item" | "mv" | "mi" | "move" => Some(BuiltinKind::MoveItem),
        "rename-item" | "rni" | "ren" => Some(BuiltinKind::RenameItem),
        // Search
        "select-string" | "sls" => Some(BuiltinKind::SelectString),
        // Tier 3 Pipeline
        "where-object" | "where" | "?" => Some(BuiltinKind::WhereObject),
        "foreach-object" | "foreach" | "%" => Some(BuiltinKind::ForEachObject),
        "select-object" | "select" => Some(BuiltinKind::SelectObject),
        "sort-object" | "sort" => Some(BuiltinKind::SortObject),
        "measure-object" | "measure" => Some(BuiltinKind::MeasureObject),
        // Tier 3 JSON
        "convertfrom-json" => Some(BuiltinKind::ConvertFromJson),
        "convertto-json" => Some(BuiltinKind::ConvertToJson),
        // Tier 6 Modern Utility & Data
        "get-date" => Some(BuiltinKind::GetDate),
        "get-filehash" => Some(BuiltinKind::GetFileHash),
        "start-sleep" | "sleep" => Some(BuiltinKind::StartSleep),
        "measure-command" => Some(BuiltinKind::MeasureCommand),
        "convertfrom-csv" => Some(BuiltinKind::ConvertFromCsv),
        "convertto-csv" => Some(BuiltinKind::ConvertToCsv),
        "group-object" | "group" => Some(BuiltinKind::GroupObject),
        "tee-object" | "tee" => Some(BuiltinKind::TeeObject),
        _ => None,
    }
}

/// Static preflight check using raw flag names extracted from AST arguments.
pub fn preflight_builtin(
    kind: BuiltinKind,
    invoker_name: &str,
    raw_args: &[Option<String>],
) -> Result<(), String> {
    match kind {
        BuiltinKind::WriteOutput
        | BuiltinKind::OutNull
        | BuiltinKind::OutString
        | BuiltinKind::JoinString
        | BuiltinKind::RefreshEnv
        | BuiltinKind::GetCommand
        | BuiltinKind::GetAlias
        | BuiltinKind::NewGuid
        | BuiltinKind::InvokeExpression => core::preflight(kind, raw_args),
        BuiltinKind::GetContent
        | BuiltinKind::SetContent
        | BuiltinKind::AddContent
        | BuiltinKind::ClearContent => content::preflight(kind, raw_args),
        BuiltinKind::GetLocation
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
        | BuiltinKind::RenameItem => fs::preflight(kind, invoker_name, raw_args),
        BuiltinKind::SelectString => search::preflight(raw_args),
        BuiltinKind::WhereObject
        | BuiltinKind::ForEachObject
        | BuiltinKind::SelectObject
        | BuiltinKind::SortObject
        | BuiltinKind::MeasureObject => pipeline::preflight(kind, raw_args),
        BuiltinKind::ConvertFromJson | BuiltinKind::ConvertToJson => json::preflight(kind, raw_args),
        BuiltinKind::GetDate
        | BuiltinKind::GetFileHash
        | BuiltinKind::StartSleep
        | BuiltinKind::MeasureCommand
        | BuiltinKind::ConvertFromCsv
        | BuiltinKind::ConvertToCsv
        | BuiltinKind::GroupObject
        | BuiltinKind::TeeObject => utility::preflight(kind, raw_args),
    }
}

pub fn run_builtin(
    kind: BuiltinKind,
    invoker_name: &str,
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
    runner: &mut dyn ScriptBlockRunner,
) -> Result<BuiltinResult, String> {
    match kind {
        BuiltinKind::WriteOutput
        | BuiltinKind::OutNull
        | BuiltinKind::OutString
        | BuiltinKind::JoinString
        | BuiltinKind::GetAlias
        | BuiltinKind::NewGuid => core::run(kind, args, ctx),
        BuiltinKind::RefreshEnv | BuiltinKind::GetCommand | BuiltinKind::InvokeExpression => {
            unreachable!("handled directly by Executor")
        }
        BuiltinKind::GetContent
        | BuiltinKind::SetContent
        | BuiltinKind::AddContent
        | BuiltinKind::ClearContent => content::run(kind, args, ctx),
        BuiltinKind::GetLocation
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
        | BuiltinKind::RenameItem => fs::run(kind, invoker_name, args, ctx),
        BuiltinKind::SelectString => search::run(args, ctx),
        BuiltinKind::WhereObject
        | BuiltinKind::ForEachObject
        | BuiltinKind::SelectObject
        | BuiltinKind::SortObject
        | BuiltinKind::MeasureObject => pipeline::run(kind, args, ctx, runner),
        BuiltinKind::ConvertFromJson | BuiltinKind::ConvertToJson => json::run(kind, args, ctx),
        BuiltinKind::GetDate
        | BuiltinKind::GetFileHash
        | BuiltinKind::StartSleep
        | BuiltinKind::MeasureCommand
        | BuiltinKind::ConvertFromCsv
        | BuiltinKind::ConvertToCsv
        | BuiltinKind::GroupObject
        | BuiltinKind::TeeObject => utility::run(kind, args, ctx, runner),
    }
}

pub fn eol() -> &'static str {
    if cfg!(windows) { "\r\n" } else { "\n" }
}

pub fn user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

/// Expand leading `~`, `~/...`, or `~\...` against the given home directory (PS 7.5 semantics:
/// preserves `/` vs `\` separator as written by the caller).
pub fn expand_tilde_with_home(raw: &str, home: Option<&str>) -> String {
    let Some(home) = home.filter(|h| !h.is_empty()) else {
        return raw.to_string();
    };
    if raw == "~" {
        return home.to_string();
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        let clean_home = home.trim_end_matches(['\\', '/']);
        return format!("{}/{}", clean_home, rest);
    }
    if let Some(rest) = raw.strip_prefix("~\\") {
        let clean_home = home.trim_end_matches(['\\', '/']);
        return format!("{}\\{}", clean_home, rest);
    }
    raw.to_string()
}

pub fn resolve_path(cwd: &Path, raw: &str) -> PathBuf {
    let home_owned = user_home_dir().map(|p| p.to_string_lossy().into_owned());
    let expanded = expand_tilde_with_home(raw, home_owned.as_deref());
    let p = Path::new(&expanded);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(stripped) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(stripped);
            }
        }
    }
    path.to_path_buf()
}

/// Convert a Value pipeline slice into individual string lines (expanding RawBytes by line).
pub fn input_to_lines(input: &[Value]) -> Vec<String> {
    let mut lines = Vec::new();
    for v in input {
        match v {
            Value::Null => {}
            Value::RawBytes(b) => {
                let s = String::from_utf8_lossy(b);
                for line in s.lines() {
                    lines.push(line.to_string());
                }
            }
            Value::Array(arr) => {
                lines.extend(input_to_lines(arr));
            }
            other => lines.push(other.to_ps_string()),
        }
    }
    lines
}

/// Expand any `Value::RawBytes` in pipeline input into line strings for object cmdlets.
pub fn normalize_pipeline_input(input: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for v in input {
        match v {
            Value::Null => {}
            Value::RawBytes(b) => {
                let s = String::from_utf8_lossy(b);
                for line in s.lines() {
                    out.push(Value::String(line.to_string()));
                }
            }
            other => out.push(other.clone()),
        }
    }
    out
}

/// Case-insensitive wildcard matcher supporting `*` and `?` (Windows / PowerShell semantics).
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    wildcard_match_case(pattern, text, false)
}

pub fn wildcard_match_case(pattern: &str, text: &str, case_sensitive: bool) -> bool {
    let p: Vec<char> = if case_sensitive {
        pattern.chars().collect()
    } else {
        pattern.to_lowercase().chars().collect()
    };
    let t: Vec<char> = if case_sensitive {
        text.chars().collect()
    } else {
        text.to_lowercase().chars().collect()
    };
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx: usize = 0;

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(s) = star_idx {
            pi = s + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }

    pi == p.len()
}

pub fn is_param(arg: &str, names: &[&str]) -> bool {
    if !arg.starts_with('-') {
        return false;
    }
    let lower = arg.to_ascii_lowercase();
    names.iter().any(|n| lower == *n)
}

pub fn flatten_eval_strings(args: &[EvalArg]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for a in args {
        match a {
            EvalArg::Value(v) => out.push(v.to_ps_string()),
            EvalArg::List(vals) => {
                for v in vals {
                    out.push(v.to_ps_string());
                }
            }
            EvalArg::ScriptBlock(_) => return Err("unexpected script block argument".into()),
        }
    }
    Ok(out)
}
