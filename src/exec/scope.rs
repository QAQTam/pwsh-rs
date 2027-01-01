use std::collections::HashMap;

use crate::ast::*;
use crate::builtins::EvalArg;
use crate::dotnet::{self, DotNetCtx};
use crate::value::Value;

use super::Executor;
use super::ops::{
    collapse_values, eval_add, eval_arg_to_value, eval_sub, make_typed_error_object,
    set_container_index, set_object_property,
};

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

/// Update an existing slot without allocating a new key. Returns the value if no slot exists.
fn replace_if_present(
    map: &mut HashMap<String, Value>,
    name: &str,
    value: Value,
) -> Result<(), Value> {
    if let Some(slot) = map.get_mut(name) {
        *slot = value;
        return Ok(());
    }
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        let key = name.to_ascii_lowercase();
        if let Some(slot) = map.get_mut(&key) {
            *slot = value;
            return Ok(());
        }
    }
    Err(value)
}

fn remove_var_key(map: &mut HashMap<String, Value>, name: &str) {
    if map.remove(name).is_none() && name.bytes().any(|b| b.is_ascii_uppercase()) {
        map.remove(&name.to_ascii_lowercase());
    }
}

fn owned_var_key(name: &str) -> String {
    if name.bytes().any(|b| b.is_ascii_uppercase()) {
        name.to_ascii_lowercase()
    } else {
        name.to_string()
    }
}

impl Executor {
    pub(super) fn script_scope_index(&self) -> usize {
        self.scopes.iter().rposition(|f| f.is_script).unwrap_or(0)
    }

    pub(super) fn resolve_raw_var(&self, scope: VarScope, key: &str) -> Option<&Value> {
        resolve_raw_var_in_scopes(&self.scopes, scope, key)
    }

    pub(super) fn invalidate_utf16_cache(&mut self, key: &str) {
        if !self.utf16_cache.is_empty() {
            self.utf16_cache.remove(key);
        }
    }

    pub(super) fn clear_utf16_cache(&mut self) {
        if !self.utf16_cache.is_empty() {
            self.utf16_cache.clear();
        }
    }

    pub(super) fn try_get_cached_utf16_str_len(&mut self, expr: &Expr) -> Option<i64> {
        let (scope, name) = match expr {
            Expr::Var(n) => (VarScope::Unqualified, n.as_str()),
            Expr::ScopedVar(s, n) => (*s, n.as_str()),
            _ => return None,
        };
        if scope == VarScope::Unqualified && is_dynamic_auto_var(name) {
            return None;
        }
        let lower_owned;
        let key = if name.bytes().any(|b| b.is_ascii_uppercase()) {
            lower_owned = name.to_ascii_lowercase();
            lower_owned.as_str()
        } else {
            name
        };
        let Value::String(s) = resolve_raw_var_in_scopes(&self.scopes, scope, key)? else {
            return None;
        };
        if s.is_ascii() {
            return Some(s.len() as i64);
        }
        if s.len() < super::UTF16_CACHE_MIN_BYTES {
            return Some(s.encode_utf16().count() as i64);
        }
        let ptr = s.as_ptr() as usize;
        let byte_len = s.len();
        if let Some((cp, cl, units)) = self.utf16_cache.get(key) {
            if *cp == ptr && *cl == byte_len {
                return Some(units.len() as i64);
            }
        }
        let units: Vec<u16> = s.encode_utf16().collect();
        let len = units.len() as i64;
        if self.utf16_cache.len() >= super::MAX_UTF16_CACHE {
            self.utf16_cache.clear();
        }
        self.utf16_cache
            .insert(key.to_string(), (ptr, byte_len, units));
        Some(len)
    }

    pub(super) fn try_get_cached_utf16_str_index(
        &mut self,
        expr: &Expr,
        idx: &Value,
    ) -> Option<Value> {
        if matches!(idx, Value::Array(_)) {
            return None;
        }
        let (scope, name) = match expr {
            Expr::Var(n) => (VarScope::Unqualified, n.as_str()),
            Expr::ScopedVar(s, n) => (*s, n.as_str()),
            _ => return None,
        };
        if scope == VarScope::Unqualified && is_dynamic_auto_var(name) {
            return None;
        }
        let lower_owned;
        let key = if name.bytes().any(|b| b.is_ascii_uppercase()) {
            lower_owned = name.to_ascii_lowercase();
            lower_owned.as_str()
        } else {
            name
        };
        let Value::String(s) = resolve_raw_var_in_scopes(&self.scopes, scope, key)? else {
            return None;
        };
        if s.is_ascii() || s.len() < super::UTF16_CACHE_MIN_BYTES {
            return None;
        }
        let Some(i) = idx.to_i64() else {
            return Some(Value::Null);
        };
        let ptr = s.as_ptr() as usize;
        let byte_len = s.len();
        let needs_build = match self.utf16_cache.get(key) {
            Some((cp, cl, _)) => !(*cp == ptr && *cl == byte_len),
            None => true,
        };
        if needs_build {
            let units: Vec<u16> = s.encode_utf16().collect();
            if self.utf16_cache.len() >= super::MAX_UTF16_CACHE {
                self.utf16_cache.clear();
            }
            self.utf16_cache
                .insert(key.to_string(), (ptr, byte_len, units));
        }
        let (_, _, units) = self.utf16_cache.get(key)?;
        let len = units.len() as i64;
        let pos = if i < 0 { len + i } else { i };
        if pos >= 0 && pos < len {
            let u = units[pos as usize];
            Some(crate::dotnet::primitives::make_char_from_utf16(u))
        } else {
            Some(Value::Null)
        }
    }

