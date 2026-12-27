use std::collections::HashMap;
use std::path::Path;

use crate::value::Value;

use super::{BuiltinKind, BuiltinResult, EvalArg, eol, resolve_flag, wildcard_match_case};

pub fn run_var_or_new_object_builtin(
    kind: BuiltinKind,
    args: &[EvalArg],
    vars: &mut HashMap<String, Value>,
    cwd: &Path,
    env_map: &HashMap<String, (String, String)>,
) -> Result<BuiltinResult, String> {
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

            let mut keys: Vec<String> = vars.keys().cloned().collect();
            keys.sort();
            let mut out = Vec::new();

            if names.is_empty() {
                for k in keys {
                    if let Some(v) = vars.get(&k) {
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
                        if let Some(v) = vars.get(k) {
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
            vars.insert(n.to_ascii_lowercase(), value.clone());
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
                let matching: Vec<String> = vars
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
                    vars.remove(&k);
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
                let matching: Vec<String> = vars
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
                    vars.insert(k.clone(), Value::Null);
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
                cwd: cwd,
                env_map: env_map,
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
