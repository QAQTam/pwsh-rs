use std::cmp::Ordering;

use crate::value::{Value, flatten_into_stream, ps_compare, ps_equals};

use super::{
    BuiltinContext, BuiltinKind, BuiltinResult, EvalArg, ScriptBlockRunner, is_param,
    normalize_pipeline_input, wildcard_match_case,
};

pub fn preflight(kind: BuiltinKind, raw_args: &[Option<String>]) -> Result<(), String> {
    match kind {
        BuiltinKind::WhereObject => {
            for a in raw_args.iter().flatten() {
                if a.starts_with('-') {
                    if !is_param(
                        a,
                        &[
                            "-filterscript",
                            "-property",
                            "-value",
                            "-eq",
                            "-ceq",
                            "-ieq",
                            "-ne",
                            "-cne",
                            "-ine",
                            "-gt",
                            "-cgt",
                            "-ge",
                            "-cge",
                            "-lt",
                            "-clt",
                            "-le",
                            "-cle",
                            "-like",
                            "-clike",
                            "-notlike",
                            "-cnotlike",
                            "-match",
                            "-cmatch",
                            "-notmatch",
                            "-cnotmatch",
                            "-in",
                            "-cin",
                            "-notin",
                            "-cnotin",
                            "-contains",
                            "-ccontains",
                            "-notcontains",
                            "-cnotcontains",
                        ],
                    ) {
                        return Err(format!("Where-Object parameter '{}'", a));
                    }
                }
            }
            Ok(())
        }
        BuiltinKind::ForEachObject => {
            for a in raw_args.iter().flatten() {
                if a.starts_with('-')
                    && !is_param(
                        a,
                        &[
                            "-process",
                            "-begin",
                            "-end",
                            "-membername",
                            "-parallel",
                            "-throttlelimit",
                        ],
                    )
                {
                    return Err(format!("ForEach-Object parameter '{}'", a));
                }
            }
            Ok(())
        }
        BuiltinKind::SelectObject => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-unique"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(
                            a,
                            &[
                                "-first",
                                "-last",
                                "-skip",
                                "-skiplast",
                                "-property",
                                "-expandproperty",
                            ],
                        ) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Select-Object parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::SortObject => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-descending", "-unique", "-casesensitive"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(a, &["-property"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Sort-Object parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::MeasureObject => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(
                            a,
                            &[
                                "-sum",
                                "-average",
                                "-maximum",
                                "-minimum",
                                "-line",
                                "-word",
                                "-character",
                            ],
                        ) {
                            i += 1;
                            continue;
                        }
                        if is_param(a, &["-property"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Measure-Object parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        _ => unreachable!(),
    }
}

pub fn run(
    kind: BuiltinKind,
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
    runner: &mut dyn ScriptBlockRunner,
) -> Result<BuiltinResult, String> {
    match kind {
        BuiltinKind::WhereObject => run_where(args, ctx, runner),
        BuiltinKind::ForEachObject => run_foreach(args, ctx, runner),
        BuiltinKind::SelectObject => run_select(args, ctx, runner),
        BuiltinKind::SortObject => run_sort(args, ctx),
        BuiltinKind::MeasureObject => run_measure(args, ctx),
        _ => unreachable!(),
    }
}