    pub(super) fn get_var_mut_scoped(&mut self, scope: VarScope, name: &str) -> Option<&mut Value> {
        let key = name.to_ascii_lowercase();
        self.invalidate_utf16_cache(&key);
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
        if !self.utf16_cache.is_empty() {
            if name.bytes().any(|b| b.is_ascii_uppercase()) {
                self.utf16_cache.remove(&name.to_ascii_lowercase());
            } else {
                self.utf16_cache.remove(name);
            }
        }
        let len = self.scopes.len();
        if len == 0 {
            self.scopes.push(ScopeFrame::new_script());
            self.clear_utf16_cache();
        }
        let len = self.scopes.len();
        match scope {
            VarScope::Global => {
                if len == 1 {
                    remove_var_key(&mut self.scopes[0].private_vars, name);
                }
                let value = match replace_if_present(&mut self.scopes[0].vars, name, value) {
                    Ok(()) => return,
                    Err(v) => v,
                };
                self.scopes[0].vars.insert(owned_var_key(name), value);
            }
            VarScope::Script => {
                let idx = self.script_scope_index();
                if idx + 1 == len {
                    remove_var_key(&mut self.scopes[idx].private_vars, name);
                }
                let value = match replace_if_present(&mut self.scopes[idx].vars, name, value) {
                    Ok(()) => return,
                    Err(v) => v,
                };
                self.scopes[idx].vars.insert(owned_var_key(name), value);
            }
            VarScope::Private => {
                let top = &mut self.scopes[len - 1];
                // Match PowerShell 7: if the variable already exists as non-private in the
                // current scope, `$private:x = ...` updates it without flipping its Private option.
                let value = match replace_if_present(&mut top.vars, name, value) {
                    Ok(()) => return,
                    Err(v) => v,
                };
                let value = match replace_if_present(&mut top.private_vars, name, value) {
                    Ok(()) => return,
                    Err(v) => v,
                };
                top.private_vars.insert(owned_var_key(name), value);
            }
            VarScope::Local | VarScope::Unqualified => {
                let top = &mut self.scopes[len - 1];
                let value = match replace_if_present(&mut top.private_vars, name, value) {
                    Ok(()) => return,
                    Err(v) => v,
                };
                let value = match replace_if_present(&mut top.vars, name, value) {
                    Ok(()) => return,
                    Err(v) => v,
                };
                top.vars.insert(owned_var_key(name), value);
            }
        }
    }

    pub(super) fn get_top_raw(&self, name: &str) -> Option<Value> {
        self.scopes.last()?.vars.get(name).cloned()
    }

    pub(super) fn insert_top_raw(&mut self, name: &str, value: Value) -> Option<Value> {
        self.invalidate_utf16_cache(name);
        self.scopes
            .last_mut()
            .and_then(|top| top.vars.insert(name.to_string(), value))
    }

