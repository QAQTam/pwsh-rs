use std::collections::HashMap;

use crate::ast::*;
use crate::builtins::EvalArg;
use crate::dotnet::{self, DotNetCtx};
use crate::value::Value;

use super::ops::{
    collapse_values, eval_add, eval_arg_to_value, eval_sub, set_container_index,
    set_object_property,
};
use super::Executor;

/// One lexical/dynamic PowerShell variable scope frame.
/// `scopes[0]` is Global; `.ps1` scripts push `is_script = true`; functions and
/// `& { ... }` script blocks push `is_script = false`.
#[derive(Debug, Clone, Default)]
pub struct ScopeFrame {
    pub(crate) vars: HashMap<String, Value>,
    pub(crate) private_vars: HashMap<String, Value>,
    pub(crate) constraints: HashMap<String, CastType>,
    pub(crate) is_script: bool,
}

impl ScopeFrame {
    pub(crate) fn new_script() -> Self {
        Self {
            vars: HashMap::new(),
            private_vars: HashMap::new(),
            constraints: HashMap::new(),
            is_script: true,
        }
    }

    pub(crate) fn new_local() -> Self {
        Self {
            vars: HashMap::new(),
            private_vars: HashMap::new(),
            constraints: HashMap::new(),
            is_script: false,
        }
    }
}

impl Executor {
    pub(super) fn script_scope_index(&self) -> usize {
        self.scopes
            .iter()
            .rposition(|f| f.is_script)
            .unwrap_or(0)
    }

    pub(super) fn resolve_raw_var(&self, scope: VarScope, key: &str) -> Option<&Value> {
        let len = self.scopes.len();
        if len == 0 {
            return None;
        }
        match scope {
            VarScope::Global => {
                let f = &self.scopes[0];
                if len == 1 {
                    f.private_vars.get(key).or_else(|| f.vars.get(key))
                } else {
                    f.vars.get(key)
                }
            }
            VarScope::Script => {
                let idx = self.script_scope_index();
                let f = &self.scopes[idx];
                if idx + 1 == len {
                    f.private_vars.get(key).or_else(|| f.vars.get(key))
                } else {
                    f.vars.get(key)
                }
            }
            VarScope::Local | VarScope::Private => {
                let f = &self.scopes[len - 1];
                f.private_vars.get(key).or_else(|| f.vars.get(key))
            }
            VarScope::Unqualified => {
                let top = &self.scopes[len - 1];
                if let Some(v) = top.private_vars.get(key).or_else(|| top.vars.get(key)) {
                    return Some(v);
                }
                for f in self.scopes[..len - 1].iter().rev() {
                    if let Some(v) = f.vars.get(key) {
                        return Some(v);
                    }
                }
                None
            }
        }
    }

    pub(super) fn get_var_mut_scoped(
        &mut self,
        scope: VarScope,
        name: &str,
    ) -> Option<&mut Value> {
        let key = name.to_ascii_lowercase();
        let len = self.scopes.len();
        if len == 0 {
            return None;
        }
        match scope {
            VarScope::Global => {
                let f = &mut self.scopes[0];
                if len == 1 && f.private_vars.contains_key(&key) {
                    f.private_vars.get_mut(&key)
                } else {
                    f.vars.get_mut(&key)
                }
            }
            VarScope::Script => {
                let idx = self.script_scope_index();
                let f = &mut self.scopes[idx];
                if idx + 1 == len && f.private_vars.contains_key(&key) {
                    f.private_vars.get_mut(&key)
                } else {
                    f.vars.get_mut(&key)
                }
            }
            VarScope::Local | VarScope::Private => {
                let f = &mut self.scopes[len - 1];
                if f.private_vars.contains_key(&key) {
                    f.private_vars.get_mut(&key)
                } else {
                    f.vars.get_mut(&key)
                }
            }
            VarScope::Unqualified => {
                if self.scopes[len - 1].private_vars.contains_key(&key) {
                    return self.scopes[len - 1].private_vars.get_mut(&key);
                }
                if self.scopes[len - 1].vars.contains_key(&key) {
                    return self.scopes[len - 1].vars.get_mut(&key);
                }
                let mut found_idx = None;
                for i in (0..len - 1).rev() {
                    if self.scopes[i].vars.contains_key(&key) {
                        found_idx = Some(i);
                        break;
                    }
                }
                found_idx.and_then(|i| self.scopes[i].vars.get_mut(&key))
            }
        }
    }