fn run_where(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
    runner: &mut dyn ScriptBlockRunner,
) -> Result<BuiltinResult, String> {
    let items = normalize_pipeline_input(ctx.input);

    // ScriptBlock form: `Where-Object { ... }` or `Where-Object -FilterScript { ... }`
    let script_block = match args {
        [EvalArg::ScriptBlock(b)] => Some(b),
        [a, EvalArg::ScriptBlock(b)]
            if a.as_str()
                .is_some_and(|s| is_param(&s, &["-filterscript"])) =>
        {
            Some(b)
        }
        _ => None,
    };

    if let Some(block) = script_block {
        let mut out = Vec::new();
        for item in items {
            let res = runner.eval_block_with_item(block, &item)?;
            let keep = match res.len() {
                0 => false,
                1 => res[0].is_truthy(),
                _ => true,
            };
            if keep {
                out.push(item);
            }
        }
        return Ok(BuiltinResult::values(out));
    }

    // Simplified comparison syntax: `Where-Object Property [-Op Value]`
    let mut prop: Option<String> = None;
    let mut op: Option<String> = None;
    let mut rhs: Option<Value> = None;

    let mut i = 0;
    while i < args.len() {
        match &args[i] {
            EvalArg::Value(v) => {
                let s = v.to_ps_string();
                if is_param(&s, &["-property"]) && i + 1 < args.len() {
                    prop = args[i + 1].as_str();
                    i += 2;
                } else if is_param(&s, &["-value"]) && i + 1 < args.len() {
                    if let EvalArg::Value(rv) = &args[i + 1] {
                        rhs = Some(rv.clone());
                    }
                    i += 2;
                } else if s.starts_with('-') && op.is_none() {
                    op = Some(s.to_ascii_lowercase());
                    i += 1;
                } else if prop.is_none() {
                    prop = Some(s);
                    i += 1;
                } else if rhs.is_none() {
                    rhs = Some(v.clone());
                    i += 1;
                } else {
                    return Err(format!("Where-Object unsupported argument '{}'", s));
                }
            }
            EvalArg::List(vals) if rhs.is_none() => {
                rhs = Some(Value::Array(vals.clone()));
                i += 1;
            }
            _ => return Err("Where-Object unsupported simplified syntax".into()),
        }
    }

    let Some(prop_name) = prop else {
        return Err("Where-Object missing predicate".into());
    };

    let mut out = Vec::new();
    for item in items {
        let lhs = item.get_property(&prop_name);
        let keep = match (&op, &rhs) {
            (None, None) => lhs.is_truthy(),
            (Some(op_name), Some(rv)) => eval_where_op(op_name, &lhs, rv)?,
            _ => return Err("Where-Object incomplete simplified filter".into()),
        };
        if keep {
            out.push(item);
        }
    }

    Ok(BuiltinResult::values(out))
}

fn eval_where_op(op: &str, lhs: &Value, rhs: &Value) -> Result<bool, String> {
    let cs = op.starts_with("-c");
    match op {
        "-eq" | "-ieq" | "-ceq" => Ok(ps_equals(lhs, rhs, cs)),
        "-ne" | "-ine" | "-cne" => Ok(!ps_equals(lhs, rhs, cs)),
        "-gt" | "-cgt" => Ok(ps_compare(lhs, rhs, cs) == Some(Ordering::Greater)),
        "-ge" | "-cge" => Ok(matches!(
            ps_compare(lhs, rhs, cs),
            Some(Ordering::Greater | Ordering::Equal)
        )),
        "-lt" | "-clt" => Ok(ps_compare(lhs, rhs, cs) == Some(Ordering::Less)),
        "-le" | "-cle" => Ok(matches!(
            ps_compare(lhs, rhs, cs),
            Some(Ordering::Less | Ordering::Equal)
        )),
        "-like" | "-clike" => Ok(wildcard_match_case(
            &rhs.to_ps_string(),
            &lhs.to_ps_string(),
            cs,
        )),
        "-notlike" | "-cnotlike" => Ok(!wildcard_match_case(
            &rhs.to_ps_string(),
            &lhs.to_ps_string(),
            cs,
        )),
        "-match" | "-cmatch" | "-notmatch" | "-cnotmatch" => {
            let pat = rhs.to_ps_string();
            let re = regex::RegexBuilder::new(&pat)
                .case_insensitive(!cs)
                .build()
                .map_err(|e| format!("invalid regex '{}': {}", pat, e))?;
            let hit = re.is_match(&lhs.to_ps_string());
            Ok(if op.contains("not") { !hit } else { hit })
        }
        "-in" | "-cin" | "-notin" | "-cnotin" => {
            let hit = match rhs {
                Value::Array(arr) => arr.iter().any(|x| ps_equals(lhs, x, cs)),
                other => ps_equals(lhs, other, cs),
            };
            Ok(if op.contains("not") { !hit } else { hit })
        }
        "-contains" | "-ccontains" | "-notcontains" | "-cnotcontains" => {
            let hit = match lhs {
                Value::Array(arr) => arr.iter().any(|x| ps_equals(x, rhs, cs)),
                other => ps_equals(other, rhs, cs),
            };
            Ok(if op.contains("not") { !hit } else { hit })
        }
        _ => Err(format!("Where-Object unsupported operator '{}'", op)),
    }
}

