use std::cmp::Ordering;
use std::collections::HashMap;
use std::env;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use regex::RegexBuilder;

use crate::ast::*;
use crate::builtins::{
    BuiltinContext, BuiltinKind, EvalArg, ScriptBlockRunner, core as builtin_core,
    expand_tilde_with_home, preflight_builtin, resolve_builtin, resolve_path, run_builtin,
    wildcard_match_case,
};
use crate::coreutils::CoreutilsBridge;
use crate::i18n;
use crate::output::{OutDefaultFormatter, render_values_standalone};
use crate::platform;
use crate::style;
use crate::value::{Value, flatten_into_stream, ps_compare, ps_equals};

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
    /// `$?`
    last_success: bool,
    /// `$LASTEXITCODE`
    last_exit_code: Option<i32>,
    /// Set by `exit [code]`
    explicit_exit: Option<i32>,
    /// Set by terminating errors (e.g. `$ErrorActionPreference = 'Stop'`)
    terminated: bool,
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
            last_success: true,
            last_exit_code: None,
            explicit_exit: None,
            terminated: false,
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

    pub fn execute_script(&mut self, script: &Script) -> ExecOutcome {
        self.terminated = false;
        if let Err(reason) = self.preflight_script(script) {
            return ExecOutcome::Fallback(reason);
        }

        let mut sink = Vec::new();
        if let Err(reason) = self.exec_statements(&script.statements, Some(&mut sink), true) {
            return ExecOutcome::Fallback(reason);
        }

        self.flush_top_level_output();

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
            Statement::While { cond, body } => {
                self.preflight_expr(cond)?;
                self.preflight_script(body)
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

    fn preflight_pipeline(&mut self, pipeline: &Pipeline) -> Result<(), String> {
        for elem in &pipeline.elements {
            match &elem.kind {
                ElementKind::Assign { value, .. } => match value {
                    AssignRhs::Expr(e) => self.preflight_expr(e)?,
                    AssignRhs::Pipeline(p) => self.preflight_pipeline(p)?,
                },
                ElementKind::Exit { code } => {
                    if let Some(e) = code {
                        self.preflight_expr(e)?;
                    }
                }
                ElementKind::Expr(e) => self.preflight_expr(e)?,
                ElementKind::Command(cmd) => {
                    self.preflight_word(&cmd.name)?;
                    let cmd_name = cmd
                        .name
                        .as_simple_literal()
                        .map(|s| s.to_string())
                        .unwrap_or_default();
                    if cmd_name.is_empty() {
                        return Err("dynamic command name".into());
                    }

                    // Preflight nested expressions and script blocks in args
                    for arg in &cmd.args {
                        self.preflight_command_arg(arg)?;
                    }

                    if let Some(builtin) = resolve_builtin(&cmd_name) {
                        let raw_flags: Vec<Option<String>> = cmd
                            .args
                            .iter()
                            .map(|a| match a {
                                CommandArg::Word(w) => w.as_simple_literal().map(String::from),
                                _ => None,
                            })
                            .collect();
                        let overlapped = CoreutilsBridge::is_overlapped_alias(&cmd_name);
                        if overlapped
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
                    } else if let Some(exe_path) =
                        platform::resolve_executable(&cmd_name, &self.cwd, self.path_env())
                    {
                        if platform::is_ps1_script(&exe_path) {
                            return Err(format!("PowerShell script '{}'", exe_path.display()));
                        }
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
            Expr::Null | Expr::Bool(_) | Expr::Int(_) | Expr::Float(_) | Expr::Var(_) | Expr::EnvVar(_) => {
                Ok(())
            }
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
            Expr::Cast { expr, .. } | Expr::Unary { expr, .. } | Expr::Member { target: expr, .. } => {
                self.preflight_expr(expr)
            }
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
            Expr::Index { target, index } => {
                self.preflight_expr(target)?;
                self.preflight_expr(index)
            }
        }
    }

    // --- Statement & Control Flow Execution ---

    fn exec_statements(
        &mut self,
        stmts: &[Statement],
        mut capture: Option<&mut Vec<Value>>,
        top_level: bool,
    ) -> Result<(), String> {
        for stmt in stmts {
            self.exec_statement(stmt, capture.as_deref_mut(), top_level)?;
            if self.explicit_exit.is_some() || self.terminated || self.loop_signal != LoopSignal::None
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
                    other => vec![other],
                };
                let key = var_name.to_ascii_lowercase();
                for item in items {
                    self.vars.insert(key.clone(), item);
                    self.exec_statements(&body.statements, capture.as_deref_mut(), top_level)?;
                    if self.explicit_exit.is_some() {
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
            Statement::While { cond, body } => {
                while self.eval_expr(cond)?.is_truthy() {
                    self.exec_statements(&body.statements, capture.as_deref_mut(), top_level)?;
                    if self.explicit_exit.is_some() {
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
        if self.explicit_exit.is_some() || self.terminated {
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
                if self.explicit_exit.is_some() || self.terminated {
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

            if self.explicit_exit.is_some() || self.terminated {
                if top_level && !out_vals.is_empty() {
                    self.out_formatter.push_values(&out_vals, &mut self.out_buffer);
                }
                if !err_bytes.is_empty() {
                    let _ = io::stderr().write_all(&err_bytes);
                }
                if self.terminated {
                    self.last_success = false;
                }
                return Ok(if top_level { Vec::new() } else { out_vals });
            }

            if elem.redirections.is_empty() {
                if !err_bytes.is_empty() {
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
                let rhs_val = match value {
                    AssignRhs::Expr(e) => self.eval_expr(e)?,
                    AssignRhs::Pipeline(p) => {
                        let vals = self.execute_pipeline(p, false)?;
                        collapse_values(vals)
                    }
                };
                match target {
                    AssignTarget::Env(name) => {
                        let key = name.to_ascii_uppercase();
                        let new_val = match op {
                            AssignOp::Set => rhs_val,
                            AssignOp::AddSet => {
                                let cur = self.resolve_env(name);
                                eval_add(&cur, &rhs_val)?
                            }
                            AssignOp::SubSet => return Err("'-=' on env var".into()),
                        };
                        match new_val {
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
                    }
                    AssignTarget::Var(name) => {
                        let key = name.to_ascii_lowercase();
                        let new_val = match op {
                            AssignOp::Set => rhs_val,
                            AssignOp::AddSet => {
                                let cur = self.vars.get(&key).cloned().unwrap_or(Value::Null);
                                eval_add(&cur, &rhs_val)?
                            }
                            AssignOp::SubSet => {
                                let cur = self.vars.get(&key).cloned().unwrap_or(Value::Null);
                                eval_sub(&cur, &rhs_val)?
                            }
                        };
                        self.vars.insert(key, new_val);
                    }
                }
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
                let val = self.eval_expr(expr)?;
                let mut stream = Vec::new();
                flatten_into_stream(val, &mut stream);
                Ok((stream, Vec::new(), true))
            }
            ElementKind::Command(cmd) => {
                let cmd_name = self.expand_word(&cmd.name)?.to_ps_string();
                let mut eval_args = Vec::with_capacity(cmd.args.len());
                for arg in &cmd.args {
                    eval_args.push(self.eval_command_arg(arg)?);
                }

                let mut routed_coreutils = None;

                if let Some(builtin) = resolve_builtin(&cmd_name) {
                    if builtin == BuiltinKind::RefreshEnv {
                        let res = builtin_core::run_refresh_env(&eval_args, &mut self.env_map)?;
                        if !res.success && self.error_action_is_stop() {
                            self.terminated = true;
                        }
                        return Ok((res.values, res.stderr, res.success));
                    }
                    if builtin == BuiltinKind::GetCommand {
                        let res = builtin_core::run_get_command(
                            &eval_args,
                            &self.cwd,
                            &self.env_map,
                            &mut self.coreutils,
                        )?;
                        if !res.success && self.error_action_is_stop() {
                            self.terminated = true;
                        }
                        return Ok((res.values, res.stderr, res.success));
                    }

                    let overlapped = CoreutilsBridge::is_overlapped_alias(&cmd_name);
                    let eval_raw_flags: Vec<Option<String>> =
                        eval_args.iter().map(|a| a.as_str()).collect();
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
                                run_builtin(builtin, &cmd_name, &eval_args, &mut ctx, self);
                            self.cwd = cwd;
                            self.dir_stack = dir_stack;

                            let res = res?;
                            if !res.success && self.error_action_is_stop() {
                                self.terminated = true;
                            }
                            return Ok((res.values, res.stderr, res.success));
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

                // Native external executable or coreutils applet (with PS 7.5 unquoted `~` expansion)
                let home = self.home_dir();
                let mut str_args = Vec::new();
                for (raw_ast_arg, eval_arg) in cmd.args.iter().zip(eval_args.into_iter()) {
                    let is_unquoted_word = matches!(
                        raw_ast_arg,
                        CommandArg::Word(w) if !w.quoted && !w.single_quoted
                    );
                    match eval_arg {
                        EvalArg::Value(v) => {
                            let s = v.to_ps_string();
                            if is_unquoted_word {
                                str_args.push(expand_tilde_with_home(&s, home.as_deref()));
                            } else {
                                str_args.push(s);
                            }
                        }
                        EvalArg::List(vals) => {
                            let joined = vals
                                .iter()
                                .map(|v| v.to_ps_string())
                                .collect::<Vec<_>>()
                                .join(",");
                            str_args.push(joined);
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
                    return Err(format!("PowerShell script '{}'", exe_path.display()));
                }

                let mut proc_cmd = if cfg!(windows) && platform::is_batch_script(&exe_path) {
                    let mut c = Command::new("cmd.exe");
                    c.arg("/d").arg("/c").arg(&exe_path).args(&str_args);
                    c
                } else {
                    let mut c = Command::new(&exe_path);
                    if !prefix_args.is_empty() {
                        c.args(&prefix_args);
                    }
                    c.args(&str_args);
                    c
                };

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
                        let status = proc_cmd
                            .status()
                            .map_err(|e| format!("failed spawning '{}': {}", exe_path.display(), e))?;
                        let code = status.code().unwrap_or(1);
                        self.last_exit_code = Some(code);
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
                        if let Some(mut child_stdin) = child.stdin.take() {
                            let _ = child_stdin.write_all(&stdin_bytes);
                        }
                        let status = child
                            .wait()
                            .map_err(|e| format!("failed waiting for '{}': {}", exe_path.display(), e))?;
                        let code = status.code().unwrap_or(1);
                        self.last_exit_code = Some(code);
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

    fn eval_command_arg(&mut self, arg: &CommandArg) -> Result<EvalArg, String> {
        match arg {
            CommandArg::Word(w) => Ok(EvalArg::Value(self.expand_word(w)?)),
            CommandArg::Expr(e) => Ok(EvalArg::Value(self.eval_expr(e)?)),
            CommandArg::ScriptBlock(s) => Ok(EvalArg::ScriptBlock(s.clone())),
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
            Expr::ArrayLiteral(items) => {
                let mut vals = Vec::with_capacity(items.len());
                for item in items {
                    vals.push(self.eval_expr(item)?);
                }
                Ok(Value::Array(vals))
            }
            Expr::ArraySubExpr(script) => {
                let mut vals = Vec::new();
                self.exec_statements(&script.statements, Some(&mut vals), false)?;
                Ok(Value::Array(vals))
            }
            Expr::SubExpr(script) => {
                let mut vals = Vec::new();
                self.exec_statements(&script.statements, Some(&mut vals), false)?;
                Ok(collapse_values(vals))
            }
            Expr::Paren(chain) => {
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
            Expr::ScriptBlock(_) => Err("evaluating standalone ScriptBlock as value".into()),
            Expr::Cast { type_name, expr } => {
                let val = self.eval_expr(expr)?;
                match type_name {
                    CastType::Int => val
                        .to_i64()
                        .map(Value::Int)
                        .ok_or_else(|| format!("cannot cast {:?} to [int]", val)),
                    CastType::Double => val
                        .to_f64()
                        .map(Value::Float)
                        .ok_or_else(|| format!("cannot cast {:?} to [double]", val)),
                    CastType::String => Ok(Value::String(val.to_ps_string())),
                    CastType::Bool => Ok(Value::Bool(val.is_truthy())),
                    CastType::PSCustomObject => match val {
                        Value::Hashtable(entries) => Ok(Value::Object(entries)),
                        other => Ok(other),
                    },
                }
            }
            Expr::Unary { op, expr } => {
                let val = self.eval_expr(expr)?;
                match op {
                    UnaryOp::Not => Ok(Value::Bool(!val.is_truthy())),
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
            Expr::Index { target, index } => {
                let t = self.eval_expr(target)?;
                let i = self.eval_expr(index)?;
                Ok(t.get_index(&i))
            }
            Expr::Binary { op, lhs, rhs } => self.eval_binary(*op, lhs, rhs),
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
                    return Err("division by zero".into());
                }
                let q = a / b;
                if q.fract() == 0.0 && q.abs() < i64::MAX as f64 {
                    Ok(Value::Int(q as i64))
                } else {
                    Ok(Value::Float(q))
                }
            }
            BinaryOp::Mod => match (lhs.to_i64(), rhs.to_i64()) {
                (Some(a), Some(b)) if b != 0 => Ok(Value::Int(a % b)),
                _ => Err("invalid operands for '%'".into()),
            },
            BinaryOp::Range => {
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
                    other => other.to_ps_string(),
                };
                Ok(Value::String(joined))
            }
            BinaryOp::Split(cs) => {
                let pat = rhs.to_ps_string();
                let re = RegexBuilder::new(&pat)
                    .case_insensitive(!cs)
                    .build()
                    .map_err(|e| format!("invalid -split regex '{}': {}", pat, e))?;
                let s = lhs.to_ps_string();
                let parts = re
                    .split(&s)
                    .map(|p| Value::String(p.to_string()))
                    .collect();
                Ok(Value::Array(parts))
            }
            BinaryOp::Replace(cs) => {
                let (pat, repl) = match &rhs {
                    Value::Array(arr) => (
                        arr.first().map(|v| v.to_ps_string()).unwrap_or_default(),
                        arr.get(1).map(|v| v.to_ps_string()).unwrap_or_default(),
                    ),
                    other => (other.to_ps_string(), String::new()),
                };
                let re = RegexBuilder::new(&pat)
                    .case_insensitive(!cs)
                    .build()
                    .map_err(|e| format!("invalid -replace regex '{}': {}", pat, e))?;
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
