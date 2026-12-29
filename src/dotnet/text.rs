use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;

use crate::value::Value;

use super::io::{bytes_to_value, extract_bytes};
use super::{
    DotNetCtx, DotNetError, DotNetObject, DotNetRegistry, DotNetType, InvokeResult, wrap_obj,
};

pub fn make_utf8_encoding(emit_bom: bool) -> Value {
    wrap_obj(EncodingObj {
        kind: EncodingKind::Utf8 { emit_bom },
    })
}

pub fn register(reg: &mut DotNetRegistry) {
    reg.register(EncodingType);
    reg.register(Utf8EncodingType);
    reg.register(StringBuilderType);
    reg.register(ConvertType);
    reg.register(UriType);
}

// --- [System.Text.Encoding] & [System.Text.UTF8Encoding] ---

#[derive(Debug, Clone, Copy)]
enum EncodingKind {
    Utf8 { emit_bom: bool },
    Ascii,
    Utf16Le,
    Utf16Be,
    Utf32Le,
    Latin1,
}

#[derive(Debug)]
struct EncodingObj {
    kind: EncodingKind,
}

impl EncodingObj {
    fn encode(&self, s: &str) -> Vec<u8> {
        match self.kind {
            EncodingKind::Utf8 { .. } => s.as_bytes().to_vec(),
            EncodingKind::Ascii => s
                .chars()
                .map(|c| if (c as u32) < 0x80 { c as u8 } else { b'?' })
                .collect(),
            EncodingKind::Latin1 => s
                .chars()
                .map(|c| if (c as u32) <= 0xff { c as u8 } else { b'?' })
                .collect(),
            EncodingKind::Utf16Le => {
                let mut out = Vec::with_capacity(s.len() * 2);
                for u in s.encode_utf16() {
                    out.extend_from_slice(&u.to_le_bytes());
                }
                out
            }
            EncodingKind::Utf16Be => {
                let mut out = Vec::with_capacity(s.len() * 2);
                for u in s.encode_utf16() {
                    out.extend_from_slice(&u.to_be_bytes());
                }
                out
            }
            EncodingKind::Utf32Le => {
                let mut out = Vec::with_capacity(s.len() * 4);
                for c in s.chars() {
                    out.extend_from_slice(&(c as u32).to_le_bytes());
                }
                out
            }
        }
    }

    fn decode(&self, bytes: &[u8]) -> String {
        match self.kind {
            EncodingKind::Utf8 { .. } => String::from_utf8_lossy(bytes).into_owned(),
            EncodingKind::Ascii => bytes
                .iter()
                .map(|&b| if b < 0x80 { b as char } else { '?' })
                .collect(),
            EncodingKind::Latin1 => bytes.iter().map(|&b| b as char).collect(),
            EncodingKind::Utf16Le => {
                let units: Vec<u16> = bytes
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                String::from_utf16_lossy(&units)
            }
            EncodingKind::Utf16Be => {
                let units: Vec<u16> = bytes
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                String::from_utf16_lossy(&units)
            }
            EncodingKind::Utf32Le => bytes
                .chunks_exact(4)
                .map(|c| {
                    let cp = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
                    char::from_u32(cp).unwrap_or('\u{FFFD}')
                })
                .collect(),
        }
    }

    fn preamble(&self) -> &'static [u8] {
        match self.kind {
            EncodingKind::Utf8 { emit_bom: true } => &[0xEF, 0xBB, 0xBF],
            EncodingKind::Utf8 { emit_bom: false } => &[],
            EncodingKind::Utf16Le => &[0xFF, 0xFE],
            EncodingKind::Utf16Be => &[0xFE, 0xFF],
            EncodingKind::Utf32Le => &[0xFF, 0xFE, 0x00, 0x00],
            EncodingKind::Ascii | EncodingKind::Latin1 => &[],
        }
    }

    fn web_name(&self) -> &'static str {
        match self.kind {
            EncodingKind::Utf8 { .. } => "utf-8",
            EncodingKind::Ascii => "us-ascii",
            EncodingKind::Utf16Le => "utf-16",
            EncodingKind::Utf16Be => "utf-16BE",
            EncodingKind::Utf32Le => "utf-32",
            EncodingKind::Latin1 => "iso-8859-1",
        }
    }

    fn code_page(&self) -> i64 {
        match self.kind {
            EncodingKind::Utf8 { .. } => 65001,
            EncodingKind::Ascii => 20127,
            EncodingKind::Utf16Le => 1200,
            EncodingKind::Utf16Be => 1201,
            EncodingKind::Utf32Le => 12000,
            EncodingKind::Latin1 => 28591,
        }
    }

    fn encoding_name(&self) -> &'static str {
        match self.kind {
            EncodingKind::Utf8 { .. } => "Unicode (UTF-8)",
            EncodingKind::Ascii => "US-ASCII",
            EncodingKind::Utf16Le => "Unicode",
            EncodingKind::Utf16Be => "Unicode (Big-Endian)",
            EncodingKind::Utf32Le => "Unicode (UTF-32)",
            EncodingKind::Latin1 => "Western European (ISO)",
        }
    }
}