fn run_foreach(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
    runner: &mut dyn ScriptBlockRunner,
) -> Result<BuiltinResult, String> {
    let items = normalize_pipeline_input(ctx.input);

    let mut begin_block = None;
    let mut process_block = None;
    let mut end_block = None;
    let mut parallel_block = None;
    let mut throttle_limit: usize = 5;
    let mut member_name: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match &args[i] {
            EvalArg::ScriptBlock(b) => {
                if process_block.is_none() {
                    process_block = Some(b);
                } else {
                    return Err("ForEach-Object multiple positional blocks".into());
                }
                i += 1;
            }
            EvalArg::Value(v) => {
                let s = v.to_ps_string();
                if is_param(&s, &["-begin"]) && i + 1 < args.len() {
                    if let EvalArg::ScriptBlock(b) = &args[i + 1] {
                        begin_block = Some(b);
                        i += 2;
                        continue;
                    }
                    return Err("ForEach-Object -Begin expects ScriptBlock".into());
                }
                if is_param(&s, &["-process"]) && i + 1 < args.len() {
                    if let EvalArg::ScriptBlock(b) = &args[i + 1] {
                        process_block = Some(b);
                        i += 2;
                        continue;
                    }
                    return Err("ForEach-Object -Process expects ScriptBlock".into());
                }
                if is_param(&s, &["-end"]) && i + 1 < args.len() {
                    if let EvalArg::ScriptBlock(b) = &args[i + 1] {
                        end_block = Some(b);
                        i += 2;
                        continue;
                    }
                    return Err("ForEach-Object -End expects ScriptBlock".into());
                }
                if is_param(&s, &["-parallel"]) && i + 1 < args.len() {
                    if let EvalArg::ScriptBlock(b) = &args[i + 1] {
                        parallel_block = Some(b);
                        i += 2;
                        continue;
                    }
                    return Err("ForEach-Object -Parallel expects ScriptBlock".into());
                }
                if is_param(&s, &["-throttlelimit"]) && i + 1 < args.len() {
                    throttle_limit = args[i + 1]
                        .as_str()
                        .and_then(|x| x.parse::<usize>().ok())
                        .unwrap_or(5)
                        .max(1);
                    i += 2;
                    continue;
                }
                if is_param(&s, &["-membername"]) && i + 1 < args.len() {
                    member_name = args[i + 1].as_str();
                    i += 2;
                    continue;
                }
                if !s.starts_with('-') && member_name.is_none() && process_block.is_none() {
                    member_name = Some(s);
                    i += 1;
                    continue;
                }
                return Err(format!("ForEach-Object unsupported arg '{}'", s));
            }
            _ => return Err("ForEach-Object unsupported argument".into()),
        }
    }

    if let Some(pblock) = parallel_block {
        let out = runner.run_parallel(pblock, &items, throttle_limit)?;
        return Ok(BuiltinResult::values(out));
    }

    let mut out = Vec::new();
    if let Some(b) = begin_block {
        let vals = runner.eval_block_with_item(b, &Value::Null)?;
        for v in vals {
            flatten_into_stream(v, &mut out);
        }
    }

    if let Some(prop) = member_name {
        for item in items {
            let v = item.get_property(&prop);
            flatten_into_stream(v, &mut out);
        }
    } else if let Some(b) = process_block {
        for item in items {
            let vals = runner.eval_block_with_item(b, &item)?;
            for v in vals {
                flatten_into_stream(v, &mut out);
            }
        }
    }

    if let Some(b) = end_block {
        let vals = runner.eval_block_with_item(b, &Value::Null)?;
        for v in vals {
            flatten_into_stream(v, &mut out);
        }
    }

    Ok(BuiltinResult::values(out))
}

