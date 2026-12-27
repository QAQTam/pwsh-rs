use std::collections::HashSet;

use crate::ast::Script;
use crate::style;
use crate::value::{FsEntry, Value};

use super::{
    BuiltinContext, BuiltinKind, BuiltinResult, EvalArg, ScriptBlockRunner, eol, is_param,
    normalize_pipeline_input, resolve_flag, wildcard_match,
};

pub fn preflight(kind: BuiltinKind, raw_args: &[Option<String>]) -> Result<(), String> {
    match kind {
        BuiltinKind::FormatTable => {
            const SWITCHES: &[&str] = &["-autosize", "-wrap", "-hidetableheaders", "-force", "-expand"];
            const VALUES: &[&str] = &["-property", "-inputobject", "-groupby", "-view"];
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if resolve_flag(a, SWITCHES).is_some() {
                            i += 1;
                            continue;
                        }
                        if resolve_flag(a, VALUES).is_some() {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Format-Table parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::FormatList => {
            const SWITCHES: &[&str] = &["-force"];
            const VALUES: &[&str] = &["-property", "-inputobject", "-groupby", "-view", "-expand"];
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if resolve_flag(a, SWITCHES).is_some() {
                            i += 1;
                            continue;
                        }
                        if resolve_flag(a, VALUES).is_some() {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Format-List parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::GetMember => {
            const SWITCHES: &[&str] = &["-static", "-force"];
            const VALUES: &[&str] = &["-inputobject", "-name", "-membertype", "-view"];
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if resolve_flag(a, SWITCHES).is_some() {
                            i += 1;
                            continue;
                        }
                        if resolve_flag(a, VALUES).is_some() {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Get-Member parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::CompareObject => {
            const SWITCHES: &[&str] = &[
                "-includeequal",
                "-excludedifferent",
                "-casesensitive",
                "-passthru",
            ];
            const VALUES: &[&str] = &[
                "-referenceobject",
                "-differenceobject",
                "-property",
                "-syncwindow",
                "-culture",
            ];
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if resolve_flag(a, SWITCHES).is_some() {
                            i += 1;
                            continue;
                        }
                        if resolve_flag(a, VALUES).is_some() {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Compare-Object parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::GetUnique => {
            const SWITCHES: &[&str] = &["-asstring", "-ontype", "-casesensitive"];
            const VALUES: &[&str] = &["-inputobject"];
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if resolve_flag(a, SWITCHES).is_some() {
                            i += 1;
                            continue;
                        }
                        if resolve_flag(a, VALUES).is_some() {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Get-Unique parameter '{}'", a));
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
        BuiltinKind::FormatTable => run_format_table(args, ctx, runner),
        BuiltinKind::FormatList => run_format_list(args, ctx, runner),
        BuiltinKind::GetMember => run_get_member(args, ctx),
        BuiltinKind::CompareObject => run_compare_object(args, ctx),
        BuiltinKind::GetUnique => run_get_unique(args, ctx),
        _ => unreachable!(),
    }
}

enum PropSpec {
    Name(String),
    Calculated { name: String, expr: Script },
}

fn parse_prop_specs(arg: &EvalArg) -> Result<Vec<PropSpec>, String> {
    let mut out = Vec::new();
    match arg {
        EvalArg::Value(Value::Array(items)) => {
            for item in items {
                out.push(value_to_prop_spec(item)?);
            }
        }
        EvalArg::Value(v) => out.push(value_to_prop_spec(v)?),
        EvalArg::List(vals) => {
            for v in vals {
                out.push(value_to_prop_spec(v)?);
            }
        }
        EvalArg::ScriptBlock(sb) => {
            out.push(PropSpec::Calculated {
                name: "Value".into(),
                expr: sb.clone(),
            });
        }
    }
    Ok(out)
}

fn value_to_prop_spec(v: &Value) -> Result<PropSpec, String> {
    match v {
        Value::Hashtable(entries) | Value::Object(entries) => {
            let mut name: Option<String> = None;
            let mut expr: Option<Script> = None;
            for (k, val) in entries {
                let kl = k.to_ascii_lowercase();
                if matches!(kl.as_str(), "name" | "n" | "label" | "l") {
                    name = Some(val.to_ps_string());
                } else if matches!(kl.as_str(), "expression" | "e") {
                    if let Value::ScriptBlock(sb) = val {
                        expr = Some(sb.clone());
                    }
                }
            }
            match (name, expr) {
                (Some(n), Some(e)) => Ok(PropSpec::Calculated { name: n, expr: e }),
                (Some(n), None) => Ok(PropSpec::Name(n)),
                _ => Err("invalid calculated property hashtable".into()),
            }
        }
        Value::ScriptBlock(sb) => Ok(PropSpec::Calculated {
            name: "Expression".into(),
            expr: sb.clone(),
        }),
        other => Ok(PropSpec::Name(other.to_ps_string())),
    }
}

fn all_property_pairs(v: &Value) -> Vec<(String, Value)> {
    match v {
        Value::Object(entries) | Value::Hashtable(entries) => entries.clone(),
        Value::FsEntry(e) => fs_entry_properties(e),
        Value::PathInfo(p) => vec![("Path".into(), Value::String(p.clone()))],
        Value::MatchInfo(m) => vec![
            (
                "Path".into(),
                Value::String(m.path.clone().unwrap_or_else(|| "InputStream".into())),
            ),
            ("LineNumber".into(), Value::Int(m.line_number as i64)),
            ("Line".into(), Value::String(m.line.clone())),
        ],
        other => vec![("Value".into(), other.clone())],
    }
}

fn fs_entry_properties(e: &FsEntry) -> Vec<(String, Value)> {
    let mode = crate::platform::format_pwsh_mode(&e.path);
    vec![
        ("Mode".into(), Value::String(mode)),
        (
            "LastWriteTime".into(),
            Value::String(crate::platform::format_pwsh_last_write_time(e.mtime)),
        ),
        (
            "Length".into(),
            if e.is_dir {
                Value::Null
            } else {
                Value::Int(e.len as i64)
            },
        ),
        ("Name".into(), Value::String(e.file_name.clone())),
        (
            "FullName".into(),
            Value::String(e.path.to_string_lossy().into_owned()),
        ),
        ("PSIsContainer".into(), Value::Bool(e.is_dir)),
    ]
}

fn default_table_columns(v: &Value) -> Vec<String> {
    match v {
        Value::FsEntry(_) => vec![
            "Mode".into(),
            "LastWriteTime".into(),
            "Length".into(),
            "Name".into(),
        ],
        Value::Object(entries) | Value::Hashtable(entries) => {
            entries.iter().map(|(k, _)| k.clone()).collect()
        }
        Value::PathInfo(_) => vec!["Path".into()],
        Value::MatchInfo(_) => vec!["Path".into(), "LineNumber".into(), "Line".into()],
        _ => vec![],
    }
}

fn eval_props_for_item(
    item: &Value,
    specs: &[PropSpec],
    runner: &mut dyn ScriptBlockRunner,
) -> Result<Vec<(String, String)>, String> {
    if specs.is_empty() {
        let cols = default_table_columns(item);
        if cols.is_empty() {
            return Ok(vec![(String::new(), item.to_ps_string())]);
        }
        return Ok(cols
            .into_iter()
            .map(|c| {
                let val = item.get_property(&c);
                (c, val.to_ps_string())
            })
            .collect());
    }

    let mut out = Vec::new();
    for spec in specs {
        match spec {
            PropSpec::Name(n) if n == "*" => {
                for (k, val) in all_property_pairs(item) {
                    out.push((k, val.to_ps_string()));
                }
            }
            PropSpec::Name(n) if n.contains('*') || n.contains('?') => {
                for (k, val) in all_property_pairs(item) {
                    if wildcard_match(n, &k) {
                        out.push((k, val.to_ps_string()));
                    }
                }
            }
            PropSpec::Name(n) => {
                let val = item.get_property(n);
                out.push((n.clone(), val.to_ps_string()));
            }
            PropSpec::Calculated { name, expr } => {
                let res = runner.eval_block_with_item(expr, item)?;
                let text = match res.len() {
                    0 => String::new(),
                    1 => res[0].to_ps_string(),
                    _ => res
                        .iter()
                        .map(|x| x.to_ps_string())
                        .collect::<Vec<_>>()
                        .join(" "),
                };
                out.push((name.clone(), text));
            }
        }
    }
    Ok(out)
}

fn run_format_table(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
    runner: &mut dyn ScriptBlockRunner,
) -> Result<BuiltinResult, String> {
    const SWITCHES: &[&str] = &["-autosize", "-wrap", "-hidetableheaders", "-force", "-expand"];
    const VALUES: &[&str] = &["-property", "-inputobject", "-groupby", "-view"];

    let mut hide_headers = false;
    let mut specs: Vec<PropSpec> = Vec::new();
    let mut explicit_input: Option<Vec<Value>> = None;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if s.starts_with('-') {
                if let Some(sw) = resolve_flag(&s, SWITCHES) {
                    if sw == "-hidetableheaders" {
                        hide_headers = true;
                    }
                    i += 1;
                    continue;
                }
                if let Some(vf) = resolve_flag(&s, VALUES) {
                    if i + 1 < args.len() {
                        match vf {
                            "-property" => specs.extend(parse_prop_specs(&args[i + 1])?),
                            "-inputobject" => {
                                explicit_input = Some(eval_arg_to_values(&args[i + 1]));
                            }
                            _ => {}
                        }
                        i += 2;
                        continue;
                    }
                }
            }
        }
        specs.extend(parse_prop_specs(&args[i])?);
        i += 1;
    }

    let items = explicit_input.unwrap_or_else(|| normalize_pipeline_input(ctx.input));
    if items.is_empty() {
        return Ok(BuiltinResult::empty(true));
    }

    // Plain scalars without explicit -Property just print as strings
    if specs.is_empty()
        && items.iter().all(|v| {
            matches!(
                v,
                Value::String(_) | Value::Int(_) | Value::Float(_) | Value::Bool(_)
            )
        })
    {
        return Ok(BuiltinResult::values(
            items.into_iter().map(|v| Value::String(v.to_ps_string())).collect(),
        ));
    }

    let mut rows: Vec<Vec<(String, String)>> = Vec::with_capacity(items.len());
    for item in &items {
        rows.push(eval_props_for_item(item, &specs, runner)?);
    }

    let headers: Vec<String> = rows
        .first()
        .map(|r| r.iter().map(|(k, _)| k.clone()).collect())
        .unwrap_or_default();
    if headers.is_empty() {
        return Ok(BuiltinResult::empty(true));
    }

    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in &rows {
        for (idx, (_, val)) in row.iter().enumerate() {
            if idx < widths.len() {
                widths[idx] = widths[idx].max(val.chars().count());
            }
        }
    }

    let color = style::stdout_color_enabled();
    let mut lines: Vec<Value> = Vec::new();

    if !hide_headers {
        let mut h_line = String::new();
        let mut d_line = String::new();
        for (idx, h) in headers.iter().enumerate() {
            if idx > 0 {
                h_line.push(' ');
                d_line.push(' ');
            }
            let w = widths[idx];
            if idx + 1 == headers.len() {
                h_line.push_str(h);
                d_line.push_str(&"-".repeat(h.chars().count().max(1)));
            } else {
                h_line.push_str(&format!("{:<width$}", h, width = w));
                let dashes = "-".repeat(h.chars().count().max(1));
                d_line.push_str(&format!("{:<width$}", dashes, width = w));
            }
        }
        lines.push(Value::String(style::paint(&h_line, style::TABLE_HEADER, color)));
        lines.push(Value::String(style::paint(&d_line, style::TABLE_HEADER, color)));
    }

    for row in &rows {
        let mut line = String::new();
        for (idx, (_, val)) in row.iter().enumerate() {
            if idx > 0 {
                line.push(' ');
            }
            let w = widths.get(idx).copied().unwrap_or(0);
            if idx + 1 == row.len() {
                line.push_str(val);
            } else {
                line.push_str(&format!("{:<width$}", val, width = w));
            }
        }
        lines.push(Value::String(line));
    }

    Ok(BuiltinResult::values(lines))
}

fn run_format_list(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
    runner: &mut dyn ScriptBlockRunner,
) -> Result<BuiltinResult, String> {
    const SWITCHES: &[&str] = &["-force"];
    const VALUES: &[&str] = &["-property", "-inputobject", "-groupby", "-view", "-expand"];

    let mut specs: Vec<PropSpec> = Vec::new();
    let mut explicit_input: Option<Vec<Value>> = None;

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
                            "-property" => specs.extend(parse_prop_specs(&args[i + 1])?),
                            "-inputobject" => {
                                explicit_input = Some(eval_arg_to_values(&args[i + 1]));
                            }
                            _ => {}
                        }
                        i += 2;
                        continue;
                    }
                }
            }
        }
        specs.extend(parse_prop_specs(&args[i])?);
        i += 1;
    }

    let items = explicit_input.unwrap_or_else(|| normalize_pipeline_input(ctx.input));
    if items.is_empty() {
        return Ok(BuiltinResult::empty(true));
    }

    let color = style::stdout_color_enabled();
    let mut out: Vec<Value> = Vec::new();

    for (item_idx, item) in items.iter().enumerate() {
        if item_idx > 0 {
            out.push(Value::String(String::new()));
        }
        let pairs = if specs.is_empty() {
            all_property_pairs(item)
                .into_iter()
                .map(|(k, v)| (k, v.to_ps_string()))
                .collect()
        } else {
            eval_props_for_item(item, &specs, runner)?
        };
        let key_width = pairs
            .iter()
            .map(|(k, _)| k.chars().count())
            .max()
            .unwrap_or(0);
        for (k, v) in pairs {
            let padded = format!("{:<width$}", k, width = key_width);
            let line = format!(
                "{} : {}",
                style::paint(&padded, style::FORMAT_ACCENT, color),
                v
            );
            out.push(Value::String(line));
        }
    }

    Ok(BuiltinResult::values(out))
}

fn run_get_member(args: &[EvalArg], ctx: &mut BuiltinContext<'_>) -> Result<BuiltinResult, String> {
    const SWITCHES: &[&str] = &["-static", "-force"];
    const VALUES: &[&str] = &["-inputobject", "-name", "-membertype", "-view"];

    let mut name_filter: Option<String> = None;
    let mut member_type_filter: Option<String> = None;
    let mut explicit_input: Option<Vec<Value>> = None;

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
                            "-inputobject" => {
                                explicit_input = Some(eval_arg_to_values(&args[i + 1]));
                            }
                            "-name" => name_filter = args[i + 1].as_str(),
                            "-membertype" => member_type_filter = args[i + 1].as_str(),
                            _ => {}
                        }
                        i += 2;
                        continue;
                    }
                }
            } else if name_filter.is_none() {
                name_filter = Some(s);
                i += 1;
                continue;
            }
        }
        i += 1;
    }

    let items = explicit_input.unwrap_or_else(|| normalize_pipeline_input(ctx.input));
    if items.is_empty() {
        return Ok(BuiltinResult::error(format!(
            "Get-Member: You must specify an object for the Get-Member cmdlet.{}",
            eol()
        )));
    }

    let mut seen_types: HashSet<String> = HashSet::new();
    let mut out: Vec<Value> = Vec::new();

    for item in &items {
        let type_name = ps_type_name(item);
        if !seen_types.insert(type_name.clone()) {
            continue;
        }
        let mut members: Vec<(&str, String, String)> = Vec::new();
        match item {
            Value::Object(entries) => {
                for (k, v) in entries {
                    members.push((
                        "NoteProperty",
                        k.clone(),
                        format!("{} {}={}", ps_short_type(v), k, v.to_ps_string()),
                    ));
                }
                members.push(("Method", "ToString".into(), "string ToString()".into()));
            }
            Value::Hashtable(entries) => {
                members.push(("Property", "Count".into(), "int Count {get;}".into()));
                members.push(("Property", "Keys".into(), "ICollection Keys {get;}".into()));
                members.push(("Property", "Values".into(), "ICollection Values {get;}".into()));
                members.push(("Method", "ContainsKey".into(), "bool ContainsKey(object key)".into()));
                members.push(("Method", "Clone".into(), "object Clone()".into()));
                members.push(("Method", "ToString".into(), "string ToString()".into()));
                for (k, _) in entries {
                    members.push(("NoteProperty", k.clone(), format!("object {}", k)));
                }
            }
            Value::FsEntry(e) => {
                for (k, v) in fs_entry_properties(e) {
                    members.push(("Property", k.clone(), format!("{} {} {{get;}}", ps_short_type(&v), k)));
                }
                members.push(("Property", "Extension".into(), "string Extension {get;}".into()));
                members.push(("Property", "BaseName".into(), "string BaseName {get;}".into()));
                members.push(("Property", "DirectoryName".into(), "string DirectoryName {get;}".into()));
                members.push(("Property", "Exists".into(), "bool Exists {get;}".into()));
                members.push(("Method", "ToString".into(), "string ToString()".into()));
            }
            Value::String(_) => {
                members.push(("Property", "Length".into(), "int Length {get;}".into()));
                for (m, def) in [
                    ("Contains", "bool Contains(string value)"),
                    ("EndsWith", "bool EndsWith(string value)"),
                    ("IndexOf", "int IndexOf(string value)"),
                    ("Replace", "string Replace(string oldValue, string newValue)"),
                    ("Split", "string[] Split(string separator)"),
                    ("StartsWith", "bool StartsWith(string value)"),
                    ("Substring", "string Substring(int startIndex, int length)"),
                    ("ToLower", "string ToLower()"),
                    ("ToUpper", "string ToUpper()"),
                    ("Trim", "string Trim()"),
                    ("TrimStart", "string TrimStart()"),
                    ("TrimEnd", "string TrimEnd()"),
                    ("ToString", "string ToString()"),
                ] {
                    members.push(("Method", m.into(), def.into()));
                }
            }
            Value::Array(_) => {
                members.push(("Property", "Count".into(), "int Count {get;}".into()));
                members.push(("Property", "Length".into(), "int Length {get;}".into()));
                members.push(("Method", "ToString".into(), "string ToString()".into()));
            }
            Value::MatchInfo(_) => {
                members.push(("Property", "Path".into(), "string Path {get;}".into()));
                members.push(("Property", "LineNumber".into(), "int LineNumber {get;}".into()));
                members.push(("Property", "Line".into(), "string Line {get;}".into()));
                members.push(("Property", "Filename".into(), "string Filename {get;}".into()));
                members.push(("Property", "Context".into(), "MatchInfoContext Context {get;}".into()));
                members.push(("Method", "ToString".into(), "string ToString()".into()));
            }
            _ => {
                members.push(("Method", "ToString".into(), "string ToString()".into()));
                members.push(("Method", "GetType".into(), "type GetType()".into()));
            }
        }

        members.sort_by(|a, b| a.1.to_ascii_lowercase().cmp(&b.1.to_ascii_lowercase()));

        for (mt, name, def) in members {
            if let Some(ref pat) = name_filter {
                if !wildcard_match(pat, &name) {
                    continue;
                }
            }
            if let Some(ref mtf) = member_type_filter {
                let ml = mtf.to_ascii_lowercase();
                if ml != "all" && !ml.contains(&mt.to_ascii_lowercase()) && !mt.eq_ignore_ascii_case(&ml) {
                    if !(ml == "properties" && mt.ends_with("Property"))
                        && !(ml == "methods" && mt == "Method")
                    {
                        continue;
                    }
                }
            }
            out.push(Value::Object(vec![
                ("TypeName".into(), Value::String(type_name.clone())),
                ("Name".into(), Value::String(name)),
                ("MemberType".into(), Value::String(mt.into())),
                ("Definition".into(), Value::String(def)),
            ]));
        }
    }

    Ok(BuiltinResult::values(out))
}