    pub(super) fn restore_top_raw(&mut self, name: &str, prev: Option<Value>) {
        self.invalidate_utf16_cache(name);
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

    pub(super) fn is_pure_var_read_expr(expr: &Expr) -> bool {
        match expr {
            Expr::Null
            | Expr::Bool(_)
            | Expr::Int(_)
            | Expr::Float(_)
            | Expr::Var(_)
            | Expr::ScopedVar(_, _)
            | Expr::EnvVar(_)
            | Expr::UsingVar(_)
            | Expr::TypeLiteral(_) => true,
            Expr::String(w) => w.parts.iter().all(|p| !matches!(p, WordPart::SubExpr(_))),
            Expr::Binary { lhs, rhs, .. } => {
                Self::is_pure_var_read_expr(lhs) && Self::is_pure_var_read_expr(rhs)
            }
            Expr::Unary { expr, .. } | Expr::Cast { expr, .. } => Self::is_pure_var_read_expr(expr),
            Expr::ArrayLiteral(items) => items.iter().all(Self::is_pure_var_read_expr),
            _ => false,
        }
    }

    /// Borrow a variable directly when it refers to a plain scoped variable (not a
    /// dynamic automatic variable like `$null`, `$true`, `$psitem`, `$error`, etc.).
    pub(super) fn try_borrow_var(&self, expr: &Expr) -> Option<&Value> {
        let (scope, name) = match expr {
            Expr::Var(n) => (VarScope::Unqualified, n.as_str()),
            Expr::ScopedVar(s, n) => (*s, n.as_str()),
            _ => return None,
        };
        if scope == VarScope::Unqualified {
            let is_auto = name.eq_ignore_ascii_case("null")
                || name.eq_ignore_ascii_case("true")
                || name.eq_ignore_ascii_case("false")
                || name == "?"
                || name.eq_ignore_ascii_case("lastexitcode")
                || name.eq_ignore_ascii_case("psitem")
                || name.eq_ignore_ascii_case("home")
                || name.eq_ignore_ascii_case("pid")
                || name.eq_ignore_ascii_case("pwd")
                || name.eq_ignore_ascii_case("iswindows")
                || name.eq_ignore_ascii_case("islinux")
                || name.eq_ignore_ascii_case("ismacos")
                || name.eq_ignore_ascii_case("iscoreclr")
                || name.eq_ignore_ascii_case("psedition")
                || name.eq_ignore_ascii_case("psversiontable")
                || name.eq_ignore_ascii_case("error")
                || name.eq_ignore_ascii_case("psboundparameters")
                || name.eq_ignore_ascii_case("erroractionpreference")
                || name.eq_ignore_ascii_case("psnativecommanduseerroractionpreference")
                || name.eq_ignore_ascii_case("myinvocation");
            if is_auto {
                return None;
            }
        }
        if name.bytes().any(|b| b.is_ascii_uppercase()) {
            let lower = name.to_ascii_lowercase();
            self.resolve_raw_var(scope, &lower)
        } else {
            self.resolve_raw_var(scope, name)
        }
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
                    return Value::Hashtable(crate::value::PsHashtable::from_entries(entries));
                }
                "error" => return Value::Array(self.error_stack.clone()),
                "psboundparameters" => {
                    return self
                        .resolve_raw_var(VarScope::Local, "psboundparameters")
                        .cloned()
                        .unwrap_or_else(|| Value::Hashtable(crate::value::PsHashtable::new()));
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
                "myinvocation" => return self.my_invocation_value(),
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

    fn auto_string(&self, name: &str) -> String {
        self.resolve_raw_var(VarScope::Unqualified, name)
            .map(|v| v.to_ps_string())
            .unwrap_or_default()
    }

    fn my_invocation_value(&self) -> Value {
        let script_path = self.auto_string("pscommandpath");
        let (name, invocation_name, command_type) =
            if let Some(frame) = self.invocation_stack.last() {
                (
                    frame.name.clone(),
                    frame.invocation_name.clone(),
                    frame.command_type,
                )
            } else {
                let file_name = std::path::Path::new(&script_path)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let kind = if script_path.is_empty() {
                    "Script"
                } else {
                    "ExternalScript"
                };
                (file_name.clone(), file_name, kind)
            };
        let script_root = if script_path.is_empty() {
            self.auto_string("psscriptroot")
        } else {
            std::path::Path::new(&script_path)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        let command_path = if command_type == "Function" {
            script_path.clone()
        } else {
            script_path.clone()
        };
        let my_command = Value::Object(vec![
            ("Name".into(), Value::String(name)),
            ("Path".into(), Value::String(command_path)),
            ("CommandType".into(), Value::String(command_type.into())),
            ("Source".into(), Value::String(script_path.clone())),
        ]);
        let bound = self.resolve_var("psboundparameters");
        let unbound = self
            .resolve_raw_var(VarScope::Unqualified, "args")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        Value::Object(vec![
            ("MyCommand".into(), my_command),
            ("InvocationName".into(), Value::String(invocation_name)),
            ("ScriptName".into(), Value::String(script_path.clone())),
            ("PSCommandPath".into(), Value::String(script_path)),
            ("PSScriptRoot".into(), Value::String(script_root)),
            ("Line".into(), Value::String(String::new())),
            ("BoundParameters".into(), bound),
            ("UnboundArguments".into(), unbound),
        ])
    }

    pub(super) fn cast_dynamic_type(&self, type_name: &str, val: Value) -> Result<Value, String> {
        let lower = type_name.to_ascii_lowercase();
        match lower.as_str() {
            "intptr" | "uintptr" | "system.intptr" | "system.uintptr" => val
                .to_i64()
                .map(Value::Int)
                .ok_or_else(|| format!("cannot cast {:?} to [{}]", val, type_name)),
            "ref" | "psreference" | "system.management.automation.psreference" => Ok(val),
            _ if (lower.starts_with("system.collections.generic.list[")
                || lower.starts_with("list["))
                && val.is_null() =>
            {
                Ok(Value::Null)
            }
            _ => Err(format!("unsupported type cast '[{}]'", type_name)),
        }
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
                Value::Int(n) if (0..=0xFFFF).contains(&n) => {
                    Ok(crate::dotnet::primitives::make_char_from_utf16(n as u16))
                }
                Value::Int(n) => Err(format!("cannot cast {} to [char]", n)),
                Value::DotNetObj(ref obj)
                    if obj.try_lock().ok().and_then(|g| g.as_char_code()).is_some() =>
                {
                    Ok(val)
                }
                other => {
                    let s = other.to_ps_string();
                    let ch = s.chars().next().unwrap_or('\0');
                    Ok(Value::String(ch.to_string()))
                }
            },
            CastType::Void => Ok(Value::Null),
            CastType::PSCustomObject => match val {
                Value::Hashtable(ht) => Ok(Value::Object(ht.into_entries())),
                other => Ok(other),
            },
            CastType::Ordered | CastType::Hashtable => match val {
                Value::Hashtable(ht) => Ok(Value::Hashtable(ht)),
                Value::Object(entries) => Ok(Value::Hashtable(
                    crate::value::PsHashtable::from_entries(entries),
                )),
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
            CastType::BoolArray => {
                if val.is_null() {
                    return Ok(Value::Null);
                }
                match val {
                    Value::Array(items) => Ok(Value::Array(
                        items
                            .into_iter()
                            .map(|v| Value::Bool(v.is_truthy()))
                            .collect(),
                    )),
                    other => Ok(Value::Array(vec![Value::Bool(other.is_truthy())])),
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
            CastType::Xml => crate::dotnet::xml::cast_to_xml(val),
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
                | AssignTarget::TypedVar { scope, name, .. }
                | AssignTarget::DynamicTypedVar { scope, name, .. } => self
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
                AssignTarget::Multi(_) | AssignTarget::Discard => Value::Null,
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
                let new_val =
                    if let Some(cast) = self.get_var_constraint(VarScope::Unqualified, name) {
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
            AssignTarget::DynamicTypedVar {
                type_name,
                scope,
                name,
            } => {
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
                let new_val = self.cast_dynamic_type(type_name, raw_val)?;
                self.set_var_scoped(*scope, name, new_val.clone());
                Ok(new_val)
            }
            AssignTarget::Discard => Ok(Value::Null),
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
        let mut ht = crate::value::PsHashtable::with_capacity(caps.len());
        if let Some(m0) = caps.get(0) {
            ht.insert("0".into(), Value::String(m0.as_str().to_string()));
        }
        if re.captures_len() > 1 {
            let mut unnamed_idx = 1usize;
            for (i, name_opt) in re.capture_names().enumerate().skip(1) {
                if let Some(gm) = caps.get(i) {
                    match name_opt {
                        Some(name) => {
                            ht.insert(name.to_string(), Value::String(gm.as_str().to_string()));
                        }
                        None => {
                            ht.insert(
                                unnamed_idx.to_string(),
                                Value::String(gm.as_str().to_string()),
                            );
                            unnamed_idx += 1;
                        }
                    }
                } else if name_opt.is_none() {
                    unnamed_idx += 1;
                }
            }
        }
        self.insert_top_raw("matches", Value::Hashtable(ht));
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
            "char" | "system.char" => self
                .cast_value(CastType::Char, val.clone())
                .unwrap_or(Value::Null),
            "hashtable" | "system.collections.hashtable" => match val {
                Value::Hashtable(ht) => Value::Hashtable(ht.clone()),
                Value::Object(e) => {
                    Value::Hashtable(crate::value::PsHashtable::from_entries(e.clone()))
                }
                _ => Value::Null,
            },
            "pscustomobject" | "psobject" | "system.management.automation.pscustomobject" => {
                match val {
                    Value::Hashtable(ht) => Value::Object(ht.to_entries_vec()),
                    Value::Object(e) => Value::Object(e.clone()),
                    _ => Value::Null,
                }
            }
            "array" | "object[]" | "system.array" | "system.object[]" => match val {
                Value::Array(a) => Value::Array(a.clone()),
                Value::Null => Value::Null,
                other => Value::Array(vec![other.clone()]),
            },
            "xml" | "system.xml.xmldocument" => {
                return crate::dotnet::xml::cast_to_xml(val.clone()).unwrap_or(Value::Null);
            }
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
        let has_named_blocks = matches!(
            script.statements.first().map(|_| ()).and(
                if matches!(script.statements.first(), Some(Statement::Param(_))) {
                    script.statements.get(1)
                } else {
                    script.statements.first()
                }
            ),
            Some(Statement::NamedBlocks { .. })
        );
        let has_process = matches!(
            if matches!(script.statements.first(), Some(Statement::Param(_))) {
                script.statements.get(1)
            } else {
                script.statements.first()
            },
            Some(Statement::NamedBlocks {
                process: Some(_),
                ..
            })
        );
        let start_idx = if let Some(Statement::Param(params)) = script.statements.first() {
            if let Err(e) = self.bind_params(params, args, input, has_process, false, None) {
                self.return_signal = saved_return;
                return Err(e);
            }
            if self.thrown.is_some() {
                self.return_signal = saved_return;
                return Ok(out);
            }
            1
        } else {
            if !args.is_empty() {
                let pos_vals: Vec<Value> = args.iter().map(eval_arg_to_value).collect();
                self.insert_top_raw("args", Value::Array(pos_vals));
            }
            0
        };

        if has_named_blocks {
            if let [
                Statement::NamedBlocks {
                    begin,
                    process,
                    end,
                    clean,
                },
            ] = &script.statements[start_idx..]
            {
                let vfp_params = match script.statements.first() {
                    Some(Statement::Param(params)) => params.as_slice(),
                    _ => &[],
                };
                let mut ran_any_block = false;
                let exec_res = self.exec_named_or_body(
                    vfp_params,
                    None,
                    begin.as_ref(),
                    process.as_ref(),
                    end.as_ref(),
                    input,
                    false,
                    &mut ran_any_block,
                    &mut out,
                );
                if ran_any_block {
                    if let Some(clean_blk) = clean {
                        self.run_clean_block(clean_blk);
                    }
                }
                self.return_signal = saved_return;
                exec_res?;
                return Ok(out);
            }
        }

        self.insert_top_raw("input", Value::Array(input.to_vec()));

        let res = self.exec_statements(&script.statements[start_idx..], Some(&mut out), false);
        self.return_signal = saved_return;
        res?;
        Ok(out)
    }

    /// Bind `ValueFromPipeline` / `ValueFromPipelineByPropertyName` for one object.
    /// Explicitly bound parameters are left alone. A validation failure sets `thrown`.
    pub(super) fn assign_pipeline_params(
        &mut self,
        params: &[ParamDef],
        bound_keys: &[String],
        item: &Value,
    ) {
        for param in params {
            if bound_keys.contains(&param.name.to_ascii_lowercase()) {
                continue;
            }
            let candidate = if param.value_from_pipeline {
                Some(item.clone())
            } else if param.value_from_pipeline_by_property_name {
                let prop_val = item.get_property(&param.name);
                if prop_val.is_null() {
                    None
                } else {
                    Some(prop_val)
                }
            } else {
                None
            };
            let Some(cand_val) = candidate else {
                continue;
            };
            let val = if let Some(cast) = param.cast {
                match self.cast_value(cast, cand_val) {
                    Ok(v) => v,
                    Err(msg) => {
                        self.record_error(make_typed_error_object(
                            "System.Management.Automation.ParameterBindingArgumentTransformationException",
                            msg,
                        ));
                        continue;
                    }
                }
            } else {
                cand_val
            };
            if let Err(msg) = self.validate_param_value(param, &val) {
                self.throw_binding_error(
                    "System.Management.Automation.ValidationMetadataException",
                    msg,
                );
                return;
            }
            self.set_var_scoped(VarScope::Local, &param.name, val);
        }
    }

    fn throw_binding_error(&mut self, type_name: &str, msg: String) {
        let err_val = make_typed_error_object(type_name, msg);
        self.record_error(err_val.clone());
        self.thrown = Some(err_val);
        self.last_success = false;
    }

    fn validate_param_value(&mut self, p: &ParamDef, val: &Value) -> Result<(), String> {
        if p.validate_not_null_or_empty {
            let is_empty = match val {
                Value::Null => true,
                Value::String(s) => s.is_empty(),
                Value::Array(a) => a.is_empty(),
                Value::Hashtable(h) => h.is_empty(),
                _ => false,
            };
            if is_empty {
                return Err(format!(
                    "The argument is null or empty for parameter '-{}'. Provide an argument that is not null or empty.",
                    p.name
                ));
            }
        }
        if let Some(ref allowed) = p.validate_set {
            let joined = allowed.join(",");
            let check_one = |item: &Value| -> Result<(), String> {
                let s = item.to_ps_string();
                let ok = if p.validate_set_ignore_case {
                    allowed.iter().any(|cand| cand.eq_ignore_ascii_case(&s))
                } else {
                    allowed.iter().any(|cand| cand == &s)
                };
                if ok {
                    Ok(())
                } else if let Some(ref tmpl) = p.validate_set_error_message {
                    let rendered = tmpl.replace("{0}", &s).replace("{1}", &joined);
                    Err(format!(
                        "Cannot validate argument on parameter '{}'. {}",
                        p.name, rendered
                    ))
                } else {
                    Err(format!(
                        "The argument '{}' does not belong to the set '{}' specified by the ValidateSet attribute for parameter '-{}'.",
                        s, joined, p.name
                    ))
                }
            };
            if let Value::Array(items) = val {
                for item in items {
                    check_one(item)?;
                }
            } else {
                check_one(val)?;
            }
        }
        if let Some((min, max)) = p.validate_range {
            let check_one = |item: &Value| -> Result<(), String> {
                let Some(num) = item.to_f64().filter(|f| !f.is_nan()) else {
                    return Err(format!(
                        "The argument '{}' cannot be converted to a number for ValidateRange on parameter '-{}'.",
                        item.to_ps_string(),
                        p.name
                    ));
                };
                if num < min || num > max {
                    return Err(format!(
                        "The {} argument is outside the range [{}, {}] for parameter '-{}'.",
                        num, min, max, p.name
                    ));
                }
                Ok(())
            };
            if let Value::Array(items) = val {
                for item in items {
                    check_one(item)?;
                }
            } else {
                check_one(val)?;
            }
        }
        if let Some((ref pattern, ref err_msg)) = p.validate_pattern {
            let re = self
                .get_or_compile_regex(pattern, true, false, false, false)
                .map_err(|e| format!("Invalid ValidatePattern '{}': {}", pattern, e))?;
            let check_one = |item: &Value| -> Result<(), String> {
                let s = item.to_ps_string();
                if re.is_match(&s) {
                    Ok(())
                } else if let Some(tmpl) = err_msg {
                    let rendered = tmpl.replace("{0}", &s).replace("{1}", pattern);
                    Err(format!(
                        "Cannot validate argument on parameter '{}'. {}",
                        p.name, rendered
                    ))
                } else {
                    Err(format!(
                        "Cannot validate argument on parameter '{}'. The argument \"{}\" does not match the \"{}\" pattern.",
                        p.name, s, pattern
                    ))
                }
            };
            if let Value::Array(items) = val {
                for item in items {
                    check_one(item)?;
                }
            } else {
                check_one(val)?;
            }
        }
        if let Some((ref script, ref script_text, ref err_msg)) = p.validate_script {
            let items: Vec<Value> = match val {
                Value::Array(a) => a.clone(),
                other => vec![other.clone()],
            };
            for item in items {
                let saved_under = self.insert_top_raw("_", item.clone());
                let mut res = Vec::new();
                let exec_res = self.exec_statements(&script.statements, Some(&mut res), false);
                self.restore_top_raw("_", saved_under);
                exec_res?;
                let ok = collapse_values(res).is_truthy();
                if !ok {
                    let s = item.to_ps_string();
                    if let Some(tmpl) = err_msg {
                        let rendered = tmpl.replace("{0}", &s).replace("{1}", script_text);
                        return Err(format!(
                            "Cannot validate argument on parameter '{}'. {}",
                            p.name, rendered
                        ));
                    }
                    return Err(format!(
                        "Cannot validate argument on parameter '{}'. The \"{}\" validation script for the argument with value \"{}\" did not return a result of True.",
                        p.name, script_text, s
                    ));
                }
            }
        }
        Ok(())
    }

    fn param_matches_flag(p: &ParamDef, flag: &str) -> bool {
        p.name.eq_ignore_ascii_case(flag) || p.aliases.iter().any(|a| a.eq_ignore_ascii_case(flag))
    }

    pub(super) fn bind_params(
        &mut self,
        params: &[ParamDef],
        args: &[EvalArg],
        input: &[Value],
        has_process: bool,
        cmdlet_binding: bool,
        default_parameter_set_name: Option<&str>,
    ) -> Result<(), String> {
        let mut bound: Vec<Option<Value>> = vec![None; params.len()];
        let mut bound_sets: Vec<String> = Vec::new();
        let mut positional_vals: Vec<Value> = Vec::new();
        let mut extra_positional: Vec<Value> = Vec::new();

        let record_param_set = |p: &ParamDef, sets: &mut Vec<String>| {
            if let Some(ref psn) = p.parameter_set_name {
                let lower = psn.to_ascii_lowercase();
                if !sets.contains(&lower) {
                    sets.push(lower);
                }
            }
        };

        let mut i = 0;
        while i < args.len() {
            if let Some(s) = args[i].as_str() {
                if let Some(flag_raw) = s.strip_prefix('-') {
                    // Support colon-attached syntax: `-ReadOnly:$CheckOnly` -> `"-ReadOnly:True"` / `"-ReadOnly:False"`
                    if let Some((flag, colon_val)) = flag_raw.split_once(':') {
                        if let Some(pidx) = params
                            .iter()
                            .position(|p| Self::param_matches_flag(p, flag))
                        {
                            record_param_set(&params[pidx], &mut bound_sets);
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
                        .position(|p| Self::param_matches_flag(p, flag_raw))
                    {
                        record_param_set(&params[pidx], &mut bound_sets);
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

            positional_vals.push(eval_arg_to_value(&args[i]));
            i += 1;
        }

        if bound_sets.len() > 1 {
            self.throw_binding_error(
                "System.Management.Automation.ParameterBindingException",
                "Parameter set cannot be resolved using the specified named parameters. (AmbiguousParameterSet)".into(),
            );
            return Ok(());
        }
        let active_set: Option<String> = bound_sets
            .first()
            .cloned()
            .or_else(|| default_parameter_set_name.map(|s| s.to_ascii_lowercase()));

        // Order positional candidates: explicit `[Parameter(Position = N)]` first (ascending N),
        // then remaining non-switch, non-ValueFromRemainingArguments parameters in declaration order.
        // Filter by the active/default parameter set when parameter sets are declared.
        let mut pos_order: Vec<usize> = (0..params.len())
            .filter(|&idx| {
                let p = &params[idx];
                let set_ok = match (&active_set, &p.parameter_set_name) {
                    (Some(aset), Some(psn)) => psn.eq_ignore_ascii_case(aset),
                    _ => true,
                };
                bound[idx].is_none() && !p.is_switch && !p.value_from_remaining_args && set_ok
            })
            .collect();
        pos_order.sort_by_key(|&idx| match params[idx].position {
            Some(p) => (0u8, p, idx),
            None => (1u8, usize::MAX, idx),
        });
        let mut pos_iter = pos_order.into_iter();
        for val in positional_vals {
            if let Some(pidx) = pos_iter.next() {
                bound[pidx] = Some(val);
            } else {
                extra_positional.push(val);
            }
        }

        let norm_input = if !has_process
            && !input.is_empty()
            && params
                .iter()
                .enumerate()
                .any(|(idx, p)| p.value_from_pipeline && bound[idx].is_none())
        {
            crate::builtins::normalize_pipeline_input(input)
        } else {
            Vec::new()
        };

        let mut bound_params_entries: Vec<(String, Value)> = Vec::new();
        for (idx, p) in params.iter().enumerate() {
            let mut was_bound = bound[idx].is_some();
            if !was_bound && p.value_from_remaining_args {
                bound[idx] = Some(Value::Array(extra_positional.clone()));
                was_bound = !extra_positional.is_empty();
            }
            if !was_bound && !has_process && p.value_from_pipeline {
                if let Some(last_item) = norm_input.last() {
                    bound[idx] = Some(last_item.clone());
                    was_bound = true;
                }
            }
            let deferred_pipeline_mandatory = has_process
                && (p.value_from_pipeline || p.value_from_pipeline_by_property_name)
                && !input.is_empty();
            if !was_bound && p.mandatory && p.default.is_none() && !deferred_pipeline_mandatory {
                self.throw_binding_error(
                    "System.Management.Automation.ParameterBindingException",
                    format!("Missing mandatory parameter '-{}'.", p.name),
                );
                return Ok(());
            }
            let raw_val = match bound[idx].take() {
                Some(v) => v,
                None if p.is_switch => Value::Bool(false),
                None if p.cast == Some(CastType::Bool) && p.default.is_none() => Value::Bool(false),
                None => match &p.default {
                    Some(def_expr) => self.eval_expr(def_expr)?,
                    None => Value::Null,
                },
            };
            let final_val = if let Some(cast) = p.cast {
                if cast == CastType::BoolArray && cmdlet_binding && was_bound {
                    let items: Vec<Value> = match raw_val.clone() {
                        Value::Array(a) => a,
                        other => vec![other],
                    };
                    let mut converted = Vec::with_capacity(items.len());
                    for item in items {
                        if let Value::String(ref s) = item {
                            let sl = s.trim().to_ascii_lowercase();
                            match sl.as_str() {
                                "true" | "$true" | "1" => converted.push(Value::Bool(true)),
                                "false" | "$false" | "0" => converted.push(Value::Bool(false)),
                                _ => {
                                    self.throw_binding_error(
                                        "System.Management.Automation.ParameterBindingArgumentTransformationException",
                                        format!(
                                            "Cannot process argument transformation on parameter '{}'. Cannot convert value \"{}\" to type \"System.Boolean\".",
                                            p.name, s
                                        ),
                                    );
                                    return Ok(());
                                }
                            }
                        } else {
                            converted.push(Value::Bool(item.is_truthy()));
                        }
                    }
                    Value::Array(converted)
                } else {
                    match self.cast_value(cast, raw_val.clone()) {
                        Ok(v) => v,
                        Err(msg) => {
                            if was_bound {
                                self.throw_binding_error(
                                    "System.Management.Automation.ParameterBindingArgumentTransformationException",
                                    msg,
                                );
                                return Ok(());
                            }
                            return Err(msg);
                        }
                    }
                }
            } else {
                raw_val
            };
            if was_bound {
                if let Err(msg) = self.validate_param_value(p, &final_val) {
                    self.throw_binding_error(
                        "System.Management.Automation.ValidationMetadataException",
                        msg,
                    );
                    return Ok(());
                }
            }
            if was_bound && p.mandatory {
                if final_val.is_null() && !p.allow_null {
                    self.throw_binding_error(
                        "System.Management.Automation.ParameterBindingValidationException",
                        format!(
                            "Cannot bind argument to parameter '{}' because it is null. (ParameterArgumentValidationErrorNullNotAllowed)",
                            p.name
                        ),
                    );
                    return Ok(());
                }
                if p.cast == Some(CastType::String)
                    && matches!(final_val, Value::String(ref s) if s.is_empty())
                    && !p.allow_empty_string
                {
                    self.throw_binding_error(
                        "System.Management.Automation.ParameterBindingValidationException",
                        format!(
                            "Cannot bind argument to parameter '{}' because it is an empty string. (ParameterArgumentValidationErrorEmptyStringNotAllowed)",
                            p.name
                        ),
                    );
                    return Ok(());
                }
                if matches!(final_val, Value::Array(ref a) if a.is_empty())
                    && !p.allow_empty_collection
                {
                    self.throw_binding_error(
                        "System.Management.Automation.ParameterBindingValidationException",
                        format!(
                            "Cannot bind argument to parameter '{}' because it is an empty collection. (ParameterArgumentValidationErrorEmptyArrayNotAllowed)",
                            p.name
                        ),
                    );
                    return Ok(());
                }
            }
            if was_bound {
                bound_params_entries.push((p.name.clone(), final_val.clone()));
            }
            self.set_var_scoped(VarScope::Local, &p.name, final_val);
        }

        self.insert_top_raw(
            "psboundparameters",
            Value::Hashtable(crate::value::PsHashtable::from_entries(
                bound_params_entries,
            )),
        );
        self.insert_top_raw("args", Value::Array(extra_positional));
        Ok(())
    }

    pub(super) fn call_function(
        &mut self,
        func: &FunctionDef,
        args: &[EvalArg],
        input: &[Value],
        from_pipeline_upstream: bool,
    ) -> Result<Vec<Value>, String> {
        if self.call_depth >= super::MAX_CALL_DEPTH {
            self.thrown = Some(make_typed_error_object(
                "System.Management.Automation.ScriptCallDepthException",
                "The script failed due to call depth overflow.".into(),
            ));
            self.last_success = false;
            return Ok(Vec::new());
        }
        self.call_depth += 1;
        self.scopes.push(ScopeFrame::new_local());
        self.invocation_stack.push(super::InvocationFrame {
            name: func.name.clone(),
            invocation_name: func.name.clone(),
            command_type: "Function",
        });
        self.clear_utf16_cache();
        let saved_return = std::mem::replace(&mut self.return_signal, false);

        let mut out = Vec::new();
        let bind_res = self.bind_params(
            &func.params,
            args,
            input,
            func.process.is_some(),
            func.cmdlet_binding,
            func.default_parameter_set_name.as_deref(),
        );
        if let Err(e) = bind_res {
            self.scopes.pop();
            self.invocation_stack.pop();
            self.clear_utf16_cache();
            self.return_signal = saved_return;
            self.call_depth -= 1;
            return Err(e);
        }
        if self.thrown.is_some() {
            self.scopes.pop();
            self.invocation_stack.pop();
            self.clear_utf16_cache();
            self.return_signal = saved_return;
            self.call_depth -= 1;
            return Ok(out);
        }

        let mut ran_any_block = false;
        let exec_res = self.exec_named_or_body(
            &func.params,
            func.body.as_ref(),
            func.begin.as_ref(),
            func.process.as_ref(),
            func.end.as_ref(),
            input,
            from_pipeline_upstream,
            &mut ran_any_block,
            &mut out,
        );

        // PowerShell 7.3 `clean {}` block runs when at least one other named block executed
        // (even after `return` or `throw`), and its pipeline output is discarded.
        if ran_any_block {
            if let Some(ref clean_blk) = func.clean {
                self.run_clean_block(clean_blk);
            }
        }

        self.scopes.pop();
        self.invocation_stack.pop();
        self.clear_utf16_cache();
        self.return_signal = saved_return;
        self.call_depth -= 1;
        exec_res?;
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_named_or_body(
        &mut self,
        params: &[ParamDef],
        body: Option<&Script>,
        begin: Option<&Script>,
        process: Option<&Script>,
        end: Option<&Script>,
        input: &[Value],
        from_pipeline_upstream: bool,
        ran_any_block: &mut bool,
        out: &mut Vec<Value>,
    ) -> Result<(), String> {
        self.insert_top_raw("input", Value::Array(input.to_vec()));
        if let Some(body) = body {
            *ran_any_block = true;
            self.exec_statements(&body.statements, Some(out), false)?;
            return Ok(());
        }
        // In PowerShell 7.3+, when a downstream command receives no input from upstream and has
        // only `process {}` (no `begin`/`end`), neither `process` nor `clean` executes.
        if from_pipeline_upstream
            && input.is_empty()
            && begin.is_none()
            && end.is_none()
            && process.is_some()
        {
            return Ok(());
        }
        if let Some(b) = begin {
            *ran_any_block = true;
            self.exec_statements(&b.statements, Some(out), false)?;
        }
        if !self.return_signal
            && self.thrown.is_none()
            && !self.terminated
            && self.explicit_exit.is_none()
        {
            if let Some(p) = process {
                let bound_keys: Vec<String> = match self
                    .scopes
                    .last()
                    .and_then(|f| f.vars.get("psboundparameters"))
                {
                    Some(Value::Hashtable(ht)) => {
                        ht.iter().map(|(k, _)| k.to_ascii_lowercase()).collect()
                    }
                    _ => Vec::new(),
                };
                if input.is_empty() {
                    if !from_pipeline_upstream {
                        *ran_any_block = true;
                        self.insert_top_raw("_", Value::Null);
                        self.exec_statements(&p.statements, Some(out), false)?;
                        self.return_signal = false;
                    }
                } else {
                    *ran_any_block = true;
                    let items = crate::builtins::normalize_pipeline_input(input);
                    for item in items {
                        self.assign_pipeline_params(params, &bound_keys, &item);
                        if self.thrown.is_some() {
                            return Ok(());
                        }
                        self.insert_top_raw("_", item);
                        self.exec_statements(&p.statements, Some(out), false)?;
                        // In PowerShell, `return` inside `process {}` only ends the current item's invocation.
                        self.return_signal = false;
                        if self.thrown.is_some() || self.terminated || self.explicit_exit.is_some()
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
                *ran_any_block = true;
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
        if self.call_depth >= super::MAX_CALL_DEPTH {
            self.thrown = Some(make_typed_error_object(
                "System.Management.Automation.ScriptCallDepthException",
                "The script failed due to call depth overflow.".into(),
            ));
            self.last_success = false;
            return Ok(Vec::new());
        }
        self.call_depth += 1;
        self.scopes.push(frame);
        self.clear_utf16_cache();
        let saved_return = std::mem::replace(&mut self.return_signal, false);

        let mut out = Vec::new();
        let has_named_blocks = matches!(
            if matches!(script.statements.first(), Some(Statement::Param(_))) {
                script.statements.get(1)
            } else {
                script.statements.first()
            },
            Some(Statement::NamedBlocks { .. })
        );
        let has_process = matches!(
            if matches!(script.statements.first(), Some(Statement::Param(_))) {
                script.statements.get(1)
            } else {
                script.statements.first()
            },
            Some(Statement::NamedBlocks {
                process: Some(_),
                ..
            })
        );
        let start_idx = if let Some(Statement::Param(params)) = script.statements.first() {
            if let Err(e) = self.bind_params(params, args, input, has_process, false, None) {
                self.scopes.pop();
                self.clear_utf16_cache();
                self.return_signal = saved_return;
                self.call_depth -= 1;
                return Err(e);
            }
            if self.thrown.is_some() {
                self.scopes.pop();
                self.clear_utf16_cache();
                self.return_signal = saved_return;
                self.call_depth -= 1;
                return Ok(out);
            }
            1
        } else {
            let pos_vals: Vec<Value> = args.iter().map(eval_arg_to_value).collect();
            self.insert_top_raw("args", Value::Array(pos_vals));
            0
        };

        if has_named_blocks {
            if let [
                Statement::NamedBlocks {
                    begin,
                    process,
                    end,
                    clean,
                },
            ] = &script.statements[start_idx..]
            {
                let vfp_params = match script.statements.first() {
                    Some(Statement::Param(params)) => params.as_slice(),
                    _ => &[],
                };
                let mut ran_any_block = false;
                let exec_res = self.exec_named_or_body(
                    vfp_params,
                    None,
                    begin.as_ref(),
                    process.as_ref(),
                    end.as_ref(),
                    input,
                    false,
                    &mut ran_any_block,
                    &mut out,
                );
                if ran_any_block {
                    if let Some(clean_blk) = clean {
                        self.run_clean_block(clean_blk);
                    }
                }
                self.scopes.pop();
                self.clear_utf16_cache();
                self.return_signal = saved_return;
                self.call_depth -= 1;
                exec_res?;
                return Ok(out);
            }
        }

        self.insert_top_raw("input", Value::Array(input.to_vec()));

        let res = self.exec_statements(&script.statements[start_idx..], Some(&mut out), false);
        self.scopes.pop();
        self.clear_utf16_cache();
        self.return_signal = saved_return;
        self.call_depth -= 1;
        res?;
        Ok(out)
    }
}

fn is_dynamic_auto_var(name: &str) -> bool {
    name.eq_ignore_ascii_case("null")
        || name.eq_ignore_ascii_case("true")
        || name.eq_ignore_ascii_case("false")
        || name == "?"
        || name.eq_ignore_ascii_case("lastexitcode")
        || name.eq_ignore_ascii_case("psitem")
        || name.eq_ignore_ascii_case("home")
        || name.eq_ignore_ascii_case("pid")
        || name.eq_ignore_ascii_case("pwd")
        || name.eq_ignore_ascii_case("iswindows")
        || name.eq_ignore_ascii_case("islinux")
        || name.eq_ignore_ascii_case("ismacos")
        || name.eq_ignore_ascii_case("iscoreclr")
        || name.eq_ignore_ascii_case("psedition")
        || name.eq_ignore_ascii_case("psversiontable")
        || name.eq_ignore_ascii_case("error")
        || name.eq_ignore_ascii_case("psboundparameters")
        || name.eq_ignore_ascii_case("erroractionpreference")
        || name.eq_ignore_ascii_case("psnativecommanduseerroractionpreference")
        || name.eq_ignore_ascii_case("myinvocation")
}

fn resolve_raw_var_in_scopes<'a>(
    scopes: &'a [ScopeFrame],
    scope: VarScope,
    key: &str,
) -> Option<&'a Value> {
    let len = scopes.len();
    if len == 0 {
        return None;
    }
    match scope {
        VarScope::Global => {
            let f = &scopes[0];
            if len == 1 {
                f.private_vars.get(key).or_else(|| f.vars.get(key))
            } else {
                f.vars.get(key)
            }
        }
        VarScope::Script => {
            let idx = scopes.iter().rposition(|f| f.is_script).unwrap_or(0);
            let f = &scopes[idx];
            if idx + 1 == len {
                f.private_vars.get(key).or_else(|| f.vars.get(key))
            } else {
                f.vars.get(key)
            }
        }
        VarScope::Local | VarScope::Private => {
            let f = &scopes[len - 1];
            f.private_vars.get(key).or_else(|| f.vars.get(key))
        }
        VarScope::Unqualified => {
            let top = &scopes[len - 1];
            if let Some(v) = top.private_vars.get(key).or_else(|| top.vars.get(key)) {
                return Some(v);
            }
            for f in scopes[..len - 1].iter().rev() {
                if let Some(v) = f.vars.get(key) {
                    return Some(v);
                }
            }
            None
        }
    }
}