enum SelectProp {
    Name(String),
    Aliased {
        name: String,
        source: String,
    },
    Calculated {
        name: String,
        expr: crate::ast::Script,
    },
}

fn push_select_prop_value(val: &Value, out: &mut Vec<SelectProp>) -> Result<(), String> {
    match val {
        Value::Array(items) => {
            for item in items {
                push_select_prop_value(item, out)?;
            }
            Ok(())
        }
        Value::Hashtable(entries) | Value::Object(entries) => {
            let mut label: Option<String> = None;
            let mut expr_val: Option<&Value> = None;
            for (k, v) in entries {
                let kl = k.to_ascii_lowercase();
                if matches!(kl.as_str(), "name" | "n" | "label" | "l")
                    || ("name".starts_with(&kl) && !kl.is_empty())
                    || ("label".starts_with(&kl) && !kl.is_empty())
                {
                    label = Some(v.to_ps_string());
                } else if matches!(kl.as_str(), "expression" | "e")
                    || ("expression".starts_with(&kl) && !kl.is_empty())
                {
                    expr_val = Some(v);
                }
            }
            let Some(name) = label.filter(|s| !s.is_empty()) else {
                return Err("Select-Object calculated property missing Name/Label".into());
            };
            let Some(ev) = expr_val else {
                return Err("Select-Object calculated property missing Expression".into());
            };
            match ev {
                Value::ScriptBlock(script) => {
                    out.push(SelectProp::Calculated {
                        name,
                        expr: script.clone(),
                    });
                    Ok(())
                }
                Value::String(src) => {
                    out.push(SelectProp::Aliased {
                        name,
                        source: src.clone(),
                    });
                    Ok(())
                }
                other => {
                    out.push(SelectProp::Aliased {
                        name,
                        source: other.to_ps_string(),
                    });
                    Ok(())
                }
            }
        }
        Value::String(s) => {
            out.push(SelectProp::Name(s.clone()));
            Ok(())
        }
        other => {
            out.push(SelectProp::Name(other.to_ps_string()));
            Ok(())
        }
    }
}

fn collect_select_props(arg: &EvalArg, out: &mut Vec<SelectProp>) -> Result<(), String> {
    match arg {
        EvalArg::Value(v) => push_select_prop_value(v, out),
        EvalArg::List(vals) => {
            for v in vals {
                push_select_prop_value(v, out)?;
            }
            Ok(())
        }
        EvalArg::ScriptBlock(_) => Err("Select-Object unexpected bare script block".into()),
    }
}

