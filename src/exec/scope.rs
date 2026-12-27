use crate::ast::*;
use crate::builtins::EvalArg;
use crate::dotnet::{self, DotNetCtx};
use crate::value::Value;

use super::ops::{
    collapse_values, eval_add, eval_arg_to_value, eval_sub, set_container_index,
    set_object_property,
};
use super::Executor;

impl Executor {
    pub(super) fn expand_word(&mut self, word: &Word) -> Result<Value, String> {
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

    pub(super) fn resolve_var(&self, name: &str) -> Value {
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

    pub(super) fn resolve_env(&self, name: &str) -> Value {
        self.env_map
            .get(&name.to_ascii_uppercase())
            .map(|(_, v)| Value::String(v.clone()))
            .unwrap_or(Value::Null)
    }

    pub(super) fn resolve_using(&self, name: &str) -> Value {
        let lower = name.to_ascii_lowercase();
        self.using_vars
            .get(&lower)
            .or_else(|| self.vars.get(&lower))
            .cloned()
            .unwrap_or(Value::Null)
    }


    pub(super) fn cast_value(&self, cast: CastType, val: Value) -> Result<Value, String> {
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

    pub(super) fn exec_assign(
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
    pub(super) fn populate_regex_matches(&mut self, re: &regex::Regex, caps: &regex::Captures<'_>) {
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

    pub(super) fn ps_as_type(&self, val: &Value, type_val: &Value) -> Value {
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
    pub(super) fn call_ps1_script_dot_source(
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

    pub(super) fn bind_params(&mut self, params: &[ParamDef], args: &[EvalArg]) -> Result<(), String> {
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

    pub(super) fn call_function(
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

    pub(super) fn call_ps1_script(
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
