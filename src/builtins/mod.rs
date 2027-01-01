pub mod archive;
pub mod clipboard;
pub mod compat;
pub mod content;
pub mod core;
pub mod format;
pub mod fs;
pub mod json;
pub mod metadata;
pub mod pipeline;
pub mod registry;
pub mod search;
pub mod system;
pub mod utility;
pub mod variables;
pub mod web;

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
    WriteHost,
    WriteWarning,
    WriteError,
    WriteVerbose,
    WriteDebug,
    WriteInformation,
    OutNull,
    OutString,
    ClearHost,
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
    OutFile,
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
    // System & Network (Batch 1)
    GetProcess,
    StopProcess,
    GetNetTcpConnection,
    StartProcess,
    // Web, Clipboard & Archive (Batch 3)
    InvokeRestMethod,
    InvokeWebRequest,
    GetClipboard,
    SetClipboard,
    CompressArchive,
    ExpandArchive,
    // Format, Reflection, Variables, Registry & Net Diagnostics (Batch 4)
    FormatTable,
    FormatList,
    GetMember,
    CompareObject,
    GetUnique,
    GetVariable,
    SetVariable,
    RemoveVariable,
    ClearVariable,
    NewObject,
    TestNetConnection,
    ResolveDnsName,
    GetItemProperty,
    GetItemPropertyValue,
    SetItem,
    SetItemProperty,
    NewItemProperty,
    RemoveItemProperty,
    GetService,
    StartService,
    StopService,
    RestartService,
    // QAQHarness compatibility (Batch 5)
    SetStrictMode,
    GetPSDrive,
    GetCimInstance,
    // Everyday script cmdlets (Batch 7)
    ImportCsv,
    ExportCsv,
    GetRandom,
    TestJson,
    NewTemporaryFile,
    NewTimeSpan,
    ConvertPath,
    WaitProcess,
    SetAlias,
    NewAlias,
    RemoveAlias,
}

/// Resolve built-in name or standard PowerShell alias (case-insensitive)
/// via the single-source `metadata::CMDLET_SPECS` registry.
pub fn resolve_builtin(name: &str) -> Option<BuiltinKind> {
    metadata::resolve_spec(name).map(|s| s.kind)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorActionMode {
    Continue,
    SilentlyContinue,
    Ignore,
    Stop,
    Inquire,
}

impl ErrorActionMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "continue" => Some(Self::Continue),
            "silentlycontinue" => Some(Self::SilentlyContinue),
            "ignore" => Some(Self::Ignore),
            "stop" => Some(Self::Stop),
            "inquire" => Some(Self::Inquire),
            _ => None,
        }
    }

    pub fn is_silent(self) -> bool {
        matches!(self, Self::SilentlyContinue | Self::Ignore)
    }
}

#[derive(Debug, Clone, Default)]
pub struct CommonParams {
    pub error_action: Option<ErrorActionMode>,
    pub error_variable: Option<String>,
    pub out_variable: Option<String>,
}

fn is_common_value_flag(lower: &str) -> bool {
    matches!(
        lower,
        "-erroraction"
            | "-ea"
            | "-warningaction"
            | "-wa"
            | "-informationaction"
            | "-ia"
            | "-progressaction"
            | "-errorvariable"
            | "-ev"
            | "-outvariable"
            | "-ov"
    )
}

fn is_common_switch_flag(lower: &str) -> bool {
    matches!(lower, "-verbose" | "-vb" | "-debug" | "-db")
}

fn parse_colon_common_flag(arg: &str) -> Option<(&str, &str)> {
    let (flag, val) = arg.split_once(':')?;
    let lower = flag.to_ascii_lowercase();
    if is_common_value_flag(&lower) || is_common_switch_flag(&lower) {
        Some((flag, val))
    } else {
        None
    }
}