fn ps_type_name(v: &Value) -> String {
    match v {
        Value::Null => "System.Object".into(),
        Value::Bool(_) => "System.Boolean".into(),
        Value::Int(_) => "System.Int64".into(),
        Value::Float(_) => "System.Double".into(),
        Value::String(_) => "System.String".into(),
        Value::Array(_) => "System.Object[]".into(),
        Value::Object(_) => "System.Management.Automation.PSCustomObject".into(),
        Value::Hashtable(_) => "System.Collections.Hashtable".into(),
        Value::FsEntry(e) => {
            if e.is_dir {
                "System.IO.DirectoryInfo".into()
            } else {
                "System.IO.FileInfo".into()
            }
        }
        Value::PathInfo(_) => "System.Management.Automation.PathInfo".into(),
        Value::MatchInfo(_) => "Microsoft.PowerShell.Commands.MatchInfo".into(),
        Value::ScriptBlock(_) => "System.Management.Automation.ScriptBlock".into(),
        Value::Type(_) => "System.RuntimeType".into(),
        Value::DotNetObj(o) => o
            .try_lock()
            .map(|g| g.type_name().to_string())
            .unwrap_or_else(|_| "System.Object".into()),
        Value::RawBytes(_) => "System.Byte[]".into(),
    }
}

