use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Stdio;

use regex::RegexBuilder;

use crate::ast::*;
use crate::builtins::{
    BuiltinContext, BuiltinKind, CommonParams, ErrorActionMode, EvalArg, ScriptBlockRunner,
    core as builtin_core, expand_tilde_with_home, extract_common_eval_args, preflight_builtin,
    resolve_builtin, resolve_path, run_builtin, registry as builtin_registry,
    system as builtin_system, web as builtin_web, wildcard_match_case,
};
use crate::coreutils::CoreutilsBridge;
use crate::dotnet::{self, DotNetCtx, DotNetError, InvokeResult};
use crate::i18n;
use crate::methods;
use crate::native_args::{self, NativeArg};
use crate::output::{OutDefaultFormatter, render_values_standalone};
use crate::parser::{ParseOutcome, parse_script};
use crate::platform;
use crate::proc_guard;
use crate::style;
use crate::value::{Value, flatten_into_stream, ps_compare, ps_equals};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArgOrigin {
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
enum LoopSignal {
    None,
    Break,
    Continue,
}

pub struct Executor {
    cwd: PathBuf,
    dir_stack: Vec<PathBuf>,
    /// Case-preserving env map keyed by uppercase env name (Windows convention).
    env_map: HashMap<String, (String, String)>,
    /// User variables keyed by lowercase name.
    vars: HashMap<String, Value>,
    /// Parent variables captured for `$using:var` inside `ForEach-Object -Parallel`.
    using_vars: HashMap<String, Value>,
    /// User-defined functions keyed by lowercase name.
    functions: HashMap<String, FunctionDef>,
    /// Function names discovered during static preflight of the current script.
    preflight_fns: HashSet<String>,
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
    /// Set by `return [expr]` inside a function or script
    return_signal: bool,
    /// Set by `throw [expr]` until caught by `try { ... } catch { ... }`
    thrown: Option<Value>,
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
            vars: HashMap::new(),
            using_vars: HashMap::new(),
            functions: HashMap::new(),
            preflight_fns: HashSet::new(),
            last_success: true,
            last_exit_code: None,
            explicit_exit: None,
            terminated: false,
            last_error_msg: None,
            return_signal: false,
            thrown: None,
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

    fn path_env(&self) -> Option<&str> {
        self.env_map.get("PATH").map(|(_, v)| v.as_str())
    }

    fn home_dir(&self) -> Option<String> {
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

    fn error_action_is_stop(&self) -> bool {
        self.vars
            .get("erroractionpreference")
            .is_some_and(|v| v.to_ps_string().eq_ignore_ascii_case("stop"))
    }

    fn native_use_error_action_preference(&self) -> bool {
        self.vars
            .get("psnativecommanduseerroractionpreference")
            .is_some_and(|v| v.is_truthy())
    }

    fn native_argument_passing_style(&self) -> native_args::ArgumentStyle {
        let raw = self
            .vars
            .get("psnativecommandargumentpassing")
            .map(|v| v.to_ps_string());
        native_args::ArgumentStyle::from_preference(raw.as_deref())
    }

    pub fn set_script_path(&mut self, script_path: &std::path::Path) {
        let abs = if script_path.is_absolute() {
            script_path.to_path_buf()
        } else {
            self.cwd.join(script_path)
        };
        let clean = crate::builtins::strip_verbatim_prefix(
            &std::fs::canonicalize(&abs).unwrap_or(abs),
        );
        let root = clean
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.vars
            .insert("psscriptroot".into(), Value::String(root));
        self.vars.insert(
            "pscommandpath".into(),
            Value::String(clean.to_string_lossy().into_owned()),
        );
    }

    fn record_error(&mut self, err: Value) {
        self.error_stack.insert(0, err);
        if self.error_stack.len() > 256 {
            self.error_stack.truncate(256);
        }
    }

    fn run_var_or_new_object_builtin(
        &mut self,
        kind: BuiltinKind,
        args: &[EvalArg],
    ) -> Result<crate::builtins::BuiltinResult, String> {
        use crate::builtins::{BuiltinResult, eol, resolve_flag};

        match kind {
            BuiltinKind::GetVariable => {
                const SWITCHES: &[&str] = &["-valueonly"];
                const VALUES: &[&str] = &["-name", "-scope", "-include", "-exclude"];
                let mut names: Vec<String> = Vec::new();
                let mut value_only = false;

                let mut i = 0;
                while i < args.len() {
                    if let Some(s) = args[i].as_str() {
                        if s.starts_with('-') {
                            if let Some(sw) = resolve_flag(&s, SWITCHES) {
                                if sw == "-valueonly" {
                                    value_only = true;
                                }
                                i += 1;
                                continue;
                            }
                            if let Some(vf) = resolve_flag(&s, VALUES) {
                                if i + 1 < args.len() {
                                    if vf == "-name" {
                                        if let Some(list) = args[i + 1].as_str_list() {
                                            names.extend(list);
                                        }
                                    }
                                    i += 2;
                                    continue;
                                }
                            }
                            return Err(format!("Get-Variable parameter '{}'", s));
                        }
                    }
                    if let Some(list) = args[i].as_str_list() {
                        names.extend(list);
                    }
                    i += 1;
                }

                let mut keys: Vec<String> = self.vars.keys().cloned().collect();
                keys.sort();
                let mut out = Vec::new();

                if names.is_empty() {
                    for k in keys {
                        if let Some(v) = self.vars.get(&k) {
                            if value_only {
                                out.push(v.clone());
                            } else {
                                out.push(Value::Object(vec![
                                    ("Name".into(), Value::String(k)),
                                    ("Value".into(), v.clone()),
                                ]));
                            }
                        }
                    }
                    return Ok(BuiltinResult::values(out));
                }

                for q in names {
                    let mut matched = false;
                    for k in &keys {
                        if wildcard_match_case(&q, k, false) {
                            matched = true;
                            if let Some(v) = self.vars.get(k) {
                                if value_only {
                                    out.push(v.clone());
                                } else {
                                    out.push(Value::Object(vec![
                                        ("Name".into(), Value::String(k.clone())),
                                        ("Value".into(), v.clone()),
                                    ]));
                                }
                            }
                        }
                    }
                    if !matched {
                        return Ok(BuiltinResult::error(format!(
                            "Get-Variable: Cannot find a variable with the name '{}'.{}",
                            q,
                            eol()
                        )));
                    }
                }
                Ok(BuiltinResult::values(out))
            }
            BuiltinKind::SetVariable => {
                const SWITCHES: &[&str] = &["-passthru", "-force"];
                const VALUES: &[&str] = &["-name", "-value", "-scope", "-description", "-option"];
                let mut name: Option<String> = None;
                let mut value: Value = Value::Null;
                let mut has_val = false;
                let mut pass_thru = false;

                let mut i = 0;
                while i < args.len() {
                    if let Some(s) = args[i].as_str() {
                        if s.starts_with('-') {
                            if let Some(sw) = resolve_flag(&s, SWITCHES) {
                                if sw == "-passthru" {
                                    pass_thru = true;
                                }
                                i += 1;
                                continue;
                            }
                            if let Some(vf) = resolve_flag(&s, VALUES) {
                                if i + 1 < args.len() {
                                    match vf {
                                        "-name" => name = args[i + 1].as_str(),
                                        "-value" => {
                                            has_val = true;
                                            value = match &args[i + 1] {
                                                EvalArg::Value(v) => v.clone(),
                                                EvalArg::List(vs) => Value::Array(vs.clone()),
                                                EvalArg::ScriptBlock(sb) => {
                                                    Value::ScriptBlock(sb.clone())
                                                }
                                            };
                                        }
                                        _ => {}
                                    }
                                    i += 2;
                                    continue;
                                }
                            }
                            return Err(format!("Set-Variable parameter '{}'", s));
                        }
                    }
                    if name.is_none() {
                        name = args[i].as_str();
                    } else if !has_val {
                        has_val = true;
                        value = match &args[i] {
                            EvalArg::Value(v) => v.clone(),
                            EvalArg::List(vs) => Value::Array(vs.clone()),
                            EvalArg::ScriptBlock(sb) => Value::ScriptBlock(sb.clone()),
                        };
                    }
                    i += 1;
                }

                let Some(n) = name else {
                    return Ok(BuiltinResult::error(format!(
                        "Set-Variable: missing required parameter -Name{}",
                        eol()
                    )));
                };
                self.vars.insert(n.to_ascii_lowercase(), value.clone());
                if pass_thru {
                    Ok(BuiltinResult::values(vec![Value::Object(vec![
                        ("Name".into(), Value::String(n)),
                        ("Value".into(), value),
                    ])]))
                } else {
                    Ok(BuiltinResult::empty(true))
                }
            }
            BuiltinKind::RemoveVariable => {
                const SWITCHES: &[&str] = &["-force"];
                const VALUES: &[&str] = &["-name", "-scope", "-include", "-exclude"];
                let mut names: Vec<String> = Vec::new();
                let mut i = 0;
                while i < args.len() {
                    if let Some(s) = args[i].as_str() {
                        if s.starts_with('-') {
                            if resolve_flag(&s, SWITCHES).is_some() {
                                i += 1;
                                continue;
                            }
                            if let Some(vf) = resolve_flag(&s, VALUES) {
                                if i + 1 < args.len() {
                                    if vf == "-name" {
                                        if let Some(list) = args[i + 1].as_str_list() {
                                            names.extend(list);
                                        }
                                    }
                                    i += 2;
                                    continue;
                                }
                            }
                            return Err(format!("Remove-Variable parameter '{}'", s));
                        }
                    }
                    if let Some(list) = args[i].as_str_list() {
                        names.extend(list);
                    }
                    i += 1;
                }
                for q in names {
                    let matching: Vec<String> = self
                        .vars
                        .keys()
                        .filter(|k| wildcard_match_case(&q, k, false))
                        .cloned()
                        .collect();
                    if matching.is_empty() {
                        return Ok(BuiltinResult::error(format!(
                            "Remove-Variable: Cannot find a variable with the name '{}'.{}",
                            q,
                            eol()
                        )));
                    }
                    for k in matching {
                        self.vars.remove(&k);
                    }
                }
                Ok(BuiltinResult::empty(true))
            }
            BuiltinKind::ClearVariable => {
                const SWITCHES: &[&str] = &["-force", "-passthru"];
                const VALUES: &[&str] = &["-name", "-scope", "-include", "-exclude"];
                let mut names: Vec<String> = Vec::new();
                let mut pass_thru = false;
                let mut i = 0;
                while i < args.len() {
                    if let Some(s) = args[i].as_str() {
                        if s.starts_with('-') {
                            if let Some(sw) = resolve_flag(&s, SWITCHES) {
                                if sw == "-passthru" {
                                    pass_thru = true;
                                }
                                i += 1;
                                continue;
                            }
                            if let Some(vf) = resolve_flag(&s, VALUES) {
                                if i + 1 < args.len() {
                                    if vf == "-name" {
                                        if let Some(list) = args[i + 1].as_str_list() {
                                            names.extend(list);
                                        }
                                    }
                                    i += 2;
                                    continue;
                                }
                            }
                            return Err(format!("Clear-Variable parameter '{}'", s));
                        }
                    }
                    if let Some(list) = args[i].as_str_list() {
                        names.extend(list);
                    }
                    i += 1;
                }
                let mut out = Vec::new();
                for q in names {
                    let matching: Vec<String> = self
                        .vars
                        .keys()
                        .filter(|k| wildcard_match_case(&q, k, false))
                        .cloned()
                        .collect();
                    if matching.is_empty() {
                        return Ok(BuiltinResult::error(format!(
                            "Clear-Variable: Cannot find a variable with the name '{}'.{}",
                            q,
                            eol()
                        )));
                    }
                    for k in matching {
                        self.vars.insert(k.clone(), Value::Null);
                        if pass_thru {
                            out.push(Value::Object(vec![
                                ("Name".into(), Value::String(k)),
                                ("Value".into(), Value::Null),
                            ]));
                        }
                    }
                }
                Ok(BuiltinResult::values(out))
            }
            BuiltinKind::NewObject => {
                const VALUES: &[&str] = &["-typename", "-argumentlist", "-property"];
                let mut type_name: Option<String> = None;
                let mut ctor_args: Vec<Value> = Vec::new();
                let mut props: Option<Vec<(String, Value)>> = None;

                let mut i = 0;
                while i < args.len() {
                    if let Some(s) = args[i].as_str() {
                        if s.starts_with('-') {
                            if let Some(vf) = resolve_flag(&s, VALUES) {
                                if i + 1 < args.len() {
                                    match vf {
                                        "-typename" => type_name = args[i + 1].as_str(),
                                        "-argumentlist" => match &args[i + 1] {
                                            EvalArg::Value(Value::Array(arr)) => {
                                                ctor_args.extend(arr.clone());
                                            }
                                            EvalArg::Value(v) => ctor_args.push(v.clone()),
                                            EvalArg::List(vs) => ctor_args.extend(vs.clone()),
                                            EvalArg::ScriptBlock(_) => {}
                                        },
                                        "-property" => {
                                            if let EvalArg::Value(
                                                Value::Hashtable(entries) | Value::Object(entries),
                                            ) = &args[i + 1]
                                            {
                                                props = Some(entries.clone());
                                            }
                                        }
                                        _ => {}
                                    }
                                    i += 2;
                                    continue;
                                }
                            }
                            return Err(format!("New-Object parameter '{}'", s));
                        }
                    }
                    if type_name.is_none() {
                        type_name = args[i].as_str();
                    } else if let EvalArg::Value(v) = &args[i] {
                        ctor_args.push(v.clone());
                    }
                    i += 1;
                }

                let Some(tn) = type_name else {
                    return Ok(BuiltinResult::error(format!(
                        "New-Object: missing required parameter -TypeName{}",
                        eol()
                    )));
                };
                let tl = tn.to_ascii_lowercase();
                if matches!(
                    tl.as_str(),
                    "psobject"
                        | "pscustomobject"
                        | "system.management.automation.psobject"
                        | "system.management.automation.pscustomobject"
                ) {
                    return Ok(BuiltinResult::values(vec![Value::Object(
                        props.unwrap_or_default(),
                    )]));
                }

                let ctx = crate::dotnet::DotNetCtx {
                    cwd: &self.cwd,
                    env_map: &self.env_map,
                };
                match crate::dotnet::registry().resolve(&tn) {
                    Some(ty) => match ty.construct(&ctor_args, &ctx) {
                        Ok(v) => Ok(BuiltinResult::values(vec![v])),
                        Err(e) => Ok(BuiltinResult::error(format!(
                            "New-Object: Cannot create type '{}': {:?}{}",
                            tn,
                            e,
                            eol()
                        ))),
                    },
                    None => Ok(BuiltinResult::error(format!(
                        "New-Object: Cannot find type [{}]: verify that the assembly containing this type is loaded.{}",
                        tn,
                        eol()
                    ))),
                }
            }
            _ => unreachable!(),
        }
    }

    pub fn execute_script(&mut self, script: &Script) -> ExecOutcome {
        self.execute_script_with_args(script, &[])
    }

    pub fn execute_script_with_args(&mut self, script: &Script, raw_args: &[String]) -> ExecOutcome {
        self.terminated = false;
        self.last_error_msg = None;
        self.return_signal = false;
        self.thrown = None;
        self.preflight_fns.clear();
        if let Err(reason) = self.preflight_script(script) {
            return ExecOutcome::Fallback(reason);
        }

        // Bind top-level script `param(...)` and `$args` if present
        let eval_args: Vec<EvalArg> = raw_args
            .iter()
            .map(|s| EvalArg::Value(Value::String(s.clone())))
            .collect();
        let start_idx = if let Some(Statement::Param(params)) = script.statements.first() {
            if let Err(reason) = self.bind_params(params, &eval_args) {
                return ExecOutcome::Fallback(reason);
            }
            1
        } else {
            if !raw_args.is_empty() {
                self.vars.insert(
                    "args".into(),
                    Value::Array(raw_args.iter().cloned().map(Value::String).collect()),
                );
            }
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

    fn flush_top_level_output(&mut self) {
        self.out_formatter.finish(&mut self.out_buffer);
        if !self.out_buffer.is_empty() {
            let _ = io::stdout().write_all(&self.out_buffer);
            let _ = io::stdout().flush();
            self.out_buffer.clear();
        }
    }

    // --- Recursive static preflight check (zero side effects before fallback) ---

    fn preflight_script(&mut self, script: &Script) -> Result<(), String> {
        for stmt in &script.statements {
            self.preflight_statement(stmt)?;
        }
        Ok(())
    }

    fn preflight_statement(&mut self, stmt: &Statement) -> Result<(), String> {
        match stmt {
            Statement::Chain(c) => self.preflight_chain(c),
            Statement::Param(params) => {
                for p in params {
                    if let Some(ref d) = p.default {
                        self.preflight_expr(d)?;
                    }
                }
                Ok(())
            }
            Statement::Function(def) => {
                // Register function name so callers in the same script recognize it,
                // but defer preflighting the body until invocation (matching real PowerShell).
                // This avoids failing on uncalled helper functions containing rare .NET types or cmdlets.
                self.preflight_fns.insert(def.name.to_ascii_lowercase());
                for p in &def.params {
                    if let Some(ref d) = p.default {
                        self.preflight_expr(d)?;
                    }
                }
                Ok(())
            }
            Statement::If {
                branches,
                else_branch,
            } => {
                for (cond, body) in branches {
                    self.preflight_expr(cond)?;
                    self.preflight_script(body)?;
                }
                if let Some(eb) = else_branch {
                    self.preflight_script(eb)?;
                }
                Ok(())
            }
            Statement::ForEach { iterable, body, .. } => {
                self.preflight_expr(iterable)?;
                self.preflight_script(body)
            }
            Statement::For {
                init,
                cond,
                step,
                body,
            } => {
                if let Some(i) = init {
                    self.preflight_statement(i)?;
                }
                if let Some(c) = cond {
                    self.preflight_expr(c)?;
                }
                if let Some(s) = step {
                    self.preflight_statement(s)?;
                }
                self.preflight_script(body)
            }
            Statement::While { cond, body } => {
                self.preflight_expr(cond)?;
                self.preflight_script(body)
            }
            Statement::Do { body, cond, .. } => {
                self.preflight_script(body)?;
                self.preflight_expr(cond)
            }
            Statement::Switch { expr, clauses, .. } => {
                self.preflight_expr(expr)?;
                for (pat, body) in clauses {
                    if let SwitchPattern::Value(e) = pat {
                        self.preflight_expr(e)?;
                    }
                    self.preflight_script(body)?;
                }
                Ok(())
            }
            Statement::Try {
                try_body,
                catches,
                finally_body,
            } => {
                self.preflight_script(try_body)?;
                for c in catches {
                    self.preflight_script(&c.body)?;
                }
                if let Some(fb) = finally_body {
                    self.preflight_script(fb)?;
                }
                Ok(())
            }
            Statement::Trap { body, .. } => self.preflight_script(body),
            Statement::Throw(expr) | Statement::Return(expr) => {
                if let Some(e) = expr {
                    self.preflight_expr(e)?;
                }
                Ok(())
            }
            Statement::Break | Statement::Continue => Ok(()),
        }
    }

    fn preflight_chain(&mut self, chain: &Chain) -> Result<(), String> {
        self.preflight_pipeline(&chain.first)?;
        for (_, p) in &chain.rest {
            self.preflight_pipeline(p)?;
        }
        Ok(())
    }

    fn preflight_assign_target(&mut self, target: &AssignTarget) -> Result<(), String> {
        match target {
            AssignTarget::Env(_)
            | AssignTarget::Var(_)
            | AssignTarget::TypedVar { .. }
            | AssignTarget::Member { .. } => Ok(()),
            AssignTarget::Index { index, .. } => self.preflight_expr(index),
            AssignTarget::StaticMember { target, property } => {
                if let Expr::TypeLiteral(tname) = target {
                    if !dotnet::registry().has_type(tname) {
                        return Err(format!(
                            ".NET static member access '[{}]::{}'",
                            tname, property
                        ));
                    }
                }
                self.preflight_expr(target)
            }
            AssignTarget::Multi(targets) => {
                for t in targets {
                    self.preflight_assign_target(t)?;
                }
                Ok(())
            }
        }
    }

    fn preflight_assign_rhs(&mut self, value: &AssignRhs) -> Result<(), String> {
        match value {
            AssignRhs::Expr(e) => self.preflight_expr(e),
            AssignRhs::Pipeline(p) => self.preflight_pipeline(p),
            AssignRhs::Statement(s) => self.preflight_statement(s),
            AssignRhs::NestedAssign { target, value, .. } => {
                self.preflight_assign_target(target)?;
                self.preflight_assign_rhs(value)
            }
        }
    }

    fn preflight_pipeline(&mut self, pipeline: &Pipeline) -> Result<(), String> {
        for elem in &pipeline.elements {
            match &elem.kind {
                ElementKind::Assign { target, value, .. } => {
                    self.preflight_assign_target(target)?;
                    self.preflight_assign_rhs(value)?;
                }
                ElementKind::Exit { code } => {
                    if let Some(e) = code {
                        self.preflight_expr(e)?;
                    }
                }
                ElementKind::Expr(e) => self.preflight_expr(e)?,
                ElementKind::Command(cmd) => {
                    // Preflight nested expressions and script blocks in args
                    for arg in &cmd.args {
                        self.preflight_command_arg(arg)?;
                    }

                    match &cmd.target {
                        CommandTarget::ScriptBlock(sb) => {
                            self.preflight_script(sb)?;
                            continue;
                        }
                        CommandTarget::Expr(e) => {
                            self.preflight_expr(e)?;
                            continue;
                        }
                        CommandTarget::Word(w) => {
                            self.preflight_word(w)?;
                            // Allow `& $scriptBlock` or `. $scriptBlock`
                            if cmd.invoke_mode != InvokeMode::Normal
                                && !w.quoted
                                && matches!(w.parts.as_slice(), [WordPart::Var(_)])
                            {
                                continue;
                            }
                        }
                    }

                    let cmd_name = match &cmd.target {
                        CommandTarget::Word(w) => w
                            .as_simple_literal()
                            .map(|s| s.to_string())
                            .unwrap_or_default(),
                        _ => unreachable!(),
                    };
                    if cmd_name.is_empty() {
                        return Err("dynamic command name".into());
                    }

                    let lower_cmd = cmd_name.to_ascii_lowercase();
                    if self.functions.contains_key(&lower_cmd)
                        || self.preflight_fns.contains(&lower_cmd)
                    {
                        // User-defined PowerShell function!
                    } else if let Some(builtin) = resolve_builtin(&cmd_name) {
                        let has_splat = cmd
                            .args
                            .iter()
                            .any(|a| matches!(a, CommandArg::Splat(_)));
                        let raw_flags: Vec<Option<String>> = cmd
                            .args
                            .iter()
                            .map(|a| match a {
                                CommandArg::Word(w) => w.as_simple_literal().map(String::from),
                                _ => None,
                            })
                            .collect();
                        let overlapped = CoreutilsBridge::is_overlapped_alias(&cmd_name);
                        if has_splat {
                            // Runtime splatting `@params` expands dynamically before runtime preflight.
                        } else if overlapped
                            && CoreutilsBridge::prefer_coreutils(&self.env_map)
                            && self
                                .coreutils
                                .resolve(&cmd_name, &self.cwd, &self.env_map)
                                .is_some()
                        {
                            // Explicit GNU-first mode (`PS_PREFER_COREUTILS=1`).
                        } else if let Err(err) = preflight_builtin(builtin, &cmd_name, &raw_flags) {
                            if overlapped
                                && self
                                    .coreutils
                                    .resolve(&cmd_name, &self.cwd, &self.env_map)
                                    .is_some()
                            {
                                // Smart bilingual routing for GNU flags (e.g. `ls -la`, `rm -rf`, `cat -n`).
                            } else {
                                return Err(err);
                            }
                        }
                    } else if let Some(_exe_path) =
                        platform::resolve_executable(&cmd_name, &self.cwd, self.path_env())
                    {
                        // External executable OR native `.ps1` script!
                    } else if self
                        .coreutils
                        .resolve(&cmd_name, &self.cwd, &self.env_map)
                        .is_some()
                    {
                        // Handled natively via microsoft/coreutils multi-call binary (including `la`/`ll`)!
                    } else {
                        return Err(format!(
                            "unknown command '{}' (may be cmdlet/alias/function)",
                            cmd_name
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn preflight_command_arg(&mut self, arg: &CommandArg) -> Result<(), String> {
        match arg {
            CommandArg::Word(w) => self.preflight_word(w),
            CommandArg::Expr(e) => self.preflight_expr(e),
            CommandArg::ScriptBlock(s) => self.preflight_script(s),
            CommandArg::Splat(_) | CommandArg::Verbatim(_) => Ok(()),
            CommandArg::List(items) => {
                for it in items {
                    self.preflight_command_arg(it)?;
                }
                Ok(())
            }
        }
    }

    fn preflight_word(&mut self, word: &Word) -> Result<(), String> {
        for part in &word.parts {
            if let WordPart::SubExpr(s) = part {
                self.preflight_script(s)?;
            }
        }
        Ok(())
    }

    fn preflight_expr(&mut self, expr: &Expr) -> Result<(), String> {
        match expr {
            Expr::Null
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::Var(_)
            | Expr::EnvVar(_)
            | Expr::UsingVar(_)
            | Expr::TypeLiteral(_) => Ok(()),
            Expr::String(w) => self.preflight_word(w),
            Expr::ArrayLiteral(items) => {
                for e in items {
                    self.preflight_expr(e)?;
                }
                Ok(())
            }
            Expr::ArraySubExpr(s) | Expr::SubExpr(s) | Expr::ScriptBlock(s) => {
                self.preflight_script(s)
            }
            Expr::Hashtable(pairs) => {
                for (_, v) in pairs {
                    self.preflight_expr(v)?;
                }
                Ok(())
            }
            Expr::Paren(chain) => self.preflight_chain(chain),
            Expr::Cast { expr, .. }
            | Expr::DynamicCast { expr, .. }
            | Expr::Unary { expr, .. }
            | Expr::Member { target: expr, .. }
            | Expr::NullMember { target: expr, .. } => self.preflight_expr(expr),
            Expr::Binary { lhs, rhs, .. } => {
                self.preflight_expr(lhs)?;
                self.preflight_expr(rhs)
            }
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                self.preflight_expr(cond)?;
                self.preflight_expr(then_expr)?;
                self.preflight_expr(else_expr)
            }
            Expr::DynamicMember {
                target, property, ..
            } => {
                self.preflight_expr(target)?;
                self.preflight_expr(property)
            }
            Expr::Index { target, index } | Expr::NullIndex { target, index } => {
                self.preflight_expr(target)?;
                self.preflight_expr(index)
            }
            Expr::MethodCall {
                target,
                method,
                args,
                ..
            } => {
                if !methods::is_supported_method(method)
                    && !dotnet::is_known_dotnet_instance_method(method)
                {
                    return Err(format!("method invocation '.{}()'", method));
                }
                self.preflight_expr(target)?;
                for a in args {
                    self.preflight_expr(a)?;
                }
                Ok(())
            }
            Expr::StaticMember { target, property } => {
                if let Expr::TypeLiteral(tname) = target.as_ref() {
                    if !dotnet::registry().has_type(tname) {
                        return Err(format!(
                            ".NET static member access '[{}]::{}'",
                            tname, property
                        ));
                    }
                }
                self.preflight_expr(target)
            }
            Expr::StaticMethodCall {
                target,
                method,
                args,
            } => {
                if let Expr::TypeLiteral(tname) = target.as_ref() {
                    if !dotnet::registry().has_type(tname) {
                        return Err(format!(
                            ".NET static member access '[{}]::{}()'",
                            tname, method
                        ));
                    }
                }
                self.preflight_expr(target)?;
                for a in args {
                    self.preflight_expr(a)?;
                }
                Ok(())
            }
            Expr::PostfixStep { .. } | Expr::PrefixStep { .. } | Expr::MemberStep { .. } => Ok(()),
        }
    }

    // --- Statement & Control Flow Execution ---

    fn exec_statements(
        &mut self,
        stmts: &[Statement],
        mut capture: Option<&mut Vec<Value>>,
        top_level: bool,
    ) -> Result<(), String> {
        // Collect `trap` handlers active in this script block scope
        let traps: Vec<(&[String], &Script)> = stmts
            .iter()
            .filter_map(|s| match s {
                Statement::Trap { types, body } => Some((types.as_slice(), body)),
                _ => None,
            })
            .collect();

        for stmt in stmts {
            if proc_guard::is_interrupted() {
                self.terminated = true;
                self.last_success = false;
                break;
            }
            if matches!(stmt, Statement::Trap { .. }) {
                continue;
            }
            self.exec_statement(stmt, capture.as_deref_mut(), top_level)?;

            if let Some(err_val) = self.thrown.as_ref().cloned() {
                if let Some((_, trap_body)) = traps.iter().find(|(types, _)| {
                    types.is_empty() || error_matches_catch_types(&err_val, types)
                }) {
                    self.thrown = None;
                    let prev_under = self.vars.insert("_".into(), err_val.clone());
                    let prev_loop = std::mem::replace(&mut self.loop_signal, LoopSignal::None);
                    let trap_res = self.exec_statements(
                        &trap_body.statements,
                        capture.as_deref_mut(),
                        top_level,
                    );
                    match prev_under {
                        Some(old) => {
                            self.vars.insert("_".into(), old);
                        }
                        None => {
                            self.vars.remove("_");
                        }
                    }
                    let trap_sig = std::mem::replace(&mut self.loop_signal, prev_loop);
                    trap_res?;
                    match trap_sig {
                        LoopSignal::Continue => {
                            // `continue` inside trap suppresses error and resumes next statement
                            continue;
                        }
                        LoopSignal::Break => {
                            // `break` inside trap rethrows the error out of this block
                            self.thrown = Some(err_val);
                            break;
                        }
                        LoopSignal::None => {
                            // Normal trap completion handles error and continues in PowerShell
                            continue;
                        }
                    }
                }
            }

            if self.explicit_exit.is_some()
                || self.terminated
                || self.return_signal
                || self.thrown.is_some()
                || self.loop_signal != LoopSignal::None
            {
                break;
            }
        }
        Ok(())
    }

    fn exec_statement(
        &mut self,
        stmt: &Statement,
        mut capture: Option<&mut Vec<Value>>,
        top_level: bool,
    ) -> Result<(), String> {
        match stmt {
            Statement::Param(params) => self.bind_params(params, &[]),
            Statement::Function(def) => {
                self.functions
                    .insert(def.name.to_ascii_lowercase(), def.clone());
                Ok(())
            }
            Statement::Chain(chain) => {
                let vals = self.execute_chain(chain, top_level)?;
                if !top_level {
                    if let Some(buf) = capture.as_deref_mut() {
                        buf.extend(vals);
                    }
                }
                Ok(())
            }
            Statement::If {
                branches,
                else_branch,
            } => {
                for (cond, body) in branches {
                    let cval = self.eval_expr(cond)?;
                    if cval.is_truthy() {
                        return self.exec_statements(&body.statements, capture, top_level);
                    }
                }
                if let Some(eb) = else_branch {
                    self.exec_statements(&eb.statements, capture, top_level)?;
                }
                Ok(())
            }
            Statement::ForEach {
                var_name,
                iterable,
                body,
            } => {
                let iter_val = self.eval_expr(iterable)?;
                let items = match iter_val {
                    Value::Null => Vec::new(),
                    Value::Array(a) => a,
                    Value::DotNetObj(ref obj) => {
                        if let Ok(guard) = obj.lock() {
                            if guard.is_automation_null() {
                                Vec::new()
                            } else if let Some(list) = guard.as_items() {
                                list
                            } else {
                                vec![iter_val.clone()]
                            }
                        } else {
                            vec![iter_val.clone()]
                        }
                    }
                    other => vec![other],
                };
                let key = var_name.to_ascii_lowercase();
                for item in items {
                    if proc_guard::is_interrupted() {
                        self.terminated = true;
                        self.last_success = false;
                        break;
                    }
                    self.vars.insert(key.clone(), item);
                    self.exec_statements(&body.statements, capture.as_deref_mut(), top_level)?;
                    if self.explicit_exit.is_some()
                        || self.terminated
                        || self.return_signal
                        || self.thrown.is_some()
                    {
                        break;
                    }
                    match self.loop_signal {
                        LoopSignal::Break => {
                            self.loop_signal = LoopSignal::None;
                            break;
                        }
                        LoopSignal::Continue => {
                            self.loop_signal = LoopSignal::None;
                            continue;
                        }
                        LoopSignal::None => {}
                    }
                }
                Ok(())
            }
            Statement::For {
                init,
                cond,
                step,
                body,
            } => {
                if let Some(i) = init {
                    self.exec_statement(i, capture.as_deref_mut(), top_level)?;
                }
                loop {
                    if proc_guard::is_interrupted() {
                        self.terminated = true;
                        self.last_success = false;
                        break;
                    }
                    if self.explicit_exit.is_some()
                        || self.terminated
                        || self.return_signal
                        || self.thrown.is_some()
                    {
                        break;
                    }
                    if let Some(c) = cond {
                        if !self.eval_expr(c)?.is_truthy() {
                            break;
                        }
                    }
                    self.exec_statements(&body.statements, capture.as_deref_mut(), top_level)?;
                    if self.explicit_exit.is_some()
                        || self.terminated
                        || self.return_signal
                        || self.thrown.is_some()
                    {
                        break;
                    }
                    match self.loop_signal {
                        LoopSignal::Break => {
                            self.loop_signal = LoopSignal::None;
                            break;
                        }
                        LoopSignal::Continue => {
                            self.loop_signal = LoopSignal::None;
                        }
                        LoopSignal::None => {}
                    }
                    if let Some(s) = step {
                        self.exec_statement(s, capture.as_deref_mut(), top_level)?;
                    }
                }
                Ok(())
            }
            Statement::While { cond, body } => {
                loop {
                    if proc_guard::is_interrupted() {
                        self.terminated = true;
                        self.last_success = false;
                        break;
                    }
                    if !self.eval_expr(cond)?.is_truthy() {
                        break;
                    }
                    self.exec_statements(&body.statements, capture.as_deref_mut(), top_level)?;
                    if self.explicit_exit.is_some()
                        || self.terminated
                        || self.return_signal
                        || self.thrown.is_some()
                    {
                        break;
                    }
                    match self.loop_signal {
                        LoopSignal::Break => {
                            self.loop_signal = LoopSignal::None;
                            break;
                        }
                        LoopSignal::Continue => {
                            self.loop_signal = LoopSignal::None;
                            continue;
                        }
                        LoopSignal::None => {}
                    }
                }
                Ok(())
            }
            Statement::Do {
                body,
                cond,
                is_until,
            } => {
                loop {
                    if proc_guard::is_interrupted() {
                        self.terminated = true;
                        self.last_success = false;
                        break;
                    }
                    self.exec_statements(&body.statements, capture.as_deref_mut(), top_level)?;
                    if self.explicit_exit.is_some()
                        || self.terminated
                        || self.return_signal
                        || self.thrown.is_some()
                    {
                        break;
                    }
                    match self.loop_signal {
                        LoopSignal::Break => {
                            self.loop_signal = LoopSignal::None;
                            break;
                        }
                        LoopSignal::Continue => {
                            self.loop_signal = LoopSignal::None;
                        }
                        LoopSignal::None => {}
                    }
                    let c = self.eval_expr(cond)?.is_truthy();
                    let keep_going = if *is_until { !c } else { c };
                    if !keep_going {
                        break;
                    }
                }
                Ok(())
            }
            Statement::Switch {
                regex,
                wildcard,
                case_sensitive,
                file,
                expr,
                clauses,
            } => {
                let items = if *file {
                    let raw_path = self.eval_expr(expr)?.to_ps_string();
                    let full = resolve_path(&self.cwd, &raw_path);
                    let content = std::fs::read_to_string(&full).map_err(|e| {
                        format!("switch -File failed reading '{}': {}", full.display(), e)
                    })?;
                    content
                        .lines()
                        .map(|l| Value::String(l.to_string()))
                        .collect()
                } else {
                    match self.eval_expr(expr)? {
                        Value::Array(arr) => arr,
                        other => vec![other],
                    }
                };
                let prev_under = self.vars.get("_").cloned();
                for item in items {
                    self.vars.insert("_".into(), item.clone());
                    let mut matched_any = false;
                    let mut default_body: Option<&Script> = None;

                    for (pat, body) in clauses {
                        match pat {
                            SwitchPattern::Default => {
                                default_body = Some(body);
                            }
                            SwitchPattern::Value(pat_expr) => {
                                let pval = self.eval_expr(pat_expr)?;
                                let is_match = if *regex {
                                    let re = match RegexBuilder::new(&pval.to_ps_string())
                                        .case_insensitive(!*case_sensitive)
                                        .build()
                                    {
                                        Ok(r) => r,
                                        Err(e) => {
                                            self.thrown = Some(make_typed_error_object(
                                                "InvalidRegularExpression",
                                                format!("Invalid regular expression: {}", e),
                                            ));
                                            self.last_success = false;
                                            break;
                                        }
                                    };
                                    let text = item.to_ps_string();
                                    if let Some(caps) = re.captures(&text) {
                                        self.populate_regex_matches(&re, &caps);
                                        true
                                    } else {
                                        false
                                    }
                                } else if *wildcard {
                                    wildcard_match_case(
                                        &pval.to_ps_string(),
                                        &item.to_ps_string(),
                                        *case_sensitive,
                                    )
                                } else {
                                    ps_equals(&item, &pval, *case_sensitive)
                                };

                                if is_match {
                                    matched_any = true;
                                    self.exec_statements(
                                        &body.statements,
                                        capture.as_deref_mut(),
                                        top_level,
                                    )?;
                                    if matches!(
                                        self.loop_signal,
                                        LoopSignal::Break | LoopSignal::Continue
                                    ) {
                                        let was_break = self.loop_signal == LoopSignal::Break;
                                        self.loop_signal = LoopSignal::None;
                                        if was_break {
                                            break;
                                        }
                                        // `continue` in switch moves to the next input item
                                        break;
                                    }
                                    if self.explicit_exit.is_some()
                                        || self.terminated
                                        || self.return_signal
                                        || self.thrown.is_some()
                                    {
                                        break;
                                    }
                                }
                            }
                        }
                    }

                    if !matched_any {
                        if let Some(db) = default_body {
                            self.exec_statements(&db.statements, capture.as_deref_mut(), top_level)?;
                            if self.loop_signal == LoopSignal::Break {
                                self.loop_signal = LoopSignal::None;
                            }
                        }
                    }

                    if self.explicit_exit.is_some()
                        || self.terminated
                        || self.return_signal
                        || self.thrown.is_some()
                    {
                        break;
                    }
                }
                match prev_under {
                    Some(old) => {
                        self.vars.insert("_".into(), old);
                    }
                    None => {
                        self.vars.remove("_");
                    }
                }
                Ok(())
            }
            Statement::Trap { .. } => Ok(()),
            Statement::Try {
                try_body,
                catches,
                finally_body,
            } => {
                let has_catches = !catches.is_empty();
                if has_catches {
                    self.try_depth += 1;
                }
                let try_res =
                    self.exec_statements(&try_body.statements, capture.as_deref_mut(), top_level);
                if has_catches {
                    self.try_depth = self.try_depth.saturating_sub(1);
                }
                try_res?;

                // Catch both explicit `throw` and `$ErrorActionPreference = 'Stop'` terminating errors!
                let err_to_catch = if let Some(err) = self.thrown.take() {
                    Some(err)
                } else if self.terminated {
                    self.terminated = false;
                    let msg = self
                        .last_error_msg
                        .take()
                        .unwrap_or_else(|| "TerminatingError".into());
                    Some(make_error_object(msg))
                } else {
                    None
                };

                if let Some(err_val) = err_to_catch {
                    let matched_catch = catches.iter().find(|c| {
                        c.types.is_empty() || error_matches_catch_types(&err_val, &c.types)
                    });
                    if let Some(cb) = matched_catch {
                        let prev_under = self.vars.insert("_".into(), err_val);
                        let res = self.exec_statements(
                            &cb.body.statements,
                            capture.as_deref_mut(),
                            top_level,
                        );
                        match prev_under {
                            Some(old) => {
                                self.vars.insert("_".into(), old);
                            }
                            None => {
                                self.vars.remove("_");
                            }
                        }
                        res?;
                    } else {
                        // No matching catch block: re-arm the error so it propagates after `finally`
                        self.thrown = Some(err_val);
                    }
                }

                if let Some(fb) = finally_body {
                    let saved_thrown = self.thrown.take();
                    let saved_terminated = std::mem::replace(&mut self.terminated, false);
                    let saved_return = std::mem::replace(&mut self.return_signal, false);
                    let saved_loop = std::mem::replace(&mut self.loop_signal, LoopSignal::None);

                    self.exec_statements(&fb.statements, capture.as_deref_mut(), top_level)?;

                    if self.thrown.is_none() {
                        self.thrown = saved_thrown;
                    }
                    if !self.terminated {
                        self.terminated = saved_terminated;
                    }
                    if !self.return_signal {
                        self.return_signal = saved_return;
                    }
                    if self.loop_signal == LoopSignal::None {
                        self.loop_signal = saved_loop;
                    }
                }
                Ok(())
            }
            Statement::Throw(expr) => {
                let err_obj = match expr {
                    Some(e) => {
                        let v = self.eval_expr(e)?;
                        if let Value::DotNetObj(ref obj) = v {
                            if let Ok(guard) = obj.lock() {
                                if let Some((tname, msg)) = guard.as_exception() {
                                    make_typed_error_object(tname, msg)
                                } else {
                                    make_error_object(guard.to_ps_string())
                                }
                            } else {
                                make_error_object(v.to_ps_string())
                            }
                        } else {
                            make_error_object(v.to_ps_string())
                        }
                    }
                    None => make_error_object("ScriptHalted".into()),
                };
                self.thrown = Some(err_obj);
                self.last_success = false;
                Ok(())
            }
            Statement::Return(expr) => {
                if let Some(e) = expr {
                    let val = self.eval_expr(e)?;
                    let mut stream = Vec::new();
                    flatten_into_stream(val, &mut stream);
                    if top_level {
                        self.out_formatter
                            .push_values(&stream, &mut self.out_buffer);
                    } else if let Some(buf) = capture.as_deref_mut() {
                        buf.extend(stream);
                    }
                }
                self.return_signal = true;
                Ok(())
            }
            Statement::Break => {
                self.loop_signal = LoopSignal::Break;
                Ok(())
            }
            Statement::Continue => {
                self.loop_signal = LoopSignal::Continue;
                Ok(())
            }
        }
    }

    fn execute_chain(&mut self, chain: &Chain, top_level: bool) -> Result<Vec<Value>, String> {
        let mut all = self.execute_pipeline(&chain.first, top_level)?;
        if self.explicit_exit.is_some()
            || self.terminated
            || self.return_signal
            || self.thrown.is_some()
        {
            return Ok(all);
        }

        for (op, pipeline) in &chain.rest {
            let should_run = match op {
                ChainOp::And => self.last_success,
                ChainOp::Or => !self.last_success,
            };
            if should_run {
                let more = self.execute_pipeline(pipeline, top_level)?;
                all.extend(more);
                if self.explicit_exit.is_some()
                    || self.terminated
                    || self.return_signal
                    || self.thrown.is_some()
                {
                    break;
                }
            }
        }
        Ok(all)
    }

    fn execute_pipeline(
        &mut self,
        pipeline: &Pipeline,
        top_level: bool,
    ) -> Result<Vec<Value>, String> {
        let mut pipe_vals: Vec<Value> = Vec::new();
        let last_idx = pipeline.elements.len().saturating_sub(1);
        let mut pipeline_ok = true;

        for (idx, elem) in pipeline.elements.iter().enumerate() {
            let is_last = idx == last_idx;
            let passthrough = top_level && is_last && elem.redirections.is_empty();
            let (out_vals, err_bytes, ok) =
                self.execute_element(elem, &pipe_vals, passthrough)?;

            if !ok {
                pipeline_ok = false;
            }

            if self.explicit_exit.is_some()
                || self.terminated
                || self.return_signal
                || self.thrown.is_some()
            {
                if top_level && !out_vals.is_empty() {
                    self.out_formatter.push_values(&out_vals, &mut self.out_buffer);
                }
                if !err_bytes.is_empty() && !(self.terminated && self.try_depth > 0) {
                    let _ = io::stderr().write_all(&err_bytes);
                }
                if self.terminated || self.thrown.is_some() {
                    self.last_success = false;
                }
                return Ok(if top_level { Vec::new() } else { out_vals });
            }

            if elem.redirections.is_empty() {
                if !err_bytes.is_empty() && !(self.terminated && self.try_depth > 0) {
                    let _ = io::stderr().write_all(&err_bytes);
                }
                if is_last {
                    if top_level {
                        self.out_formatter.push_values(&out_vals, &mut self.out_buffer);
                        pipe_vals = Vec::new();
                    } else {
                        pipe_vals = out_vals;
                    }
                } else {
                    pipe_vals = out_vals;
                }
            } else {
                let out_bytes = render_values_standalone(&out_vals);
                let (remaining_out, remaining_err) =
                    self.apply_redirections(&elem.redirections, out_bytes, err_bytes)?;

                if !remaining_err.is_empty() {
                    let _ = io::stderr().write_all(&remaining_err);
                }

                if is_last {
                    if top_level {
                        if !remaining_out.is_empty() {
                            self.out_formatter
                                .push_value(&Value::RawBytes(remaining_out), &mut self.out_buffer);
                        }
                        pipe_vals = Vec::new();
                    } else if remaining_out.is_empty() {
                        pipe_vals = Vec::new();
                    } else {
                        pipe_vals = vec![Value::RawBytes(remaining_out)];
                    }
                } else if remaining_out.is_empty() {
                    pipe_vals = Vec::new();
                } else {
                    pipe_vals = vec![Value::RawBytes(remaining_out)];
                }
            }
        }

        self.last_success = pipeline_ok;
        Ok(pipe_vals)
    }

    fn execute_element(
        &mut self,
        elem: &PipelineElement,
        input: &[Value],
        passthrough: bool,
    ) -> Result<(Vec<Value>, Vec<u8>, bool), String> {
        match &elem.kind {
            ElementKind::Assign { target, op, value } => {
                let _ = self.exec_assign(target, *op, value)?;
                Ok((Vec::new(), Vec::new(), true))
            }
            ElementKind::Exit { code } => {
                let exit_code = match code {
                    None => 0,
                    Some(e) => self.eval_expr(e)?.to_i64().unwrap_or(0) as i32,
                };
                self.explicit_exit = Some(exit_code);
                Ok((Vec::new(), Vec::new(), exit_code == 0))
            }
            ElementKind::Expr(expr) => {
                // Standalone `$i++` / `++$i` / `$obj.Prop++` mutates without emitting to pipeline output!
                if matches!(
                    expr,
                    Expr::PostfixStep { .. }
                        | Expr::PrefixStep { .. }
                        | Expr::MemberStep { .. }
                ) {
                    let _ = self.eval_expr(expr)?;
                    return Ok((Vec::new(), Vec::new(), true));
                }
                let val = self.eval_expr(expr)?;
                let mut stream = Vec::new();
                flatten_into_stream(val, &mut stream);
                Ok((stream, Vec::new(), true))
            }
            ElementKind::Command(cmd) => {
                let eval_args_flagged = self.eval_command_args(&cmd.args)?;
                let eval_args: Vec<EvalArg> =
                    eval_args_flagged.iter().map(|(a, _)| a.clone()).collect();

                // Direct ScriptBlock invocation: `& { ... }` (child scope) or `. { ... }` (dot-source current scope)
                if let CommandTarget::ScriptBlock(ref sb) = cmd.target {
                    let vals = if cmd.invoke_mode == InvokeMode::DotSource {
                        self.call_ps1_script_dot_source(sb, &eval_args, input)?
                    } else {
                        self.call_ps1_script(sb, &eval_args, input)?
                    };
                    let ok = self.thrown.is_none() && !self.terminated;
                    return Ok((vals, Vec::new(), ok));
                }

                let expanded_name = match &cmd.target {
                    CommandTarget::Word(w) => self.expand_word(w)?,
                    CommandTarget::Expr(e) => self.eval_expr(e)?,
                    CommandTarget::ScriptBlock(_) => unreachable!(),
                };

                // Invoke `& $scriptBlock` or `. $scriptBlock` natively!
                if let Value::ScriptBlock(sb) = expanded_name {
                    let vals = if cmd.invoke_mode == InvokeMode::DotSource {
                        self.call_ps1_script_dot_source(&sb, &eval_args, input)?
                    } else {
                        self.call_ps1_script(&sb, &eval_args, input)?
                    };
                    let ok = self.thrown.is_none() && !self.terminated;
                    return Ok((vals, Vec::new(), ok));
                }

                let cmd_name = expanded_name.to_ps_string();

                let mut routed_coreutils = None;

                // 0. User-defined function takes priority over builtins/externals
                if let Some(func) = self.functions.get(&cmd_name.to_ascii_lowercase()).cloned() {
                    let vals = self.call_function(&func, &eval_args, input)?;
                    let ok = self.thrown.is_none() && !self.terminated;
                    return Ok((vals, Vec::new(), ok));
                }

                if let Some(builtin) = resolve_builtin(&cmd_name) {
                    let (builtin_args, common_params) = extract_common_eval_args(&eval_args)?;
                    let ea_silent = common_params
                        .error_action
                        .is_some_and(ErrorActionMode::is_silent);
                    let ea_stop = common_params.error_action == Some(ErrorActionMode::Stop);

                    let apply_common = |exec: &mut Self,
                                        mut res: crate::builtins::BuiltinResult,
                                        common: CommonParams|
                     -> (Vec<Value>, Vec<u8>, bool) {
                        let silent = common
                            .error_action
                            .is_some_and(ErrorActionMode::is_silent);
                        let stop = common.error_action == Some(ErrorActionMode::Stop);
                        if !res.success && !res.stderr.is_empty() && common.error_action != Some(ErrorActionMode::Ignore) {
                            let err_msg = String::from_utf8_lossy(&res.stderr).trim().to_string();
                            exec.record_error(make_typed_error_object("CmdletError", err_msg));
                        }
                        if silent && !res.success {
                            res.stderr.clear();
                            res.success = true;
                        } else if silent && !res.stderr.is_empty() {
                            res.stderr.clear();
                        }
                        if !res.success && (exec.error_action_is_stop() || stop) {
                            exec.terminated = true;
                            exec.last_error_msg =
                                Some(String::from_utf8_lossy(&res.stderr).trim().to_string());
                        }
                        (res.values, res.stderr, res.success)
                    };

                    if builtin == BuiltinKind::RefreshEnv {
                        let res = builtin_core::run_refresh_env(&builtin_args, &mut self.env_map)?;
                        return Ok(apply_common(self, res, common_params));
                    }
                    if builtin == BuiltinKind::GetCommand {
                        let res = builtin_core::run_get_command(
                            &builtin_args,
                            &self.cwd,
                            &self.env_map,
                            &mut self.coreutils,
                        )?;
                        return Ok(apply_common(self, res, common_params));
                    }
                    if builtin == BuiltinKind::StartProcess {
                        let eval_raw_flags: Vec<Option<String>> =
                            builtin_args.iter().map(|a| a.as_str()).collect();
                        preflight_builtin(builtin, &cmd_name, &eval_raw_flags)?;
                        let res = builtin_system::run_start_process(
                            &builtin_args,
                            &self.cwd,
                            &self.env_map,
                        )?;
                        return Ok(apply_common(self, res, common_params));
                    }
                    if matches!(
                        builtin,
                        BuiltinKind::InvokeRestMethod | BuiltinKind::InvokeWebRequest
                    ) {
                        let eval_raw_flags: Vec<Option<String>> =
                            builtin_args.iter().map(|a| a.as_str()).collect();
                        preflight_builtin(builtin, &cmd_name, &eval_raw_flags)?;
                        let res = builtin_web::run(
                            builtin,
                            &builtin_args,
                            &self.cwd,
                            &self.env_map,
                            input,
                        )?;
                        return Ok(apply_common(self, res, common_params));
                    }
                    if matches!(
                        builtin,
                        BuiltinKind::GetVariable
                            | BuiltinKind::SetVariable
                            | BuiltinKind::RemoveVariable
                            | BuiltinKind::ClearVariable
                            | BuiltinKind::NewObject
                    ) {
                        let res = self.run_var_or_new_object_builtin(builtin, &builtin_args)?;
                        return Ok(apply_common(self, res, common_params));
                    }
                    if matches!(
                        builtin,
                        BuiltinKind::GetChildItem
                            | BuiltinKind::GetItem
                            | BuiltinKind::TestPath
                            | BuiltinKind::RemoveItem
                    ) {
                        if let Some(prov_res) = builtin_registry::try_run_provider_fs_builtin(
                            builtin,
                            &builtin_args,
                            &mut self.env_map,
                        ) {
                            let res = prov_res?;
                            return Ok(apply_common(self, res, common_params));
                        }
                    }
                    if builtin == BuiltinKind::InvokeExpression {
                        let mut code_str: Option<String> = None;
                        let mut i = 0;
                        while i < builtin_args.len() {
                            if let Some(s) = builtin_args[i].as_str() {
                                if s.eq_ignore_ascii_case("-command") && i + 1 < builtin_args.len() {
                                    code_str = builtin_args[i + 1].as_str();
                                    i += 2;
                                    continue;
                                }
                            }
                            if code_str.is_none() {
                                code_str = builtin_args[i].as_str();
                            }
                            i += 1;
                        }
                        let code = code_str.unwrap_or_default();
                        let parsed = match parse_script(&code) {
                            ParseOutcome::Ast(s) => s,
                            ParseOutcome::Fallback(r) => return Err(r),
                        };
                        self.preflight_script(&parsed)?;
                        let vals = self.call_ps1_script_dot_source(&parsed, &[], input)?;
                        let ok = self.thrown.is_none() && !self.terminated;
                        let _ = (ea_silent, ea_stop);
                        return Ok((vals, Vec::new(), ok));
                    }

                    let overlapped = CoreutilsBridge::is_overlapped_alias(&cmd_name);
                    let eval_raw_flags: Vec<Option<String>> =
                        builtin_args.iter().map(|a| a.as_str()).collect();
                    let prefer_cu =
                        overlapped && CoreutilsBridge::prefer_coreutils(&self.env_map);
                    let preflight_res = if prefer_cu {
                        Err("PS_PREFER_COREUTILS=1".into())
                    } else {
                        preflight_builtin(builtin, &cmd_name, &eval_raw_flags)
                    };

                    match preflight_res {
                        Ok(()) => {
                            // Split borrow cleanly via temporary take of cwd / dir_stack
                            let mut cwd = std::mem::take(&mut self.cwd);
                            let mut dir_stack = std::mem::take(&mut self.dir_stack);
                            let mut ctx = BuiltinContext {
                                cwd: &mut cwd,
                                dir_stack: &mut dir_stack,
                                input,
                            };
                            let res =
                                run_builtin(builtin, &cmd_name, &builtin_args, &mut ctx, self);
                            self.cwd = cwd;
                            self.dir_stack = dir_stack;

                            let res = res?;
                            return Ok(apply_common(self, res, common_params));
                        }
                        Err(err) => {
                            if overlapped {
                                routed_coreutils =
                                    self.coreutils.resolve(&cmd_name, &self.cwd, &self.env_map);
                                if routed_coreutils.is_none() {
                                    return Err(err);
                                }
                            } else {
                                return Err(err);
                            }
                        }
                    }
                }

                // Native external executable or coreutils applet (with PS 7.5 unquoted `~` expansion
                // and `$PSNativeCommandArgumentPassing` Standard / Windows / Legacy dispatch)
                let home = self.home_dir();
                let mut native_args: Vec<NativeArg> = Vec::new();
                for (eval_arg, origin) in eval_args_flagged {
                    match eval_arg {
                        EvalArg::Value(v) => {
                            let s = v.to_ps_string();
                            match origin {
                                ArgOrigin::UnquotedWord => native_args.push(NativeArg {
                                    text: expand_tilde_with_home(&s, home.as_deref()),
                                    verbatim: false,
                                }),
                                ArgOrigin::Verbatim => native_args.push(NativeArg {
                                    text: s,
                                    verbatim: true,
                                }),
                                ArgOrigin::Normal => native_args.push(NativeArg {
                                    text: s,
                                    verbatim: false,
                                }),
                            }
                        }
                        EvalArg::List(vals) => {
                            let joined = vals
                                .iter()
                                .map(|v| v.to_ps_string())
                                .collect::<Vec<_>>()
                                .join(",");
                            native_args.push(NativeArg {
                                text: joined,
                                verbatim: false,
                            });
                        }
                        EvalArg::ScriptBlock(_) => {
                            return Err("script block passed to external executable".into());
                        }
                    }
                }

                let (exe_path, prefix_args) = if let Some(m) = routed_coreutils {
                    (m.binary, m.prefix_args)
                } else if let Some(p) =
                    platform::resolve_executable(&cmd_name, &self.cwd, self.path_env())
                {
                    (p, Vec::new())
                } else if let Some(m) = self.coreutils.resolve(&cmd_name, &self.cwd, &self.env_map)
                {
                    (m.binary, m.prefix_args)
                } else {
                    return Err(format!("command '{}' not found at runtime", cmd_name));
                };

                if platform::is_ps1_script(&exe_path) {
                    let raw = std::fs::read_to_string(&exe_path).map_err(|e| {
                        format!("failed reading script '{}': {}", exe_path.display(), e)
                    })?;
                    let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
                    let script_ast = match parse_script(clean) {
                        ParseOutcome::Ast(s) => s,
                        ParseOutcome::Fallback(r) => return Err(r),
                    };
                    let ps1_eval_args: Vec<EvalArg> = native_args
                        .into_iter()
                        .map(|a| EvalArg::Value(Value::String(a.text)))
                        .collect();
                    let prev_root = self.vars.get("psscriptroot").cloned();
                    let prev_cmd_path = self.vars.get("pscommandpath").cloned();
                    self.set_script_path(&exe_path);
                    let call_res = if cmd.invoke_mode == InvokeMode::DotSource {
                        self.call_ps1_script_dot_source(&script_ast, &ps1_eval_args, input)
                    } else {
                        self.call_ps1_script(&script_ast, &ps1_eval_args, input)
                    };
                    match prev_root {
                        Some(v) => {
                            self.vars.insert("psscriptroot".into(), v);
                        }
                        None => {
                            self.vars.remove("psscriptroot");
                        }
                    }
                    match prev_cmd_path {
                        Some(v) => {
                            self.vars.insert("pscommandpath".into(), v);
                        }
                        None => {
                            self.vars.remove("pscommandpath");
                        }
                    }
                    let vals = call_res?;
                    let ok = self.thrown.is_none() && !self.terminated;
                    return Ok((vals, Vec::new(), ok));
                }

                let arg_style = self.native_argument_passing_style();
                let mut proc_cmd =
                    native_args::build_command(&exe_path, &prefix_args, &native_args, arg_style);

                proc_cmd.current_dir(&self.cwd);
                proc_cmd.env_clear();
                for (orig_k, v) in self.env_map.values() {
                    proc_cmd.env(orig_k, v);
                }

                let stdin_bytes = if input.is_empty() {
                    Vec::new()
                } else {
                    render_values_standalone(input)
                };

                // Direct pass-through for top-level, unredirected final external commands:
                // streams stdout/stderr live to the terminal with TTY colors/progress bars intact!
                if passthrough {
                    self.flush_top_level_output();
                    let _ = io::stderr().flush();

                    proc_cmd.stdout(Stdio::inherit()).stderr(Stdio::inherit());
                    if stdin_bytes.is_empty() {
                        proc_cmd.stdin(Stdio::inherit());
                        let mut child = proc_cmd
                            .spawn()
                            .map_err(|e| format!("failed spawning '{}': {}", exe_path.display(), e))?;
                        let _job = proc_guard::ChildJobGuard::attach(&child);
                        let status = child
                            .wait()
                            .map_err(|e| format!("failed waiting for '{}': {}", exe_path.display(), e))?;
                        let code = status.code().unwrap_or(1);
                        self.last_exit_code = Some(code);
                        if proc_guard::is_interrupted() {
                            self.terminated = true;
                            return Ok((Vec::new(), Vec::new(), false));
                        }
                        if code != 0
                            && self.native_use_error_action_preference()
                            && self.error_action_is_stop()
                        {
                            self.terminated = true;
                            let msg = format!("{}\n", i18n::err_native_exit(&cmd_name, code));
                            return Ok((Vec::new(), msg.into_bytes(), false));
                        }
                        return Ok((Vec::new(), Vec::new(), code == 0));
                    } else {
                        proc_cmd.stdin(Stdio::piped());
                        let mut child = proc_cmd
                            .spawn()
                            .map_err(|e| format!("failed spawning '{}': {}", exe_path.display(), e))?;
                        let _job = proc_guard::ChildJobGuard::attach(&child);
                        if let Some(mut child_stdin) = child.stdin.take() {
                            let _ = child_stdin.write_all(&stdin_bytes);
                        }
                        let status = child
                            .wait()
                            .map_err(|e| format!("failed waiting for '{}': {}", exe_path.display(), e))?;
                        let code = status.code().unwrap_or(1);
                        self.last_exit_code = Some(code);
                        if proc_guard::is_interrupted() {
                            self.terminated = true;
                            return Ok((Vec::new(), Vec::new(), false));
                        }
                        if code != 0
                            && self.native_use_error_action_preference()
                            && self.error_action_is_stop()
                        {
                            self.terminated = true;
                            let msg = format!("{}\n", i18n::err_native_exit(&cmd_name, code));
                            return Ok((Vec::new(), msg.into_bytes(), false));
                        }
                        return Ok((Vec::new(), Vec::new(), code == 0));
                    }
                }

                if stdin_bytes.is_empty() {
                    proc_cmd.stdin(Stdio::null());
                } else {
                    proc_cmd.stdin(Stdio::piped());
                }
                proc_cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

                let mut child = proc_cmd
                    .spawn()
                    .map_err(|e| format!("failed spawning '{}': {}", exe_path.display(), e))?;
                let _job = proc_guard::ChildJobGuard::attach(&child);

                if !stdin_bytes.is_empty() {
                    if let Some(mut child_stdin) = child.stdin.take() {
                        let _ = child_stdin.write_all(&stdin_bytes);
                    }
                }

                let output = child
                    .wait_with_output()
                    .map_err(|e| format!("failed waiting for '{}': {}", exe_path.display(), e))?;

                let code = output.status.code().unwrap_or(1);
                self.last_exit_code = Some(code);
                let ok = code == 0;
                let vals = if output.stdout.is_empty() {
                    Vec::new()
                } else {
                    vec![Value::RawBytes(output.stdout)]
                };
                let mut stderr_bytes = output.stderr;
                if !ok
                    && self.native_use_error_action_preference()
                    && self.error_action_is_stop()
                {
                    self.terminated = true;
                    let msg = format!("{}\n", i18n::err_native_exit(&cmd_name, code));
                    stderr_bytes.extend_from_slice(msg.as_bytes());
                }
                Ok((vals, stderr_bytes, ok))
            }
        }
    }

    fn eval_command_args(
        &mut self,
        args: &[CommandArg],
    ) -> Result<Vec<(EvalArg, ArgOrigin)>, String> {
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            match arg {
                CommandArg::Splat(var_name) => {
                    let val = self.resolve_var(var_name);
                    match val {
                        Value::Null => {}
                        Value::Hashtable(entries) | Value::Object(entries) => {
                            for (k, v) in entries {
                                let flag = if k.starts_with('-') {
                                    k
                                } else {
                                    format!("-{}", k)
                                };
                                match v {
                                    Value::Bool(true) => {
                                        out.push((
                                            EvalArg::Value(Value::String(flag)),
                                            ArgOrigin::Normal,
                                        ));
                                    }
                                    Value::Bool(false) => {
                                        // Omit switch when splatted with `$false`
                                    }
                                    Value::ScriptBlock(sb) => {
                                        out.push((
                                            EvalArg::Value(Value::String(flag)),
                                            ArgOrigin::Normal,
                                        ));
                                        out.push((EvalArg::ScriptBlock(sb), ArgOrigin::Normal));
                                    }
                                    other => {
                                        out.push((
                                            EvalArg::Value(Value::String(flag)),
                                            ArgOrigin::Normal,
                                        ));
                                        out.push((EvalArg::Value(other), ArgOrigin::Normal));
                                    }
                                }
                            }
                        }
                        Value::Array(items) => {
                            for item in items {
                                out.push((EvalArg::Value(item), ArgOrigin::Normal));
                            }
                        }
                        other => {
                            out.push((EvalArg::Value(other), ArgOrigin::Normal));
                        }
                    }
                }
                CommandArg::Verbatim(raw) => {
                    let lookup: HashMap<String, String> = self
                        .env_map
                        .iter()
                        .map(|(k, (_, v))| (k.to_ascii_uppercase(), v.clone()))
                        .collect();
                    let expanded = platform::expand_percent_vars(raw, &lookup);
                    out.push((
                        EvalArg::Value(Value::String(expanded)),
                        ArgOrigin::Verbatim,
                    ));
                }
                other => {
                    let origin = if matches!(
                        other,
                        CommandArg::Word(w) if !w.quoted && !w.single_quoted
                    ) {
                        ArgOrigin::UnquotedWord
                    } else {
                        ArgOrigin::Normal
                    };
                    out.push((self.eval_command_arg(other)?, origin));
                }
            }
        }
        Ok(out)
    }

    fn eval_command_arg(&mut self, arg: &CommandArg) -> Result<EvalArg, String> {
        match arg {
            CommandArg::Word(w) => Ok(EvalArg::Value(self.expand_word(w)?)),
            CommandArg::Expr(e) => Ok(EvalArg::Value(self.eval_expr(e)?)),
            CommandArg::ScriptBlock(s) => Ok(EvalArg::ScriptBlock(s.clone())),
            CommandArg::Splat(var_name) => Ok(EvalArg::Value(self.resolve_var(var_name))),
            CommandArg::Verbatim(raw) => Ok(EvalArg::Value(Value::String(raw.clone()))),
            CommandArg::List(items) => {
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    match self.eval_command_arg(item)? {
                        EvalArg::Value(v) => vals.push(v),
                        EvalArg::List(sub) => vals.extend(sub),
                        EvalArg::ScriptBlock(_) => {
                            return Err("script block inside argument list".into());
                        }
                    }
                }
                Ok(EvalArg::List(vals))
            }
        }
    }

    // --- Expression Evaluator ---

    fn eval_expr(&mut self, expr: &Expr) -> Result<Value, String> {
        match expr {
            Expr::Null => Ok(Value::Null),
            Expr::Bool(b) => Ok(Value::Bool(*b)),
            Expr::Int(n) => Ok(Value::Int(*n)),
            Expr::Float(f) => Ok(Value::Float(*f)),
            Expr::String(w) => self.expand_word(w),
            Expr::Var(name) => Ok(self.resolve_var(name)),
            Expr::EnvVar(name) => Ok(self.resolve_env(name)),
            Expr::UsingVar(name) => Ok(self.resolve_using(name)),
            Expr::ArrayLiteral(items) => {
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(self.eval_expr(item)?);
                }
                Ok(Value::Array(vals))
            }
            Expr::ArraySubExpr(script) => {
                let mut vals = Vec::new();
                for stmt in &script.statements {
                    // PowerShell `@($null)` / `@([object[]]$null)` preserves a single `$null` element,
                    // while `@()` stays empty and `@([void]1)` emits nothing!
                    if let Statement::Chain(c) = stmt {
                        if c.rest.is_empty() && c.first.elements.len() == 1 && c.first.elements[0].redirections.is_empty() {
                            if let ElementKind::Expr(ref e) = c.first.elements[0].kind {
                                if !matches!(e, Expr::Cast { type_name: CastType::Void, .. }) {
                                    let v = self.eval_expr(e)?;
                                    match v {
                                        Value::Array(items) => vals.extend(items),
                                        Value::DotNetObj(obj) => {
                                            let action = obj.lock().ok().map(|guard| {
                                                if guard.is_automation_null() {
                                                    None
                                                } else if let Some(items) = guard.as_items() {
                                                    Some(Ok(items))
                                                } else {
                                                    Some(Err(()))
                                                }
                                            });
                                            match action {
                                                Some(None) => {}
                                                Some(Some(Ok(items))) => vals.extend(items),
                                                _ => vals.push(Value::DotNetObj(obj)),
                                            }
                                        }
                                        other => vals.push(other),
                                    }
                                    continue;
                                }
                            }
                        }
                    }
                    self.exec_statement(stmt, Some(&mut vals), false)?;
                    if self.explicit_exit.is_some()
                        || self.terminated
                        || self.return_signal
                        || self.thrown.is_some()
                    {
                        break;
                    }
                }
                Ok(Value::Array(vals))
            }
            Expr::SubExpr(script) => {
                let mut vals = Vec::new();
                self.exec_statements(&script.statements, Some(&mut vals), false)?;
                Ok(collapse_values(vals))
            }
            Expr::Paren(chain) => {
                // In PowerShell, parenthesized assignment `($a = 1)` both assigns AND evaluates to the assigned value!
                if chain.rest.is_empty()
                    && chain.first.elements.len() == 1
                    && chain.first.elements[0].redirections.is_empty()
                {
                    if let ElementKind::Assign { target, op, value } = &chain.first.elements[0].kind
                    {
                        return self.exec_assign(target, *op, value);
                    }
                }
                let vals = self.execute_chain(chain, false)?;
                Ok(collapse_values(vals))
            }
            Expr::Hashtable(pairs) => {
                let mut entries = Vec::with_capacity(pairs.len());
                for (k, v_expr) in pairs {
                    entries.push((k.clone(), self.eval_expr(v_expr)?));
                }
                Ok(Value::Hashtable(entries))
            }
            Expr::ScriptBlock(s) => Ok(Value::ScriptBlock(s.clone())),
            Expr::TypeLiteral(name) => Ok(Value::Type(name.clone())),
            Expr::Cast { type_name, expr } => {
                let val = self.eval_expr(expr)?;
                self.cast_value(*type_name, val)
            }
            Expr::DynamicCast { type_name, expr } => {
                let val = self.eval_expr(expr)?;
                match type_name.to_ascii_lowercase().as_str() {
                    "intptr" | "uintptr" | "system.intptr" | "system.uintptr" => val
                        .to_i64()
                        .map(Value::Int)
                        .ok_or_else(|| format!("cannot cast {:?} to [{}]", val, type_name)),
                    "ref" | "psreference" | "system.management.automation.psreference" => Ok(val),
                    _ => Err(format!("unsupported type cast '[{}]'", type_name)),
                }
            }
            Expr::Unary { op, expr } => {
                let val = self.eval_expr(expr)?;
                match op {
                    UnaryOp::Not => Ok(Value::Bool(!val.is_truthy())),
                    UnaryOp::BitNot => {
                        let n = val.to_i64().ok_or("cannot apply '-bnot' to non-integer")?;
                        Ok(Value::Int(!n))
                    }
                    UnaryOp::Split => {
                        let inputs = match val {
                            Value::Array(items) => items,
                            other => vec![other],
                        };
                        let mut parts = Vec::new();
                        for item in inputs {
                            for p in item.to_ps_string().split_whitespace() {
                                parts.push(Value::String(p.to_string()));
                            }
                        }
                        Ok(Value::Array(parts))
                    }
                    UnaryOp::Neg => match val {
                        Value::Int(n) => Ok(Value::Int(-n)),
                        Value::Float(f) => Ok(Value::Float(-f)),
                        other => other
                            .to_f64()
                            .map(|f| Value::Float(-f))
                            .ok_or("cannot negate value".into()),
                    },
                    UnaryOp::Pos => match val {
                        Value::Int(n) => Ok(Value::Int(n)),
                        Value::Float(f) => Ok(Value::Float(f)),
                        other => other
                            .to_i64()
                            .map(Value::Int)
                            .or_else(|| other.to_f64().map(Value::Float))
                            .ok_or("cannot apply unary '+'".into()),
                    },
                }
            }
            Expr::Ternary {
                cond,
                then_expr,
                else_expr,
            } => {
                if self.eval_expr(cond)?.is_truthy() {
                    self.eval_expr(then_expr)
                } else {
                    self.eval_expr(else_expr)
                }
            }
            Expr::Member { target, property } => {
                let t = self.eval_expr(target)?;
                Ok(t.get_property(property))
            }
            Expr::NullMember { target, property } => {
                let t = self.eval_expr(target)?;
                if t.is_null() {
                    Ok(Value::Null)
                } else {
                    Ok(t.get_property(property))
                }
            }
            Expr::DynamicMember {
                target,
                property,
                null_conditional,
            } => {
                let t = self.eval_expr(target)?;
                if *null_conditional && t.is_null() {
                    return Ok(Value::Null);
                }
                let prop_name = self.eval_expr(property)?.to_ps_string();
                Ok(t.get_property(&prop_name))
            }
            Expr::Index { target, index } => {
                let t = self.eval_expr(target)?;
                let i = self.eval_expr(index)?;
                Ok(t.get_index(&i))
            }
            Expr::NullIndex { target, index } => {
                let t = self.eval_expr(target)?;
                if t.is_null() {
                    Ok(Value::Null)
                } else {
                    let i = self.eval_expr(index)?;
                    Ok(t.get_index(&i))
                }
            }
            Expr::MethodCall {
                target,
                method,
                args,
                null_conditional,
            } => {
                let mut evaled_args = Vec::with_capacity(args.len());
                for a in args {
                    evaled_args.push(self.eval_expr(a)?);
                }

                // Support in-place mutating Hashtable methods like `$h.Add('k', 1)` / `$h.Remove('k')`
                if methods::is_mutating_hashtable_method(method) {
                    if let Expr::Var(var_name) = target.as_ref() {
                        let key = var_name.to_ascii_lowercase();
                        if let Some(val) = self.vars.get_mut(&key) {
                            if *null_conditional && val.is_null() {
                                return Ok(Value::Null);
                            }
                            if matches!(val, Value::Hashtable(_)) {
                                return methods::invoke_mutating_hashtable(val, method, &evaled_args);
                            }
                        }
                    }
                }

                let t = self.eval_expr(target)?;
                if *null_conditional && t.is_null() {
                    return Ok(Value::Null);
                }
                // PowerShell 7 intrinsic collection methods `.Where({ ... })` and `.ForEach({ ... })`
                if method.eq_ignore_ascii_case("where") {
                    if let Some(Value::ScriptBlock(sb)) = evaled_args.first() {
                        let items = match t {
                            Value::Null => Vec::new(),
                            Value::Array(a) => a,
                            other => vec![other],
                        };
                        let mut kept = Vec::new();
                        for item in items {
                            let res = self.eval_block_with_item(sb, &item)?;
                            if collapse_values(res).is_truthy() {
                                kept.push(item);
                            }
                        }
                        return Ok(Value::Array(kept));
                    }
                }
                if method.eq_ignore_ascii_case("foreach") {
                    if let Some(Value::ScriptBlock(sb)) = evaled_args.first() {
                        let items = match t {
                            Value::Null => Vec::new(),
                            Value::Array(a) => a,
                            other => vec![other],
                        };
                        let mut out = Vec::new();
                        for item in items {
                            out.extend(self.eval_block_with_item(sb, &item)?);
                        }
                        return Ok(Value::Array(out));
                    }
                }
                if let Value::DotNetObj(ref obj_arc) = t {
                    if method.eq_ignore_ascii_case("gettype") {
                        return methods::invoke_method(&t, method, &evaled_args);
                    }
                    let res = obj_arc
                        .lock()
                        .map_err(|_| "DotNetObj lock poisoned".to_string())?
                        .invoke(method, &evaled_args);
                    return match res {
                        Ok(InvokeResult::Value(v)) => Ok(v),
                        Ok(InvokeResult::ReturnSelf) => Ok(Value::DotNetObj(std::sync::Arc::clone(obj_arc))),
                        Err(e) => self.handle_dotnet_error(e),
                    };
                }
                methods::invoke_method(&t, method, &evaled_args)
            }
            Expr::StaticMember { target, property } => {
                let type_name = self.resolve_static_target_type(target)?;
                let Some(ty) = dotnet::registry().resolve(&type_name) else {
                    return Err(format!(
                        ".NET static member access '[{}]::{}'",
                        type_name, property
                    ));
                };
                let ctx = DotNetCtx {
                    cwd: &self.cwd,
                    env_map: &self.env_map,
                };
                match ty.get_static_prop(property, &ctx) {
                    Ok(v) => Ok(v),
                    Err(e) => self.handle_dotnet_error(e),
                }
            }
            Expr::StaticMethodCall {
                target,
                method,
                args,
            } => {
                let type_name = self.resolve_static_target_type(target)?;
                let mut evaled_args = Vec::with_capacity(args.len());
                for a in args {
                    evaled_args.push(self.eval_expr(a)?);
                }
                let Some(ty) = dotnet::registry().resolve(&type_name) else {
                    return Err(format!(
                        ".NET static member access '[{}]::{}()'",
                        type_name, method
                    ));
                };
                let ctx = DotNetCtx {
                    cwd: &self.cwd,
                    env_map: &self.env_map,
                };
                match ty.invoke_static(method, &evaled_args, &ctx) {
                    Ok(v) => Ok(v),
                    Err(e) => self.handle_dotnet_error(e),
                }
            }
            Expr::PostfixStep { var_name, delta } => {
                let key = var_name.to_ascii_lowercase();
                let cur = self
                    .vars
                    .get(&key)
                    .and_then(|v| v.to_i64())
                    .unwrap_or(0);
                self.vars.insert(key, Value::Int(cur + delta));
                Ok(Value::Int(cur))
            }
            Expr::PrefixStep { var_name, delta } => {
                let key = var_name.to_ascii_lowercase();
                let cur = self
                    .vars
                    .get(&key)
                    .and_then(|v| v.to_i64())
                    .unwrap_or(0);
                let next = cur + delta;
                self.vars.insert(key, Value::Int(next));
                Ok(Value::Int(next))
            }
            Expr::MemberStep {
                var_name,
                property,
                delta,
                prefix,
            } => {
                let key = var_name.to_ascii_lowercase();
                let cur = self
                    .vars
                    .get(&key)
                    .map(|v| v.get_property(property))
                    .and_then(|v| v.to_i64())
                    .unwrap_or(0);
                let next = cur + delta;
                if let Some(obj) = self.vars.get_mut(&key) {
                    set_object_property(obj, property, Value::Int(next));
                }
                Ok(Value::Int(if *prefix { next } else { cur }))
            }
            Expr::Binary { op, lhs, rhs } => self.eval_binary(*op, lhs, rhs),
        }
    }

    fn resolve_static_target_type(&mut self, target: &Expr) -> Result<String, String> {
        if let Expr::TypeLiteral(name) = target {
            return Ok(name.clone());
        }
        let val = self.eval_expr(target)?;
        match val {
            Value::Type(t) => Ok(t),
            other => Ok(other.ps_type_info().1.to_string()),
        }
    }

    fn handle_dotnet_error(&mut self, err: DotNetError) -> Result<Value, String> {
        match err {
            DotNetError::RuntimeException { type_name, message } => {
                self.thrown = Some(make_typed_error_object(&type_name, message));
                self.last_success = false;
                Ok(Value::Null)
            }
            other => Err(other
                .to_fallback_reason()
                .unwrap_or_else(|| ".NET static member access".into())),
        }
    }

    fn eval_binary(&mut self, op: BinaryOp, lhs_expr: &Expr, rhs_expr: &Expr) -> Result<Value, String> {
        // Short-circuiting operators
        match op {
            BinaryOp::And => {
                let l = self.eval_expr(lhs_expr)?;
                if !l.is_truthy() {
                    return Ok(Value::Bool(false));
                }
                let r = self.eval_expr(rhs_expr)?;
                return Ok(Value::Bool(r.is_truthy()));
            }
            BinaryOp::Or => {
                let l = self.eval_expr(lhs_expr)?;
                if l.is_truthy() {
                    return Ok(Value::Bool(true));
                }
                let r = self.eval_expr(rhs_expr)?;
                return Ok(Value::Bool(r.is_truthy()));
            }
            BinaryOp::NullCoalesce => {
                let l = self.eval_expr(lhs_expr)?;
                if !l.is_null() {
                    return Ok(l);
                }
                return self.eval_expr(rhs_expr);
            }
            _ => {}
        }

        let lhs = self.eval_expr(lhs_expr)?;
        let rhs = self.eval_expr(rhs_expr)?;

        match op {
            BinaryOp::Xor => Ok(Value::Bool(lhs.is_truthy() ^ rhs.is_truthy())),
            BinaryOp::Add => eval_add(&lhs, &rhs),
            BinaryOp::Sub => eval_sub(&lhs, &rhs),
            BinaryOp::Mul => eval_mul(&lhs, &rhs),
            BinaryOp::Div => {
                let a = lhs.to_f64().ok_or("invalid LHS for '/'")?;
                let b = rhs.to_f64().ok_or("invalid RHS for '/'")?;
                if b == 0.0 {
                    self.thrown = Some(make_typed_error_object(
                        "System.DivideByZeroException",
                        "Attempted to divide by zero.".into(),
                    ));
                    self.last_success = false;
                    return Ok(Value::Null);
                }
                let q = a / b;
                if q.fract() == 0.0 && q.abs() < i64::MAX as f64 {
                    Ok(Value::Int(q as i64))
                } else {
                    Ok(Value::Float(q))
                }
            }
            BinaryOp::Mod => match (lhs.to_i64(), rhs.to_i64()) {
                (Some(_), Some(0)) => {
                    self.thrown = Some(make_typed_error_object(
                        "System.DivideByZeroException",
                        "Attempted to divide by zero.".into(),
                    ));
                    self.last_success = false;
                    Ok(Value::Null)
                }
                (Some(a), Some(b)) => Ok(Value::Int(a % b)),
                _ => Err("invalid operands for '%'".into()),
            },
            BinaryOp::BitAnd => match (lhs.to_i64(), rhs.to_i64()) {
                (Some(a), Some(b)) => Ok(Value::Int(a & b)),
                _ => Err("invalid operands for '-band'".into()),
            },
            BinaryOp::BitOr => match (lhs.to_i64(), rhs.to_i64()) {
                (Some(a), Some(b)) => Ok(Value::Int(a | b)),
                _ => Err("invalid operands for '-bor'".into()),
            },
            BinaryOp::BitXor => match (lhs.to_i64(), rhs.to_i64()) {
                (Some(a), Some(b)) => Ok(Value::Int(a ^ b)),
                _ => Err("invalid operands for '-bxor'".into()),
            },
            BinaryOp::Shl => match (lhs.to_i64(), rhs.to_i64()) {
                (Some(a), Some(b)) => Ok(Value::Int(a.wrapping_shl((b & 63) as u32))),
                _ => Err("invalid operands for '-shl'".into()),
            },
            BinaryOp::Shr => match (lhs.to_i64(), rhs.to_i64()) {
                (Some(a), Some(b)) => Ok(Value::Int(a.wrapping_shr((b & 63) as u32))),
                _ => Err("invalid operands for '-shr'".into()),
            },
            BinaryOp::Format => {
                let template = lhs.to_ps_string();
                let fmt_args = match rhs {
                    Value::Array(items) => items,
                    other => vec![other],
                };
                Ok(Value::String(methods::format_ps_string(
                    &template, &fmt_args,
                )?))
            }
            BinaryOp::Range => {
                // PowerShell 7 character range expansion: `'A'..'E'`, `'c'..'a'`
                if let (Value::String(sa), Value::String(sb)) = (&lhs, &rhs) {
                    let ca: Vec<char> = sa.chars().collect();
                    let cb: Vec<char> = sb.chars().collect();
                    if ca.len() == 1 && cb.len() == 1 {
                        let a = ca[0] as u32;
                        let b = cb[0] as u32;
                        if a.abs_diff(b) > 100_000 {
                            return Err("character range too large".into());
                        }
                        let mut vals = Vec::new();
                        if a <= b {
                            for cp in a..=b {
                                if let Some(ch) = char::from_u32(cp) {
                                    vals.push(Value::String(ch.to_string()));
                                }
                            }
                        } else {
                            let mut cp = a;
                            loop {
                                if let Some(ch) = char::from_u32(cp) {
                                    vals.push(Value::String(ch.to_string()));
                                }
                                if cp == b {
                                    break;
                                }
                                cp -= 1;
                            }
                        }
                        return Ok(Value::Array(vals));
                    }
                }
                let a = lhs.to_i64().ok_or("non-integer range start")?;
                let b = rhs.to_i64().ok_or("non-integer range end")?;
                if (b - a).abs() > 100_000 {
                    return Err("range too large".into());
                }
                let mut vals = Vec::new();
                if a <= b {
                    for n in a..=b {
                        vals.push(Value::Int(n));
                    }
                } else {
                    let mut n = a;
                    while n >= b {
                        vals.push(Value::Int(n));
                        n -= 1;
                    }
                }
                Ok(Value::Array(vals))
            }
            BinaryOp::Join => {
                let sep = rhs.to_ps_string();
                let joined = match lhs {
                    Value::Array(items) => items
                        .iter()
                        .map(|v| v.to_ps_string())
                        .collect::<Vec<_>>()
                        .join(&sep),
                    Value::DotNetObj(ref obj) => {
                        if let Some(items) = obj.lock().ok().and_then(|g| g.as_items()) {
                            items
                                .iter()
                                .map(|v| v.to_ps_string())
                                .collect::<Vec<_>>()
                                .join(&sep)
                        } else {
                            lhs.to_ps_string()
                        }
                    }
                    other => other.to_ps_string(),
                };
                Ok(Value::String(joined))
            }
            BinaryOp::Split(cs) => {
                let (pat_val, max_substrings, opts_str) = match &rhs {
                    Value::Array(arr) => (
                        arr.first().cloned().unwrap_or(Value::Null),
                        arr.get(1).and_then(|v| v.to_i64()).unwrap_or(0),
                        arr.get(2).map(|v| v.to_ps_string()).unwrap_or_default(),
                    ),
                    other => (other.clone(), 0, String::new()),
                };

                // ScriptBlock predicate: `"a::b::c::d" -split { $_ -eq 'b' -or $_ -eq 'C' }, $max`
                if let Value::ScriptBlock(sb) = pat_val {
                    let inputs = match lhs {
                        Value::Array(items) => items,
                        other => vec![other],
                    };
                    let mut out = Vec::new();
                    for item in inputs {
                        let s = item.to_ps_string();
                        if max_substrings == 1 || max_substrings == -1 {
                            out.push(Value::String(s));
                            continue;
                        }
                        let chars: Vec<char> = s.chars().collect();
                        let mut match_indices = Vec::new();
                        for (ci, &ch) in chars.iter().enumerate() {
                            let ch_val = Value::String(ch.to_string());
                            let pred_out = self.eval_block_with_item(&sb, &ch_val)?;
                            if collapse_values(pred_out).is_truthy() {
                                match_indices.push(ci);
                            }
                        }
                        let selected: &[usize] = if max_substrings > 1 {
                            let lim = (max_substrings as usize).saturating_sub(1);
                            &match_indices[..lim.min(match_indices.len())]
                        } else if max_substrings < -1 {
                            let lim = (max_substrings.unsigned_abs() as usize).saturating_sub(1);
                            let start = match_indices.len().saturating_sub(lim);
                            &match_indices[start..]
                        } else {
                            &match_indices[..]
                        };
                        let mut last = 0usize;
                        for &idx in selected {
                            out.push(Value::String(chars[last..idx].iter().collect()));
                            last = idx + 1;
                        }
                        out.push(Value::String(chars[last..].iter().collect()));
                    }
                    return Ok(Value::Array(out));
                }

                let mut pat = pat_val.to_ps_string();
                let mut case_insensitive = !cs;
                let mut ignore_ws = false;
                let mut multiline = false;
                let mut singleline = false;
                let mut simple_match = false;
                let mut explicit_regex = false;
                for opt in opts_str.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    match opt.to_ascii_lowercase().as_str() {
                        "simplematch" => simple_match = true,
                        "regexmatch" => explicit_regex = true,
                        "ignorecase" => case_insensitive = true,
                        "casesensitive" => case_insensitive = false,
                        "ignorepatternwhitespace" => ignore_ws = true,
                        "multiline" => multiline = true,
                        "singleline" => singleline = true,
                        "cultureinvariant" | "explicitcapture" => {}
                        other => return Err(format!("unsupported -split option '{}'", other)),
                    }
                }
                if simple_match && (explicit_regex || ignore_ws || multiline || singleline) {
                    self.thrown = Some(make_error_object(
                        "SimpleMatch cannot be combined with RegexMatch or regex options".into(),
                    ));
                    self.last_success = false;
                    return Ok(Value::Null);
                }
                if simple_match {
                    pat = regex::escape(&pat);
                }
                let re = RegexBuilder::new(&pat)
                    .case_insensitive(case_insensitive)
                    .ignore_whitespace(ignore_ws)
                    .multi_line(multiline)
                    .dot_matches_new_line(singleline)
                    .build()
                    .map_err(|e| format!("invalid -split regex '{}': {}", pat, e))?;

                let inputs = match lhs {
                    Value::Array(items) => items,
                    other => vec![other],
                };
                let mut out = Vec::new();
                for item in inputs {
                    let s = item.to_ps_string();
                    for part in ps_regex_split(&s, &re, max_substrings) {
                        out.push(Value::String(part));
                    }
                }
                Ok(Value::Array(out))
            }
            BinaryOp::Replace(cs) => {
                let (pat, repl_val) = match &rhs {
                    Value::Array(arr) => (
                        arr.first().map(|v| v.to_ps_string()).unwrap_or_default(),
                        arr.get(1).cloned().unwrap_or(Value::String(String::new())),
                    ),
                    other => (other.to_ps_string(), Value::String(String::new())),
                };
                let re = RegexBuilder::new(&pat)
                    .case_insensitive(!cs)
                    .build()
                    .map_err(|e| format!("invalid -replace regex '{}': {}", pat, e))?;

                // PowerShell 7 ScriptBlock substitution callback: `"ID 000123" -replace "\b0+", { "X" * $_.Value.Length }`
                if let Value::ScriptBlock(sb) = repl_val {
                    let mut replace_one = |s: &str| -> Result<String, String> {
                        let mut result = String::with_capacity(s.len());
                        let mut last_end = 0usize;
                        for caps in re.captures_iter(s) {
                            let m = caps.get(0).unwrap();
                            result.push_str(s.get(last_end..m.start()).unwrap_or_default());
                            let match_obj = make_regex_match_object(s, &caps);
                            let out_vals = self.eval_block_with_item(&sb, &match_obj)?;
                            let replacement = collapse_values(out_vals).to_ps_string();
                            result.push_str(&replacement);
                            last_end = m.end();
                        }
                        result.push_str(s.get(last_end..).unwrap_or_default());
                        Ok(result)
                    };
                    return match lhs {
                        Value::Array(items) => {
                            let mut out = Vec::with_capacity(items.len());
                            for item in items {
                                out.push(Value::String(replace_one(&item.to_ps_string())?));
                            }
                            Ok(Value::Array(out))
                        }
                        other => Ok(Value::String(replace_one(&other.to_ps_string())?)),
                    };
                }

                let repl = repl_val.to_ps_string();
                match lhs {
                    Value::Array(items) => Ok(Value::Array(
                        items
                            .iter()
                            .map(|v| {
                                Value::String(
                                    re.replace_all(&v.to_ps_string(), repl.as_str()).into_owned(),
                                )
                            })
                            .collect(),
                    )),
                    other => Ok(Value::String(
                        re.replace_all(&other.to_ps_string(), repl.as_str())
                            .into_owned(),
                    )),
                }
            }
            BinaryOp::Is => Ok(Value::Bool(ps_is_type(&lhs, &rhs))),
            BinaryOp::IsNot => Ok(Value::Bool(!ps_is_type(&lhs, &rhs))),
            BinaryOp::As => Ok(self.ps_as_type(&lhs, &rhs)),
            BinaryOp::Match(cs) | BinaryOp::NotMatch(cs) if !matches!(lhs, Value::Array(_)) => {
                let pat = rhs.to_ps_string();
                let re = RegexBuilder::new(&pat)
                    .case_insensitive(!cs)
                    .build()
                    .map_err(|e| format!("invalid regex '{}': {}", pat, e))?;
                let text = lhs.to_ps_string();
                let hit = if let Some(caps) = re.captures(&text) {
                    self.populate_regex_matches(&re, &caps);
                    true
                } else {
                    false
                };
                Ok(Value::Bool(if matches!(op, BinaryOp::NotMatch(_)) {
                    !hit
                } else {
                    hit
                }))
            }
            BinaryOp::Contains(cs) | BinaryOp::NotContains(cs) => {
                let hit = match &lhs {
                    Value::Array(arr) => arr.iter().any(|x| ps_equals(x, &rhs, cs)),
                    other => ps_equals(other, &rhs, cs),
                };
                let res = if matches!(op, BinaryOp::NotContains(_)) {
                    !hit
                } else {
                    hit
                };
                Ok(Value::Bool(res))
            }
            BinaryOp::In(cs) | BinaryOp::NotIn(cs) => {
                let hit = match &rhs {
                    Value::Array(arr) => arr.iter().any(|x| ps_equals(&lhs, x, cs)),
                    other => ps_equals(&lhs, other, cs),
                };
                let res = if matches!(op, BinaryOp::NotIn(_)) {
                    !hit
                } else {
                    hit
                };
                Ok(Value::Bool(res))
            }
            // Comparison operators support PowerShell's array-filtering behavior when LHS is an Array!
            cmp_op => eval_comparison_op(cmp_op, &lhs, &rhs),
        }
    }

    fn apply_redirections(
        &mut self,
        redirs: &[Redirection],
        mut stdout: Vec<u8>,
        mut stderr: Vec<u8>,
    ) -> Result<(Vec<u8>, Vec<u8>), String> {
        for r in redirs {
            match (r.stream, &r.target) {
                (RedirStream::Error, RedirTarget::MergeToSuccess)
                | (RedirStream::All, RedirTarget::MergeToSuccess) => {
                    stdout.extend_from_slice(&stderr);
                    stderr.clear();
                }
                (RedirStream::Success, RedirTarget::Null) => stdout.clear(),
                (RedirStream::Error, RedirTarget::Null) => stderr.clear(),
                (RedirStream::All, RedirTarget::Null) => {
                    stdout.clear();
                    stderr.clear();
                }
                (RedirStream::Success, RedirTarget::File { path, append }) => {
                    let p = self.expand_word(path)?.to_ps_string();
                    self.write_redir_file(&p, *append, &stdout)?;
                    stdout.clear();
                }
                (RedirStream::Error, RedirTarget::File { path, append }) => {
                    let p = self.expand_word(path)?.to_ps_string();
                    self.write_redir_file(&p, *append, &stderr)?;
                    stderr.clear();
                }
                (RedirStream::All, RedirTarget::File { path, append }) => {
                    let p = self.expand_word(path)?.to_ps_string();
                    let mut combined = Vec::with_capacity(stdout.len() + stderr.len());
                    combined.extend_from_slice(&stdout);
                    combined.extend_from_slice(&stderr);
                    self.write_redir_file(&p, *append, &combined)?;
                    stdout.clear();
                    stderr.clear();
                }
                (RedirStream::Success, RedirTarget::MergeToSuccess) => {}
            }
        }
        Ok((stdout, stderr))
    }

    fn write_redir_file(&self, raw_path: &str, append: bool, bytes: &[u8]) -> Result<(), String> {
        let full = resolve_path(&self.cwd, raw_path);
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .append(append)
            .truncate(!append)
            .open(&full)
            .map_err(|e| format!("failed opening redirection target '{}': {}", full.display(), e))?;
        f.write_all(bytes)
            .map_err(|e| format!("failed writing redirection target '{}': {}", full.display(), e))?;
        Ok(())
    }

    fn expand_word(&mut self, word: &Word) -> Result<Value, String> {
        if word.single_quoted {
            let s: String = word
                .parts
                .iter()
                .filter_map(|p| match p {
                    WordPart::Literal(lit) => Some(lit.as_str()),
                    _ => None,
                })
                .collect();
            return Ok(Value::String(s));
        }

        if !word.quoted && word.parts.len() == 1 {
            return match &word.parts[0] {
                WordPart::Literal(s) => Ok(Value::String(s.clone())),
                WordPart::Var(v) => Ok(self.resolve_var(v)),
                WordPart::EnvVar(e) => Ok(self.resolve_env(e)),
                WordPart::UsingVar(u) => Ok(self.resolve_using(u)),
                WordPart::SubExpr(script) => {
                    let mut vals = Vec::new();
                    self.exec_statements(&script.statements, Some(&mut vals), false)?;
                    Ok(collapse_values(vals))
                }
            };
        }

        let mut out = String::new();
        for part in &word.parts {
            match part {
                WordPart::Literal(s) => out.push_str(s),
                WordPart::Var(v) => out.push_str(&self.resolve_var(v).to_ps_string()),
                WordPart::EnvVar(e) => out.push_str(&self.resolve_env(e).to_ps_string()),
                WordPart::UsingVar(u) => out.push_str(&self.resolve_using(u).to_ps_string()),
                WordPart::SubExpr(script) => {
                    let mut vals = Vec::new();
                    self.exec_statements(&script.statements, Some(&mut vals), false)?;
                    let v = collapse_values(vals);
                    out.push_str(&v.to_ps_string());
                }
            }
        }
        Ok(Value::String(out))
    }

    fn resolve_var(&self, name: &str) -> Value {
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "null" => Value::Null,
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            "?" => Value::Bool(self.last_success),
            "lastexitcode" => self
                .last_exit_code
                .map(|c| Value::Int(c as i64))
                .unwrap_or(Value::Null),
            "psitem" => self.vars.get("_").cloned().unwrap_or(Value::Null),
            "home" => self
                .home_dir()
                .map(Value::String)
                .unwrap_or(Value::Null),
            "pwd" => Value::PathInfo(
                crate::builtins::strip_verbatim_prefix(&self.cwd)
                    .to_string_lossy()
                    .into_owned(),
            ),
            "iswindows" => Value::Bool(cfg!(windows)),
            "islinux" => Value::Bool(cfg!(target_os = "linux")),
            "ismacos" => Value::Bool(cfg!(target_os = "macos")),
            "iscoreclr" => Value::Bool(true),
            "psedition" => Value::String("Core".into()),
            "psversiontable" => {
                let stealth = self.env_map.get("PS_STEALTH").is_some_and(|(_, v)| {
                    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
                });
                let mut entries = vec![
                    (
                        "PSVersion".into(),
                        crate::dotnet::primitives::make_version_value(7, 7, 0, None),
                    ),
                    ("PSEdition".into(), Value::String("Core".into())),
                    (
                        "Platform".into(),
                        Value::String(if cfg!(windows) { "Win32NT" } else { "Unix" }.into()),
                    ),
                    (
                        "OS".into(),
                        Value::String(format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)),
                    ),
                ];
                if !stealth {
                    entries.push((
                        "Engine".into(),
                        Value::String(format!("pwsh-rs {}", env!("CARGO_PKG_VERSION"))),
                    ));
                }
                Value::Hashtable(entries)
            }
            "error" => Value::Array(self.error_stack.clone()),
            "psboundparameters" => self
                .vars
                .get("psboundparameters")
                .cloned()
                .unwrap_or_else(|| Value::Hashtable(Vec::new())),
            "erroractionpreference" => self
                .vars
                .get("erroractionpreference")
                .cloned()
                .unwrap_or_else(|| Value::String("Continue".into())),
            "psnativecommanduseerroractionpreference" => self
                .vars
                .get("psnativecommanduseerroractionpreference")
                .cloned()
                .unwrap_or(Value::Bool(false)),
            _ => self.vars.get(&lower).cloned().unwrap_or(Value::Null),
        }
    }

    fn resolve_env(&self, name: &str) -> Value {
        self.env_map
            .get(&name.to_ascii_uppercase())
            .map(|(_, v)| Value::String(v.clone()))
            .unwrap_or(Value::Null)
    }

    fn resolve_using(&self, name: &str) -> Value {
        let lower = name.to_ascii_lowercase();
        self.using_vars
            .get(&lower)
            .or_else(|| self.vars.get(&lower))
            .cloned()
            .unwrap_or(Value::Null)
    }

    fn new_parallel_worker(
        cwd: PathBuf,
        env_map: HashMap<String, (String, String)>,
        using_vars: HashMap<String, Value>,
        functions: HashMap<String, FunctionDef>,
    ) -> Self {
        Self {
            cwd,
            dir_stack: Vec::new(),
            env_map,
            vars: HashMap::new(),
            using_vars,
            functions,
            preflight_fns: HashSet::new(),
            last_success: true,
            last_exit_code: None,
            explicit_exit: None,
            terminated: false,
            last_error_msg: None,
            return_signal: false,
            thrown: None,
            try_depth: 0,
            error_stack: Vec::new(),
            loop_signal: LoopSignal::None,
            out_formatter: OutDefaultFormatter::new(),
            out_buffer: Vec::new(),
            coreutils: CoreutilsBridge::new(),
        }
    }

    fn cast_value(&self, cast: CastType, val: Value) -> Result<Value, String> {
        match cast {
            CastType::Int => val
                .to_i64()
                .map(Value::Int)
                .ok_or_else(|| format!("cannot cast {:?} to [int]", val)),
            CastType::Byte => val
                .to_i64()
                .map(|n| Value::Int(n & 0xff))
                .ok_or_else(|| format!("cannot cast {:?} to [byte]", val)),
            CastType::Double => val
                .to_f64()
                .map(Value::Float)
                .ok_or_else(|| format!("cannot cast {:?} to [double]", val)),
            CastType::String => Ok(Value::String(val.to_ps_string())),
            CastType::Bool => Ok(Value::Bool(val.is_truthy())),
            CastType::Char => match val {
                Value::Int(n) => char::from_u32(n as u32)
                    .map(|c| Value::String(c.to_string()))
                    .ok_or_else(|| format!("cannot cast {} to [char]", n)),
                other => {
                    let s = other.to_ps_string();
                    let ch = s.chars().next().unwrap_or('\0');
                    Ok(Value::String(ch.to_string()))
                }
            },
            CastType::Void => Ok(Value::Null),
            CastType::PSCustomObject => match val {
                Value::Hashtable(entries) => Ok(Value::Object(entries)),
                other => Ok(other),
            },
            CastType::Ordered | CastType::Hashtable => match val {
                Value::Hashtable(entries) | Value::Object(entries) => Ok(Value::Hashtable(entries)),
                other => Ok(other),
            },
            CastType::Array | CastType::ObjectArray => match val {
                Value::Null => Ok(Value::Null),
                Value::Array(a) => Ok(Value::Array(a)),
                other => Ok(Value::Array(vec![other])),
            },
            CastType::IntArray => match val {
                Value::Null => Ok(Value::Null),
                Value::Array(items) => {
                    let mut out = Vec::with_capacity(items.len());
                    for item in items {
                        out.push(self.cast_value(CastType::Int, item)?);
                    }
                    Ok(Value::Array(out))
                }
                other => Ok(Value::Array(vec![self.cast_value(CastType::Int, other)?])),
            },
            CastType::StringArray => match val {
                Value::Null => Ok(Value::Null),
                Value::Array(items) => Ok(Value::Array(
                    items
                        .into_iter()
                        .map(|v| Value::String(v.to_ps_string()))
                        .collect(),
                )),
                other => Ok(Value::Array(vec![Value::String(other.to_ps_string())])),
            },
            CastType::Object => Ok(val),
            CastType::Version => {
                let ctx = crate::dotnet::DotNetCtx {
                    cwd: &self.cwd,
                    env_map: &self.env_map,
                };
                let ty = crate::dotnet::registry()
                    .resolve("System.Version")
                    .ok_or_else(|| "System.Version not registered".to_string())?;
                ty.invoke_static("Parse", &[val], &ctx)
                    .map_err(|e| format!("{:?}", e))
            }
        }
    }

    fn exec_assign(
        &mut self,
        target: &AssignTarget,
        op: AssignOp,
        value: &AssignRhs,
    ) -> Result<Value, String> {
        // Short-circuit `??=` when target is already non-null!
        if op == AssignOp::NullCoalesceSet {
            let cur_val = match target {
                AssignTarget::Env(name) => self.resolve_env(name),
                AssignTarget::Var(name) | AssignTarget::TypedVar { name, .. } => self
                    .vars
                    .get(&name.to_ascii_lowercase())
                    .cloned()
                    .unwrap_or(Value::Null),
                AssignTarget::Member { var_name, property } => self
                    .vars
                    .get(&var_name.to_ascii_lowercase())
                    .map(|v| v.get_property(property))
                    .unwrap_or(Value::Null),
                AssignTarget::Index { var_name, index } => {
                    let idx = self.eval_expr(index)?;
                    self.vars
                        .get(&var_name.to_ascii_lowercase())
                        .map(|v| v.get_index(&idx))
                        .unwrap_or(Value::Null)
                }
                AssignTarget::StaticMember { target, property } => {
                    let tname = self.resolve_static_target_type(target)?;
                    if let Some(ty) = dotnet::registry().resolve(&tname) {
                        let ctx = DotNetCtx {
                            cwd: &self.cwd,
                            env_map: &self.env_map,
                        };
                        ty.get_static_prop(property, &ctx).unwrap_or(Value::Null)
                    } else {
                        Value::Null
                    }
                }
                AssignTarget::Multi(_) => Value::Null,
            };
            if !cur_val.is_null() {
                return Ok(cur_val);
            }
        }

        let rhs_val = match value {
            AssignRhs::Expr(e) => self.eval_expr(e)?,
            AssignRhs::Pipeline(p) => {
                let vals = self.execute_pipeline(p, false)?;
                collapse_values(vals)
            }
            AssignRhs::Statement(stmt) => {
                let mut vals = Vec::new();
                self.exec_statement(stmt, Some(&mut vals), false)?;
                collapse_values(vals)
            }
            AssignRhs::NestedAssign {
                target: inner_target,
                op: inner_op,
                value: inner_val,
            } => self.exec_assign(inner_target, *inner_op, inner_val)?,
        };

        self.assign_value_to_target(target, op, rhs_val)
    }

    fn assign_value_to_target(
        &mut self,
        target: &AssignTarget,
        op: AssignOp,
        rhs_val: Value,
    ) -> Result<Value, String> {
        match target {
            AssignTarget::Env(name) => {
                let key = name.to_ascii_uppercase();
                let new_val = match op {
                    AssignOp::Set | AssignOp::NullCoalesceSet => rhs_val,
                    AssignOp::AddSet => {
                        let cur = self.resolve_env(name);
                        eval_add(&cur, &rhs_val)?
                    }
                    AssignOp::SubSet => return Err("'-=' on env var".into()),
                };
                match &new_val {
                    Value::Null => {
                        self.env_map.remove(&key);
                    }
                    other => {
                        let s = other.to_ps_string();
                        if s.is_empty() {
                            self.env_map.remove(&key);
                        } else {
                            self.env_map.insert(key, (name.clone(), s));
                        }
                    }
                }
                Ok(new_val)
            }
            AssignTarget::Var(name) => {
                let key = name.to_ascii_lowercase();
                let new_val = match op {
                    AssignOp::Set | AssignOp::NullCoalesceSet => rhs_val,
                    AssignOp::AddSet => {
                        let cur = self.vars.get(&key).cloned().unwrap_or(Value::Null);
                        eval_add(&cur, &rhs_val)?
                    }
                    AssignOp::SubSet => {
                        let cur = self.vars.get(&key).cloned().unwrap_or(Value::Null);
                        eval_sub(&cur, &rhs_val)?
                    }
                };
                self.vars.insert(key, new_val.clone());
                Ok(new_val)
            }
            AssignTarget::TypedVar { cast, name } => {
                let key = name.to_ascii_lowercase();
                let raw_val = match op {
                    AssignOp::Set | AssignOp::NullCoalesceSet => rhs_val,
                    AssignOp::AddSet => {
                        let cur = self.vars.get(&key).cloned().unwrap_or(Value::Null);
                        eval_add(&cur, &rhs_val)?
                    }
                    AssignOp::SubSet => {
                        let cur = self.vars.get(&key).cloned().unwrap_or(Value::Null);
                        eval_sub(&cur, &rhs_val)?
                    }
                };
                let new_val = self.cast_value(*cast, raw_val)?;
                self.vars.insert(key, new_val.clone());
                Ok(new_val)
            }
            AssignTarget::Member { var_name, property } => {
                let key = var_name.to_ascii_lowercase();
                let cur = self
                    .vars
                    .get(&key)
                    .map(|v| v.get_property(property))
                    .unwrap_or(Value::Null);
                let new_val = match op {
                    AssignOp::Set | AssignOp::NullCoalesceSet => rhs_val,
                    AssignOp::AddSet => eval_add(&cur, &rhs_val)?,
                    AssignOp::SubSet => eval_sub(&cur, &rhs_val)?,
                };
                if let Some(obj) = self.vars.get_mut(&key) {
                    set_object_property(obj, property, new_val.clone());
                }
                Ok(new_val)
            }
            AssignTarget::Index { var_name, index } => {
                let idx_val = self.eval_expr(index)?;
                let key = var_name.to_ascii_lowercase();
                let cur = self
                    .vars
                    .get(&key)
                    .map(|v| v.get_index(&idx_val))
                    .unwrap_or(Value::Null);
                let new_val = match op {
                    AssignOp::Set | AssignOp::NullCoalesceSet => rhs_val,
                    AssignOp::AddSet => eval_add(&cur, &rhs_val)?,
                    AssignOp::SubSet => eval_sub(&cur, &rhs_val)?,
                };
                if let Some(container) = self.vars.get_mut(&key) {
                    set_container_index(container, &idx_val, new_val.clone());
                }
                Ok(new_val)
            }
            AssignTarget::StaticMember { target, property } => {
                let tname = self.resolve_static_target_type(target)?;
                let Some(ty) = dotnet::registry().resolve(&tname) else {
                    return Err(format!(
                        ".NET static member access '[{}]::{}'",
                        tname, property
                    ));
                };
                let ctx = DotNetCtx {
                    cwd: &self.cwd,
                    env_map: &self.env_map,
                };
                let new_val = match op {
                    AssignOp::Set | AssignOp::NullCoalesceSet => rhs_val,
                    AssignOp::AddSet => {
                        let cur = ty.get_static_prop(property, &ctx).unwrap_or(Value::Null);
                        eval_add(&cur, &rhs_val)?
                    }
                    AssignOp::SubSet => {
                        let cur = ty.get_static_prop(property, &ctx).unwrap_or(Value::Null);
                        eval_sub(&cur, &rhs_val)?
                    }
                };
                match ty.set_static_prop(property, new_val.clone(), &ctx) {
                    Ok(()) => Ok(new_val),
                    Err(e) => self.handle_dotnet_error(e),
                }
            }
            AssignTarget::Multi(targets) => {
                let items = match &rhs_val {
                    Value::Array(arr) => arr.clone(),
                    other => vec![other.clone()],
                };
                let n = targets.len();
                for (i, t) in targets.iter().enumerate() {
                    let v = if n > 0 && i + 1 == n && items.len() > n {
                        Value::Array(items[i..].to_vec())
                    } else {
                        items.get(i).cloned().unwrap_or(Value::Null)
                    };
                    self.assign_value_to_target(t, op, v)?;
                }
                Ok(rhs_val)
            }
        }
    }

    /// Populate PowerShell's `$matches` hashtable following .NET regex group numbering:
    /// `0` = full match, `1..` = unnamed groups in order, named groups stored by name.
    fn populate_regex_matches(&mut self, re: &regex::Regex, caps: &regex::Captures<'_>) {
        let mut entries: Vec<(String, Value)> = Vec::new();
        if let Some(m0) = caps.get(0) {
            entries.push(("0".into(), Value::String(m0.as_str().to_string())));
        }
        let mut unnamed_idx = 1usize;
        for (i, name_opt) in re.capture_names().enumerate().skip(1) {
            if let Some(gm) = caps.get(i) {
                match name_opt {
                    Some(name) => {
                        entries.push((name.to_string(), Value::String(gm.as_str().to_string())));
                    }
                    None => {
                        entries.push((
                            unnamed_idx.to_string(),
                            Value::String(gm.as_str().to_string()),
                        ));
                        unnamed_idx += 1;
                    }
                }
            } else if name_opt.is_none() {
                unnamed_idx += 1;
            }
        }
        self.vars.insert("matches".into(), Value::Hashtable(entries));
    }

    fn ps_as_type(&self, val: &Value, type_val: &Value) -> Value {
        let tname = type_val.to_ps_string().to_ascii_lowercase();
        match tname.as_str() {
            "int" | "int32" | "int64" | "long" | "system.int32" | "system.int64" => {
                val.to_i64().map(Value::Int).unwrap_or(Value::Null)
            }
            "double" | "float" | "system.double" => {
                val.to_f64().map(Value::Float).unwrap_or(Value::Null)
            }
            "string" | "system.string" => Value::String(val.to_ps_string()),
            "bool" | "boolean" | "system.boolean" => Value::Bool(val.is_truthy()),
            "char" | "system.char" => self.cast_value(CastType::Char, val.clone()).unwrap_or(Value::Null),
            "hashtable" | "system.collections.hashtable" => match val {
                Value::Hashtable(e) | Value::Object(e) => Value::Hashtable(e.clone()),
                _ => Value::Null,
            },
            "pscustomobject" | "psobject" | "system.management.automation.pscustomobject" => {
                match val {
                    Value::Hashtable(e) | Value::Object(e) => Value::Object(e.clone()),
                    _ => Value::Null,
                }
            }
            "array" | "object[]" | "system.array" | "system.object[]" => match val {
                Value::Array(a) => Value::Array(a.clone()),
                Value::Null => Value::Null,
                other => Value::Array(vec![other.clone()]),
            },
            "datetime" | "system.datetime" => {
                let s = val.to_ps_string();
                if s.parse::<jiff::civil::DateTime>().is_ok()
                    || s.parse::<jiff::civil::Date>().is_ok()
                    || s.parse::<jiff::Timestamp>().is_ok()
                {
                    Value::String(s)
                } else {
                    Value::Null
                }
            }
            _ => Value::Null,
        }
    }

    /// Execute a script block or `.ps1` in the caller's current scope (dot-sourcing `. { ... }`).
    fn call_ps1_script_dot_source(
        &mut self,
        script: &Script,
        args: &[EvalArg],
        input: &[Value],
    ) -> Result<Vec<Value>, String> {
        let saved_return = std::mem::replace(&mut self.return_signal, false);
        let mut out = Vec::new();
        let start_idx = if let Some(Statement::Param(params)) = script.statements.first() {
            if let Err(e) = self.bind_params(params, args) {
                self.return_signal = saved_return;
                return Err(e);
            }
            1
        } else {
            if !args.is_empty() {
                let pos_vals: Vec<Value> = args.iter().map(eval_arg_to_value).collect();
                self.vars.insert("args".into(), Value::Array(pos_vals));
            }
            0
        };

        if !input.is_empty() {
            self.vars.insert("input".into(), Value::Array(input.to_vec()));
        }

        let res = self.exec_statements(&script.statements[start_idx..], Some(&mut out), false);
        self.return_signal = saved_return;
        res?;
        Ok(out)
    }

    fn bind_params(&mut self, params: &[ParamDef], args: &[EvalArg]) -> Result<(), String> {
        let mut bound: Vec<Option<Value>> = vec![None; params.len()];
        let mut extra_positional: Vec<Value> = Vec::new();
        let mut next_pos = 0usize;

        let mut i = 0;
        while i < args.len() {
            if let Some(s) = args[i].as_str() {
                if let Some(flag_raw) = s.strip_prefix('-') {
                    // Support colon-attached syntax: `-ReadOnly:$CheckOnly` -> `"-ReadOnly:True"` / `"-ReadOnly:False"`
                    if let Some((flag, colon_val)) = flag_raw.split_once(':') {
                        if let Some(pidx) = params
                            .iter()
                            .position(|p| p.name.eq_ignore_ascii_case(flag))
                        {
                            if params[pidx].is_switch {
                                let v_lower = colon_val.trim().to_ascii_lowercase();
                                let b = matches!(v_lower.as_str(), "true" | "$true" | "1");
                                bound[pidx] = Some(Value::Bool(b));
                            } else {
                                bound[pidx] = Some(Value::String(colon_val.to_string()));
                            }
                            i += 1;
                            continue;
                        }
                    }
                    if let Some(pidx) = params
                        .iter()
                        .position(|p| p.name.eq_ignore_ascii_case(flag_raw))
                    {
                        if params[pidx].is_switch {
                            bound[pidx] = Some(Value::Bool(true));
                            i += 1;
                            continue;
                        } else if i + 1 < args.len() {
                            let val = eval_arg_to_value(&args[i + 1]);
                            bound[pidx] = Some(val);
                            i += 2;
                            continue;
                        }
                    }
                }
            }

            let val = eval_arg_to_value(&args[i]);
            // Find next unbound non-switch positional parameter
            while next_pos < params.len()
                && (bound[next_pos].is_some() || params[next_pos].is_switch)
            {
                next_pos += 1;
            }
            if next_pos < params.len() {
                bound[next_pos] = Some(val);
                next_pos += 1;
            } else {
                extra_positional.push(val);
            }
            i += 1;
        }

        let mut bound_params_entries: Vec<(String, Value)> = Vec::new();
        for (idx, p) in params.iter().enumerate() {
            let was_bound = bound[idx].is_some();
            let raw_val = match bound[idx].take() {
                Some(v) => v,
                None if p.is_switch => Value::Bool(false),
                None => match &p.default {
                    Some(def_expr) => self.eval_expr(def_expr)?,
                    None => Value::Null,
                },
            };
            let final_val = if let Some(cast) = p.cast {
                self.cast_value(cast, raw_val)?
            } else {
                raw_val
            };
            if was_bound {
                bound_params_entries.push((p.name.clone(), final_val.clone()));
            }
            self.vars.insert(p.name.to_ascii_lowercase(), final_val);
        }

        self.vars.insert(
            "psboundparameters".into(),
            Value::Hashtable(bound_params_entries),
        );
        self.vars.insert("args".into(), Value::Array(extra_positional));
        Ok(())
    }

    fn call_function(
        &mut self,
        func: &FunctionDef,
        args: &[EvalArg],
        input: &[Value],
    ) -> Result<Vec<Value>, String> {
        let saved_vars = self.vars.clone();
        let saved_return = std::mem::replace(&mut self.return_signal, false);

        let mut out = Vec::new();
        let bind_res = self.bind_params(&func.params, args);
        if let Err(e) = bind_res {
            self.vars = saved_vars;
            self.return_signal = saved_return;
            return Err(e);
        }

        let exec_res = (|| -> Result<(), String> {
            if let Some(ref body) = func.body {
                if !input.is_empty() {
                    self.vars.insert("input".into(), Value::Array(input.to_vec()));
                }
                self.exec_statements(&body.statements, Some(&mut out), false)?;
            } else {
                if let Some(ref b) = func.begin {
                    self.exec_statements(&b.statements, Some(&mut out), false)?;
                }
                if !self.return_signal
                    && self.thrown.is_none()
                    && !self.terminated
                    && self.explicit_exit.is_none()
                {
                    if let Some(ref p) = func.process {
                        if input.is_empty() {
                            self.vars.insert("_".into(), Value::Null);
                            self.exec_statements(&p.statements, Some(&mut out), false)?;
                            self.return_signal = false;
                        } else {
                            let items = crate::builtins::normalize_pipeline_input(input);
                            for item in items {
                                self.vars.insert("_".into(), item);
                                self.exec_statements(&p.statements, Some(&mut out), false)?;
                                // In PowerShell, `return` inside `process {}` only ends the current item's invocation.
                                self.return_signal = false;
                                if self.thrown.is_some()
                                    || self.terminated
                                    || self.explicit_exit.is_some()
                                {
                                    break;
                                }
                            }
                        }
                    }
                }
                if !self.return_signal
                    && self.thrown.is_none()
                    && !self.terminated
                    && self.explicit_exit.is_none()
                {
                    if let Some(ref e) = func.end {
                        self.exec_statements(&e.statements, Some(&mut out), false)?;
                    }
                }
            }
            Ok(())
        })();

        // PowerShell 7.3 `clean {}` block ALWAYS runs (even after `return` or `throw`),
        // and its pipeline output is discarded while side effects are preserved.
        if let Some(ref clean_blk) = func.clean {
            let saved_thrown = self.thrown.take();
            let saved_terminated = std::mem::replace(&mut self.terminated, false);
            let saved_ret = std::mem::replace(&mut self.return_signal, false);
            let mut discarded = Vec::new();
            let _ = self.exec_statements(&clean_blk.statements, Some(&mut discarded), false);
            if self.thrown.is_none() {
                self.thrown = saved_thrown;
            }
            if !self.terminated {
                self.terminated = saved_terminated;
            }
            self.return_signal = saved_ret;
        }

        self.vars = saved_vars;
        self.return_signal = saved_return;
        exec_res?;
        Ok(out)
    }

    fn call_ps1_script(
        &mut self,
        script: &Script,
        args: &[EvalArg],
        input: &[Value],
    ) -> Result<Vec<Value>, String> {
        let saved_vars = self.vars.clone();
        let saved_return = std::mem::replace(&mut self.return_signal, false);

        let mut out = Vec::new();
        let start_idx = if let Some(Statement::Param(params)) = script.statements.first() {
            if let Err(e) = self.bind_params(params, args) {
                self.vars = saved_vars;
                self.return_signal = saved_return;
                return Err(e);
            }
            1
        } else {
            let pos_vals: Vec<Value> = args.iter().map(eval_arg_to_value).collect();
            self.vars.insert("args".into(), Value::Array(pos_vals));
            0
        };

        if !input.is_empty() {
            self.vars.insert("input".into(), Value::Array(input.to_vec()));
        }

        let res = self.exec_statements(&script.statements[start_idx..], Some(&mut out), false);
        self.vars = saved_vars;
        self.return_signal = saved_return;
        res?;
        Ok(out)
    }
}

fn eval_arg_to_value(arg: &EvalArg) -> Value {
    match arg {
        EvalArg::Value(v) => v.clone(),
        EvalArg::List(vals) => Value::Array(vals.clone()),
        EvalArg::ScriptBlock(s) => Value::ScriptBlock(s.clone()),
    }
}

/// PowerShell-compatible regex split supporting:
/// - `max == 0`: unlimited split
/// - `max > 0`: split from left into at most `max` substrings
/// - `max < 0`: split from right into at most `|max|` substrings
/// - Capturing groups in the regex are preserved in output (matching .NET `Regex.Split`).
fn ps_regex_split(text: &str, re: &regex::Regex, max_substrings: i64) -> Vec<String> {
    if max_substrings == 1 || max_substrings == -1 {
        return vec![text.to_string()];
    }

    let caps: Vec<regex::Captures<'_>> = re.captures_iter(text).collect();
    if caps.is_empty() {
        return vec![text.to_string()];
    }

    let selected: &[regex::Captures<'_>] = if max_substrings > 1 {
        let limit = (max_substrings as usize).saturating_sub(1);
        &caps[..limit.min(caps.len())]
    } else if max_substrings < -1 {
        let limit = (max_substrings.unsigned_abs() as usize).saturating_sub(1);
        let start = caps.len().saturating_sub(limit);
        &caps[start..]
    } else {
        &caps[..]
    };

    let mut out = Vec::new();
    let mut last_end = 0usize;
    for cap in selected {
        let m = cap.get(0).unwrap();
        out.push(text.get(last_end..m.start()).unwrap_or_default().to_string());
        for g in 1..cap.len() {
            if let Some(gm) = cap.get(g) {
                out.push(gm.as_str().to_string());
            }
        }
        last_end = m.end();
    }
    out.push(text.get(last_end..).unwrap_or_default().to_string());
    out
}

fn make_error_object(msg: String) -> Value {
    make_typed_error_object("System.Management.Automation.RuntimeException", msg)
}

fn make_typed_error_object(type_name: &str, msg: String) -> Value {
    Value::Object(vec![
        ("Message".into(), Value::String(msg.clone())),
        ("ErrorType".into(), Value::String(type_name.into())),
        ("FullyQualifiedErrorId".into(), Value::String(type_name.into())),
        (
            "Exception".into(),
            Value::Object(vec![
                ("Message".into(), Value::String(msg)),
                ("TypeName".into(), Value::String(type_name.into())),
            ]),
        ),
    ])
}

fn error_matches_catch_types(err: &Value, types: &[String]) -> bool {
    let msg = err.get_property("Message").to_ps_string().to_ascii_lowercase();
    let etype = err.get_property("ErrorType").to_ps_string().to_ascii_lowercase();
    let etype_short = etype.rsplit('.').next().unwrap_or(&etype);
    for t in types {
        let lower = t.to_ascii_lowercase();
        let short = lower.rsplit('.').next().unwrap_or(&lower);
        if matches!(
            short,
            "exception" | "systemexception" | "runtimeexception" | "errorrecord" | "object"
        ) {
            return true;
        }
        if etype == lower || etype_short == short || msg.contains(short) {
            return true;
        }
        // Standard .NET exception inheritance hierarchy
        if short == "argumentexception"
            && matches!(
                etype_short,
                "argumentnullexception" | "argumentoutofrangeexception"
            )
        {
            return true;
        }
        if short == "ioexception"
            && matches!(
                etype_short,
                "filenotfoundexception" | "directorynotfoundexception"
            )
        {
            return true;
        }
    }
    false
}

fn set_object_property(obj: &mut Value, prop: &str, new_val: Value) {
    match obj {
        Value::Object(entries) | Value::Hashtable(entries) => {
            if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(prop))
            {
                *slot = new_val;
            } else {
                entries.push((prop.to_string(), new_val));
            }
        }
        Value::DotNetObj(inner) => {
            if let Ok(mut guard) = inner.lock() {
                let _ = guard.set_prop(prop, new_val);
            }
        }
        _ => {}
    }
}

fn set_container_index(container: &mut Value, idx: &Value, new_val: Value) {
    match container {
        Value::Hashtable(entries) | Value::Object(entries) => {
            let key = idx.to_ps_string();
            if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(&key))
            {
                *slot = new_val;
            } else {
                entries.push((key, new_val));
            }
        }
        Value::Array(items) => {
            if let Some(i) = idx.to_i64() {
                let len = items.len() as i64;
                let pos = if i < 0 { len + i } else { i };
                if pos >= 0 && pos < len {
                    items[pos as usize] = new_val;
                }
            }
        }
        Value::DotNetObj(inner) => {
            if let Ok(mut guard) = inner.lock() {
                let _ = guard.set_index(idx, new_val);
            }
        }
        _ => {}
    }
}

fn make_regex_match_object(full_text: &str, caps: &regex::Captures<'_>) -> Value {
    let m0 = caps.get(0).unwrap();
    let val_str = m0.as_str().to_string();
    let char_index = full_text
        .get(..m0.start())
        .unwrap_or_default()
        .chars()
        .count() as i64;
    let char_len = val_str.encode_utf16().count() as i64;
    let groups: Vec<Value> = (0..caps.len())
        .map(|i| {
            let g_str = caps
                .get(i)
                .map(|m| m.as_str().to_string())
                .unwrap_or_default();
            let g_len = g_str.encode_utf16().count() as i64;
            Value::Object(vec![
                ("Value".into(), Value::String(g_str)),
                ("Length".into(), Value::Int(g_len)),
                ("Success".into(), Value::Bool(caps.get(i).is_some())),
            ])
        })
        .collect();
    Value::Object(vec![
        ("Value".into(), Value::String(val_str)),
        ("Index".into(), Value::Int(char_index)),
        ("Length".into(), Value::Int(char_len)),
        ("Success".into(), Value::Bool(true)),
        ("Groups".into(), Value::Array(groups)),
    ])
}

fn ps_is_type(val: &Value, type_val: &Value) -> bool {
    let raw = type_val.to_ps_string().to_ascii_lowercase();
    let short = raw.rsplit('.').next().unwrap_or(&raw);
    if let Value::DotNetObj(obj) = val {
        if let Ok(guard) = obj.lock() {
            if guard.is_automation_null() {
                return false;
            }
            if short == "object" {
                return true;
            }
            return guard.is_instance_of(&raw);
        }
    }
    match short {
        "object" => !val.is_null(),
        "int" | "int32" | "int64" | "long" | "byte" | "sbyte" | "int16" | "uint32" | "uint64" => {
            matches!(val, Value::Int(_))
        }
        "double" | "float" | "single" | "decimal" => matches!(val, Value::Float(_)),
        "string" => matches!(val, Value::String(_)),
        "char" => matches!(val, Value::String(s) if s.chars().count() == 1),
        "bool" | "boolean" => matches!(val, Value::Bool(_)),
        "array" | "object[]" | "int[]" | "int32[]" | "string[]" => matches!(val, Value::Array(_)),
        "hashtable" | "idictionary" | "ordereddictionary" => matches!(val, Value::Hashtable(_)),
        "pscustomobject" | "psobject" => matches!(val, Value::Object(_)),
        "scriptblock" => matches!(val, Value::ScriptBlock(_)),
        "type" | "runtimetype" => matches!(val, Value::Type(_)),
        "fileinfo" => matches!(val, Value::FsEntry(e) if !e.is_dir),
        "directoryinfo" => matches!(val, Value::FsEntry(e) if e.is_dir),
        "filesysteminfo" => matches!(val, Value::FsEntry(_)),
        _ => {
            let (s, f) = val.ps_type_info();
            s.eq_ignore_ascii_case(short) || f.eq_ignore_ascii_case(&raw)
        }
    }
}

impl ScriptBlockRunner for Executor {
    fn eval_block_with_item(&mut self, block: &Script, item: &Value) -> Result<Vec<Value>, String> {
        let prev_under = self.vars.insert("_".into(), item.clone());
        let mut out = Vec::new();
        let res = self.exec_statements(&block.statements, Some(&mut out), false);
        match prev_under {
            Some(old) => {
                self.vars.insert("_".into(), old);
            }
            None => {
                self.vars.remove("_");
            }
        }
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
        let base_vars = &self.vars;
        let base_fns = &self.functions;

        std::thread::scope(|s| {
            for _ in 0..worker_count {
                s.spawn(|| loop {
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
        self.vars.insert(name.to_ascii_lowercase(), value);
    }
}

fn collapse_values(mut vals: Vec<Value>) -> Value {
    match vals.len() {
        0 => Value::Null,
        1 => vals.pop().unwrap(),
        _ => Value::Array(vals),
    }
}

fn eval_add(lhs: &Value, rhs: &Value) -> Result<Value, String> {
    match (lhs, rhs) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(a + b)),
        (Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 + b)),
        (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a + *b as f64)),
        (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a + b)),
        (Value::String(a), b) => Ok(Value::String(format!("{}{}", a, b.to_ps_string()))),
        (Value::Array(a), Value::Array(b)) => {
            let mut combined = a.clone();
            combined.extend(b.iter().cloned());
            Ok(Value::Array(combined))
        }
        (Value::Array(a), b) => {
            let mut combined = a.clone();
            combined.push(b.clone());
            Ok(Value::Array(combined))
        }
        (Value::Null, b) => Ok(b.clone()),
        (a, Value::Null) => Ok(a.clone()),
        _ => match (lhs.to_f64(), rhs.to_f64()) {
            (Some(a), Some(b)) => Ok(Value::Float(a + b)),
            _ => Ok(Value::String(format!(
                "{}{}",
                lhs.to_ps_string(),
                rhs.to_ps_string()
            ))),
        },
    }
}

fn eval_sub(lhs: &Value, rhs: &Value) -> Result<Value, String> {
    match (lhs, rhs) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(a - b)),
        (Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 - b)),
        (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a - *b as f64)),
        (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a - b)),
        _ => match (lhs.to_f64(), rhs.to_f64()) {
            (Some(a), Some(b)) => Ok(Value::Float(a - b)),
            _ => Err("invalid operands for '-'".into()),
        },
    }
}