/// Strip PowerShell universal common parameters (`-ErrorAction`/`-ea`, `-WarningAction`/`-wa`,
/// `-InformationAction`/`-ia`, `-Verbose`, `-Debug`, plus `:Value` forms) before cmdlet preflight.
pub fn strip_common_raw_flags(raw_args: &[Option<String>]) -> Vec<Option<String>> {
    let mut out = Vec::with_capacity(raw_args.len());
    let mut i = 0;
    while i < raw_args.len() {
        if let Some(a) = &raw_args[i] {
            if a.starts_with('-') {
                let lower = a.to_ascii_lowercase();
                if parse_colon_common_flag(a).is_some() || is_common_switch_flag(&lower) {
                    i += 1;
                    continue;
                }
                if is_common_value_flag(&lower) {
                    i += 2;
                    continue;
                }
            }
        }
        out.push(raw_args[i].clone());
        i += 1;
    }
    out
}

/// Strip universal common parameters from evaluated args and return parsed `CommonParams`.
pub fn extract_common_eval_args(args: &[EvalArg]) -> Result<(Vec<EvalArg>, CommonParams), String> {
    let mut cleaned = Vec::with_capacity(args.len());
    let mut common = CommonParams::default();
    let mut i = 0;
    while i < args.len() {
        if let Some(a) = args[i].as_str() {
            if a.starts_with('-') {
                if let Some((flag, val)) = parse_colon_common_flag(&a) {
                    let fl = flag.to_ascii_lowercase();
                    if matches!(fl.as_str(), "-erroraction" | "-ea") {
                        common.error_action = Some(
                            ErrorActionMode::parse(val)
                                .ok_or_else(|| format!("invalid -ErrorAction '{}'", val))?,
                        );
                    } else if matches!(fl.as_str(), "-errorvariable" | "-ev") {
                        common.error_variable = Some(val.to_string());
                    } else if matches!(fl.as_str(), "-outvariable" | "-ov") {
                        common.out_variable = Some(val.to_string());
                    }
                    i += 1;
                    continue;
                }
                let lower = a.to_ascii_lowercase();
                if is_common_switch_flag(&lower) {
                    i += 1;
                    continue;
                }
                if is_common_value_flag(&lower) && i + 1 < args.len() {
                    if matches!(lower.as_str(), "-erroraction" | "-ea") {
                        let val = args[i + 1].as_str().unwrap_or_default();
                        common.error_action = Some(
                            ErrorActionMode::parse(&val)
                                .ok_or_else(|| format!("invalid -ErrorAction '{}'", val))?,
                        );
                    } else if matches!(lower.as_str(), "-errorvariable" | "-ev") {
                        let val = args[i + 1].as_str().unwrap_or_default();
                        common.error_variable = Some(val);
                    } else if matches!(lower.as_str(), "-outvariable" | "-ov") {
                        let val = args[i + 1].as_str().unwrap_or_default();
                        common.out_variable = Some(val);
                    }
                    i += 2;
                    continue;
                }
            }
        }
        cleaned.push(args[i].clone());
        i += 1;
    }
    Ok((cleaned, common))
}

