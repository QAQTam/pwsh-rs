mod expr;
mod ops;
mod pipeline;
mod preflight;
mod scope;
mod stmt;

pub use scope::ScopeFrame;

use crate::ast::*;
use crate::builtins::core::SessionAliasMap;
use crate::builtins::{EvalArg, ScriptBlockRunner};
use crate::coreutils::CoreutilsBridge;
use crate::native_args;
use crate::output::OutDefaultFormatter;
use crate::platform;
use crate::style;
use crate::value::Value;
use std::collections::{HashMap, HashSet};
use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArgOrigin {
    Normal,
    UnquotedWord,
    Verbatim,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecOutcome {
    Completed(i32),
    Fallback(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LoopSignal {
    None,
    Break,
    Continue,
}

const MAX_REGEX_CACHE: usize = 1000;
const MAX_CALL_DEPTH: usize = 1024;
const MAX_UTF16_CACHE: usize = 8;
const UTF16_CACHE_MIN_BYTES: usize = 64;

pub struct Executor {
    cwd: PathBuf,
    dir_stack: Vec<PathBuf>,
    /// Case-preserving env map keyed by uppercase env name (Windows convention).
    env_map: HashMap<String, (String, String)>,
    /// Layered PowerShell variable scope stack (`scopes[0]` is Global).
    pub(crate) scopes: Vec<ScopeFrame>,
    /// Parent variables captured for `$using:var` inside `ForEach-Object -Parallel`.
    using_vars: HashMap<String, Value>,
    /// User-defined functions keyed by lowercase name (Arc avoids cloning AST on recursion).
    functions: HashMap<String, Arc<FunctionDef>>,
    /// Function names discovered during static preflight of the current script.
    preflight_fns: HashSet<String>,
    /// Session aliases from Set-Alias / New-Alias. `definition: None` hides a built-in alias.
    session_aliases: SessionAliasMap,
    /// Aliases discovered while preflighting the current script, layered over `session_aliases`.
    preflight_aliases: SessionAliasMap,
    /// Compiled regex cache keyed by option flags then pattern string (matches PS7 ParserOps.NewRegex).
    regex_cache: HashMap<u8, HashMap<String, regex::Regex>>,
    /// Bounded UTF-16 code-unit cache for non-ASCII string variables so `$s[$i]` and `$s.Length` are O(1).
    utf16_cache: HashMap<String, (usize, usize, Vec<u16>)>,
    /// Current script/function call nesting depth (guards against stack overflow).
    call_depth: usize,
    /// `$MyInvocation` stack. Empty means top-level `-Command` / script scope.
    invocation_stack: Vec<InvocationFrame>,
    /// `$?`
    last_success: bool,
    /// `$LASTEXITCODE`
    last_exit_code: Option<i32>,
    /// Set by `exit [code]`
    explicit_exit: Option<i32>,
    /// Set by terminating errors (e.g. `$ErrorActionPreference = 'Stop'`)
    terminated: bool,
    /// Last error text captured when a terminating error occurs
    last_error_msg: Option<String>,
    /// Active stderr capture sink when executing inside `2>` / `*>` redirection.
    captured_err: Option<Vec<u8>>,
    /// Active `-ErrorVariable` collection sinks across nested command/function calls.
    active_error_sinks: Vec<Vec<Value>>,
    /// Tracks whether the current element is downstream of a pipe (`idx > 0`).
    in_pipeline_consumer: bool,
    /// Set by `return [expr]` inside a function or script
    return_signal: bool,
    /// Set by `throw [expr]` until caught by `try { ... } catch { ... }`
    thrown: Option<Value>,
    /// Active `catch` block error stack (for bare `throw;` rethrow).
    catch_error_stack: Vec<Value>,
    /// Depth of active `try { ... }` blocks (suppresses stderr for caught terminating errors)
    try_depth: usize,
    /// Recent errors stack (`$Error`, newest at index 0)
    error_stack: Vec<Value>,
    /// Loop control flow signal
    loop_signal: LoopSignal,
    /// Top-level Out-Default formatter that coalesces consecutive same-type objects.
    out_formatter: OutDefaultFormatter,
    out_buffer: Vec<u8>,
    /// Lazy bridge to microsoft/coreutils multi-call binary (70+ GNU utilities).
    coreutils: CoreutilsBridge,
}

impl Default for Executor {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone)]
pub(super) struct InvocationFrame {
    pub name: String,
    pub invocation_name: String,
    pub command_type: &'static str,
}

pub(super) enum AliasExpand {
    Unchanged,
    Redirect(String),
    Hidden,
    /// Alias target is dynamic; skip static command validation.
    Unchecked,
}

impl Executor {
    pub fn new() -> Self {
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let mut env_map = HashMap::new();
        for (k, v) in env::vars() {
            env_map.insert(k.to_ascii_uppercase(), (k, v));
        }
        Self {
            cwd,
            dir_stack: Vec::new(),
            env_map,
            scopes: vec![ScopeFrame::new_script()],
            using_vars: HashMap::new(),
            functions: HashMap::new(),
            preflight_fns: HashSet::new(),
            session_aliases: SessionAliasMap::new(),
            preflight_aliases: SessionAliasMap::new(),
            regex_cache: HashMap::new(),
            utf16_cache: HashMap::new(),
            call_depth: 0,
            invocation_stack: Vec::new(),
            last_success: true,
            last_exit_code: None,
            explicit_exit: None,
            terminated: false,
            last_error_msg: None,
            captured_err: None,
            active_error_sinks: Vec::new(),
            in_pipeline_consumer: false,
            return_signal: false,
            thrown: None,
            catch_error_stack: Vec::new(),
            try_depth: 0,
            error_stack: Vec::new(),
            loop_signal: LoopSignal::None,
            out_formatter: OutDefaultFormatter::with_color(style::stdout_color_enabled()),
            out_buffer: Vec::new(),
            coreutils: CoreutilsBridge::new(),
        }
    }

    pub fn last_success(&self) -> bool {
        self.last_success
    }

    pub fn cwd(&self) -> &std::path::Path {
        &self.cwd
    }

    pub fn take_explicit_exit(&mut self) -> Option<i32> {
        self.explicit_exit.take()
    }

    pub fn env_overrides(&self) -> HashMap<String, Option<String>> {
        self.env_map
            .values()
            .map(|(k, v)| (k.clone(), Some(v.clone())))
            .collect()
    }

    pub fn refresh_env_from_registry(&mut self) -> Result<platform::RefreshStats, String> {
        platform::refresh_env_from_registry(&mut self.env_map)
    }

    pub(super) fn path_env(&self) -> Option<&str> {
        self.env_map.get("PATH").map(|(_, v)| v.as_str())
    }

    pub(super) fn expand_alias(&self, name: &str, preflight: bool) -> AliasExpand {
        let mut current = name.to_string();
        let mut seen = HashSet::new();
        let mut changed = false;
        for _ in 0..8 {
            let key = current.to_ascii_lowercase();
            if !seen.insert(key.clone()) {
                break;
            }
            let entry = if preflight {
                self.preflight_aliases
                    .get(&key)
                    .or_else(|| self.session_aliases.get(&key))
            } else {
                self.session_aliases.get(&key)
            };
            match entry {
                Some(alias) => match &alias.definition {
                    Some(def) if def.is_empty() => return AliasExpand::Unchecked,
                    Some(def) => {
                        current = def.clone();
                        changed = true;
                    }
                    None => return AliasExpand::Hidden,
                },
                None => break,
            }
        }
        if changed {
            AliasExpand::Redirect(current)
        } else {
            AliasExpand::Unchanged
        }
    }

    pub(super) fn home_dir(&self) -> Option<String> {
        #[cfg(windows)]
        {
            self.env_map
                .get("USERPROFILE")
                .or_else(|| self.env_map.get("HOME"))
                .map(|(_, v)| v.clone())
                .filter(|v| !v.is_empty())
        }
        #[cfg(not(windows))]
        {
            self.env_map
                .get("HOME")
                .map(|(_, v)| v.clone())
                .filter(|v| !v.is_empty())
        }
    }

    pub(super) fn error_action_is_stop(&self) -> bool {
        self.resolve_raw_var(VarScope::Unqualified, "erroractionpreference")
            .is_some_and(|v| v.to_ps_string().eq_ignore_ascii_case("stop"))
    }

    pub(super) fn native_use_error_action_preference(&self) -> bool {
        self.resolve_raw_var(
            VarScope::Unqualified,
            "psnativecommanduseerroractionpreference",
        )
        .is_some_and(|v| v.is_truthy())
    }

    pub(super) fn native_argument_passing_style(&self) -> native_args::ArgumentStyle {
        let raw = self
            .resolve_raw_var(VarScope::Unqualified, "psnativecommandargumentpassing")
            .map(|v| v.to_ps_string());
        native_args::ArgumentStyle::from_preference(raw.as_deref())
    }

    pub fn set_script_path(&mut self, script_path: &std::path::Path) {
        let abs = if script_path.is_absolute() {
            script_path.to_path_buf()
        } else {
            self.cwd.join(script_path)
        };
        let clean =
            crate::builtins::strip_verbatim_prefix(&std::fs::canonicalize(&abs).unwrap_or(abs));
        let root = clean
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.insert_top_raw("psscriptroot", Value::String(root));
        self.insert_top_raw(
            "pscommandpath",
            Value::String(clean.to_string_lossy().into_owned()),
        );
    }

    pub(super) fn record_error(&mut self, err: Value) {
        for sink in &mut self.active_error_sinks {
            sink.push(err.clone());
        }
        self.error_stack.insert(0, err);
        if self.error_stack.len() > 256 {
            self.error_stack.truncate(256);
        }
    }

    pub fn execute_script(&mut self, script: &Script) -> ExecOutcome {
        self.execute_script_with_args(script, &[])
    }

    pub fn execute_script_with_args(
        &mut self,
        script: &Script,
        raw_args: &[String],
    ) -> ExecOutcome {
        self.terminated = false;
        self.last_error_msg = None;
        self.return_signal = false;
        self.thrown = None;
        self.preflight_fns.clear();
        self.preflight_aliases.clear();
        if let Err(reason) = self.preflight_script(script) {
            return ExecOutcome::Fallback(reason);
        }

        // Bind top-level script `param(...)` and `$args` if present
        let eval_args: Vec<EvalArg> = raw_args
            .iter()
            .map(|s| EvalArg::Value(Value::String(s.clone())))
            .collect();
        let start_idx = if let Some(Statement::Param(params)) = script.statements.first() {
            if let Err(reason) = self.bind_params(params, &eval_args, &[], false, false, None) {
                return ExecOutcome::Fallback(reason);
            }
            if self.thrown.is_some() {
                let err_val = self.thrown.take().unwrap();
                let msg = err_val.get_property("Message").to_ps_string();
                let line = format!("Exception: {}\n", msg);
                let _ = io::stderr().write_all(line.as_bytes());
                self.last_success = false;
                return ExecOutcome::Completed(1);
            }
            1
        } else {
            self.insert_top_raw(
                "args",
                Value::Array(raw_args.iter().cloned().map(Value::String).collect()),
            );
            0
        };

        let mut sink = Vec::new();
        if let Err(reason) =
            self.exec_statements(&script.statements[start_idx..], Some(&mut sink), true)
        {
            return ExecOutcome::Fallback(reason);
        }

        self.flush_top_level_output();

        if let Some(err_val) = self.thrown.take() {
            let msg = err_val.get_property("Message").to_ps_string();
            let line = format!("Exception: {}\n", msg);
            let _ = io::stderr().write_all(line.as_bytes());
            self.last_success = false;
            return ExecOutcome::Completed(1);
        }

        if let Some(code) = self.explicit_exit {
            return ExecOutcome::Completed(code);
        }

        let final_code = if self.last_success && !self.terminated {
            0
        } else {
            1
        };
        ExecOutcome::Completed(final_code)
    }

    pub(super) fn flush_top_level_output(&mut self) {
        self.out_formatter.finish(&mut self.out_buffer);
        if !self.out_buffer.is_empty() {
            let _ = io::stdout().write_all(&self.out_buffer);
            let _ = io::stdout().flush();
            self.out_buffer.clear();
        }
    }

    pub(super) fn eval_match_evaluator(
        &mut self,
        block: &Script,
        match_obj: &Value,
    ) -> Result<Vec<Value>, String> {
        self.call_script_block(block, &[EvalArg::Value(match_obj.clone())], &[])
    }

    pub(super) fn get_or_compile_regex(
        &mut self,
        pattern: &str,
        case_insensitive: bool,
        multi_line: bool,
        dot_matches_new_line: bool,
        ignore_whitespace: bool,
    ) -> Result<regex::Regex, regex::Error> {
        let flags = (u8::from(case_insensitive))
            | (u8::from(multi_line) << 1)
            | (u8::from(dot_matches_new_line) << 2)
            | (u8::from(ignore_whitespace) << 3);
        let sub = self.regex_cache.entry(flags).or_default();
        if let Some(re) = sub.get(pattern) {
            return Ok(re.clone());
        }
        if sub.len() >= MAX_REGEX_CACHE {
            sub.clear();
        }
        let re = regex::RegexBuilder::new(pattern)
            .case_insensitive(case_insensitive)
            .multi_line(multi_line)
            .dot_matches_new_line(dot_matches_new_line)
            .ignore_whitespace(ignore_whitespace)
            .build()?;
        sub.insert(pattern.to_string(), re.clone());
        Ok(re)
    }

    pub(super) fn new_parallel_worker(
        cwd: PathBuf,
        env_map: HashMap<String, (String, String)>,
        using_vars: HashMap<String, Value>,
        functions: HashMap<String, Arc<FunctionDef>>,
    ) -> Self {
        Self {
            cwd,
            dir_stack: Vec::new(),
            env_map,
            scopes: vec![ScopeFrame::new_script()],
            using_vars,
            functions,
            preflight_fns: HashSet::new(),
            session_aliases: SessionAliasMap::new(),
            preflight_aliases: SessionAliasMap::new(),
            regex_cache: HashMap::new(),
            utf16_cache: HashMap::new(),
            call_depth: 0,
            invocation_stack: Vec::new(),
            last_success: true,
            last_exit_code: None,
            explicit_exit: None,
            terminated: false,
            last_error_msg: None,
            captured_err: None,
            active_error_sinks: Vec::new(),
            in_pipeline_consumer: false,
            return_signal: false,
            thrown: None,
            catch_error_stack: Vec::new(),
            try_depth: 0,
            error_stack: Vec::new(),
            loop_signal: LoopSignal::None,
            out_formatter: OutDefaultFormatter::new(),
            out_buffer: Vec::new(),
            coreutils: CoreutilsBridge::new(),
        }
    }
}

impl ScriptBlockRunner for Executor {
    fn eval_block_with_item(&mut self, block: &Script, item: &Value) -> Result<Vec<Value>, String> {
        let prev_under = self.insert_top_raw("_", item.clone());
        let mut out = Vec::new();
        let res = self.exec_statements(&block.statements, Some(&mut out), false);
        self.restore_top_raw("_", prev_under);
        res?;
        Ok(out)
    }

    fn run_parallel(
        &mut self,
        block: &Script,
        items: &[Value],
        throttle: usize,
    ) -> Result<Vec<Value>, String> {
        use std::sync::Mutex;

        if items.is_empty() {
            return Ok(Vec::new());
        }

        let worker_count = throttle.max(1).min(items.len());
        let next_idx = Mutex::new(0usize);
        let collected: Mutex<Vec<Vec<Value>>> = Mutex::new(vec![Vec::new(); items.len()]);
        let first_err: Mutex<Option<String>> = Mutex::new(None);

        let base_cwd = &self.cwd;
        let base_env = &self.env_map;
        let base_vars = self.visible_vars_snapshot();
        let base_fns = &self.functions;

        std::thread::scope(|s| {
            for _ in 0..worker_count {
                s.spawn(|| {
                    loop {
                        if first_err.lock().unwrap().is_some() {
                            break;
                        }
                        let idx = {
                            let mut guard = next_idx.lock().unwrap();
                            let cur = *guard;
                            if cur >= items.len() {
                                break;
                            }
                            *guard += 1;
                            cur
                        };

                        let mut worker = Executor::new_parallel_worker(
                            base_cwd.clone(),
                            base_env.clone(),
                            base_vars.clone(),
                            base_fns.clone(),
                        );
                        match worker.eval_block_with_item(block, &items[idx]) {
                            Ok(vals) => {
                                collected.lock().unwrap()[idx] = vals;
                            }
                            Err(e) => {
                                let mut err_guard = first_err.lock().unwrap();
                                if err_guard.is_none() {
                                    *err_guard = Some(e);
                                }
                                break;
                            }
                        }
                    }
                });
            }
        });

        if let Some(err) = first_err.into_inner().unwrap() {
            return Err(err);
        }

        let mut out = Vec::new();
        for chunk in collected.into_inner().unwrap() {
            out.extend(chunk);
        }
        Ok(out)
    }

    fn set_var(&mut self, name: &str, value: Value) {
        self.set_var_scoped(VarScope::Unqualified, name, value);
    }
}