fn eval_mul(lhs: &Value, rhs: &Value) -> Result<Value, String> {
    match (lhs, rhs) {
        (Value::Int(a), Value::Int(b)) => Ok(Value::Int(a * b)),
        (Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 * b)),
        (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a * *b as f64)),
        (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a * b)),
        (Value::String(s), r) => {
            let count = r.to_i64().unwrap_or(0).max(0) as usize;
            Ok(Value::String(s.repeat(count)))
        }
        (Value::Array(arr), r) => {
            let count = r.to_i64().unwrap_or(0).max(0) as usize;
            let mut out = Vec::with_capacity(arr.len() * count);
            for _ in 0..count {
                out.extend(arr.iter().cloned());
            }
            Ok(Value::Array(out))
        }
        _ => match (lhs.to_f64(), rhs.to_f64()) {
            (Some(a), Some(b)) => Ok(Value::Float(a * b)),
            _ => Err("invalid operands for '*'".into()),
        },
    }
}

fn eval_comparison_op(op: BinaryOp, lhs: &Value, rhs: &Value) -> Result<Value, String> {
    if let Value::Array(items) = lhs {
        let mut kept = Vec::new();
        for item in items {
            if eval_scalar_cmp(op, item, rhs)? {
                kept.push(item.clone());
            }
        }
        return Ok(Value::Array(kept));
    }
    Ok(Value::Bool(eval_scalar_cmp(op, lhs, rhs)?))
}