/// Static preflight check using raw flag names validated against the single-source
/// `metadata::CMDLET_SPECS` registry (eliminates preflight/metadata drift).
pub fn preflight_builtin(
    kind: BuiltinKind,
    invoker_name: &str,
    raw_args: &[Option<String>],
) -> Result<(), String> {
    let stripped = strip_common_raw_flags(raw_args);
    metadata::spec_for(kind).validate_raw_args(invoker_name, &stripped)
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
        | BuiltinKind::WriteHost
        | BuiltinKind::WriteWarning
        | BuiltinKind::WriteError
        | BuiltinKind::WriteVerbose
        | BuiltinKind::WriteDebug
        | BuiltinKind::WriteInformation
        | BuiltinKind::OutNull
        | BuiltinKind::OutString
        | BuiltinKind::ClearHost
        | BuiltinKind::JoinString
        | BuiltinKind::GetAlias
        | BuiltinKind::NewGuid
        | BuiltinKind::SetStrictMode => core::run(kind, args, ctx),
        BuiltinKind::RefreshEnv
        | BuiltinKind::GetCommand
        | BuiltinKind::InvokeExpression
        | BuiltinKind::StartProcess
        | BuiltinKind::InvokeRestMethod
        | BuiltinKind::InvokeWebRequest
        | BuiltinKind::GetVariable
        | BuiltinKind::SetVariable
        | BuiltinKind::RemoveVariable
        | BuiltinKind::ClearVariable
        | BuiltinKind::NewObject => {
            unreachable!("handled directly by Executor")
        }
        BuiltinKind::GetContent
        | BuiltinKind::SetContent
        | BuiltinKind::AddContent
        | BuiltinKind::ClearContent
        | BuiltinKind::OutFile => content::run(kind, args, ctx),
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
        BuiltinKind::GetProcess
        | BuiltinKind::StopProcess
        | BuiltinKind::GetNetTcpConnection
        | BuiltinKind::TestNetConnection
        | BuiltinKind::ResolveDnsName
        | BuiltinKind::GetPSDrive
        | BuiltinKind::GetCimInstance => system::run(kind, args, ctx),
        BuiltinKind::GetClipboard | BuiltinKind::SetClipboard => clipboard::run(kind, args, ctx),
        BuiltinKind::CompressArchive | BuiltinKind::ExpandArchive => archive::run(kind, args, ctx),
        BuiltinKind::FormatTable
        | BuiltinKind::FormatList
        | BuiltinKind::GetMember
        | BuiltinKind::CompareObject
        | BuiltinKind::GetUnique => format::run(kind, args, ctx, runner),
        BuiltinKind::GetItemProperty | BuiltinKind::GetItemPropertyValue => {
            registry::run_item_property(kind, args, ctx.cwd)
        }
        BuiltinKind::SetItem
        | BuiltinKind::SetItemProperty
        | BuiltinKind::NewItemProperty
        | BuiltinKind::RemoveItemProperty => {
            unreachable!("item property writers are dispatched by Executor")
        }
        BuiltinKind::GetService
        | BuiltinKind::StartService
        | BuiltinKind::StopService
        | BuiltinKind::RestartService => system::run(kind, args, ctx),
        BuiltinKind::ImportCsv | BuiltinKind::ExportCsv => utility::run(kind, args, ctx, runner),
        BuiltinKind::GetRandom => compat::run_get_random(args, ctx),
        BuiltinKind::TestJson => compat::run_test_json(args, ctx),
        BuiltinKind::NewTemporaryFile => compat::run_new_temporary_file(),
        BuiltinKind::NewTimeSpan => compat::run_new_timespan(args),
        BuiltinKind::ConvertPath => compat::run_convert_path(args, ctx),
        BuiltinKind::WaitProcess => system::run(kind, args, ctx),
        BuiltinKind::SetAlias | BuiltinKind::NewAlias | BuiltinKind::RemoveAlias => {
            unreachable!("alias cmdlets are dispatched by Executor")
        }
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

pub fn has_wildcard(raw: &str) -> bool {
    raw.contains('*') || raw.contains('?')
}

/// Expand PowerShell `*` / `?` wildcards in any path segment (both leaf like `*.toml`
/// and parent directories like `crates/*/Cargo.toml`). Returns deterministically sorted
/// matches without trailing verbatim prefixes.
pub fn expand_wildcard_paths(cwd: &Path, raw: &str, force: bool) -> Vec<PathBuf> {
    use std::path::Component;

    let home_owned = user_home_dir().map(|p| p.to_string_lossy().into_owned());
    let expanded = expand_tilde_with_home(raw, home_owned.as_deref());
    let dirs_only = expanded.ends_with('/') || expanded.ends_with('\\');
    let raw_path = Path::new(&expanded);

    let mut current: Vec<PathBuf> = Vec::new();
    let mut rest_start = Vec::new();
    let mut comps = raw_path.components().peekable();

    if raw_path.is_absolute() {
        let mut root = PathBuf::new();
        while let Some(c) = comps.peek().copied() {
            match c {
                Component::Prefix(_) | Component::RootDir => {
                    root.push(c.as_os_str());
                    comps.next();
                }
                _ => break,
            }
        }
        current.push(root);
    } else {
        current.push(cwd.to_path_buf());
    }
    rest_start.extend(comps);

    for comp in rest_start {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                for p in &mut current {
                    p.push("..");
                }
            }
            Component::Normal(os_seg) => {
                let seg = os_seg.to_string_lossy();
                if has_wildcard(&seg) {
                    let mut next = Vec::new();
                    for base in &current {
                        let Ok(rd) = std::fs::read_dir(base) else {
                            continue;
                        };
                        for entry in rd.flatten() {
                            let path = entry.path();
                            if !force && crate::platform::is_hidden_or_system(&path) {
                                continue;
                            }
                            let name = entry.file_name().to_string_lossy().into_owned();
                            if wildcard_match(&seg, &name) {
                                next.push(strip_verbatim_prefix(&path));
                            }
                        }
                    }
                    current = next;
                    if current.is_empty() {
                        break;
                    }
                } else {
                    for p in &mut current {
                        p.push(os_seg);
                    }
                }
            }
            Component::Prefix(_) | Component::RootDir => {}
        }
    }

    current.retain(|p| p.exists() && (!dirs_only || p.is_dir()));
    current.sort_by_key(|p| p.to_string_lossy().to_lowercase());
    current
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

