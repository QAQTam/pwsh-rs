use std::fs::{self, OpenOptions};
use std::io::Write;

use crate::i18n;
use crate::output::render_values_standalone;
use crate::value::Value;

use super::{
    BuiltinContext, BuiltinKind, BuiltinResult, EvalArg, eol, expand_wildcard_paths,
    flatten_eval_strings, has_wildcard, input_to_lines, is_param, resolve_flag, resolve_path,
};

pub fn run(
    kind: BuiltinKind,
    eval_args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let eol = eol();
    let args = flatten_eval_strings(eval_args)?;

    match kind {
        BuiltinKind::GetContent => {
            let mut paths: Vec<(String, bool)> = Vec::new();
            let mut raw = false;
            let mut as_byte_stream = false;
            let mut head: Option<usize> = None;
            let mut tail: Option<usize> = None;
            let mut encoding: Option<TextEncoding> = None;

            let mut i = 0;
            while i < eval_args.len() {
                if let Some(a) = eval_args[i].as_str() {
                    if is_param(&a, &["-raw"]) {
                        raw = true;
                        i += 1;
                        continue;
                    }
                    if is_param(&a, &["-asbytestream"]) {
                        as_byte_stream = true;
                        i += 1;
                        continue;
                    }
                    if is_param(&a, &["-path"]) && i + 1 < eval_args.len() {
                        if let Some(list) = eval_args[i + 1].as_str_list() {
                            paths.extend(list.into_iter().map(|p| (p, false)));
                        }
                        i += 2;
                        continue;
                    }
                    if is_param(&a, &["-literalpath"]) && i + 1 < eval_args.len() {
                        if let Some(list) = eval_args[i + 1].as_str_list() {
                            paths.extend(list.into_iter().map(|p| (p, true)));
                        }
                        i += 2;
                        continue;
                    }
                    if is_param(&a, &["-encoding"]) && i + 1 < eval_args.len() {
                        let enc = eval_args[i + 1].as_str().unwrap_or_default();
                        encoding = Some(TextEncoding::parse(&enc)?);
                        i += 2;
                        continue;
                    }
                    if is_param(&a, &["-totalcount", "-head", "-first"]) && i + 1 < eval_args.len()
                    {
                        let raw_n = eval_args[i + 1].as_str().unwrap_or_default();
                        let n = raw_n
                            .parse::<isize>()
                            .map_err(|_| format!("invalid TotalCount '{}'", raw_n))?;
                        if n < 0 {
                            return Err("negative TotalCount".into());
                        }
                        head = Some(n as usize);
                        i += 2;
                        continue;
                    }
                    if is_param(&a, &["-tail", "-last"]) && i + 1 < eval_args.len() {
                        let raw_n = eval_args[i + 1].as_str().unwrap_or_default();
                        let n = raw_n
                            .parse::<isize>()
                            .map_err(|_| format!("invalid Tail '{}'", raw_n))?;
                        if n < 0 {
                            return Err("negative Tail".into());
                        }
                        tail = Some(n as usize);
                        i += 2;
                        continue;
                    }
                    if a.starts_with('-') {
                        return Err(format!("Get-Content unsupported arg '{}'", a));
                    }
                }
                if let Some(list) = eval_args[i].as_str_list() {
                    paths.extend(list.into_iter().map(|p| (p, false)));
                    i += 1;
                } else {
                    return Err("Get-Content unsupported arg".into());
                }
            }

            if raw && (head.is_some() || tail.is_some()) {
                return Err("Get-Content -Raw combined with -TotalCount/-Tail".into());
            }
            if head.is_some() && tail.is_some() {
                return Err("Get-Content -TotalCount combined with -Tail".into());
            }
            if as_byte_stream && encoding.is_some() {
                return Err("Get-Content -AsByteStream cannot be combined with -Encoding".into());
            }

            if paths.is_empty() {
                return Err("Get-Content missing path".into());
            }
            let mut out = Vec::new();
            let mut stderr = String::new();
            let mut all_ok = true;
            for (p, is_literal) in paths {
                let targets = if !is_literal && has_wildcard(&p) {
                    let hits = expand_wildcard_paths(ctx.cwd, &p, true);
                    if hits.is_empty() {
                        all_ok = false;
                        stderr.push_str(&format!(
                            "{}{eol}",
                            i18n::err_path_not_found("Get-Content", &resolve_path(ctx.cwd, &p))
                        ));
                        continue;
                    }
                    hits
                } else {
                    vec![resolve_path(ctx.cwd, &p)]
                };
                for full in targets {
                    match fs::read(&full) {
                        Ok(bytes) => {
                            if as_byte_stream {
                                if raw {
                                    if !bytes.is_empty() {
                                        out.push(Value::RawBytes(bytes));
                                    }
                                    continue;
                                }
                                let selected: &[u8] = if let Some(h) = head {
                                    &bytes[..h.min(bytes.len())]
                                } else if let Some(t) = tail {
                                    let start = bytes.len().saturating_sub(t);
                                    &bytes[start..]
                                } else {
                                    &bytes[..]
                                };
                                out.extend(selected.iter().map(|&b| Value::Int(b as i64)));
                                continue;
                            }
                            let content = decode_text_bytes(&bytes, encoding);
                            if raw {
                                if !content.is_empty() {
                                    out.push(Value::String(content));
                                }
                            } else {
                                let lines: Vec<&str> = content.lines().collect();
                                let selected: &[&str] = if let Some(h) = head {
                                    &lines[..h.min(lines.len())]
                                } else if let Some(t) = tail {
                                    let start = lines.len().saturating_sub(t);
                                    &lines[start..]
                                } else {
                                    &lines[..]
                                };
                                out.extend(
                                    selected.iter().map(|l| Value::String((*l).to_string())),
                                );
                            }
                        }
                        Err(e) => {
                            all_ok = false;
                            stderr.push_str(&format!(
                                "{}{eol}",
                                i18n::err_cannot_read_file("Get-Content", &full, &e)
                            ));
                        }
                    }
                }
            }
            Ok(BuiltinResult {
                values: out,
                stderr: stderr.into_bytes(),
                success: all_ok,
            })
        }
        BuiltinKind::SetContent | BuiltinKind::AddContent => {
            let append = matches!(kind, BuiltinKind::AddContent);
            let mut path_arg: Option<String> = None;
            let mut value_lines: Option<Vec<String>> = None;
            let mut no_newline = false;
            let mut encoding = TextEncoding::Utf8;
            let extract_lines = |arg: &EvalArg| -> Vec<String> {
                match arg {
                    EvalArg::List(items) => items.iter().map(|v| v.to_ps_string()).collect(),
                    EvalArg::Value(Value::Array(items)) => {
                        items.iter().map(|v| v.to_ps_string()).collect()
                    }
                    EvalArg::Value(Value::Null) => Vec::new(),
                    other => other.as_str().into_iter().collect(),
                }
            };
            let mut i = 0;
            while i < eval_args.len() {
                if let Some(a) = eval_args[i].as_str() {
                    if is_param(&a, &["-nonewline"]) {
                        no_newline = true;
                        i += 1;
                        continue;
                    } else if is_param(&a, &["-path", "-literalpath"]) && i + 1 < eval_args.len() {
                        path_arg = eval_args[i + 1].as_str();
                        i += 2;
                        continue;
                    } else if is_param(&a, &["-value"]) && i + 1 < eval_args.len() {
                        value_lines = Some(extract_lines(&eval_args[i + 1]));
                        i += 2;
                        continue;
                    } else if is_param(&a, &["-encoding"]) && i + 1 < eval_args.len() {
                        if let Some(enc) = eval_args[i + 1].as_str() {
                            encoding = TextEncoding::parse(&enc)?;
                        }
                        i += 2;
                        continue;
                    } else if a.starts_with('-') {
                        return Err(format!("Content cmdlet unsupported arg '{}'", a));
                    }
                }
                if path_arg.is_none() {
                    path_arg = eval_args[i].as_str();
                } else if value_lines.is_none() {
                    value_lines = Some(extract_lines(&eval_args[i]));
                } else {
                    return Err("Content cmdlet too many positional args".into());
                }
                i += 1;
            }
            let Some(p) = path_arg else {
                return Err("Content cmdlet missing path".into());
            };
            let full = resolve_path(ctx.cwd, &p);
            let existing_nonempty =
                append && fs::metadata(&full).map(|m| m.len() > 0).unwrap_or(false);
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .append(append)
                .truncate(!append)
                .open(&full)
                .map_err(|e| format!("failed opening '{}': {}", full.display(), e))?;

            let mut text = String::new();
            if let Some(lines) = value_lines {
                if no_newline {
                    text.push_str(&lines.join(""));
                } else {
                    for line in lines {
                        text.push_str(&line);
                        text.push_str(eol);
                    }
                }
            } else if !ctx.input.is_empty() {
                let lines = input_to_lines(ctx.input);
                if no_newline {
                    text.push_str(&lines.join(""));
                } else {
                    for line in lines {
                        text.push_str(&line);
                        text.push_str(eol);
                    }
                }
            }

            let encoded = encode_text_bytes(&text, encoding, !existing_nonempty);
            file.write_all(&encoded).map_err(|e| e.to_string())?;

            Ok(BuiltinResult::empty(true))
        }
        BuiltinKind::ClearContent => {
            let mut path_arg: Option<String> = None;
            let mut i = 0;
            while i < args.len() {
                let a = &args[i];
                if is_param(a, &["-force"]) {
                    i += 1;
                } else if is_param(a, &["-path", "-literalpath"]) && i + 1 < args.len() {
                    path_arg = Some(args[i + 1].clone());
                    i += 2;
                } else if !a.starts_with('-') && path_arg.is_none() {
                    path_arg = Some(a.clone());
                    i += 1;
                } else {
                    return Err(format!("Clear-Content unsupported arg '{}'", a));
                }
            }
            let Some(p) = path_arg else {
                return Err("Clear-Content missing path".into());
            };
            let full = resolve_path(ctx.cwd, &p);
            if !full.exists() {
                return Ok(BuiltinResult::error(format!(
                    "{}{eol}",
                    i18n::err_path_not_found("Clear-Content", &full)
                )));
            }
            fs::write(&full, b"").map_err(|e| e.to_string())?;
            Ok(BuiltinResult::empty(true))
        }
        BuiltinKind::OutFile => {
            const SWITCHES: &[&str] = &["-append", "-noclobber", "-nonewline", "-force"];
            const VALUES: &[&str] = &[
                "-filepath",
                "-path",
                "-literalpath",
                "-encoding",
                "-inputobject",
                "-width",
            ];

            let mut path_arg: Option<String> = None;
            let mut append = false;
            let mut no_clobber = false;
            let mut no_newline = false;
            let mut encoding = TextEncoding::Utf8;
            let mut explicit_input: Option<Vec<Value>> = None;

            let mut i = 0;
            while i < eval_args.len() {
                if let Some(s) = eval_args[i].as_str() {
                    if s.starts_with('-') {
                        if let Some(sw) = resolve_flag(&s, SWITCHES) {
                            match sw {
                                "-append" => append = true,
                                "-noclobber" => no_clobber = true,
                                "-nonewline" => no_newline = true,
                                _ => {}
                            }
                            i += 1;
                            continue;
                        }
                        if let Some(vf) = resolve_flag(&s, VALUES) {
                            if i + 1 < eval_args.len() {
                                match vf {
                                    "-filepath" | "-path" | "-literalpath" => {
                                        path_arg = eval_args[i + 1].as_str();
                                    }
                                    "-encoding" => {
                                        if let Some(enc) = eval_args[i + 1].as_str() {
                                            encoding = TextEncoding::parse(&enc)?;
                                        }
                                    }
                                    "-inputobject" => {
                                        explicit_input = match &eval_args[i + 1] {
                                            EvalArg::Value(Value::Array(arr)) => Some(arr.clone()),
                                            EvalArg::Value(v) => Some(vec![v.clone()]),
                                            EvalArg::List(vals) => Some(vals.clone()),
                                            EvalArg::ScriptBlock(_) => None,
                                        };
                                    }
                                    _ => {}
                                }
                                i += 2;
                                continue;
                            }
                        }
                        return Err(format!("Out-File parameter '{}'", s));
                    }
                    if path_arg.is_none() {
                        path_arg = Some(s);
                        i += 1;
                        continue;
                    }
                }
                i += 1;
            }

            let raw_path = path_arg.ok_or("Out-File without -FilePath")?;
            let path = resolve_path(ctx.cwd, &raw_path);
            if no_clobber && path.exists() {
                return Ok(BuiltinResult::error(format!(
                    "Out-File: The file '{}' already exists.{}",
                    path.display(),
                    eol
                )));
            }

            let values = explicit_input.unwrap_or_else(|| ctx.input.to_vec());
            let mut text = String::from_utf8_lossy(&render_values_standalone(&values)).into_owned();
            if no_newline {
                if let Some(stripped) = text
                    .strip_suffix("\r\n")
                    .or_else(|| text.strip_suffix('\n'))
                {
                    text = stripped.to_string();
                }
            }

            let file_already_has_data = append && fs::metadata(&path).is_ok_and(|m| m.len() > 0);
            let encoded = encode_text_bytes(&text, encoding, !file_already_has_data);

            if append {
                let mut f = match OpenOptions::new().create(true).append(true).open(&path) {
                    Ok(f) => f,
                    Err(e) => return Ok(BuiltinResult::error(format!("Out-File: {e}{eol}"))),
                };
                if let Err(e) = f.write_all(&encoded) {
                    return Ok(BuiltinResult::error(format!("Out-File: {e}{eol}")));
                }
            } else if let Err(e) = fs::write(&path, &encoded) {
                return Ok(BuiltinResult::error(format!("Out-File: {e}{eol}")));
            }
            Ok(BuiltinResult::empty(true))
        }
        _ => unreachable!(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextEncoding {
    Utf8,
    Utf8Bom,
    Ascii,
    Utf16Le,
    Utf16Be,
    Latin1,
}

impl TextEncoding {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw
            .trim()
            .to_ascii_lowercase()
            .replace(['-', '_'], "")
            .as_str()
        {
            "utf8" | "utf8nobom" | "default" | "oem" => Ok(Self::Utf8),
            "utf8bom" => Ok(Self::Utf8Bom),
            "ascii" => Ok(Self::Ascii),
            "unicode" | "utf16" | "utf16le" => Ok(Self::Utf16Le),
            "bigendianunicode" | "utf16be" => Ok(Self::Utf16Be),
            "latin1" | "iso88591" => Ok(Self::Latin1),
            other => Err(format!("unsupported -Encoding '{}'", other)),
        }
    }
}

fn decode_text_bytes(bytes: &[u8], explicit: Option<TextEncoding>) -> String {
    let enc = match explicit {
        Some(e) => e,
        None => {
            if bytes.starts_with(&[0xFF, 0xFE]) {
                TextEncoding::Utf16Le
            } else if bytes.starts_with(&[0xFE, 0xFF]) {
                TextEncoding::Utf16Be
            } else {
                TextEncoding::Utf8
            }
        }
    };

    match enc {
        TextEncoding::Utf8 | TextEncoding::Utf8Bom => {
            let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
            String::from_utf8_lossy(slice).into_owned()
        }
        TextEncoding::Ascii => bytes
            .iter()
            .map(|&b| if b < 0x80 { b as char } else { '?' })
            .collect(),
        TextEncoding::Latin1 => bytes.iter().map(|&b| b as char).collect(),
        TextEncoding::Utf16Le => {
            let slice = bytes.strip_prefix(&[0xFF, 0xFE]).unwrap_or(bytes);
            let units: Vec<u16> = slice
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        }
        TextEncoding::Utf16Be => {
            let slice = bytes.strip_prefix(&[0xFE, 0xFF]).unwrap_or(bytes);
            let units: Vec<u16> = slice
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        }
    }
}

fn encode_text_bytes(text: &str, enc: TextEncoding, write_bom: bool) -> Vec<u8> {
    match enc {
        TextEncoding::Utf8 => text.as_bytes().to_vec(),
        TextEncoding::Utf8Bom => {
            let mut out = Vec::with_capacity(text.len() + 3);
            if write_bom {
                out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            }
            out.extend_from_slice(text.as_bytes());
            out
        }
        TextEncoding::Ascii => text
            .chars()
            .map(|c| if (c as u32) < 0x80 { c as u8 } else { b'?' })
            .collect(),
        TextEncoding::Latin1 => text
            .chars()
            .map(|c| if (c as u32) <= 0xFF { c as u8 } else { b'?' })
            .collect(),
        TextEncoding::Utf16Le => {
            let mut out = Vec::with_capacity(text.len() * 2 + 2);
            if write_bom {
                out.extend_from_slice(&[0xFF, 0xFE]);
            }
            for u in text.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
            out
        }
        TextEncoding::Utf16Be => {
            let mut out = Vec::with_capacity(text.len() * 2 + 2);
            if write_bom {
                out.extend_from_slice(&[0xFE, 0xFF]);
            }
            for u in text.encode_utf16() {
                out.extend_from_slice(&u.to_be_bytes());
            }
            out
        }
    }
}