    pub(super) fn get_var_constraint(&self, scope: VarScope, name: &str) -> Option<CastType> {
        let key = name.to_ascii_lowercase();
        let len = self.scopes.len();
        if len == 0 {
            return None;
        }
        match scope {
            VarScope::Global => self.scopes[0].constraints.get(&key).copied(),
            VarScope::Script => {
                let idx = self.script_scope_index();
                self.scopes[idx].constraints.get(&key).copied()
            }
            VarScope::Local | VarScope::Private | VarScope::Unqualified => {
                self.scopes[len - 1].constraints.get(&key).copied()
            }
        }
    }

    pub(super) fn set_var_constraint(&mut self, scope: VarScope, name: &str, cast: CastType) {
        let key = name.to_ascii_lowercase();
        let len = self.scopes.len();
        if len == 0 {
            self.scopes.push(ScopeFrame::new_script());
        }
        let len = self.scopes.len();
        match scope {
            VarScope::Global => {
                self.scopes[0].constraints.insert(key, cast);
            }
            VarScope::Script => {
                let idx = self.script_scope_index();
                self.scopes[idx].constraints.insert(key, cast);
            }
            VarScope::Local | VarScope::Private | VarScope::Unqualified => {
                self.scopes[len - 1].constraints.insert(key, cast);
            }
        }
    }

    pub(super) fn set_var_scoped(&mut self, scope: VarScope, name: &str, value: Value) {
        let key = name.to_ascii_lowercase();
        let len = self.scopes.len();
        if len == 0 {
            self.scopes.push(ScopeFrame::new_script());
        }
        let len = self.scopes.len();
        match scope {
            VarScope::Global => {
                if len == 1 {
                    self.scopes[0].private_vars.remove(&key);
                }
                self.scopes[0].vars.insert(key, value);
            }
            VarScope::Script => {
                let idx = self.script_scope_index();
                if idx + 1 == len {
                    self.scopes[idx].private_vars.remove(&key);
                }
                self.scopes[idx].vars.insert(key, value);
            }
            VarScope::Private => {
                let top = &mut self.scopes[len - 1];
                // Match PowerShell 7: if the variable already exists as non-private in the
                // current scope, `$private:x = ...` updates it without flipping its Private option.
                if let Some(slot) = top.vars.get_mut(&key) {
                    *slot = value;
                } else {
                    top.private_vars.insert(key, value);
                }
            }
            VarScope::Local | VarScope::Unqualified => {
                let top = &mut self.scopes[len - 1];
                if let Some(slot) = top.private_vars.get_mut(&key) {
                    *slot = value;
                } else {
                    top.vars.insert(key, value);
                }
            }
        }
    }

    pub(super) fn get_top_raw(&self, name: &str) -> Option<Value> {
        self.scopes.last()?.vars.get(name).cloned()
    }

    pub(super) fn insert_top_raw(&mut self, name: &str, value: Value) -> Option<Value> {
        self.scopes
            .last_mut()
            .and_then(|top| top.vars.insert(name.to_string(), value))
    }

    pub(super) fn restore_top_raw(&mut self, name: &str, prev: Option<Value>) {
        if let Some(top) = self.scopes.last_mut() {
            match prev {
                Some(old) => {
                    top.vars.insert(name.to_string(), old);
                }
                None => {
                    top.vars.remove(name);
                }
            }
        }
    }