fn ps_short_type(v: &Value) -> &'static str {
    match v {
        Value::Null => "object",
        Value::Bool(_) => "bool",
        Value::Int(_) => "long",
        Value::Float(_) => "double",
        Value::String(_) => "string",
        Value::Array(_) => "object[]",
        Value::Object(_) => "PSCustomObject",
        Value::Hashtable(_) => "hashtable",
        Value::FsEntry(_) => "FileSystemInfo",
        Value::PathInfo(_) => "PathInfo",
        Value::MatchInfo(_) => "MatchInfo",
        Value::ScriptBlock(_) => "scriptblock",
        Value::Type(_) => "type",
        Value::DotNetObj(_) => "object",
        Value::RawBytes(_) => "byte[]",
    }
}

fn run_compare_object(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    const SWITCHES: &[&str] = &[
        "-includeequal",
        "-excludedifferent",
        "-casesensitive",
        "-passthru",
    ];
    const VALUES: &[&str] = &[
        "-referenceobject",
        "-differenceobject",
        "-property",
        "-syncwindow",
        "-culture",
    ];

    let mut ref_objs: Option<Vec<Value>> = None;
    let mut diff_objs: Option<Vec<Value>> = None;
    let mut props: Vec<String> = Vec::new();
    let mut include_equal = false;
    let mut exclude_different = false;
    let mut case_sensitive = false;
    let mut pass_thru = false;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if s.starts_with('-') {
                if let Some(sw) = resolve_flag(&s, SWITCHES) {
                    match sw {
                        "-includeequal" => include_equal = true,
                        "-excludedifferent" => exclude_different = true,
                        "-casesensitive" => case_sensitive = true,
                        "-passthru" => pass_thru = true,
                        _ => {}
                    }
                    i += 1;
                    continue;
                }
                if let Some(vf) = resolve_flag(&s, VALUES) {
                    if i + 1 < args.len() {
                        match vf {
                            "-referenceobject" => {
                                ref_objs = Some(eval_arg_to_values(&args[i + 1]));
                            }
                            "-differenceobject" => {
                                diff_objs = Some(eval_arg_to_values(&args[i + 1]));
                            }
                            "-property" => {
                                if let Some(list) = args[i + 1].as_str_list() {
                                    props.extend(list);
                                }
                            }
                            _ => {}
                        }
                        i += 2;
                        continue;
                    }
                }
            }
        }
        if ref_objs.is_none() {
            ref_objs = Some(eval_arg_to_values(&args[i]));
        } else if diff_objs.is_none() {
            diff_objs = Some(eval_arg_to_values(&args[i]));
        }
        i += 1;
    }

    let left = ref_objs.unwrap_or_else(|| normalize_pipeline_input(ctx.input));
    let right = diff_objs.unwrap_or_default();

    let key_of = |v: &Value| -> String {
        let raw = if props.is_empty() {
            v.to_ps_string()
        } else {
            props
                .iter()
                .map(|p| v.get_property(p).to_ps_string())
                .collect::<Vec<_>>()
                .join("\x1f")
        };
        if case_sensitive {
            raw
        } else {
            raw.to_ascii_lowercase()
        }
    };

    let mut right_used = vec![false; right.len()];
    let mut out = Vec::new();

    for l in &left {
        let lk = key_of(l);
        if let Some(pos) = right
            .iter()
            .enumerate()
            .position(|(idx, r)| !right_used[idx] && key_of(r) == lk)
        {
            right_used[pos] = true;
            if include_equal {
                out.push(make_compare_item(l, "==", &props, pass_thru));
            }
        } else if !exclude_different {
            out.push(make_compare_item(l, "<=", &props, pass_thru));
        }
    }

    if !exclude_different {
        for (idx, r) in right.iter().enumerate() {
            if !right_used[idx] {
                out.push(make_compare_item(r, "=>", &props, pass_thru));
            }
        }
    }

    Ok(BuiltinResult::values(out))
}

