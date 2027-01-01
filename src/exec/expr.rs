use crate::ast::*;
use crate::builtins::ScriptBlockRunner;
use crate::dotnet::{self, DotNetCtx, DotNetError, InvokeResult};
use crate::methods;
use crate::value::{Value, ps_equals};

use super::Executor;
use super::ops::{
    collapse_values, eval_add, eval_comparison_op, eval_mul, eval_sub, is_type_error_record,
    make_error_object, make_regex_match_object, make_typed_error_object, ps_is_type,
    ps_regex_split, set_object_property,
};

impl Executor {
    // --- Expression Evaluator ---

    pub(super) fn eval_expr(&mut self, expr: &Expr) -> Result<Value, String> {
        match expr {
            Expr::Null => Ok(Value::Null),
            Expr::Bool(b) => Ok(Value::Bool(*b)),
            Expr::Int(n) => Ok(Value::Int(*n)),
            Expr::Float(f) => Ok(Value::Float(*f)),
            Expr::String(w) => self.expand_word(w),
            Expr::Var(name) => Ok(self.resolve_var(name)),
            Expr::ScopedVar(scope, name) => Ok(self.resolve_var_scoped(*scope, name)),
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
                        if c.rest.is_empty()
                            && c.first.elements.len() == 1
                            && c.first.elements[0].redirections.is_empty()
                        {
                            if let ElementKind::Expr(ref e) = c.first.elements[0].kind {
                                if !matches!(
                                    e,
                                    Expr::Cast {
                                        type_name: CastType::Void,
                                        ..
                                    }
                                ) {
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
                let mut ht = crate::value::PsHashtable::with_capacity(pairs.len());
                for (k, v_expr) in pairs {
                    ht.insert(k.clone(), self.eval_expr(v_expr)?);
                }
                Ok(Value::Hashtable(ht))
            }
            Expr::ScriptBlock(s) => Ok(Value::ScriptBlock(s.clone())),
            Expr::TypeLiteral(name) => Ok(Value::Type(name.clone())),
            Expr::Cast { type_name, expr } => {
                let val = self.eval_expr(expr)?;
                self.cast_value(*type_name, val)
            }
            Expr::DynamicCast { type_name, expr } => {
                let val = self.eval_expr(expr)?;
                self.cast_dynamic_type(type_name, val)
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
                if property.eq_ignore_ascii_case("length") {
                    if let Some(len) = self.try_get_cached_utf16_str_len(target) {
                        return Ok(Value::Int(len));
                    }
                }
                if let Some(t) = self.try_borrow_var(target) {
                    return Ok(t.get_property(property));
                }
                let t = self.eval_expr(target)?;
                Ok(t.get_property(property))
            }
            Expr::NullMember { target, property } => {
                if property.eq_ignore_ascii_case("length") {
                    if let Some(len) = self.try_get_cached_utf16_str_len(target) {
                        return Ok(Value::Int(len));
                    }
                }
                if let Some(t) = self.try_borrow_var(target) {
                    return Ok(if t.is_null() {
                        Value::Null
                    } else {
                        t.get_property(property)
                    });
                }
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
                if matches!(target.as_ref(), Expr::Var(_) | Expr::ScopedVar(_, _))
                    && Self::is_pure_var_read_expr(index)
                {
                    let i = self.eval_expr(index)?;
                    if let Some(v) = self.try_get_cached_utf16_str_index(target, &i) {
                        return Ok(v);
                    }
                    if let Some(t) = self.try_borrow_var(target) {
                        return Ok(t.get_index(&i));
                    }
                }
                let t = self.eval_expr(target)?;
                let i = self.eval_expr(index)?;
                Ok(t.get_index(&i))
            }
            Expr::NullIndex { target, index } => {
                if matches!(target.as_ref(), Expr::Var(_) | Expr::ScopedVar(_, _))
                    && Self::is_pure_var_read_expr(index)
                {
                    let i = self.eval_expr(index)?;
                    if let Some(v) = self.try_get_cached_utf16_str_index(target, &i) {
                        return Ok(v);
                    }
                    if let Some(t) = self.try_borrow_var(target) {
                        return Ok(if t.is_null() {
                            Value::Null
                        } else {
                            t.get_index(&i)
                        });
                    }
                }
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
                self.invoke_method_on_expr(target, method, &evaled_args, *null_conditional, false)
            }
            Expr::DynamicMethodCall {
                target,
                method,
                args,
                null_conditional,
            } => {
                let t = self.eval_expr(target)?;
                if *null_conditional && t.is_null() {
                    return Ok(Value::Null);
                }
                let method_name = self.eval_expr(method)?.to_ps_string();
                if method_name.trim().is_empty() {
                    self.thrown = Some(make_typed_error_object(
                        "MethodNotFound",
                        "Method invocation failed because the method name is empty.".into(),
                    ));
                    self.last_success = false;
                    return Ok(Value::Null);
                }
                let mut evaled_args = Vec::with_capacity(args.len());
                for a in args {
                    evaled_args.push(self.eval_expr(a)?);
                }
                self.invoke_method_on_target(
                    target,
                    t,
                    &method_name,
                    &evaled_args,
                    *null_conditional,
                )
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
                let result = if method.eq_ignore_ascii_case("new") {
                    ty.construct_named(&type_name, &evaled_args, &ctx)
                } else {
                    ty.invoke_static(method, &evaled_args, &ctx)
                };
                match result {
                    Ok(v) => Ok(v),
                    Err(e) => self.handle_dotnet_error(e),
                }
            }
            Expr::PostfixStep {
                scope,
                var_name,
                delta,
            } => {
                let cur = self
                    .resolve_raw_var(*scope, &var_name.to_ascii_lowercase())
                    .and_then(|v| v.to_i64())
                    .unwrap_or(0);
                self.set_var_scoped(*scope, var_name, Value::Int(cur + delta));
                Ok(Value::Int(cur))
            }
            Expr::PrefixStep {
                scope,
                var_name,
                delta,
            } => {
                let cur = self
                    .resolve_raw_var(*scope, &var_name.to_ascii_lowercase())
                    .and_then(|v| v.to_i64())
                    .unwrap_or(0);
                let next = cur + delta;
                self.set_var_scoped(*scope, var_name, Value::Int(next));
                Ok(Value::Int(next))
            }
            Expr::MemberStep {
                scope,
                var_name,
                property,
                delta,
                prefix,
            } => {
                let cur = self
                    .resolve_raw_var(*scope, &var_name.to_ascii_lowercase())
                    .map(|v| v.get_property(property))
                    .and_then(|v| v.to_i64())
                    .unwrap_or(0);
                let next = cur + delta;
                if let Some(obj) = self.get_var_mut_scoped(*scope, var_name) {
                    set_object_property(obj, property, Value::Int(next));
                }
                Ok(Value::Int(if *prefix { next } else { cur }))
            }
            Expr::Binary { op, lhs, rhs } => self.eval_binary(*op, lhs, rhs),
        }
    }

    fn invoke_method_on_expr(
        &mut self,
        target: &Expr,
        method: &str,
        evaled_args: &[Value],
        null_conditional: bool,
        _dynamic: bool,
    ) -> Result<Value, String> {
        // Support in-place mutating Hashtable methods like `$h.Add('k', 1)` / `$h.Remove('k')`
        if methods::is_mutating_hashtable_method(method) {
            let var_target = match target {
                Expr::Var(n) => Some((VarScope::Unqualified, n.as_str())),
                Expr::ScopedVar(s, n) => Some((*s, n.as_str())),
                _ => None,
            };
            if let Some((scope, var_name)) = var_target {
                if let Some(val) = self.get_var_mut_scoped(scope, var_name) {
                    if null_conditional && val.is_null() {
                        return Ok(Value::Null);
                    }
                    if matches!(val, Value::Hashtable(_)) {
                        return methods::invoke_mutating_hashtable(val, method, evaled_args);
                    }
                }
            }
        }
        // Borrow fast-path for non-mutating built-in methods on plain variables
        // (avoids cloning large String/Array/Hashtable values on `$h.ContainsKey(...)`, `$s.EndsWith(...)`).
        // ScriptBlock.Invoke must not take this path: it needs the executor to run the block.
        if !methods::is_mutating_hashtable_method(method)
            && !method.eq_ignore_ascii_case("where")
            && !method.eq_ignore_ascii_case("foreach")
            && !method.eq_ignore_ascii_case("invoke")
        {
            if let Some(val) = self.try_borrow_var(target) {
                if null_conditional && val.is_null() {
                    return Ok(Value::Null);
                }
                if !matches!(val, Value::DotNetObj(_)) {
                    return methods::invoke_method(val, method, evaled_args);
                }
            }
        }
        let t = self.eval_expr(target)?;
        if null_conditional && t.is_null() {
            return Ok(Value::Null);
        }
        self.invoke_method_on_target(target, t, method, evaled_args, null_conditional)
    }

    fn invoke_method_on_target(
        &mut self,
        target: &Expr,
        t: Value,
        method: &str,
        evaled_args: &[Value],
        null_conditional: bool,
    ) -> Result<Value, String> {
        if methods::is_mutating_hashtable_method(method) && matches!(t, Value::Hashtable(_)) {
            let var_target = match target {
                Expr::Var(n) => Some((VarScope::Unqualified, n.as_str())),
                Expr::ScopedVar(s, n) => Some((*s, n.as_str())),
                _ => None,
            };
            if let Some((scope, var_name)) = var_target {
                if let Some(val) = self.get_var_mut_scoped(scope, var_name) {
                    if null_conditional && val.is_null() {
                        return Ok(Value::Null);
                    }
                    if matches!(val, Value::Hashtable(_)) {
                        return methods::invoke_mutating_hashtable(val, method, evaled_args);
                    }
                }
            }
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
        if let Value::ScriptBlock(sb) = &t {
            if method.eq_ignore_ascii_case("invoke") {
                let args: Vec<crate::builtins::EvalArg> = evaled_args
                    .iter()
                    .cloned()
                    .map(crate::builtins::EvalArg::Value)
                    .collect();
                let vals = self.call_script_block(sb, &args, &[])?;
                return Ok(match vals.len() {
                    0 => Value::Null,
                    1 => vals.into_iter().next().unwrap_or(Value::Null),
                    _ => Value::Array(vals),
                });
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
                return methods::invoke_method(&t, method, evaled_args);
            }
            let res = obj_arc
                .lock()
                .map_err(|_| "DotNetObj lock poisoned".to_string())?
                .invoke(method, evaled_args);
            return match res {
                Ok(InvokeResult::Value(v)) => Ok(v),
                Ok(InvokeResult::ReturnSelf) => {
                    Ok(Value::DotNetObj(std::sync::Arc::clone(obj_arc)))
                }
                Err(e) => self.handle_dotnet_error(e),
            };
        }
        methods::invoke_method(&t, method, evaled_args)
    }

    pub(super) fn resolve_static_target_type(&mut self, target: &Expr) -> Result<String, String> {
        if let Expr::TypeLiteral(name) = target {
            return Ok(name.clone());
        }
        let val = self.eval_expr(target)?;
        match val {
            Value::Type(t) => Ok(t),
            other => Ok(other.ps_type_info().1.to_string()),
        }
    }

    pub(super) fn handle_dotnet_error(&mut self, err: DotNetError) -> Result<Value, String> {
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

    fn eval_binary(
        &mut self,
        op: BinaryOp,
        lhs_expr: &Expr,
        rhs_expr: &Expr,
    ) -> Result<Value, String> {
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
                let is_explicit_char_range = matches!(
                    lhs_expr,
                    Expr::Cast {
                        type_name: CastType::Char,
                        ..
                    }
                ) || matches!(
                    rhs_expr,
                    Expr::Cast {
                        type_name: CastType::Char,
                        ..
                    }
                );
                let to_range_int = |v: &Value| -> Option<i64> {
                    match v {
                        Value::Null => Some(0),
                        Value::Bool(b) => Some(if *b { 1 } else { 0 }),
                        Value::Int(n) => Some(*n),
                        Value::Float(f) if f.is_finite() => Some(f.round_ties_even() as i64),
                        Value::String(s) => {
                            let t = s.trim();
                            if t.is_empty() {
                                Some(0)
                            } else if let Ok(n) = t.parse::<i64>() {
                                Some(n)
                            } else {
                                t.parse::<f64>()
                                    .ok()
                                    .filter(|f| f.is_finite())
                                    .map(|f| f.round_ties_even() as i64)
                            }
                        }
                        _ => None,
                    }
                };
                if !is_explicit_char_range {
                    if let (Some(a), Some(b)) = (to_range_int(&lhs), to_range_int(&rhs)) {
                        if (b as i128 - a as i128).abs() > 100_000 {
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
                        return Ok(Value::Array(vals));
                    }
                }
                // PowerShell 7 character range expansion: `'A'..'E'`, `'c'..'a'`, `[char]'0'..[char]'9'`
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
                let a = to_range_int(&lhs).ok_or("non-integer range start")?;
                let b = to_range_int(&rhs).ok_or("non-integer range end")?;
                if (b as i128 - a as i128).abs() > 100_000 {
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
                let mut explicit_capture = false;
                for opt in opts_str
                    .split(',')
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                {
                    match opt.to_ascii_lowercase().as_str() {
                        "simplematch" => simple_match = true,
                        "regexmatch" => explicit_regex = true,
                        "ignorecase" => case_insensitive = true,
                        "casesensitive" => case_insensitive = false,
                        "ignorepatternwhitespace" => ignore_ws = true,
                        "multiline" => multiline = true,
                        "singleline" => singleline = true,
                        "explicitcapture" => explicit_capture = true,
                        "cultureinvariant" => {}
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
                let re = self
                    .get_or_compile_regex(&pat, case_insensitive, multiline, singleline, ignore_ws)
                    .map_err(|e| format!("invalid -split regex '{}': {}", pat, e))?;

                let inputs = match lhs {
                    Value::Array(items) => items,
                    other => vec![other],
                };
                let mut out = Vec::new();
                for item in inputs {
                    let s = item.to_ps_string();
                    for part in ps_regex_split(&s, &re, max_substrings, explicit_capture) {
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
                let re = self
                    .get_or_compile_regex(&pat, !cs, false, false, false)
                    .map_err(|e| format!("invalid -replace regex '{}': {}", pat, e))?;

                // PowerShell 7 ScriptBlock / MatchEvaluator substitution callback
                let callback: Option<(Script, bool)> = match &repl_val {
                    Value::ScriptBlock(sb) => Some((sb.clone(), false)),
                    Value::DotNetObj(obj_arc) => obj_arc
                        .lock()
                        .ok()
                        .and_then(|g| g.as_script_block().cloned())
                        .map(|sb| (sb, true)),
                    _ => None,
                };
                if let Some((sb, is_match_evaluator)) = callback {
                    let mut replace_one = |s: &str| -> Result<String, String> {
                        let mut result = String::with_capacity(s.len());
                        let mut last_end = 0usize;
                        for caps in re.captures_iter(s) {
                            let m = caps.get(0).unwrap();
                            result.push_str(s.get(last_end..m.start()).unwrap_or_default());
                            let match_obj = make_regex_match_object(s, &caps);
                            let out_vals = if is_match_evaluator {
                                self.eval_match_evaluator(&sb, &match_obj)?
                            } else {
                                self.eval_block_with_item(&sb, &match_obj)?
                            };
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
                                Value::String(crate::dotnet::regex_type::dotnet_replace_all(
                                    &re,
                                    &v.to_ps_string(),
                                    &repl,
                                ))
                            })
                            .collect(),
                    )),
                    other => Ok(Value::String(
                        crate::dotnet::regex_type::dotnet_replace_all(
                            &re,
                            &other.to_ps_string(),
                            &repl,
                        ),
                    )),
                }
            }
            BinaryOp::Is => match ps_is_type(&lhs, &rhs) {
                Ok(hit) => Ok(Value::Bool(hit)),
                Err(err) => {
                    self.thrown = Some(is_type_error_record(err));
                    self.last_success = false;
                    Ok(Value::Null)
                }
            },
            BinaryOp::IsNot => match ps_is_type(&lhs, &rhs) {
                Ok(hit) => Ok(Value::Bool(!hit)),
                Err(err) => {
                    self.thrown = Some(is_type_error_record(err));
                    self.last_success = false;
                    Ok(Value::Null)
                }
            },
            BinaryOp::As => Ok(self.ps_as_type(&lhs, &rhs)),
            BinaryOp::Match(cs) | BinaryOp::NotMatch(cs) if !matches!(lhs, Value::Array(_)) => {
                let pat = rhs.to_ps_string();
                let re = self
                    .get_or_compile_regex(&pat, !cs, false, false, false)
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
            BinaryOp::Match(cs) | BinaryOp::NotMatch(cs) => {
                let pat = rhs.to_ps_string();
                let re = self
                    .get_or_compile_regex(&pat, !cs, false, false, false)
                    .map_err(|e| format!("invalid regex '{}': {}", pat, e))?;
                let negate = matches!(op, BinaryOp::NotMatch(_));
                if let Value::Array(items) = lhs {
                    let mut kept = Vec::new();
                    for item in items {
                        let hit = re.is_match(&item.to_ps_string());
                        if if negate { !hit } else { hit } {
                            kept.push(item);
                        }
                    }
                    Ok(Value::Array(kept))
                } else {
                    let hit = re.is_match(&lhs.to_ps_string());
                    Ok(Value::Bool(if negate { !hit } else { hit }))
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
}