    pub(super) fn visible_vars_snapshot(&self) -> HashMap<String, Value> {
        let mut out = HashMap::new();
        for f in &self.scopes {
            for (k, v) in &f.vars {
                out.insert(k.clone(), v.clone());
            }
        }
        if let Some(top) = self.scopes.last() {
            for (k, v) in &top.private_vars {
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }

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
                WordPart::ScopedVar(s, v) => Ok(self.resolve_var_scoped(*s, v)),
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
                WordPart::ScopedVar(s, v) => {
                    out.push_str(&self.resolve_var_scoped(*s, v).to_ps_string())
                }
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
        self.resolve_var_scoped(VarScope::Unqualified, name)
    }

    pub(super) fn resolve_var_scoped(&self, scope: VarScope, name: &str) -> Value {
        let lower = name.to_ascii_lowercase();
        if scope == VarScope::Unqualified {
            match lower.as_str() {
                "null" => return Value::Null,
                "true" => return Value::Bool(true),
                "false" => return Value::Bool(false),
                "?" => return Value::Bool(self.last_success),
                "lastexitcode" => {
                    return self
                        .last_exit_code
                        .map(|c| Value::Int(c as i64))
                        .unwrap_or(Value::Null);
                }
                "psitem" => {
                    return self
                        .resolve_raw_var(VarScope::Unqualified, "_")
                        .cloned()
                        .unwrap_or(Value::Null);
                }
                "home" => return self.home_dir().map(Value::String).unwrap_or(Value::Null),
                "pid" => return Value::Int(std::process::id() as i64),
                "pwd" => {
                    return Value::PathInfo(
                        crate::builtins::strip_verbatim_prefix(&self.cwd)
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
                "iswindows" => return Value::Bool(cfg!(windows)),
                "islinux" => return Value::Bool(cfg!(target_os = "linux")),
                "ismacos" => return Value::Bool(cfg!(target_os = "macos")),
                "iscoreclr" => return Value::Bool(true),
                "psedition" => return Value::String("Core".into()),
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
                            Value::String(format!(
                                "{} {}",
                                std::env::consts::OS,
                                std::env::consts::ARCH
                            )),
                        ),
                    ];
                    if !stealth {
                        entries.push((
                            "Engine".into(),
                            Value::String(format!("pwsh-rs {}", env!("CARGO_PKG_VERSION"))),
                        ));
                    }
                    return Value::Hashtable(entries);
                }
                "error" => return Value::Array(self.error_stack.clone()),
                "psboundparameters" => {
                    return self
                        .resolve_raw_var(VarScope::Local, "psboundparameters")
                        .cloned()
                        .unwrap_or_else(|| Value::Hashtable(Vec::new()));
                }
                "erroractionpreference" => {
                    return self
                        .resolve_raw_var(VarScope::Unqualified, "erroractionpreference")
                        .cloned()
                        .unwrap_or_else(|| Value::String("Continue".into()));
                }
                "psnativecommanduseerroractionpreference" => {
                    return self
                        .resolve_raw_var(
                            VarScope::Unqualified,
                            "psnativecommanduseerroractionpreference",
                        )
                        .cloned()
                        .unwrap_or(Value::Bool(false));
                }
                _ => {}
            }
        }
        self.resolve_raw_var(scope, &lower)
            .cloned()
            .unwrap_or(Value::Null)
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
            .or_else(|| self.resolve_raw_var(VarScope::Unqualified, &lower))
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
            CastType::Array | CastType::ObjectArray => {
                if val.is_null() {
                    return Ok(Value::Null);
                }
                match val {
                    Value::Array(a) => Ok(Value::Array(a)),
                    other => Ok(Value::Array(vec![other])),
                }
            }
            CastType::IntArray => {
                if val.is_null() {
                    return Ok(Value::Null);
                }
                match val {
                    Value::Array(items) => {
                        let mut out = Vec::with_capacity(items.len());
                        for item in items {
                            out.push(self.cast_value(CastType::Int, item)?);
                        }
                        Ok(Value::Array(out))
                    }
                    other => Ok(Value::Array(vec![self.cast_value(CastType::Int, other)?])),
                }
            }
            CastType::StringArray => {
                if val.is_null() {
                    return Ok(Value::Null);
                }
                match val {
                    Value::Array(items) => Ok(Value::Array(
                        items
                            .into_iter()
                            .map(|v| Value::String(v.to_ps_string()))
                            .collect(),
                    )),
                    other => Ok(Value::Array(vec![Value::String(other.to_ps_string())])),
                }
            }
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
                AssignTarget::Var(name) => self
                    .resolve_raw_var(VarScope::Unqualified, &name.to_ascii_lowercase())
                    .cloned()
                    .unwrap_or(Value::Null),
                AssignTarget::ScopedVar { scope, name }
                | AssignTarget::TypedVar { scope, name, .. } => self
                    .resolve_raw_var(*scope, &name.to_ascii_lowercase())
                    .cloned()
                    .unwrap_or(Value::Null),
                AssignTarget::Member {
                    scope,
                    var_name,
                    property,
                } => self
                    .resolve_raw_var(*scope, &var_name.to_ascii_lowercase())
                    .map(|v| v.get_property(property))
                    .unwrap_or(Value::Null),
                AssignTarget::Index {
                    scope,
                    var_name,
                    index,
                } => {
                    let idx = self.eval_expr(index)?;
                    self.resolve_raw_var(*scope, &var_name.to_ascii_lowercase())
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
                        let cur = self
                            .resolve_raw_var(VarScope::Local, &key)
                            .cloned()
                            .unwrap_or(Value::Null);
                        eval_add(&cur, &rhs_val)?
                    }
                    AssignOp::SubSet => {
                        let cur = self
                            .resolve_raw_var(VarScope::Local, &key)
                            .cloned()
                            .unwrap_or(Value::Null);
                        eval_sub(&cur, &rhs_val)?
                    }
                };
                let new_val = if let Some(cast) =
                    self.get_var_constraint(VarScope::Unqualified, name)
                {
                    self.cast_value(cast, new_val)?
                } else {
                    new_val
                };
                self.set_var_scoped(VarScope::Unqualified, name, new_val.clone());
                Ok(new_val)
            }
            AssignTarget::ScopedVar { scope, name } => {
                let key = name.to_ascii_lowercase();
                let new_val = match op {
                    AssignOp::Set | AssignOp::NullCoalesceSet => rhs_val,
                    AssignOp::AddSet => {
                        let cur = self
                            .resolve_raw_var(*scope, &key)
                            .cloned()
                            .unwrap_or(Value::Null);
                        eval_add(&cur, &rhs_val)?
                    }
                    AssignOp::SubSet => {
                        let cur = self
                            .resolve_raw_var(*scope, &key)
                            .cloned()
                            .unwrap_or(Value::Null);
                        eval_sub(&cur, &rhs_val)?
                    }
                };
                let new_val = if let Some(cast) = self.get_var_constraint(*scope, name) {
                    self.cast_value(cast, new_val)?
                } else {
                    new_val
                };
                self.set_var_scoped(*scope, name, new_val.clone());
                Ok(new_val)
            }
            AssignTarget::TypedVar { cast, scope, name } => {
                let key = name.to_ascii_lowercase();
                let lookup_scope = if *scope == VarScope::Unqualified {
                    VarScope::Local
                } else {
                    *scope
                };
                let raw_val = match op {
                    AssignOp::Set | AssignOp::NullCoalesceSet => rhs_val,
                    AssignOp::AddSet => {
                        let cur = self
                            .resolve_raw_var(lookup_scope, &key)
                            .cloned()
                            .unwrap_or(Value::Null);
                        eval_add(&cur, &rhs_val)?
                    }
                    AssignOp::SubSet => {
                        let cur = self
                            .resolve_raw_var(lookup_scope, &key)
                            .cloned()
                            .unwrap_or(Value::Null);
                        eval_sub(&cur, &rhs_val)?
                    }
                };
                let new_val = self.cast_value(*cast, raw_val)?;
                self.set_var_constraint(*scope, name, *cast);
                self.set_var_scoped(*scope, name, new_val.clone());
                Ok(new_val)
            }
            AssignTarget::Member {
                scope,
                var_name,
                property,
            } => {
                let cur = self
                    .resolve_raw_var(*scope, &var_name.to_ascii_lowercase())
                    .map(|v| v.get_property(property))
                    .unwrap_or(Value::Null);
                let new_val = match op {
                    AssignOp::Set | AssignOp::NullCoalesceSet => rhs_val,
                    AssignOp::AddSet => eval_add(&cur, &rhs_val)?,
                    AssignOp::SubSet => eval_sub(&cur, &rhs_val)?,
                };
                if let Some(obj) = self.get_var_mut_scoped(*scope, var_name) {
                    set_object_property(obj, property, new_val.clone());
                }
                Ok(new_val)
            }
            AssignTarget::Index {
                scope,
                var_name,
                index,
            } => {
                let idx_val = self.eval_expr(index)?;
                let cur = self
                    .resolve_raw_var(*scope, &var_name.to_ascii_lowercase())
                    .map(|v| v.get_index(&idx_val))
                    .unwrap_or(Value::Null);
                let new_val = match op {
                    AssignOp::Set | AssignOp::NullCoalesceSet => rhs_val,
                    AssignOp::AddSet => eval_add(&cur, &rhs_val)?,
                    AssignOp::SubSet => eval_sub(&cur, &rhs_val)?,
                };
                if let Some(container) = self.get_var_mut_scoped(*scope, var_name) {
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
        self.insert_top_raw("matches", Value::Hashtable(entries));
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
            "matchevaluator" | "system.text.regularexpressions.matchevaluator" => match val {
                Value::ScriptBlock(sb) => dotnet::regex_type::wrap_match_evaluator(sb.clone()),
                _ => Value::Null,
            },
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
                self.insert_top_raw("args", Value::Array(pos_vals));
            }
            0
        };

        if let [Statement::NamedBlocks {
            begin,
            process,
            end,
            clean,
        }] = &script.statements[start_idx..]
        {
            let exec_res = self.exec_named_or_body(
                None,
                begin.as_ref(),
                process.as_ref(),
                end.as_ref(),
                input,
                &mut out,
            );
            if let Some(clean_blk) = clean {
                self.run_clean_block(clean_blk);
            }
            self.return_signal = saved_return;
            exec_res?;
            return Ok(out);
        }

        if !input.is_empty() {
            self.insert_top_raw("input", Value::Array(input.to_vec()));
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
            self.set_var_scoped(VarScope::Local, &p.name, final_val);
        }

        self.insert_top_raw("psboundparameters", Value::Hashtable(bound_params_entries));
        self.insert_top_raw("args", Value::Array(extra_positional));
        Ok(())
    }

    pub(super) fn call_function(
        &mut self,
        func: &FunctionDef,
        args: &[EvalArg],
        input: &[Value],
    ) -> Result<Vec<Value>, String> {
        self.scopes.push(ScopeFrame::new_local());
        let saved_return = std::mem::replace(&mut self.return_signal, false);

        let mut out = Vec::new();
        let bind_res = self.bind_params(&func.params, args);
        if let Err(e) = bind_res {
            self.scopes.pop();
            self.return_signal = saved_return;
            return Err(e);
        }

        let exec_res = self.exec_named_or_body(
            func.body.as_ref(),
            func.begin.as_ref(),
            func.process.as_ref(),
            func.end.as_ref(),
            input,
            &mut out,
        );

        // PowerShell 7.3 `clean {}` block ALWAYS runs (even after `return` or `throw`),
        // and its pipeline output is discarded while side effects are preserved.
        if let Some(ref clean_blk) = func.clean {
            self.run_clean_block(clean_blk);
        }

        self.scopes.pop();
        self.return_signal = saved_return;
        exec_res?;
        Ok(out)
    }

    fn exec_named_or_body(
        &mut self,
        body: Option<&Script>,
        begin: Option<&Script>,
        process: Option<&Script>,
        end: Option<&Script>,
        input: &[Value],
        out: &mut Vec<Value>,
    ) -> Result<(), String> {
        if let Some(body) = body {
            if !input.is_empty() {
                self.insert_top_raw("input", Value::Array(input.to_vec()));
            }
            self.exec_statements(&body.statements, Some(out), false)?;
            return Ok(());
        }
        if let Some(b) = begin {
            self.exec_statements(&b.statements, Some(out), false)?;
        }
        if !self.return_signal
            && self.thrown.is_none()
            && !self.terminated
            && self.explicit_exit.is_none()
        {
            if let Some(p) = process {
                if input.is_empty() {
                    self.insert_top_raw("_", Value::Null);
                    self.exec_statements(&p.statements, Some(out), false)?;
                    self.return_signal = false;
                } else {
                    let items = crate::builtins::normalize_pipeline_input(input);
                    for item in items {
                        self.insert_top_raw("_", item);
                        self.exec_statements(&p.statements, Some(out), false)?;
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
            if let Some(e) = end {
                self.exec_statements(&e.statements, Some(out), false)?;
            }
        }
        Ok(())
    }

    fn run_clean_block(&mut self, clean_blk: &Script) {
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

    /// Execute `& { ... }` or `& $sb` in a new non-script local child scope.
    pub(super) fn call_script_block(
        &mut self,
        script: &Script,
        args: &[EvalArg],
        input: &[Value],
    ) -> Result<Vec<Value>, String> {
        self.call_script_in_frame(script, args, input, ScopeFrame::new_local())
    }

    /// Execute a non-dot-sourced `.ps1` file in a new script scope frame (`$script:` boundary).
    pub(super) fn call_ps1_script(
        &mut self,
        script: &Script,
        args: &[EvalArg],
        input: &[Value],
    ) -> Result<Vec<Value>, String> {
        self.call_script_in_frame(script, args, input, ScopeFrame::new_script())
    }

    fn call_script_in_frame(
        &mut self,
        script: &Script,
        args: &[EvalArg],
        input: &[Value],
        frame: ScopeFrame,
    ) -> Result<Vec<Value>, String> {
        self.scopes.push(frame);
        let saved_return = std::mem::replace(&mut self.return_signal, false);

        let mut out = Vec::new();
        let start_idx = if let Some(Statement::Param(params)) = script.statements.first() {
            if let Err(e) = self.bind_params(params, args) {
                self.scopes.pop();
                self.return_signal = saved_return;
                return Err(e);
            }
            1
        } else {
            let pos_vals: Vec<Value> = args.iter().map(eval_arg_to_value).collect();
            self.insert_top_raw("args", Value::Array(pos_vals));
            0
        };

        if let [Statement::NamedBlocks {
            begin,
            process,
            end,
            clean,
        }] = &script.statements[start_idx..]
        {
            let exec_res = self.exec_named_or_body(
                None,
                begin.as_ref(),
                process.as_ref(),
                end.as_ref(),
                input,
                &mut out,
            );
            if let Some(clean_blk) = clean {
                self.run_clean_block(clean_blk);
            }
            self.scopes.pop();
            self.return_signal = saved_return;
            exec_res?;
            return Ok(out);
        }

        if !input.is_empty() {
            self.insert_top_raw("input", Value::Array(input.to_vec()));
        }

        let res = self.exec_statements(&script.statements[start_idx..], Some(&mut out), false);
        self.scopes.pop();
        self.return_signal = saved_return;
        res?;
        Ok(out)
    }
}