fn eval_scalar_cmp(op: BinaryOp, lhs: &Value, rhs: &Value) -> Result<bool, String> {
    match op {
        BinaryOp::Eq(cs) => Ok(ps_equals(lhs, rhs, cs)),
        BinaryOp::Ne(cs) => Ok(!ps_equals(lhs, rhs, cs)),
        BinaryOp::Gt(cs) => Ok(ps_compare(lhs, rhs, cs) == Some(Ordering::Greater)),
        BinaryOp::Ge(cs) => Ok(matches!(
            ps_compare(lhs, rhs, cs),
            Some(Ordering::Greater | Ordering::Equal)
        )),
        BinaryOp::Lt(cs) => Ok(ps_compare(lhs, rhs, cs) == Some(Ordering::Less)),
        BinaryOp::Le(cs) => Ok(matches!(
            ps_compare(lhs, rhs, cs),
            Some(Ordering::Less | Ordering::Equal)
        )),
        BinaryOp::Like(cs) => Ok(wildcard_match_case(
            &rhs.to_ps_string(),
            &lhs.to_ps_string(),
            cs,
        )),
        BinaryOp::NotLike(cs) => Ok(!wildcard_match_case(
            &rhs.to_ps_string(),
            &lhs.to_ps_string(),
            cs,
        )),
        BinaryOp::Match(cs) | BinaryOp::NotMatch(cs) => {
            let pat = rhs.to_ps_string();
            let re = RegexBuilder::new(&pat)
                .case_insensitive(!cs)
                .build()
                .map_err(|e| format!("invalid regex '{}': {}", pat, e))?;
            let hit = re.is_match(&lhs.to_ps_string());
            Ok(if matches!(op, BinaryOp::NotMatch(_)) {
                !hit
            } else {
                hit
            })
        }
        _ => Err(format!("unsupported comparison op {:?}", op)),
    }
}
