pub mod archive;
pub mod clipboard;
pub mod content;
pub mod core;
pub mod format;
pub mod fs;
pub mod json;
pub mod pipeline;
pub mod registry;
pub mod search;
pub mod system;
pub mod utility;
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
    // QAQHarness compatibility (Batch 5)
    SetStrictMode,
    GetPSDrive,
    GetCimInstance,
}

/// Resolve built-in name or standard PowerShell alias (case-insensitive).
pub fn resolve_builtin(name: &str) -> Option<BuiltinKind> {
    match name.to_ascii_lowercase().as_str() {
        // Core
        "write-output" | "echo" | "write" => Some(BuiltinKind::WriteOutput),
        "write-host" => Some(BuiltinKind::WriteHost),
        "write-warning" => Some(BuiltinKind::WriteWarning),
        "write-error" => Some(BuiltinKind::WriteError),
        "write-verbose" => Some(BuiltinKind::WriteVerbose),
        "write-debug" => Some(BuiltinKind::WriteDebug),
        "write-information" => Some(BuiltinKind::WriteInformation),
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
        "out-file" => Some(BuiltinKind::OutFile),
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
        // System & Network (Batch 1)
        "get-process" | "ps" | "gps" => Some(BuiltinKind::GetProcess),
        "stop-process" | "kill" | "spps" => Some(BuiltinKind::StopProcess),
        "get-nettcpconnection" => Some(BuiltinKind::GetNetTcpConnection),
        "start-process" | "start" | "saps" => Some(BuiltinKind::StartProcess),
        // Web, Clipboard & Archive (Batch 3 — no curl/wget aliases per PS 7 rules)
        "invoke-restmethod" | "irm" => Some(BuiltinKind::InvokeRestMethod),
        "invoke-webrequest" | "iwr" => Some(BuiltinKind::InvokeWebRequest),
        "get-clipboard" | "gcb" => Some(BuiltinKind::GetClipboard),
        "set-clipboard" | "scb" => Some(BuiltinKind::SetClipboard),
        "compress-archive" => Some(BuiltinKind::CompressArchive),
        "expand-archive" => Some(BuiltinKind::ExpandArchive),
        // Format, Reflection, Variables, Registry & Net Diagnostics (Batch 4)
        "format-table" | "ft" => Some(BuiltinKind::FormatTable),
        "format-list" | "fl" => Some(BuiltinKind::FormatList),
        "get-member" | "gm" => Some(BuiltinKind::GetMember),
        "compare-object" | "diff" | "compare" => Some(BuiltinKind::CompareObject),
        "get-unique" | "gu" => Some(BuiltinKind::GetUnique),
        "get-variable" | "gv" => Some(BuiltinKind::GetVariable),
        "set-variable" | "sv" => Some(BuiltinKind::SetVariable),
        "remove-variable" | "rv" => Some(BuiltinKind::RemoveVariable),
        "clear-variable" | "clv" => Some(BuiltinKind::ClearVariable),
        "new-object" => Some(BuiltinKind::NewObject),
        "test-netconnection" | "tnc" => Some(BuiltinKind::TestNetConnection),
        "resolve-dnsname" => Some(BuiltinKind::ResolveDnsName),
        "get-itemproperty" | "gp" => Some(BuiltinKind::GetItemProperty),
        "get-itempropertyvalue" | "gpv" => Some(BuiltinKind::GetItemPropertyValue),
        // QAQHarness compatibility (Batch 5)
        "set-strictmode" => Some(BuiltinKind::SetStrictMode),
        "get-psdrive" | "gdr" => Some(BuiltinKind::GetPSDrive),
        "get-ciminstance" | "gcim" => Some(BuiltinKind::GetCimInstance),
        _ => None,
    }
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

#[derive(Debug, Clone, Copy, Default)]
pub struct CommonParams {
    pub error_action: Option<ErrorActionMode>,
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

/// Static preflight check using raw flag names extracted from AST arguments.
pub fn preflight_builtin(
    kind: BuiltinKind,
    invoker_name: &str,
    raw_args: &[Option<String>],
) -> Result<(), String> {
    let stripped = strip_common_raw_flags(raw_args);
    let raw_args = stripped.as_slice();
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
        | BuiltinKind::JoinString
        | BuiltinKind::RefreshEnv
        | BuiltinKind::GetCommand
        | BuiltinKind::GetAlias
        | BuiltinKind::NewGuid
        | BuiltinKind::InvokeExpression
        | BuiltinKind::SetStrictMode => core::preflight(kind, raw_args),
        BuiltinKind::GetContent
        | BuiltinKind::SetContent
        | BuiltinKind::AddContent
        | BuiltinKind::ClearContent
        | BuiltinKind::OutFile => content::preflight(kind, raw_args),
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
        BuiltinKind::GetProcess
        | BuiltinKind::StopProcess
        | BuiltinKind::GetNetTcpConnection
        | BuiltinKind::TestNetConnection
        | BuiltinKind::ResolveDnsName
        | BuiltinKind::StartProcess
        | BuiltinKind::GetPSDrive
        | BuiltinKind::GetCimInstance => system::preflight(kind, raw_args),
        BuiltinKind::InvokeRestMethod | BuiltinKind::InvokeWebRequest => {
            web::preflight(kind, raw_args)
        }
        BuiltinKind::GetClipboard | BuiltinKind::SetClipboard => {
            clipboard::preflight(kind, raw_args)
        }
        BuiltinKind::CompressArchive | BuiltinKind::ExpandArchive => {
            archive::preflight(kind, raw_args)
        }
        BuiltinKind::FormatTable
        | BuiltinKind::FormatList
        | BuiltinKind::GetMember
        | BuiltinKind::CompareObject
        | BuiltinKind::GetUnique => format::preflight(kind, raw_args),
        BuiltinKind::GetItemProperty | BuiltinKind::GetItemPropertyValue => {
            registry::preflight(kind, raw_args)
        }
        BuiltinKind::GetVariable
        | BuiltinKind::SetVariable
        | BuiltinKind::RemoveVariable
        | BuiltinKind::ClearVariable
        | BuiltinKind::NewObject => Ok(()),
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
        | BuiltinKind::WriteHost
        | BuiltinKind::WriteWarning
        | BuiltinKind::WriteError
        | BuiltinKind::WriteVerbose
        | BuiltinKind::WriteDebug
        | BuiltinKind::WriteInformation
        | BuiltinKind::OutNull
        | BuiltinKind::OutString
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