impl DotNetObject for EncodingObj {
    fn type_name(&self) -> &'static str {
        match self.kind {
            EncodingKind::Utf8 { .. } => "System.Text.UTF8Encoding",
            EncodingKind::Ascii => "System.Text.ASCIIEncoding",
            EncodingKind::Utf16Le | EncodingKind::Utf16Be => "System.Text.UnicodeEncoding",
            EncodingKind::Utf32Le => "System.Text.UTF32Encoding",
            EncodingKind::Latin1 => "System.Text.Latin1Encoding",
        }
    }

    fn to_ps_string(&self) -> String {
        self.type_name().to_string()
    }

    fn get_prop(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "bodyname" | "webname" | "headername" => Value::String(self.web_name().into()),
            "encodingname" => Value::String(self.encoding_name().into()),
            "codepage" => Value::Int(self.code_page()),
            "issinglebyte" => Value::Bool(matches!(
                self.kind,
                EncodingKind::Ascii | EncodingKind::Latin1
            )),
            _ => Value::Null,
        }
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<InvokeResult, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "getbytes" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                Ok(InvokeResult::Value(bytes_to_value(&self.encode(&s))))
            }
            "getstring" => {
                let bytes = match args.first() {
                    Some(v) => extract_bytes(v)?,
                    None => Vec::new(),
                };
                let slice = if args.len() >= 3 {
                    let idx = args[1].to_i64().unwrap_or(0).max(0) as usize;
                    let cnt = args[2].to_i64().unwrap_or(0).max(0) as usize;
                    let end = (idx + cnt).min(bytes.len());
                    &bytes[idx.min(bytes.len())..end]
                } else {
                    &bytes[..]
                };
                Ok(InvokeResult::Value(Value::String(self.decode(slice))))
            }
            "getpreamble" => Ok(InvokeResult::Value(bytes_to_value(self.preamble()))),
            "getbytecount" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                Ok(InvokeResult::Value(
                    Value::Int(self.encode(&s).len() as i64),
                ))
            }
            "tostring" => Ok(InvokeResult::Value(Value::String(self.to_ps_string()))),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.type_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn is_instance_of(&self, target_lower: &str) -> bool {
        target_lower == "encoding"
            || target_lower == "system.text.encoding"
            || target_lower == "text.encoding"
            || target_lower == self.type_name().to_ascii_lowercase()
            || target_lower == self.short_name().to_ascii_lowercase()
    }
}

struct EncodingType;

impl DotNetType for EncodingType {
    fn full_name(&self) -> &'static str {
        "System.Text.Encoding"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["text.encoding", "encoding"]
    }

    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        let kind = match prop.to_ascii_lowercase().as_str() {
            "utf8" => EncodingKind::Utf8 { emit_bom: true },
            "default" => EncodingKind::Utf8 { emit_bom: false },
            "ascii" => EncodingKind::Ascii,
            "unicode" => EncodingKind::Utf16Le,
            "bigendianunicode" => EncodingKind::Utf16Be,
            "utf32" => EncodingKind::Utf32Le,
            "latin1" => EncodingKind::Latin1,
            _ => {
                return Err(DotNetError::UnknownMember {
                    type_name: self.full_name().into(),
                    member: prop.into(),
                });
            }
        };
        Ok(wrap_obj(EncodingObj { kind }))
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        _ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        if method.eq_ignore_ascii_case("getencoding") {
            let name = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
            let kind = match name.trim().to_ascii_lowercase().as_str() {
                "utf-8" | "utf8" | "65001" => EncodingKind::Utf8 { emit_bom: true },
                "us-ascii" | "ascii" | "20127" => EncodingKind::Ascii,
                "utf-16" | "utf-16le" | "unicode" | "1200" => EncodingKind::Utf16Le,
                "utf-16be" | "1201" => EncodingKind::Utf16Be,
                "utf-32" | "12000" => EncodingKind::Utf32Le,
                "iso-8859-1" | "latin1" | "28591" => EncodingKind::Latin1,
                _ => {
                    return Err(DotNetError::arg(format!(
                        "'{}' is not a supported encoding name.",
                        name
                    )));
                }
            };
            return Ok(wrap_obj(EncodingObj { kind }));
        }
        Err(DotNetError::UnknownMember {
            type_name: self.full_name().into(),
            member: format!("{}()", method),
        })
    }
}

