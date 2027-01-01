use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::process::Stdio;

use crate::ast::*;
use crate::builtins::{
    BuiltinContext, BuiltinKind, BuiltinResult, CommonParams, ErrorActionMode, EvalArg,
    core as builtin_core, expand_tilde_with_home, extract_common_eval_args, preflight_builtin,
    registry as builtin_registry, resolve_builtin, resolve_path, run_builtin,
    system as builtin_system, variables as builtin_variables, web as builtin_web,
};
use crate::coreutils::CoreutilsBridge;
use crate::i18n;
use crate::native_args::{self, NativeArg};
use crate::output::render_values_standalone;
use crate::parser::{ParseOutcome, parse_script};
use crate::platform;
use crate::proc_guard;
use crate::value::{Value, flatten_into_stream};

use super::ops::{make_typed_error_object, qualify_command_error_id};
use super::{ArgOrigin, Executor};

impl Executor {
    pub(super) fn execute_chain(
        &mut self,
        chain: &Chain,
        top_level: bool,
    ) -> Result<Vec<Value>, String> {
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

    pub(super) fn execute_pipeline(
        &mut self,
        pipeline: &Pipeline,
        top_level: bool,
    ) -> Result<Vec<Value>, String> {
        if let Some(vals) = self.try_execute_streaming_pipeline(pipeline, top_level)? {
            return Ok(vals);
        }
        let mut pipe_vals: Vec<Value> = Vec::new();
        let last_idx = pipeline.elements.len().saturating_sub(1);
        let mut pipeline_ok = true;

        for (idx, elem) in pipeline.elements.iter().enumerate() {
            let is_last = idx == last_idx;
            let passthrough = top_level && is_last && elem.redirections.is_empty();
            let captures_err = elem
                .redirections
                .iter()
                .any(|r| matches!(r.stream, RedirStream::Error | RedirStream::All));
            let saved_cap = if captures_err {
                Some(self.captured_err.replace(Vec::new()))
            } else {
                None
            };
            let prev_consumer = std::mem::replace(&mut self.in_pipeline_consumer, idx > 0);
            let exec_res = self.execute_element(elem, &pipe_vals, passthrough);
            self.in_pipeline_consumer = prev_consumer;
            let nested_err = if let Some(prev) = saved_cap {
                std::mem::replace(&mut self.captured_err, prev).unwrap_or_default()
            } else {
                Vec::new()
            };
            let (out_vals, mut err_bytes, ok) = exec_res?;
            if !nested_err.is_empty() {
                let mut combined = nested_err;
                combined.extend_from_slice(&err_bytes);
                err_bytes = combined;
            }

            if !ok {
                pipeline_ok = false;
            }

            if self.explicit_exit.is_some()
                || self.terminated
                || self.return_signal
                || self.thrown.is_some()
            {
                if top_level && !out_vals.is_empty() {
                    self.out_formatter
                        .push_values(&out_vals, &mut self.out_buffer);
                }
                if !err_bytes.is_empty() && !(self.terminated && self.try_depth > 0) {
                    if let Some(ref mut cap) = self.captured_err {
                        cap.extend_from_slice(&err_bytes);
                    } else {
                        let _ = io::stderr().write_all(&err_bytes);
                    }
                }
                if self.terminated || self.thrown.is_some() {
                    self.last_success = false;
                }
                return Ok(if top_level { Vec::new() } else { out_vals });
            }

            if elem.redirections.is_empty() {
                if !err_bytes.is_empty() && !(self.terminated && self.try_depth > 0) {
                    if let Some(ref mut cap) = self.captured_err {
                        cap.extend_from_slice(&err_bytes);
                    } else {
                        let _ = io::stderr().write_all(&err_bytes);
                    }
                }
                if is_last {
                    if top_level {
                        self.out_formatter
                            .push_values(&out_vals, &mut self.out_buffer);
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
                    if let Some(ref mut cap) = self.captured_err {
                        cap.extend_from_slice(&remaining_err);
                    } else {
                        let _ = io::stderr().write_all(&remaining_err);
                    }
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

    fn parse_var_spec(spec: &str) -> (bool, VarScope, String) {
        let (append, rest) = if let Some(s) = spec.strip_prefix('+') {
            (true, s)
        } else {
            (false, spec)
        };
        let (scope, name) = if let Some((sc, nm)) = rest.split_once(':') {
            let vs = match sc.to_ascii_lowercase().as_str() {
                "global" => VarScope::Global,
                "script" => VarScope::Script,
                "local" => VarScope::Local,
                "private" => VarScope::Private,
                _ => VarScope::Unqualified,
            };
            (vs, nm.to_string())
        } else {
            (VarScope::Unqualified, rest.to_string())
        };
        (append, scope, name)
    }

    fn assign_stream_var(&mut self, spec: &str, items: Vec<Value>) {
        let (append, scope, name) = Self::parse_var_spec(spec);
        if name.is_empty() {
            return;
        }
        let next_val = if append {
            let existing = self.resolve_var_scoped(scope, &name);
            let mut arr = match existing {
                Value::Null => Vec::new(),
                Value::Array(a) => a,
                other => vec![other],
            };
            arr.extend(items);
            Value::Array(arr)
        } else {
            Value::Array(items)
        };
        self.set_var_scoped(scope, &name, next_val);
    }

    fn error_type_for_message(err_msg: &str) -> &'static str {
        if err_msg.contains("Cannot find path") || err_msg.contains("找不到路径") {
            "System.Management.Automation.ItemNotFoundException"
        } else if err_msg.contains("is not recognized as a name of a cmdlet")
            || err_msg.contains("无法将“")
        {
            "System.Management.Automation.CommandNotFoundException"
        } else if err_msg.contains("Missing an argument for parameter")
            || err_msg.contains("A parameter cannot be found")
        {
            "System.Management.Automation.ParameterBindingException"
        } else {
            "CmdletError"
        }
    }

    fn apply_common_result(
        &mut self,
        mut res: BuiltinResult,
        common: CommonParams,
        captured_fn_errors: Option<Vec<Value>>,
    ) -> (Vec<Value>, Vec<u8>, bool) {
        let silent = common.error_action.is_some_and(ErrorActionMode::is_silent);
        let stop = common.error_action == Some(ErrorActionMode::Stop);

        if let Some(ref ov) = common.out_variable {
            self.assign_stream_var(ov, res.values.clone());
        }
        if let Some(fn_errs) = captured_fn_errors {
            if let Some(ref ev) = common.error_variable {
                self.assign_stream_var(ev, fn_errs);
            }
        } else {
            let err_obj = if !res.success && !res.stderr.is_empty() {
                let raw_msg = String::from_utf8_lossy(&res.stderr).trim().to_string();
                let et = Self::error_type_for_message(&raw_msg);
                let rec_msg = raw_msg
                    .strip_prefix("Write-Error: ")
                    .map(str::to_string)
                    .unwrap_or(raw_msg);
                Some(make_typed_error_object(et, rec_msg))
            } else {
                None
            };
            if let Some(ref ev) = common.error_variable {
                let err_items = err_obj.clone().into_iter().collect();
                self.assign_stream_var(ev, err_items);
            }
            if let Some(obj) = err_obj {
                if common.error_action != Some(ErrorActionMode::Ignore) {
                    self.record_error(obj);
                }
            }
        }
        if silent && !res.success {
            res.stderr.clear();
            res.success = true;
        } else if silent && !res.stderr.is_empty() {
            res.stderr.clear();
        }
        if !res.success && (self.error_action_is_stop() || stop) {
            self.terminated = true;
            self.last_error_msg = Some(String::from_utf8_lossy(&res.stderr).trim().to_string());
        }
        (res.values, res.stderr, res.success)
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
                    Expr::PostfixStep { .. } | Expr::PrefixStep { .. } | Expr::MemberStep { .. }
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

                // Direct ScriptBlock invocation: `& { ... }` (child local scope) or `. { ... }` (dot-source current scope)
                if let CommandTarget::ScriptBlock(ref sb) = cmd.target {
                    let vals = if cmd.invoke_mode == InvokeMode::DotSource {
                        self.call_ps1_script_dot_source(sb, &eval_args, input)?
                    } else {
                        self.call_script_block(sb, &eval_args, input)?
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
                        self.call_script_block(&sb, &eval_args, input)?
                    };
                    let ok = self.thrown.is_none() && !self.terminated;
                    return Ok((vals, Vec::new(), ok));
                }

                let mut cmd_name = expanded_name.to_ps_string();
                let mut skip_builtin_alias = false;
                match self.expand_alias(&cmd_name, false) {
                    super::AliasExpand::Redirect(target) => cmd_name = target,
                    super::AliasExpand::Hidden => skip_builtin_alias = true,
                    super::AliasExpand::Unchecked | super::AliasExpand::Unchanged => {}
                }

                // 0. User-defined function takes priority over builtins/externals.
                // Session aliases are expanded above and outrank functions, matching PowerShell.
                if let Some(func) = self.functions.get(&cmd_name.to_ascii_lowercase()).cloned() {
                    let (fn_args, common_params) = extract_common_eval_args(&eval_args)?;
                    let ea_silent = common_params
                        .error_action
                        .is_some_and(ErrorActionMode::is_silent);
                    let from_upstream = self.in_pipeline_consumer;
                    self.in_pipeline_consumer = false;
                    let saved_cap = self.captured_err.replace(Vec::new());
                    let has_ev = common_params.error_variable.is_some();
                    if has_ev {
                        self.active_error_sinks.push(Vec::new());
                    }
                    let call_res = self.call_function(&func, &fn_args, input, from_upstream);
                    let fn_errs = if has_ev {
                        self.active_error_sinks.pop()
                    } else {
                        None
                    };
                    let captured_inner_err =
                        std::mem::replace(&mut self.captured_err, saved_cap).unwrap_or_default();
                    let vals = call_res?;
                    let ok = self.thrown.is_none() && !self.terminated && self.last_success;
                    let applied = self.apply_common_result(
                        BuiltinResult {
                            values: vals,
                            stderr: captured_inner_err,
                            success: ok,
                        },
                        common_params,
                        if has_ev {
                            Some(fn_errs.unwrap_or_default())
                        } else {
                            Some(Vec::new())
                        },
                    );
                    if ea_silent && self.thrown.is_none() {
                        self.terminated = false;
                    }
                    return Ok(applied);
                }

                let builtin = if skip_builtin_alias && builtin_core::builtin_alias_only(&cmd_name) {
                    None
                } else {
                    resolve_builtin(&cmd_name)
                };
                if let Some(builtin) = builtin {
                    return self.execute_builtin_or_external(
                        Some(builtin),
                        &cmd_name,
                        cmd.invoke_mode,
                        eval_args,
                        eval_args_flagged,
                        input,
                        passthrough,
                    );
                }
                self.execute_builtin_or_external(
                    None,
                    &cmd_name,
                    cmd.invoke_mode,
                    eval_args,
                    eval_args_flagged,
                    input,
                    passthrough,
                )
            }
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn execute_builtin_or_external(
        &mut self,
        builtin_opt: Option<BuiltinKind>,
        cmd_name: &str,
        invoke_mode: InvokeMode,
        eval_args: Vec<EvalArg>,
        eval_args_flagged: Vec<(EvalArg, ArgOrigin)>,
        input: &[Value],
        passthrough: bool,
    ) -> Result<(Vec<Value>, Vec<u8>, bool), String> {
        let mut routed_coreutils = None;
        if let Some(builtin) = builtin_opt {
            let (builtin_args, common_params) = extract_common_eval_args(&eval_args)?;
            let ea_silent = common_params
                .error_action
                .is_some_and(ErrorActionMode::is_silent);

            let apply_common = |exec: &mut Self,
                                res: BuiltinResult,
                                common: CommonParams|
             -> (Vec<Value>, Vec<u8>, bool) {
                exec.apply_common_result(res, common, None)
            };

            if builtin == BuiltinKind::RefreshEnv {
                let res = builtin_core::run_refresh_env(&builtin_args, &mut self.env_map)?;
                return Ok(apply_common(self, res, common_params));
            }
            if matches!(
                builtin,
                BuiltinKind::SetAlias | BuiltinKind::NewAlias | BuiltinKind::RemoveAlias
            ) {
                let res = builtin_core::run_alias_mutation(
                    builtin,
                    &builtin_args,
                    &mut self.session_aliases,
                )?;
                return Ok(apply_common(self, res, common_params));
            }
            if builtin == BuiltinKind::GetAlias {
                let res = builtin_core::run_get_alias(&builtin_args, &self.session_aliases)?;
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
                let res =
                    builtin_system::run_start_process(&builtin_args, &self.cwd, &self.env_map)?;
                return Ok(apply_common(self, res, common_params));
            }
            if matches!(
                builtin,
                BuiltinKind::InvokeRestMethod | BuiltinKind::InvokeWebRequest
            ) {
                let eval_raw_flags: Vec<Option<String>> =
                    builtin_args.iter().map(|a| a.as_str()).collect();
                preflight_builtin(builtin, &cmd_name, &eval_raw_flags)?;
                let res =
                    builtin_web::run(builtin, &builtin_args, &self.cwd, &self.env_map, input)?;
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
                let res = builtin_variables::run_var_or_new_object_builtin(
                    builtin,
                    &builtin_args,
                    &mut self.scopes,
                    &self.cwd,
                    &self.env_map,
                )?;
                if matches!(
                    builtin,
                    BuiltinKind::SetVariable
                        | BuiltinKind::RemoveVariable
                        | BuiltinKind::ClearVariable
                ) {
                    self.clear_utf16_cache();
                }
                return Ok(apply_common(self, res, common_params));
            }
            if matches!(
                builtin,
                BuiltinKind::SetItem
                    | BuiltinKind::SetItemProperty
                    | BuiltinKind::NewItemProperty
                    | BuiltinKind::RemoveItemProperty
            ) {
                let eval_raw_flags: Vec<Option<String>> =
                    builtin_args.iter().map(|a| a.as_str()).collect();
                preflight_builtin(builtin, &cmd_name, &eval_raw_flags)?;
                let res = if builtin == BuiltinKind::SetItem {
                    builtin_registry::run_set_item(&builtin_args, &self.cwd, &mut self.env_map)?
                } else {
                    builtin_registry::run_item_property_mutation(
                        builtin,
                        &builtin_args,
                        &self.cwd,
                        &mut self.env_map,
                    )?
                };
                return Ok(apply_common(self, res, common_params));
            }
            if matches!(
                builtin,
                BuiltinKind::GetChildItem
                    | BuiltinKind::GetItem
                    | BuiltinKind::TestPath
                    | BuiltinKind::RemoveItem
                    | BuiltinKind::NewItem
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
                let saved_cap = self.captured_err.replace(Vec::new());
                let call_res = self.call_ps1_script_dot_source(&parsed, &[], input);
                let captured_inner_err =
                    std::mem::replace(&mut self.captured_err, saved_cap).unwrap_or_default();
                if let Some(err) = self.thrown.as_mut() {
                    qualify_command_error_id(
                        err,
                        "Microsoft.PowerShell.Commands.InvokeExpressionCommand",
                    );
                }
                let vals = call_res?;
                let ok = self.thrown.is_none()
                    && !self.terminated
                    && (parsed.statements.is_empty() || self.last_success);
                // A terminating error stays on `thrown` so `try/catch` can see it.
                // Copying the message into the command's error stream would also
                // print it when the caller catches the exception.
                let stderr = if self.thrown.is_some() {
                    Vec::new()
                } else if !captured_inner_err.is_empty() {
                    captured_inner_err
                } else if ok {
                    Vec::new()
                } else if let Some(ref msg) = self.last_error_msg {
                    msg.clone().into_bytes()
                } else if let Some(top_err) = self.error_stack.first() {
                    top_err.get_property("Message").to_ps_string().into_bytes()
                } else {
                    Vec::new()
                };
                let res = BuiltinResult {
                    values: vals,
                    stderr,
                    success: ok,
                };
                let applied = apply_common(self, res, common_params);
                if ea_silent && self.thrown.is_none() {
                    self.terminated = false;
                }
                return Ok(applied);
            }

            let overlapped = CoreutilsBridge::is_overlapped_alias(&cmd_name);
            let eval_raw_flags: Vec<Option<String>> =
                builtin_args.iter().map(|a| a.as_str()).collect();
            let prefer_cu = overlapped && CoreutilsBridge::prefer_coreutils(&self.env_map);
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
                    let res = run_builtin(builtin, &cmd_name, &builtin_args, &mut ctx, self);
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
        } else if let Some(p) = platform::resolve_executable(&cmd_name, &self.cwd, self.path_env())
        {
            (p, Vec::new())
        } else if let Some(m) = self.coreutils.resolve(&cmd_name, &self.cwd, &self.env_map) {
            (m.binary, m.prefix_args)
        } else {
            return Err(format!("command '{}' not found at runtime", cmd_name));
        };

        if platform::is_ps1_script(&exe_path) {
            let raw = std::fs::read_to_string(&exe_path)
                .map_err(|e| format!("failed reading script '{}': {}", exe_path.display(), e))?;
            let clean = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
            let script_ast = match parse_script(clean) {
                ParseOutcome::Ast(s) => s,
                ParseOutcome::Fallback(r) => return Err(r),
            };
            let ps1_eval_args: Vec<EvalArg> = native_args
                .into_iter()
                .map(|a| EvalArg::Value(Value::String(a.text)))
                .collect();
            let prev_root = self.get_top_raw("psscriptroot");
            let prev_cmd_path = self.get_top_raw("pscommandpath");
            self.set_script_path(&exe_path);
            let call_res = if invoke_mode == InvokeMode::DotSource {
                self.call_ps1_script_dot_source(&script_ast, &ps1_eval_args, input)
            } else {
                self.call_ps1_script(&script_ast, &ps1_eval_args, input)
            };
            self.restore_top_raw("psscriptroot", prev_root);
            self.restore_top_raw("pscommandpath", prev_cmd_path);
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

        // Write stdin on a scoped thread while wait_with_output() drains stdout/stderr
        // concurrently so large bidirectional pipes never deadlock on OS pipe buffers.
        let output = if !stdin_bytes.is_empty() {
            let child_stdin = child.stdin.take();
            std::thread::scope(|s| {
                let writer = child_stdin.map(|mut stdin_pipe| {
                    s.spawn(move || {
                        let _ = stdin_pipe.write_all(&stdin_bytes);
                    })
                });
                let out = child
                    .wait_with_output()
                    .map_err(|e| format!("failed waiting for '{}': {}", exe_path.display(), e));
                if let Some(handle) = writer {
                    let _ = handle.join();
                }
                out
            })?
        } else {
            child
                .wait_with_output()
                .map_err(|e| format!("failed waiting for '{}': {}", exe_path.display(), e))?
        };

        let code = output.status.code().unwrap_or(1);
        self.last_exit_code = Some(code);
        let ok = code == 0;
        let vals = if output.stdout.is_empty() {
            Vec::new()
        } else {
            vec![Value::RawBytes(output.stdout)]
        };
        let mut stderr_bytes = output.stderr;
        if !ok && self.native_use_error_action_preference() && self.error_action_is_stop() {
            self.terminated = true;
            let msg = format!("{}\n", i18n::err_native_exit(&cmd_name, code));
            stderr_bytes.extend_from_slice(msg.as_bytes());
        }
        Ok((vals, stderr_bytes, ok))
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
                        Value::Hashtable(_) | Value::Object(_) => {
                            let entries = match val {
                                Value::Hashtable(ht) => ht.into_entries(),
                                Value::Object(e) => e,
                                _ => unreachable!(),
                            };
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
                    out.push((EvalArg::Value(Value::String(expanded)), ArgOrigin::Verbatim));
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
            .map_err(|e| {
                format!(
                    "failed opening redirection target '{}': {}",
                    full.display(),
                    e
                )
            })?;
        f.write_all(bytes).map_err(|e| {
            format!(
                "failed writing redirection target '{}': {}",
                full.display(),
                e
            )
        })?;
        Ok(())
    }
}

/// A command whose `begin` / `process` / `end` / `clean` blocks run as part of a
/// real pipeline: every `begin` runs before any `process`, output streams one
/// object at a time, and `clean` still runs after a throw or `Select-Object -First`.
struct LiveNamed {
    frame: super::scope::ScopeFrame,
    invocation: Option<super::InvocationFrame>,
    args: Vec<CommandArg>,
    params: Vec<ParamDef>,
    cmdlet_binding: bool,
    default_parameter_set: Option<String>,
    begin: Option<Script>,
    process: Option<Script>,
    end: Option<Script>,
    clean: Option<Script>,
    begin_out: Vec<Value>,
    bound_keys: Vec<String>,
    started: bool,
    /// `Select-Object -First` stopped this upstream command; skip `end`.
    halted: bool,
    depth_held: bool,
}

enum NamedPhase {
    /// Head command with nothing piped in: `process` runs once, `$_` is `$null`.
    ProcessNull,
    ProcessItem(Value),
    End,
}

enum StreamStage {
    Named(LiveNamed),
    /// `Select-Object -First N` with no other projection.
    SelectFirst {
        limit: usize,
        taken: usize,
    },
    /// `Out-Null`.
    Drop,
}

impl Executor {
    /// `None` means this pipeline is not a named-block pipeline and the caller
    /// should keep the eager "run each command to completion" path.
    fn try_execute_streaming_pipeline(
        &mut self,
        pipeline: &Pipeline,
        top_level: bool,
    ) -> Result<Option<Vec<Value>>, String> {
        if pipeline.elements.len() < 2
            || pipeline.elements.iter().any(|e| !e.redirections.is_empty())
        {
            return Ok(None);
        }
        let source_expr = if let ElementKind::Expr(expr) = &pipeline.elements[0].kind {
            Some(expr)
        } else {
            None
        };
        let stage_elems: &[PipelineElement] = if source_expr.is_some() {
            &pipeline.elements[1..]
        } else {
            &pipeline.elements[..]
        };
        if stage_elems.is_empty() {
            return Ok(None);
        }
        let mut stages: Vec<StreamStage> = Vec::with_capacity(stage_elems.len());
        for elem in stage_elems {
            match self.classify_stream_stage(elem)? {
                Some(stage) => stages.push(stage),
                None => return Ok(None),
            }
        }
        let mut source: Option<Vec<Value>> = None;
        if let Some(expr) = source_expr {
            let val = self.eval_expr(expr)?;
            if self.thrown.is_some() {
                return Ok(Some(Vec::new()));
            }
            let mut items = Vec::new();
            crate::value::flatten_into_stream(val, &mut items);
            source = Some(items);
        }

        let head_is_command = source.is_none();
        for stage in &mut stages {
            if let StreamStage::Named(live) = stage {
                self.open_named(live)?;
                if self.thrown.is_some() || self.terminated || self.explicit_exit.is_some() {
                    break;
                }
            }
        }

        let mut output = Vec::new();
        if self.thrown.is_none() && self.explicit_exit.is_none() && !self.terminated {
            // Begin output is flushed downstream-to-upstream so a later begin's
            // own output is emitted before an earlier begin's output is processed.
            for i in (0..stages.len()).rev() {
                let queued = match &mut stages[i] {
                    StreamStage::Named(live) => std::mem::take(&mut live.begin_out),
                    _ => Vec::new(),
                };
                if queued.is_empty() {
                    continue;
                }
                let stop = self.feed_items(&mut stages, i + 1, queued, &mut output)?;
                if stop || self.thrown.is_some() || self.terminated || self.explicit_exit.is_some()
                {
                    break;
                }
            }
        }

        if self.thrown.is_none() && self.explicit_exit.is_none() && !self.terminated {
            if let Some(items) = source {
                self.feed_items(&mut stages, 0, items, &mut output)?;
            } else if head_is_command {
                let produced = if let Some(StreamStage::Named(live)) = stages.first_mut() {
                    if !live.halted && live.process.is_some() {
                        Some(self.run_named_block(live, NamedPhase::ProcessNull)?)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(produced) = produced {
                    if self.thrown.is_none() && self.explicit_exit.is_none() && !self.terminated {
                        self.feed_items(&mut stages, 1, produced, &mut output)?;
                    }
                }
            }
        }

        if self.thrown.is_none() && self.explicit_exit.is_none() && !self.terminated {
            let end_count = stages.len();
            for i in 0..end_count {
                let run_end = match &stages[i] {
                    StreamStage::Named(live) => !live.halted && live.end.is_some(),
                    _ => false,
                };
                if !run_end {
                    continue;
                }
                let produced = {
                    let StreamStage::Named(live) = &mut stages[i] else {
                        continue;
                    };
                    self.run_named_block(live, NamedPhase::End)?
                };
                if self.thrown.is_some() || self.terminated || self.explicit_exit.is_some() {
                    break;
                }
                let stop = self.feed_items(&mut stages, i + 1, produced, &mut output)?;
                if stop || self.thrown.is_some() {
                    break;
                }
            }
        }

        for stage in &mut stages {
            if let StreamStage::Named(live) = stage {
                if live.started {
                    self.run_named_clean(live);
                }
                if live.depth_held {
                    self.call_depth = self.call_depth.saturating_sub(1);
                    live.depth_held = false;
                }
            }
        }

        if self.thrown.is_some() || self.terminated {
            self.last_success = false;
        }
        if top_level {
            if self.thrown.is_none() && !output.is_empty() {
                self.out_formatter
                    .push_values(&output, &mut self.out_buffer);
            }
            Ok(Some(Vec::new()))
        } else {
            Ok(Some(output))
        }
    }

    fn classify_stream_stage(&self, elem: &PipelineElement) -> Result<Option<StreamStage>, String> {
        let ElementKind::Command(cmd) = &elem.kind else {
            return Ok(None);
        };
        if cmd.invoke_mode == InvokeMode::DotSource {
            return Ok(None);
        }
        if let CommandTarget::ScriptBlock(script) = &cmd.target {
            return Ok(named_script_stage(cmd, script));
        }
        let Some(name) = simple_command_name(cmd) else {
            return Ok(None);
        };
        let lower = name.to_ascii_lowercase();
        if let Some(func) = self.functions.get(&lower) {
            if func.body.is_some()
                || (func.begin.is_none()
                    && func.process.is_none()
                    && func.end.is_none()
                    && func.clean.is_none())
            {
                return Ok(None);
            }
            return Ok(Some(StreamStage::Named(new_live_named(
                Some(super::InvocationFrame {
                    name: func.name.clone(),
                    invocation_name: func.name.clone(),
                    command_type: "Function",
                }),
                cmd.args.clone(),
                func.params.clone(),
                func.cmdlet_binding,
                func.default_parameter_set_name.clone(),
                func.begin.clone(),
                func.process.clone(),
                func.end.clone(),
                func.clean.clone(),
            ))));
        }
        if lower == "out-null" {
            return Ok(Some(StreamStage::Drop));
        }
        if lower == "select-object" || lower == "select" {
            return Ok(select_first_stage(cmd));
        }
        Ok(None)
    }

    fn open_named(&mut self, live: &mut LiveNamed) -> Result<(), String> {
        if self.call_depth >= super::MAX_CALL_DEPTH {
            self.thrown = Some(make_typed_error_object(
                "System.Management.Automation.ScriptCallDepthException",
                "The script failed due to call depth overflow.".into(),
            ));
            self.last_success = false;
            return Ok(());
        }
        let args = live.args.clone();
        let evaled = self.eval_command_args(&args)?;
        let eval_args: Vec<EvalArg> = evaled.into_iter().map(|(arg, _)| arg).collect();
        let (fn_args, _) = extract_common_eval_args(&eval_args)?;
        self.call_depth += 1;
        live.depth_held = true;
        live.frame = super::scope::ScopeFrame::new_local();
        let begin = live.begin.clone();
        let params = live.params.clone();
        let has_process = live.process.is_some();
        let cmdlet_binding = live.cmdlet_binding;
        let set_name = live.default_parameter_set.clone();
        self.enter_named(live);
        let bind_res = self.bind_params(
            &params,
            &fn_args,
            &[],
            has_process,
            cmdlet_binding,
            set_name.as_deref(),
        );
        if bind_res.is_ok() && self.thrown.is_none() {
            live.bound_keys = match self
                .scopes
                .last()
                .and_then(|frame| frame.vars.get("psboundparameters"))
            {
                Some(Value::Hashtable(ht)) => {
                    ht.iter().map(|(k, _)| k.to_ascii_lowercase()).collect()
                }
                _ => Vec::new(),
            };
            if let Some(begin) = begin {
                live.started = true;
                let mut out = Vec::new();
                let exec_res = self.exec_statements(&begin.statements, Some(&mut out), false);
                live.begin_out = out;
                self.return_signal = false;
                self.leave_named(live);
                return exec_res;
            }
        }
        self.leave_named(live);
        bind_res
    }

    fn run_named_block(
        &mut self,
        live: &mut LiveNamed,
        phase: NamedPhase,
    ) -> Result<Vec<Value>, String> {
        let script = match &phase {
            NamedPhase::ProcessNull | NamedPhase::ProcessItem(_) => live.process.clone(),
            NamedPhase::End => live.end.clone(),
        };
        let Some(script) = script else {
            return Ok(Vec::new());
        };
        live.started = true;
        let params = live.params.clone();
        let bound_keys = live.bound_keys.clone();
        self.enter_named(live);
        if let NamedPhase::ProcessItem(ref item) = phase {
            self.assign_pipeline_params(&params, &bound_keys, item);
            if self.thrown.is_none() {
                self.insert_top_raw("_", item.clone());
            }
        } else if matches!(phase, NamedPhase::ProcessNull) {
            self.insert_top_raw("_", Value::Null);
        }
        let mut out = Vec::new();
        let exec_res = if self.thrown.is_none() {
            self.exec_statements(&script.statements, Some(&mut out), false)
        } else {
            Ok(())
        };
        self.return_signal = false;
        self.leave_named(live);
        exec_res?;
        Ok(out)
    }

    fn run_named_clean(&mut self, live: &mut LiveNamed) {
        let Some(clean) = live.clean.clone() else {
            return;
        };
        let saved_thrown = self.thrown.take();
        let saved_terminated = std::mem::replace(&mut self.terminated, false);
        let saved_ret = std::mem::replace(&mut self.return_signal, false);
        self.enter_named(live);
        let mut discarded = Vec::new();
        let _ = self.exec_statements(&clean.statements, Some(&mut discarded), false);
        self.leave_named(live);
        if self.thrown.is_none() {
            self.thrown = saved_thrown;
        }
        if !self.terminated {
            self.terminated = saved_terminated;
        }
        self.return_signal = saved_ret;
    }

    fn enter_named(&mut self, live: &mut LiveNamed) {
        self.scopes.push(std::mem::replace(
            &mut live.frame,
            super::scope::ScopeFrame::new_local(),
        ));
        if let Some(inv) = live.invocation.clone() {
            self.invocation_stack.push(inv);
        }
    }

    fn leave_named(&mut self, live: &mut LiveNamed) {
        if live.invocation.is_some() {
            self.invocation_stack.pop();
        }
        if let Some(frame) = self.scopes.pop() {
            live.frame = frame;
        }
    }

    /// Returns whether the upstream producer should stop (`Select-Object -First`).
    fn feed_items(
        &mut self,
        stages: &mut [StreamStage],
        idx: usize,
        items: Vec<Value>,
        out: &mut Vec<Value>,
    ) -> Result<bool, String> {
        for item in items {
            if self.thrown.is_some() || self.terminated || self.explicit_exit.is_some() {
                return Ok(true);
            }
            if self.feed_one(stages, idx, item, out)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn feed_one(
        &mut self,
        stages: &mut [StreamStage],
        idx: usize,
        item: Value,
        out: &mut Vec<Value>,
    ) -> Result<bool, String> {
        if idx >= stages.len() {
            out.push(item);
            return Ok(false);
        }
        let step = match &mut stages[idx] {
            StreamStage::Drop => FeedStep::Done,
            StreamStage::SelectFirst { limit, taken } => {
                if *taken >= *limit {
                    FeedStep::Stop
                } else {
                    *taken += 1;
                    if *taken >= *limit {
                        FeedStep::StopAfter(item)
                    } else {
                        FeedStep::Forward(item)
                    }
                }
            }
            StreamStage::Named(live) => {
                if live.halted || live.process.is_none() {
                    FeedStep::Done
                } else {
                    let produced = self.run_named_block(live, NamedPhase::ProcessItem(item))?;
                    FeedStep::ForwardMany(produced)
                }
            }
        };
        match step {
            FeedStep::Done => Ok(false),
            FeedStep::Stop => {
                halt_upstream(stages, idx);
                Ok(true)
            }
            FeedStep::Forward(next) => self.feed_one(stages, idx + 1, next, out),
            FeedStep::StopAfter(next) => {
                let _ = self.feed_one(stages, idx + 1, next, out)?;
                halt_upstream(stages, idx);
                Ok(true)
            }
            FeedStep::ForwardMany(produced) => {
                for next in produced {
                    if self.thrown.is_some() || self.terminated || self.explicit_exit.is_some() {
                        return Ok(true);
                    }
                    if self.feed_one(stages, idx + 1, next, out)? {
                        return Ok(true);
                    }
                }
                Ok(self.thrown.is_some())
            }
        }
    }
}

enum FeedStep {
    Done,
    Stop,
    Forward(Value),
    StopAfter(Value),
    ForwardMany(Vec<Value>),
}

fn halt_upstream(stages: &mut [StreamStage], select_idx: usize) {
    for stage in stages.iter_mut().take(select_idx) {
        if let StreamStage::Named(live) = stage {
            live.halted = true;
        }
    }
}

fn simple_command_name(cmd: &CommandNode) -> Option<String> {
    let CommandTarget::Word(word) = &cmd.target else {
        return None;
    };
    word.as_simple_literal().map(str::to_string)
}

fn select_first_stage(cmd: &CommandNode) -> Option<StreamStage> {
    let mut limit = None;
    let mut i = 0;
    while i < cmd.args.len() {
        let CommandArg::Word(word) = &cmd.args[i] else {
            return None;
        };
        let lit = word.as_simple_literal()?.to_ascii_lowercase();
        if lit == "-first" {
            let CommandArg::Word(number) = cmd.args.get(i + 1)? else {
                return None;
            };
            let parsed = number.as_simple_literal()?.parse::<usize>().ok()?;
            if limit.is_some() {
                return None;
            }
            limit = Some(parsed);
            i += 2;
            continue;
        }
        return None;
    }
    limit.map(|limit| StreamStage::SelectFirst { limit, taken: 0 })
}

fn named_script_stage(cmd: &CommandNode, script: &Script) -> Option<StreamStage> {
    let has_param = matches!(script.statements.first(), Some(Statement::Param(_)));
    let start = if has_param { 1 } else { 0 };
    let Statement::NamedBlocks {
        begin,
        process,
        end,
        clean,
    } = script.statements.get(start)?
    else {
        return None;
    };
    if script.statements.len() != start + 1 {
        return None;
    }
    let params = if let Some(Statement::Param(params)) = script.statements.first() {
        params.clone()
    } else {
        Vec::new()
    };
    Some(StreamStage::Named(new_live_named(
        None,
        cmd.args.clone(),
        params,
        false,
        None,
        begin.clone(),
        process.clone(),
        end.clone(),
        clean.clone(),
    )))
}

fn new_live_named(
    invocation: Option<super::InvocationFrame>,
    args: Vec<CommandArg>,
    params: Vec<ParamDef>,
    cmdlet_binding: bool,
    default_parameter_set: Option<String>,
    begin: Option<Script>,
    process: Option<Script>,
    end: Option<Script>,
    clean: Option<Script>,
) -> LiveNamed {
    LiveNamed {
        frame: super::scope::ScopeFrame::new_local(),
        invocation,
        args,
        params,
        cmdlet_binding,
        default_parameter_set,
        begin,
        process,
        end,
        clean,
        begin_out: Vec::new(),
        bound_keys: Vec::new(),
        started: false,
        halted: false,
        depth_held: false,
    }
}
