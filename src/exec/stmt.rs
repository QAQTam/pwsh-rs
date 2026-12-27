use regex::RegexBuilder;

use crate::ast::*;
use crate::builtins::{resolve_path, wildcard_match_case};
use crate::proc_guard;
use crate::value::{Value, flatten_into_stream, ps_equals};

use super::ops::{
    error_matches_catch_types, make_action_pref_stop_error, make_error_object,
    make_typed_error_object,
};
use super::{Executor, LoopSignal};

impl Executor {
    // --- Statement & Control Flow Execution ---

    pub(super) fn exec_statements(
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
                    let prev_under = self.insert_top_raw("_", err_val.clone());
                    let prev_loop = std::mem::replace(&mut self.loop_signal, LoopSignal::None);
                    let trap_res = self.exec_statements(
                        &trap_body.statements,
                        capture.as_deref_mut(),
                        top_level,
                    );
                    self.restore_top_raw("_", prev_under);
                    let trap_sig = std::mem::replace(&mut self.loop_signal, prev_loop);
                    trap_res?;
                    if self.return_signal
                        || self.explicit_exit.is_some()
                        || self.terminated
                        || self.thrown.is_some()
                    {
                        break;
                    }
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

    pub(super) fn exec_statement(
        &mut self,
        stmt: &Statement,
        mut capture: Option<&mut Vec<Value>>,
        top_level: bool,
    ) -> Result<(), String> {
        match stmt {
            Statement::Param(params) => self.bind_params(params, &[], &[], false, false, None),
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
                    self.set_var_scoped(VarScope::Unqualified, &key, item);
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
                let prev_under = self.get_top_raw("_");
                for item in items {
                    self.insert_top_raw("_", item.clone());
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
                self.restore_top_raw("_", prev_under);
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
                    let inner_type = if msg.contains("Cannot find path")
                        || msg.contains("找不到路径")
                    {
                        "System.Management.Automation.ItemNotFoundException"
                    } else if msg.contains("is not recognized as a name of a cmdlet") {
                        "System.Management.Automation.CommandNotFoundException"
                    } else if msg.contains("Missing an argument for parameter") {
                        "System.Management.Automation.ParameterBindingException"
                    } else {
                        "System.Management.Automation.RuntimeException"
                    };
                    Some(make_action_pref_stop_error(inner_type, msg))
                } else {
                    None
                };

                if let Some(err_val) = err_to_catch {
                    let matched_catch = catches.iter().find(|c| {
                        c.types.is_empty() || error_matches_catch_types(&err_val, &c.types)
                    });
                    if let Some(cb) = matched_catch {
                        let prev_under = self.insert_top_raw("_", err_val.clone());
                        self.catch_error_stack.push(err_val);
                        let res = self.exec_statements(
                            &cb.body.statements,
                            capture.as_deref_mut(),
                            top_level,
                        );
                        self.catch_error_stack.pop();
                        self.restore_top_raw("_", prev_under);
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
                    None => self
                        .catch_error_stack
                        .last()
                        .cloned()
                        .unwrap_or_else(|| make_error_object("ScriptHalted".into())),
                };
                self.record_error(err_obj.clone());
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
            Statement::NamedBlocks { .. } => Ok(()),
        }
    }
}