struct Utf8EncodingType;

impl DotNetType for Utf8EncodingType {
    fn full_name(&self) -> &'static str {
        "System.Text.UTF8Encoding"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["text.utf8encoding", "utf8encoding"]
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        let emit_bom = args.first().is_some_and(|v| v.is_truthy());
        Ok(wrap_obj(EncodingObj {
            kind: EncodingKind::Utf8 { emit_bom },
        }))
    }
}

// --- [System.Text.StringBuilder] ---

#[derive(Debug)]
struct StringBuilderObj {
    buf: String,
}

impl DotNetObject for StringBuilderObj {
    fn type_name(&self) -> &'static str {
        "System.Text.StringBuilder"
    }

    fn to_ps_string(&self) -> String {
        self.buf.clone()
    }

    fn get_prop(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "length" => Value::Int(self.buf.encode_utf16().count() as i64),
            "capacity" => Value::Int(self.buf.capacity() as i64),
            _ => Value::Null,
        }
    }

    fn set_prop(&mut self, prop: &str, val: Value) -> Result<(), DotNetError> {
        if prop.eq_ignore_ascii_case("length") {
            let target = val.to_i64().unwrap_or(0);
            if target < 0 {
                return Err(DotNetError::runtime(
                    "System.ArgumentOutOfRangeException",
                    "Length cannot be negative.",
                ));
            }
            let target = target as usize;
            let chars: Vec<char> = self.buf.chars().collect();
            if target < chars.len() {
                self.buf = chars[..target].iter().collect();
            } else if target > chars.len() {
                for _ in 0..(target - chars.len()) {
                    self.buf.push('\0');
                }
            }
            return Ok(());
        }
        Err(DotNetError::UnknownMember {
            type_name: self.type_name().into(),
            member: prop.into(),
        })
    }

    fn get_index(&self, idx: &Value) -> Value {
        let Some(i) = idx.to_i64() else {
            return Value::Null;
        };
        if i < 0 {
            return Value::Null;
        }
        self.buf
            .chars()
            .nth(i as usize)
            .map(|c| Value::String(c.to_string()))
            .unwrap_or(Value::Null)
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<InvokeResult, DotNetError> {
        let eol = if cfg!(windows) { "\r\n" } else { "\n" };
        match method.to_ascii_lowercase().as_str() {
            "append" => {
                for a in args {
                    self.buf.push_str(&a.to_ps_string());
                }
                Ok(InvokeResult::ReturnSelf)
            }
            "appendline" => {
                if let Some(a) = args.first() {
                    self.buf.push_str(&a.to_ps_string());
                }
                self.buf.push_str(eol);
                Ok(InvokeResult::ReturnSelf)
            }
            "appendformat" => {
                let template = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let fmt_args = if args.len() > 1 { &args[1..] } else { &[] };
                let rendered = crate::methods::format_ps_string(&template, fmt_args)
                    .map_err(DotNetError::format)?;
                self.buf.push_str(&rendered);
                Ok(InvokeResult::ReturnSelf)
            }
            "insert" => {
                let idx = args.first().and_then(|v| v.to_i64()).unwrap_or(0);
                let text = args.get(1).map(|v| v.to_ps_string()).unwrap_or_default();
                let chars: Vec<char> = self.buf.chars().collect();
                if idx < 0 || (idx as usize) > chars.len() {
                    return Err(DotNetError::runtime(
                        "System.ArgumentOutOfRangeException",
                        "Index out of range.",
                    ));
                }
                let pos = idx as usize;
                let mut out: String = chars[..pos].iter().collect();
                out.push_str(&text);
                out.extend(&chars[pos..]);
                self.buf = out;
                Ok(InvokeResult::ReturnSelf)
            }
            "remove" => {
                let start = args.first().and_then(|v| v.to_i64()).unwrap_or(0);
                let len = args.get(1).and_then(|v| v.to_i64()).unwrap_or(0);
                let chars: Vec<char> = self.buf.chars().collect();
                if start < 0 || len < 0 || (start + len) as usize > chars.len() {
                    return Err(DotNetError::runtime(
                        "System.ArgumentOutOfRangeException",
                        "StartIndex/Length out of range.",
                    ));
                }
                let s = start as usize;
                let e = (start + len) as usize;
                let mut out: String = chars[..s].iter().collect();
                out.extend(&chars[e..]);
                self.buf = out;
                Ok(InvokeResult::ReturnSelf)
            }
            "replace" => {
                let old = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let new = args.get(1).map(|v| v.to_ps_string()).unwrap_or_default();
                if !old.is_empty() {
                    self.buf = self.buf.replace(&old, &new);
                }
                Ok(InvokeResult::ReturnSelf)
            }
            "clear" => {
                self.buf.clear();
                Ok(InvokeResult::ReturnSelf)
            }
            "tostring" => {
                if args.len() == 2 {
                    let start = args[0].to_i64().unwrap_or(0).max(0) as usize;
                    let len = args[1].to_i64().unwrap_or(0).max(0) as usize;
                    let sub: String = self.buf.chars().skip(start).take(len).collect();
                    Ok(InvokeResult::Value(Value::String(sub)))
                } else {
                    Ok(InvokeResult::Value(Value::String(self.buf.clone())))
                }
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.type_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

struct StringBuilderType;

impl DotNetType for StringBuilderType {
    fn full_name(&self) -> &'static str {
        "System.Text.StringBuilder"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["text.stringbuilder", "stringbuilder"]
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        let buf = match args.first() {
            None => String::new(),
            Some(Value::Int(cap)) => String::with_capacity((*cap).max(0) as usize),
            Some(v) => v.to_ps_string(),
        };
        Ok(wrap_obj(StringBuilderObj { buf }))
    }
}

// --- [System.Convert] ---

struct ConvertType;

impl DotNetType for ConvertType {
    fn full_name(&self) -> &'static str {
        "System.Convert"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["convert"]
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        _ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "tobase64string" => {
                let bytes = match args.first() {
                    Some(v) => extract_bytes(v)?,
                    None => Vec::new(),
                };
                Ok(Value::String(BASE64_STD.encode(&bytes)))
            }
            "frombase64string" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let cleaned: String = s.chars().filter(|c| !c.is_whitespace()).collect();
                let bytes = BASE64_STD
                    .decode(cleaned.as_bytes())
                    .map_err(|e| DotNetError::format(format!("Invalid Base-64 string: {}", e)))?;
                Ok(bytes_to_value(&bytes))
            }
            "tohexstring" => {
                let bytes = match args.first() {
                    Some(v) => extract_bytes(v)?,
                    None => Vec::new(),
                };
                let mut hex = String::with_capacity(bytes.len() * 2);
                for b in bytes {
                    use std::fmt::Write;
                    let _ = write!(&mut hex, "{:02X}", b);
                }
                Ok(Value::String(hex))
            }
            "fromhexstring" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let clean = s.trim();
                if clean.len() % 2 != 0 {
                    return Err(DotNetError::format("Invalid hex string length"));
                }
                let mut out = Vec::with_capacity(clean.len() / 2);
                for pair in clean.as_bytes().chunks_exact(2) {
                    let pair_s = std::str::from_utf8(pair)
                        .map_err(|_| DotNetError::format("Invalid hex"))?;
                    let b = u8::from_str_radix(pair_s, 16).map_err(|_| {
                        DotNetError::format(format!("Invalid hex byte '{}'", pair_s))
                    })?;
                    out.push(b);
                }
                Ok(bytes_to_value(&out))
            }
            "toint32" | "toint64" => {
                let Some(v) = args.first() else {
                    return Ok(Value::Int(0));
                };
                if let Some(base_val) = args.get(1) {
                    let base = base_val.to_i64().unwrap_or(10) as u32;
                    if !matches!(base, 2 | 8 | 10 | 16) {
                        return Err(DotNetError::arg(format!("Invalid base {}", base)));
                    }
                    let s = v.to_ps_string();
                    let t = s.trim();
                    let stripped = if base == 16 {
                        t.strip_prefix("0x")
                            .or_else(|| t.strip_prefix("0X"))
                            .unwrap_or(t)
                    } else {
                        t
                    };
                    let n = i64::from_str_radix(stripped, base)
                        .map_err(|e| DotNetError::format(e.to_string()))?;
                    return Ok(Value::Int(n));
                }
                let n = v.to_i64().ok_or_else(|| {
                    DotNetError::format(format!("Cannot convert '{}' to integer", v.to_ps_string()))
                })?;
                Ok(Value::Int(n))
            }
            "todouble" => {
                let n = args
                    .first()
                    .and_then(|v| v.to_f64())
                    .ok_or_else(|| DotNetError::format("Cannot convert value to Double"))?;
                Ok(Value::Float(n))
            }
            "toboolean" => Ok(Value::Bool(args.first().is_some_and(|v| v.is_truthy()))),
            "tostring" => {
                let Some(v) = args.first() else {
                    return Ok(Value::String(String::new()));
                };
                if let Some(base_val) = args.get(1) {
                    let n = v
                        .to_i64()
                        .ok_or_else(|| DotNetError::arg("Expected integer"))?;
                    let base = base_val.to_i64().unwrap_or(10);
                    let s = match base {
                        2 => format!("{:b}", n),
                        8 => format!("{:o}", n),
                        10 => format!("{}", n),
                        16 => format!("{:x}", n),
                        _ => return Err(DotNetError::arg(format!("Invalid base {}", base))),
                    };
                    return Ok(Value::String(s));
                }
                Ok(Value::String(v.to_ps_string()))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

// --- [System.Uri] ---

#[derive(Debug)]
struct UriObj {
    original: String,
    scheme: String,
    host: String,
    port: i64,
    path: String,
    query: String,
    fragment: String,
    is_absolute: bool,
}

impl UriObj {
    fn parse(raw: &str) -> Result<Self, DotNetError> {
        let trimmed = raw.trim();
        let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
            return Err(DotNetError::runtime(
                "System.UriFormatException",
                format!("Invalid URI: '{}'", raw),
            ));
        };
        let scheme = scheme_raw.to_ascii_lowercase();
        let (before_frag, fragment) = match rest.split_once('#') {
            Some((a, b)) => (a, format!("#{}", b)),
            None => (rest, String::new()),
        };
        let (before_query, query) = match before_frag.split_once('?') {
            Some((a, b)) => (a, format!("?{}", b)),
            None => (before_frag, String::new()),
        };
        let (authority, path) = match before_query.split_once('/') {
            Some((a, b)) => (a, format!("/{}", b)),
            None => (before_query, "/".to_string()),
        };
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        let default_port = match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            "ftp" => 21,
            _ => -1,
        };
        let (host, port) = if let Some((h, p_str)) = host_port.rsplit_once(':') {
            if let Ok(p) = p_str.parse::<i64>() {
                (h.to_string(), p)
            } else {
                (host_port.to_string(), default_port)
            }
        } else {
            (host_port.to_string(), default_port)
        };

        Ok(Self {
            original: trimmed.to_string(),
            scheme,
            host,
            port,
            path,
            query,
            fragment,
            is_absolute: true,
        })
    }
}

impl DotNetObject for UriObj {
    fn type_name(&self) -> &'static str {
        "System.Uri"
    }

    fn to_ps_string(&self) -> String {
        self.original.clone()
    }

    fn get_prop(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "scheme" => Value::String(self.scheme.clone()),
            "host" | "dnssafehost" => Value::String(self.host.clone()),
            "port" => Value::Int(self.port),
            "absolutepath" => Value::String(self.path.clone()),
            "pathandquery" => Value::String(format!("{}{}", self.path, self.query)),
            "query" => Value::String(self.query.clone()),
            "fragment" => Value::String(self.fragment.clone()),
            "absoluteuri" | "originalstring" => Value::String(self.original.clone()),
            "authority" => {
                let default_p = match self.scheme.as_str() {
                    "http" => 80,
                    "https" => 443,
                    "ftp" => 21,
                    _ => -1,
                };
                if self.port > 0 && self.port != default_p {
                    Value::String(format!("{}:{}", self.host, self.port))
                } else {
                    Value::String(self.host.clone())
                }
            }
            "isfile" => Value::Bool(self.scheme == "file"),
            "isabsoluteuri" => Value::Bool(self.is_absolute),
            "localpath" => {
                let decoded = percent_decode(&self.path);
                if cfg!(windows) && self.scheme == "file" {
                    let s = decoded
                        .strip_prefix('/')
                        .unwrap_or(&decoded)
                        .replace('/', "\\");
                    Value::String(s)
                } else {
                    Value::String(decoded)
                }
            }
            _ => Value::Null,
        }
    }
}

struct UriType;

impl DotNetType for UriType {
    fn full_name(&self) -> &'static str {
        "System.Uri"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["uri"]
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "new" => self.construct(args, ctx),
            "escapedatastring" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                Ok(Value::String(percent_encode(&s)))
            }
            "unescapedatastring" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                Ok(Value::String(percent_decode(&s)))
            }
            "iswellformeduristring" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                Ok(Value::Bool(UriObj::parse(&s).is_ok()))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        let s = args
            .first()
            .map(|v| v.to_ps_string())
            .ok_or_else(|| DotNetError::arg("Uri::new expects a URI string"))?;
        Ok(wrap_obj(UriObj::parse(&s)?))
    }
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{:02X}", b);
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