/// Case-insensitive wildcard matcher (`*` / `?`, backtick escapes the next character).
pub fn wildcard_match(pattern: &str, text: &str) -> bool {
    wildcard_match_case(pattern, text, false)
}

pub fn wildcard_match_case(pattern: &str, text: &str, case_sensitive: bool) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        return wildcard_match_bytes(pattern.as_bytes(), text.as_bytes(), case_sensitive);
    }
    wildcard_match_unicode(pattern, text, case_sensitive)
}

enum WildAtom<T> {
    Lit(T),
    Any,
    Star,
}

/// PowerShell wildcard atom. A backtick escapes the next character, including `*`, `?`, and `` ` ``.
/// A trailing backtick is a literal backtick.
fn byte_atom(pattern: &[u8], pi: usize) -> Option<(WildAtom<u8>, usize)> {
    if pi >= pattern.len() {
        return None;
    }
    if pattern[pi] == b'`' {
        return if pi + 1 < pattern.len() {
            Some((WildAtom::Lit(pattern[pi + 1]), pi + 2))
        } else {
            Some((WildAtom::Lit(b'`'), pi + 1))
        };
    }
    match pattern[pi] {
        b'*' => Some((WildAtom::Star, pi + 1)),
        b'?' => Some((WildAtom::Any, pi + 1)),
        c => Some((WildAtom::Lit(c), pi + 1)),
    }
}

fn char_atom(pattern: &[char], pi: usize) -> Option<(WildAtom<char>, usize)> {
    if pi >= pattern.len() {
        return None;
    }
    if pattern[pi] == '`' {
        return if pi + 1 < pattern.len() {
            Some((WildAtom::Lit(pattern[pi + 1]), pi + 2))
        } else {
            Some((WildAtom::Lit('`'), pi + 1))
        };
    }
    match pattern[pi] {
        '*' => Some((WildAtom::Star, pi + 1)),
        '?' => Some((WildAtom::Any, pi + 1)),
        c => Some((WildAtom::Lit(c), pi + 1)),
    }
}