fn run_select(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
    runner: &mut dyn ScriptBlockRunner,
) -> Result<BuiltinResult, String> {
    let mut first: Option<usize> = None;
    let mut last: Option<usize> = None;
    let mut skip: usize = 0;
    let mut skip_last: usize = 0;
    let mut unique = false;
    let mut properties: Vec<SelectProp> = Vec::new();
    let mut expand_prop: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let is_flag_str = match &args[i] {
            EvalArg::Value(Value::String(s)) => Some(s.as_str()),
            _ => None,
        };
        if let Some(s) = is_flag_str {
            if is_param(s, &["-unique"]) {
                unique = true;
                i += 1;
                continue;
            }
            if is_param(s, &["-first"]) && i + 1 < args.len() {
                first = Some(
                    args[i + 1]
                        .as_str()
                        .and_then(|x| x.parse().ok())
                        .ok_or("Select-Object invalid -First")?,
                );
                i += 2;
                continue;
            }
            if is_param(s, &["-last"]) && i + 1 < args.len() {
                last = Some(
                    args[i + 1]
                        .as_str()
                        .and_then(|x| x.parse().ok())
                        .ok_or("Select-Object invalid -Last")?,
                );
                i += 2;
                continue;
            }
            if is_param(s, &["-skip"]) && i + 1 < args.len() {
                skip = args[i + 1]
                    .as_str()
                    .and_then(|x| x.parse().ok())
                    .ok_or("Select-Object invalid -Skip")?;
                i += 2;
                continue;
            }
            if is_param(s, &["-skiplast"]) && i + 1 < args.len() {
                skip_last = args[i + 1]
                    .as_str()
                    .and_then(|x| x.parse().ok())
                    .ok_or("Select-Object invalid -SkipLast")?;
                i += 2;
                continue;
            }
            if is_param(s, &["-expandproperty"]) && i + 1 < args.len() {
                expand_prop = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(s, &["-property"]) && i + 1 < args.len() {
                collect_select_props(&args[i + 1], &mut properties)?;
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("Select-Object unsupported arg '{}'", s));
            }
        }
        // Positional -Property list (strings and/or calculated property hashtables)
        collect_select_props(&args[i], &mut properties)?;
        i += 1;
    }

    let mut items = normalize_pipeline_input(ctx.input);

    if skip > 0 {
        if skip >= items.len() {
            items.clear();
        } else {
            items = items.split_off(skip);
        }
    }
    if skip_last > 0 {
        let keep = items.len().saturating_sub(skip_last);
        items.truncate(keep);
    }
    if let Some(f) = first {
        items.truncate(f);
    } else if let Some(l) = last {
        let start = items.len().saturating_sub(l);
        items = items.split_off(start);
    }

    let mut projected: Vec<Value> = if let Some(ref ep) = expand_prop {
        let mut out = Vec::new();
        for item in items {
            let v = item.get_property(ep);
            flatten_into_stream(v, &mut out);
        }
        out
    } else if !properties.is_empty() {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let mut pairs = Vec::with_capacity(properties.len());
            for prop in &properties {
                match prop {
                    SelectProp::Name(p) if p == "*" => {
                        if let Value::Object(entries) | Value::Hashtable(entries) = &item {
                            for (k, v) in entries {
                                pairs.push((k.clone(), v.clone()));
                            }
                        }
                    }
                    SelectProp::Name(p) => {
                        pairs.push((p.clone(), item.get_property(p)));
                    }
                    SelectProp::Aliased { name, source } => {
                        pairs.push((name.clone(), item.get_property(source)));
                    }
                    SelectProp::Calculated { name, expr } => {
                        let vals = runner.eval_block_with_item(expr, &item)?;
                        let computed = match vals.len() {
                            0 => Value::Null,
                            1 => vals.into_iter().next().unwrap(),
                            _ => Value::Array(vals),
                        };
                        pairs.push((name.clone(), computed));
                    }
                }
            }
            out.push(Value::Object(pairs));
        }
        out
    } else {
        items
    };

    if unique {
        let mut deduped: Vec<Value> = Vec::new();
        for item in projected {
            if !deduped.iter().any(|existing| ps_equals(existing, &item, false)) {
                deduped.push(item);
            }
        }
        projected = deduped;
    }

    Ok(BuiltinResult::values(projected))
}

fn run_sort(args: &[EvalArg], ctx: &mut BuiltinContext<'_>) -> Result<BuiltinResult, String> {
    let mut prop: Option<String> = None;
    let mut descending = false;
    let mut unique = false;
    let mut case_sensitive = false;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-descending"]) {
                descending = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-unique"]) {
                unique = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-casesensitive"]) {
                case_sensitive = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-property"]) && i + 1 < args.len() {
                prop = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if !s.starts_with('-') && prop.is_none() {
                prop = Some(s);
                i += 1;
                continue;
            }
            return Err(format!("Sort-Object unsupported arg '{}'", s));
        }
        return Err("Sort-Object complex property expression".into());
    }

    let mut items = normalize_pipeline_input(ctx.input);
    items.sort_by(|a, b| {
        let ka = match &prop {
            Some(p) => a.get_property(p),
            None => a.clone(),
        };
        let kb = match &prop {
            Some(p) => b.get_property(p),
            None => b.clone(),
        };
        let ord = ps_compare(&ka, &kb, case_sensitive).unwrap_or(Ordering::Equal);
        if descending { ord.reverse() } else { ord }
    });

    if unique {
        let mut deduped: Vec<Value> = Vec::new();
        for item in items {
            let key = match &prop {
                Some(p) => item.get_property(p),
                None => item.clone(),
            };
            let dup = deduped.iter().any(|e| {
                let ek = match &prop {
                    Some(p) => e.get_property(p),
                    None => e.clone(),
                };
                ps_equals(&ek, &key, case_sensitive)
            });
            if !dup {
                deduped.push(item);
            }
        }
        items = deduped;
    }

    Ok(BuiltinResult::values(items))
}