fn make_compare_item(val: &Value, indicator: &str, props: &[String], pass_thru: bool) -> Value {
    if pass_thru {
        return val.clone();
    }
    if props.is_empty() {
        Value::Object(vec![
            ("InputObject".into(), val.clone()),
            ("SideIndicator".into(), Value::String(indicator.into())),
        ])
    } else {
        let mut fields: Vec<(String, Value)> = props
            .iter()
            .map(|p| (p.clone(), val.get_property(p)))
            .collect();
        fields.push(("SideIndicator".into(), Value::String(indicator.into())));
        Value::Object(fields)
    }
}

fn run_get_unique(args: &[EvalArg], ctx: &mut BuiltinContext<'_>) -> Result<BuiltinResult, String> {
    let mut as_string = false;
    let mut on_type = false;
    let mut case_sensitive = false;
    let mut explicit_input: Option<Vec<Value>> = None;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-asstring"]) {
                as_string = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-ontype"]) {
                on_type = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-casesensitive"]) {
                case_sensitive = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-inputobject"]) && i + 1 < args.len() {
                explicit_input = Some(eval_arg_to_values(&args[i + 1]));
                i += 2;
                continue;
            }
        }
        i += 1;
    }

    let items = explicit_input.unwrap_or_else(|| normalize_pipeline_input(ctx.input));
    let mut out: Vec<Value> = Vec::new();
    let mut last_key: Option<String> = None;

    for item in items {
        let key = if on_type {
            ps_type_name(&item)
        } else {
            let s = item.to_ps_string();
            if case_sensitive || as_string {
                s
            } else {
                s.to_ascii_lowercase()
            }
        };
        if last_key.as_deref() != Some(key.as_str()) {
            last_key = Some(key);
            out.push(item);
        }
    }

    Ok(BuiltinResult::values(out))
}

fn eval_arg_to_values(arg: &EvalArg) -> Vec<Value> {
    match arg {
        EvalArg::Value(Value::Array(items)) => items.clone(),
        EvalArg::Value(v) => vec![v.clone()],
        EvalArg::List(vals) => vals.clone(),
        EvalArg::ScriptBlock(sb) => vec![Value::ScriptBlock(sb.clone())],
    }
}
