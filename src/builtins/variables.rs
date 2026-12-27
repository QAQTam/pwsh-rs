use std::collections::HashMap;
use std::path::Path;

use crate::exec::ScopeFrame;
use crate::value::Value;

use super::{BuiltinKind, BuiltinResult, EvalArg, eol, resolve_flag, wildcard_match_case};

enum ScopeTarget {
    Frame(usize),
    PrivateTop,
}

fn resolve_scope_target(scopes: &[ScopeFrame], spec: Option<&str>) -> Result<ScopeTarget, String> {
    let len = scopes.len();
    if len == 0 {
        return Err("no active variable scope".into());
    }
    let Some(raw) = spec else {
        return Ok(ScopeTarget::Frame(len - 1));
    };
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "global" => Ok(ScopeTarget::Frame(0)),
        "script" => Ok(ScopeTarget::Frame(
            scopes.iter().rposition(|f| f.is_script).unwrap_or(0),
        )),
        "local" => Ok(ScopeTarget::Frame(len - 1)),
        "private" => Ok(ScopeTarget::PrivateTop),
        other => match other.parse::<usize>() {
            Ok(n) if n < len => Ok(ScopeTarget::Frame(len - 1 - n)),
            _ => Err(format!("invalid -Scope '{}'", raw)),
        },
    }
}

fn collect_visible_vars(scopes: &[ScopeFrame], scope_spec: Option<&str>) -> Result<HashMap<String, Value>, String> {
    let len = scopes.len();
    if let Some(raw) = scope_spec {
        return match resolve_scope_target(scopes, Some(raw))? {
            ScopeTarget::PrivateTop => Ok(scopes[len - 1].private_vars.clone()),
            ScopeTarget::Frame(idx) => {
                let mut m = scopes[idx].vars.clone();
                if idx + 1 == len {
                    for (k, v) in &scopes[idx].private_vars {
                        m.insert(k.clone(), v.clone());
                    }
                }
                Ok(m)
            }
        };
    }
    let mut m = HashMap::new();
    for f in scopes {
        for (k, v) in &f.vars {
            m.insert(k.clone(), v.clone());
        }
    }
    if let Some(top) = scopes.last() {
        for (k, v) in &top.private_vars {
            m.insert(k.clone(), v.clone());
        }
    }
    Ok(m)
}