fn run_measure(args: &[EvalArg], ctx: &mut BuiltinContext<'_>) -> Result<BuiltinResult, String> {
    let mut prop: Option<String> = None;
    let mut do_sum = false;
    let mut do_avg = false;
    let mut do_max = false;
    let mut do_min = false;
    let mut do_line = false;
    let mut do_word = false;
    let mut do_char = false;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-sum"]) {
                do_sum = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-average"]) {
                do_avg = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-maximum"]) {
                do_max = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-minimum"]) {
                do_min = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-line"]) {
                do_line = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-word"]) {
                do_word = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-character"]) {
                do_char = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-property"]) && i + 1 < args.len() {
                prop = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if !s.starts_with('-') && prop.is_none() {
                prop = Some(s);
                i += 1;
                continue;
            }
            return Err(format!("Measure-Object unsupported arg '{}'", s));
        }
        return Err("Measure-Object unsupported arg".into());
    }

    let items = normalize_pipeline_input(ctx.input);

    // TextMeasureInfo mode (`-Line`, `-Word`, `-Character`)
    if do_line || do_word || do_char {
        let mut lines_count: i64 = 0;
        let mut words_count: i64 = 0;
        let mut chars_count: i64 = 0;
        for item in &items {
            let text = match &prop {
                Some(p) => item.get_property(p).to_ps_string(),
                None => item.to_ps_string(),
            };
            lines_count += if text.is_empty() {
                1
            } else {
                text.lines().count() as i64
            };
            words_count += text.split_whitespace().count() as i64;
            chars_count += text.chars().count() as i64;
        }
        let obj = Value::Object(vec![
            (
                "Lines".into(),
                if do_line { Value::Int(lines_count) } else { Value::Null },
            ),
            (
                "Words".into(),
                if do_word { Value::Int(words_count) } else { Value::Null },
            ),
            (
                "Characters".into(),
                if do_char { Value::Int(chars_count) } else { Value::Null },
            ),
            (
                "Property".into(),
                prop.map(Value::String).unwrap_or(Value::Null),
            ),
        ]);
        return Ok(BuiltinResult::values(vec![obj]));
    }

    // GenericMeasureInfo mode (exact 7-property layout matching pwsh 7.7.1)
    let mut count: i64 = 0;
    let mut sum: f64 = 0.0;
    let mut min_val: Option<f64> = None;
    let mut max_val: Option<f64> = None;
    let mut num_count: i64 = 0;

    for item in &items {
        let target = match &prop {
            Some(p) => item.get_property(p),
            None => item.clone(),
        };
        if prop.is_some() && target.is_null() {
            continue;
        }
        count += 1;
        if do_sum || do_avg || do_min || do_max {
            if let Some(f) = target.to_f64() {
                num_count += 1;
                sum += f;
                min_val = Some(match min_val {
                    Some(m) => m.min(f),
                    None => f,
                });
                max_val = Some(match max_val {
                    Some(m) => m.max(f),
                    None => f,
                });
            }
        }
    }

    let obj = Value::Object(vec![
        ("Count".into(), Value::Int(count)),
        (
            "Average".into(),
            if do_avg && num_count > 0 {
                Value::Float(sum / num_count as f64)
            } else {
                Value::Null
            },
        ),
        (
            "Sum".into(),
            if do_sum { Value::Float(sum) } else { Value::Null },
        ),
        (
            "Maximum".into(),
            if do_max {
                max_val.map(Value::Float).unwrap_or(Value::Null)
            } else {
                Value::Null
            },
        ),
        (
            "Minimum".into(),
            if do_min {
                min_val.map(Value::Float).unwrap_or(Value::Null)
            } else {
                Value::Null
            },
        ),
        ("StandardDeviation".into(), Value::Null),
        (
            "Property".into(),
            prop.map(Value::String).unwrap_or(Value::Null),
        ),
    ]);

    Ok(BuiltinResult::values(vec![obj]))
}