fn wildcard_match_bytes(pattern: &[u8], text: &[u8], case_sensitive: bool) -> bool {
    let eq = |a: u8, b: u8| {
        if case_sensitive {
            a == b
        } else {
            a.to_ascii_lowercase() == b.to_ascii_lowercase()
        }
    };
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_idx: Option<usize> = None;
    let mut match_idx: usize = 0;

    while ti < text.len() {
        let mut matched = false;
        if let Some((atom, next)) = byte_atom(pattern, pi) {
            match atom {
                WildAtom::Any => {
                    pi = next;
                    ti += 1;
                    matched = true;
                }
                WildAtom::Lit(c) if eq(c, text[ti]) => {
                    pi = next;
                    ti += 1;
                    matched = true;
                }
                WildAtom::Star => {
                    star_idx = Some(next);
                    match_idx = ti;
                    pi = next;
                    matched = true;
                }
                WildAtom::Lit(_) => {}
            }
        }
        if matched {
            continue;
        }
        if let Some(s) = star_idx {
            pi = s;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }

    while let Some((WildAtom::Star, next)) = byte_atom(pattern, pi) {
        pi = next;
    }

    pi >= pattern.len()
}

fn wildcard_match_unicode(pattern: &str, text: &str, case_sensitive: bool) -> bool {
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
        let mut matched = false;
        if let Some((atom, next)) = char_atom(&p, pi) {
            match atom {
                WildAtom::Any => {
                    pi = next;
                    ti += 1;
                    matched = true;
                }
                WildAtom::Lit(c) if c == t[ti] => {
                    pi = next;
                    ti += 1;
                    matched = true;
                }
                WildAtom::Star => {
                    star_idx = Some(next);
                    match_idx = ti;
                    pi = next;
                    matched = true;
                }
                WildAtom::Lit(_) => {}
            }
        }
        if matched {
            continue;
        }
        if let Some(s) = star_idx {
            pi = s;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }

    while let Some((WildAtom::Star, next)) = char_atom(&p, pi) {
        pi = next;
    }

    pi >= p.len()
}

pub fn is_param(arg: &str, names: &[&str]) -> bool {
    if !arg.starts_with('-') {
        return false;
    }
    let lower = arg.to_ascii_lowercase();
    names.iter().any(|n| lower == *n)
}

/// PowerShell parameter prefix disambiguation:
/// 1. Exact case-insensitive match always wins.
/// 2. Otherwise, if `arg` starts with `-` and has length >= 3 (e.g. `-rec`, `-enc`, `-auto`),
///    returns the unique candidate starting with `arg` (case-insensitive).
pub fn resolve_flag<'a>(arg: &str, candidates: &[&'a str]) -> Option<&'a str> {
    if !arg.starts_with('-') {
        return None;
    }
    let lower = arg.to_ascii_lowercase();
    if let Some(&exact) = candidates.iter().find(|c| c.eq_ignore_ascii_case(&lower)) {
        return Some(exact);
    }
    if lower.len() < 3 {
        return None;
    }
    let mut matched: Option<&'a str> = None;
    for &c in candidates {
        if c.to_ascii_lowercase().starts_with(&lower) {
            if matched.is_some() {
                return None; // ambiguous prefix
            }
            matched = Some(c);
        }
    }
    matched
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

#[cfg(test)]
mod wildcard_tests {
    use super::{wildcard_match, wildcard_match_case};

    #[test]
    fn backtick_escapes_like_powershell() {
        assert!(!wildcard_match("abc`def", "abc`def"));
        assert!(wildcard_match("abc``def", "abc`def"));
        assert!(wildcard_match("abc`def", "abcdef"));
        assert!(wildcard_match("abc````def", "abc``def"));
        assert!(wildcard_match("a`*b", "a*b"));
        assert!(!wildcard_match("a`*b", "axb"));
        assert!(wildcard_match("a`?b", "a?b"));
        assert!(!wildcard_match("a`?b", "axb"));
        assert!(wildcard_match("abc`", "abc`"));
        assert!(wildcard_match("`*", "*"));
        assert!(!wildcard_match("`*", "x"));
        assert!(wildcard_match("a`[b", "a[b"));
        assert!(wildcard_match("file``name.txt", "file`name.txt"));
        assert!(wildcard_match("a*", "abc"));
        assert!(wildcard_match("a?c", "abc"));
        assert!(wildcard_match("*a*", "xxayy"));
        assert!(wildcard_match("", ""));
        assert!(wildcard_match("*", ""));
        assert!(!wildcard_match("?", ""));
        assert!(wildcard_match("a*c", "abbc"));
        assert!(wildcard_match("a*`*c", "ab*c"));
        assert!(!wildcard_match("a*`*c", "abxc"));
        assert!(wildcard_match("abc", "ABC"));
        assert!(!wildcard_match_case("abc", "ABC", true));
        assert!(wildcard_match("测`*试", "测*试"));
        assert!(!wildcard_match("测`*试", "测x试"));
        assert!(wildcard_match("é*", "école"));
    }
}