pub fn run_var_or_new_object_builtin(
    kind: BuiltinKind,
    args: &[EvalArg],
    scopes: &mut [ScopeFrame],
    cwd: &Path,
    env_map: &HashMap<String, (String, String)>,
) -> Result<BuiltinResult, String> {
    match kind {
        BuiltinKind::GetVariable => {
            const SWITCHES: &[&str] = &["-valueonly"];
            const VALUES: &[&str] = &["-name", "-scope", "-include", "-exclude"];
            let mut names: Vec<String> = Vec::new();
            let mut scope_spec: Option<String> = None;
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
                                match vf {
                                    "-name" => {
                                        if let Some(list) = args[i + 1].as_str_list() {
                                            names.extend(list);
                                        }
                                    }
                                    "-scope" => scope_spec = args[i + 1].as_str(),
                                    _ => {}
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

            let visible = collect_visible_vars(scopes, scope_spec.as_deref())?;
            let mut keys: Vec<String> = visible.keys().cloned().collect();
            keys.sort();
            let mut out = Vec::new();

            if names.is_empty() {
                for k in keys {
                    if let Some(v) = visible.get(&k) {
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
                        if let Some(v) = visible.get(k) {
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
            let mut scope_spec: Option<String> = None;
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
                                    "-scope" => scope_spec = args[i + 1].as_str(),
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
            let key = n.to_ascii_lowercase();
            let len = scopes.len();
            match resolve_scope_target(scopes, scope_spec.as_deref())? {
                ScopeTarget::PrivateTop => {
                    if scopes[len - 1].vars.contains_key(&key) {
                        scopes[len - 1].vars.insert(key, value.clone());
                    } else {
                        scopes[len - 1].private_vars.insert(key, value.clone());
                    }
                }
                ScopeTarget::Frame(idx) => {
                    let is_top = idx + 1 == len;
                    if scope_spec.is_some() && is_top {
                        scopes[idx].private_vars.remove(&key);
                        scopes[idx].vars.insert(key, value.clone());
                    } else if is_top && scopes[idx].private_vars.contains_key(&key) {
                        scopes[idx].private_vars.insert(key, value.clone());
                    } else {
                        scopes[idx].vars.insert(key, value.clone());
                    }
                }
            }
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
            let mut scope_spec: Option<String> = None;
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
                                match vf {
                                    "-name" => {
                                        if let Some(list) = args[i + 1].as_str_list() {
                                            names.extend(list);
                                        }
                                    }
                                    "-scope" => scope_spec = args[i + 1].as_str(),
                                    _ => {}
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
            let target = resolve_scope_target(scopes, scope_spec.as_deref())?;
            let len = scopes.len();
            for q in names {
                let mut found = false;
                match target {
                    ScopeTarget::PrivateTop => {
                        let matching: Vec<String> = scopes[len - 1]
                            .private_vars
                            .keys()
                            .filter(|k| wildcard_match_case(&q, k, false))
                            .cloned()
                            .collect();
                        if !matching.is_empty() {
                            found = true;
                            for k in matching {
                                scopes[len - 1].private_vars.remove(&k);
                            }
                        }
                    }
                    ScopeTarget::Frame(idx) => {
                        let matching: Vec<String> = scopes[idx]
                            .vars
                            .keys()
                            .filter(|k| wildcard_match_case(&q, k, false))
                            .cloned()
                            .collect();
                        for k in matching {
                            found = true;
                            scopes[idx].vars.remove(&k);
                        }
                        if idx + 1 == len {
                            let pmatch: Vec<String> = scopes[idx]
                                .private_vars
                                .keys()
                                .filter(|k| wildcard_match_case(&q, k, false))
                                .cloned()
                                .collect();
                            for k in pmatch {
                                found = true;
                                scopes[idx].private_vars.remove(&k);
                            }
                        }
                    }
                }
                if !found {
                    return Ok(BuiltinResult::error(format!(
                        "Remove-Variable: Cannot find a variable with the name '{}'.{}",
                        q,
                        eol()
                    )));
                }
            }
            Ok(BuiltinResult::empty(true))
        }
        BuiltinKind::ClearVariable => {
            const SWITCHES: &[&str] = &["-force", "-passthru"];
            const VALUES: &[&str] = &["-name", "-scope", "-include", "-exclude"];
            let mut names: Vec<String> = Vec::new();
            let mut scope_spec: Option<String> = None;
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
                                    "-name" => {
                                        if let Some(list) = args[i + 1].as_str_list() {
                                            names.extend(list);
                                        }
                                    }
                                    "-scope" => scope_spec = args[i + 1].as_str(),
                                    _ => {}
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
            let target = resolve_scope_target(scopes, scope_spec.as_deref())?;
            let len = scopes.len();
            let mut out = Vec::new();
            for q in names {
                let mut found = false;
                match target {
                    ScopeTarget::PrivateTop => {
                        let matching: Vec<String> = scopes[len - 1]
                            .private_vars
                            .keys()
                            .filter(|k| wildcard_match_case(&q, k, false))
                            .cloned()
                            .collect();
                        for k in matching {
                            found = true;
                            scopes[len - 1].private_vars.insert(k.clone(), Value::Null);
                            if pass_thru {
                                out.push(Value::Object(vec![
                                    ("Name".into(), Value::String(k)),
                                    ("Value".into(), Value::Null),
                                ]));
                            }
                        }
                    }
                    ScopeTarget::Frame(idx) => {
                        let matching: Vec<String> = scopes[idx]
                            .vars
                            .keys()
                            .filter(|k| wildcard_match_case(&q, k, false))
                            .cloned()
                            .collect();
                        for k in matching {
                            found = true;
                            scopes[idx].vars.insert(k.clone(), Value::Null);
                            if pass_thru {
                                out.push(Value::Object(vec![
                                    ("Name".into(), Value::String(k)),
                                    ("Value".into(), Value::Null),
                                ]));
                            }
                        }
                        if idx + 1 == len {
                            let pmatch: Vec<String> = scopes[idx]
                                .private_vars
                                .keys()
                                .filter(|k| wildcard_match_case(&q, k, false))
                                .cloned()
                                .collect();
                            for k in pmatch {
                                found = true;
                                scopes[idx].private_vars.insert(k.clone(), Value::Null);
                                if pass_thru {
                                    out.push(Value::Object(vec![
                                        ("Name".into(), Value::String(k)),
                                        ("Value".into(), Value::Null),
                                    ]));
                                }
                            }
                        }
                    }
                }
                if !found {
                    return Ok(BuiltinResult::error(format!(
                        "Clear-Variable: Cannot find a variable with the name '{}'.{}",
                        q,
                        eol()
                    )));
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
                cwd,
                env_map,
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
