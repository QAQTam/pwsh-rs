use std::fmt;

use crate::methods;
use crate::value::Value;

use super::{DotNetCtx, DotNetError, DotNetObject, DotNetRegistry, DotNetType, wrap_obj};

pub fn register(reg: &mut DotNetRegistry) {
    reg.register(StringType);
    reg.register(Int32Type);
    reg.register(Int64Type);
    reg.register(Int16Type);
    reg.register(SByteType);
    reg.register(ByteType);
    reg.register(UInt16Type);
    reg.register(UInt32Type);
    reg.register(UInt64Type);
    reg.register(DoubleType);
    reg.register(SingleType);
    reg.register(DecimalType);
    reg.register(CharType);
    reg.register(BoolType);
    reg.register(DBNullType);
    reg.register(NullStringType);
    reg.register(AutomationNullType);
    reg.register(CultureInfoType);
    reg.register(VersionType);
}

/// Construct a `[System.Version]` / `[semver]` DotNet object value (e.g. for `$PSVersionTable.PSVersion`).
pub fn make_version_value(major: i64, minor: i64, patch: i64, revision: Option<i64>) -> Value {
    wrap_obj(VersionObj {
        major,
        minor,
        build: patch,
        revision,
    })
}

/// Construct a `[System.Char]` value from a UTF-16 code unit.
/// BMP code units stay as single-character `Value::String` (zero overhead);
/// unpaired UTF-16 surrogates (`0xD800..=0xDFFF`) use `CharObj` so `[int]$c`
/// returns the exact code unit and `$c -eq ''` is `False`, matching PowerShell 7.
pub fn make_char_from_utf16(code: u16) -> Value {
    match char::from_u32(code as u32) {
        Some(c) => Value::String(c.to_string()),
        None => wrap_obj(CharObj { code }),
    }
}

#[derive(Debug, Clone, Copy)]
struct CharObj {
    code: u16,
}

impl DotNetObject for CharObj {
    fn type_name(&self) -> &'static str {
        "System.Char"
    }

    fn short_name(&self) -> &'static str {
        "Char"
    }

    fn to_ps_string(&self) -> String {
        char::from_u32(self.code as u32)
            .unwrap_or('\u{FFFD}')
            .to_string()
    }

    fn is_truthy(&self) -> bool {
        self.code != 0
    }

    fn as_char_code(&self) -> Option<u16> {
        Some(self.code)
    }

    fn get_prop(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "length" | "count" => Value::Int(1),
            _ => Value::Null,
        }
    }

    fn ps_equals(&self, other: &Value, _case_sensitive: bool) -> bool {
        match other {
            Value::DotNetObj(o) => o
                .try_lock()
                .ok()
                .and_then(|g| g.as_char_code())
                .is_some_and(|c| c == self.code),
            Value::Int(n) => (self.code as i64) == *n,
            _ => false,
        }
    }

    fn ps_compare(&self, other: &Value) -> Option<std::cmp::Ordering> {
        match other {
            Value::DotNetObj(o) => o
                .try_lock()
                .ok()
                .and_then(|g| g.as_char_code())
                .map(|c| self.code.cmp(&c)),
            Value::Int(n) => Some((self.code as i64).cmp(n)),
            _ => None,
        }
    }
}

// --- [string] / [System.String] ---

struct StringType;

impl DotNetType for StringType {
    fn full_name(&self) -> &'static str {
        "System.String"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["string"]
    }

    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "empty" => Ok(Value::String(String::new())),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            }),
        }
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "new" => self.construct(args, ctx),
            "isnullorempty" => {
                let is_empty = match args.first() {
                    None => true,
                    Some(v) if v.is_null() => true,
                    Some(v) => v.to_ps_string().is_empty(),
                };
                Ok(Value::Bool(is_empty))
            }
            "isnullorwhitespace" => {
                let is_ws = match args.first() {
                    None => true,
                    Some(v) if v.is_null() => true,
                    Some(v) => v.to_ps_string().trim().is_empty(),
                };
                Ok(Value::Bool(is_ws))
            }
            "join" => {
                if args.len() < 2 {
                    return Err(DotNetError::arg("String.Join expects at least 2 arguments"));
                }
                let sep = args[0].to_ps_string();
                let mut parts = Vec::new();
                if args.len() == 2 {
                    match &args[1] {
                        Value::Array(items) => {
                            for it in items {
                                parts.push(it.to_ps_string());
                            }
                        }
                        Value::DotNetObj(obj) => {
                            if let Some(items) = obj.lock().ok().and_then(|g| g.as_items()) {
                                for it in items {
                                    parts.push(it.to_ps_string());
                                }
                            } else {
                                parts.push(args[1].to_ps_string());
                            }
                        }
                        other => parts.push(other.to_ps_string()),
                    }
                } else {
                    for a in &args[1..] {
                        parts.push(a.to_ps_string());
                    }
                }
                Ok(Value::String(parts.join(&sep)))
            }
            "concat" => {
                let mut out = String::new();
                for a in args {
                    match a {
                        Value::Array(items) => {
                            for it in items {
                                out.push_str(&it.to_ps_string());
                            }
                        }
                        other => out.push_str(&other.to_ps_string()),
                    }
                }
                Ok(Value::String(out))
            }
            "format" => {
                let template = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let fmt_args = if args.len() == 2 {
                    match &args[1] {
                        Value::Array(a) => a.clone(),
                        other => vec![other.clone()],
                    }
                } else if args.len() > 2 {
                    args[1..].to_vec()
                } else {
                    Vec::new()
                };
                let s =
                    methods::format_ps_string(&template, &fmt_args).map_err(DotNetError::format)?;
                Ok(Value::String(s))
            }
            "compare" => {
                let a = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let b = args.get(1).map(|v| v.to_ps_string()).unwrap_or_default();
                let ignore_case = args.get(2).is_some_and(|v| v.is_truthy());
                let ord = if ignore_case {
                    a.to_lowercase().cmp(&b.to_lowercase())
                } else {
                    a.cmp(&b)
                };
                Ok(Value::Int(match ord {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                }))
            }
            "equals" => {
                let a = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let b = args.get(1).map(|v| v.to_ps_string()).unwrap_or_default();
                Ok(Value::Bool(a == b))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match args {
            [] => Ok(Value::String(String::new())),
            [Value::Array(chars)] => {
                let s: String = chars.iter().map(|c| c.to_ps_string()).collect();
                Ok(Value::String(s))
            }
            [ch, count] => {
                let c = ch.to_ps_string().chars().next().unwrap_or('\0');
                let n = count.to_i64().unwrap_or(0).max(0) as usize;
                Ok(Value::String(std::iter::repeat_n(c, n).collect()))
            }
            [single] => Ok(Value::String(single.to_ps_string())),
            _ => Err(DotNetError::arg("invalid String::new arguments")),
        }
    }
}

// --- Numeric primitives ---

macro_rules! impl_int_type {
    ($struct_name:ident, $full:expr, $aliases:expr, $min:expr, $max:expr) => {
        struct $struct_name;

        impl DotNetType for $struct_name {
            fn full_name(&self) -> &'static str {
                $full
            }

            fn aliases(&self) -> &'static [&'static str] {
                $aliases
            }

            fn get_static_prop(
                &self,
                prop: &str,
                _ctx: &DotNetCtx<'_>,
            ) -> Result<Value, DotNetError> {
                match prop.to_ascii_lowercase().as_str() {
                    "minvalue" => Ok(Value::Int($min)),
                    "maxvalue" => Ok(Value::Int($max)),
                    _ => Err(DotNetError::UnknownMember {
                        type_name: self.full_name().into(),
                        member: prop.into(),
                    }),
                }
            }

            fn invoke_static(
                &self,
                method: &str,
                args: &[Value],
                _ctx: &DotNetCtx<'_>,
            ) -> Result<Value, DotNetError> {
                match method.to_ascii_lowercase().as_str() {
                    "parse" => {
                        let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                        let n = s.trim().parse::<i64>().map_err(|_| {
                            DotNetError::format(format!(
                                "Input string '{}' was not in a correct format.",
                                s
                            ))
                        })?;
                        if n < $min || n > $max {
                            return Err(DotNetError::runtime(
                                "System.OverflowException",
                                format!(
                                    "Value '{}' was either too large or too small for {}.",
                                    s, $full
                                ),
                            ));
                        }
                        Ok(Value::Int(n))
                    }
                    _ => Err(DotNetError::UnknownMember {
                        type_name: self.full_name().into(),
                        member: format!("{}()", method),
                    }),
                }
            }
        }
    };
}

impl_int_type!(
    Int32Type,
    "System.Int32",
    &["int", "int32"],
    i32::MIN as i64,
    i32::MAX as i64
);
impl_int_type!(
    Int64Type,
    "System.Int64",
    &["long", "int64"],
    i64::MIN,
    i64::MAX
);
impl_int_type!(
    Int16Type,
    "System.Int16",
    &["short", "int16"],
    i16::MIN as i64,
    i16::MAX as i64
);
impl_int_type!(
    SByteType,
    "System.SByte",
    &["sbyte"],
    i8::MIN as i64,
    i8::MAX as i64
);
impl_int_type!(ByteType, "System.Byte", &["byte"], 0, u8::MAX as i64);
impl_int_type!(
    UInt16Type,
    "System.UInt16",
    &["uint16", "ushort"],
    0,
    u16::MAX as i64
);
impl_int_type!(
    UInt32Type,
    "System.UInt32",
    &["uint32", "uint"],
    0,
    u32::MAX as i64
);

struct UInt64Type;
impl DotNetType for UInt64Type {
    fn full_name(&self) -> &'static str {
        "System.UInt64"
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["uint64", "ulong"]
    }
    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "minvalue" => Ok(Value::Int(0)),
            "maxvalue" => Ok(Value::Float(u64::MAX as f64)),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            }),
        }
    }
}

struct DoubleType;
impl DotNetType for DoubleType {
    fn full_name(&self) -> &'static str {
        "System.Double"
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["double"]
    }
    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "minvalue" => Ok(Value::Float(f64::MIN)),
            "maxvalue" => Ok(Value::Float(f64::MAX)),
            "nan" => Ok(Value::Float(f64::NAN)),
            "positiveinfinity" => Ok(Value::Float(f64::INFINITY)),
            "negativeinfinity" => Ok(Value::Float(f64::NEG_INFINITY)),
            "epsilon" => Ok(Value::Float(f64::from_bits(1))),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            }),
        }
    }
    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        _ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "isnan" => Ok(Value::Bool(
                args.first()
                    .and_then(|v| v.to_f64())
                    .is_some_and(f64::is_nan),
            )),
            "isinfinity" => Ok(Value::Bool(
                args.first()
                    .and_then(|v| v.to_f64())
                    .is_some_and(f64::is_infinite),
            )),
            "ispositiveinfinity" => Ok(Value::Bool(
                args.first()
                    .and_then(|v| v.to_f64())
                    .is_some_and(|f| f == f64::INFINITY),
            )),
            "isnegativeinfinity" => Ok(Value::Bool(
                args.first()
                    .and_then(|v| v.to_f64())
                    .is_some_and(|f| f == f64::NEG_INFINITY),
            )),
            "parse" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let f = s.trim().parse::<f64>().map_err(|_| {
                    DotNetError::format(format!(
                        "Input string '{}' was not in a correct format.",
                        s
                    ))
                })?;
                Ok(Value::Float(f))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

struct SingleType;
impl DotNetType for SingleType {
    fn full_name(&self) -> &'static str {
        "System.Single"
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["single", "float"]
    }
    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "minvalue" => Ok(Value::Float(f32::MIN as f64)),
            "maxvalue" => Ok(Value::Float(f32::MAX as f64)),
            "nan" => Ok(Value::Float(f64::NAN)),
            "positiveinfinity" => Ok(Value::Float(f64::INFINITY)),
            "negativeinfinity" => Ok(Value::Float(f64::NEG_INFINITY)),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            }),
        }
    }
}

struct DecimalType;
impl DotNetType for DecimalType {
    fn full_name(&self) -> &'static str {
        "System.Decimal"
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["decimal"]
    }
    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "zero" => Ok(Value::Int(0)),
            "one" => Ok(Value::Int(1)),
            "minusone" => Ok(Value::Int(-1)),
            "minvalue" => Ok(Value::Float(-79228162514264337593543950335.0)),
            "maxvalue" => Ok(Value::Float(79228162514264337593543950335.0)),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            }),
        }
    }
}

struct CharType;
impl DotNetType for CharType {
    fn full_name(&self) -> &'static str {
        "System.Char"
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["char"]
    }
    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "minvalue" => Ok(Value::String("\0".into())),
            "maxvalue" => Ok(Value::String("\u{ffff}".into())),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            }),
        }
    }
    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        _ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        let ch = args
            .first()
            .and_then(|v| v.to_ps_string().chars().next())
            .unwrap_or('\0');
        match method.to_ascii_lowercase().as_str() {
            "isdigit" => Ok(Value::Bool(ch.is_ascii_digit())),
            "isletter" => Ok(Value::Bool(ch.is_alphabetic())),
            "isletterordigit" => Ok(Value::Bool(ch.is_alphanumeric())),
            "iswhitespace" => Ok(Value::Bool(ch.is_whitespace())),
            "isupper" => Ok(Value::Bool(ch.is_uppercase())),
            "islower" => Ok(Value::Bool(ch.is_lowercase())),
            "toupper" | "toupperinvariant" => Ok(Value::String(ch.to_uppercase().collect())),
            "tolower" | "tolowerinvariant" => Ok(Value::String(ch.to_lowercase().collect())),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

struct BoolType;
impl DotNetType for BoolType {
    fn full_name(&self) -> &'static str {
        "System.Boolean"
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["bool", "boolean"]
    }
    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "truestring" => Ok(Value::String("True".into())),
            "falsestring" => Ok(Value::String("False".into())),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            }),
        }
    }
    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        _ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "parse" => {
                let s = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                match s.trim().to_ascii_lowercase().as_str() {
                    "true" => Ok(Value::Bool(true)),
                    "false" => Ok(Value::Bool(false)),
                    _ => Err(DotNetError::format(format!(
                        "String '{}' was not recognized as a valid Boolean.",
                        s
                    ))),
                }
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

// --- PowerShell / .NET Null Sentinels: [DBNull], [NullString], [AutomationNull] ---

#[derive(Debug)]
struct DBNullObj;

impl DotNetObject for DBNullObj {
    fn type_name(&self) -> &'static str {
        "System.DBNull"
    }
    fn to_ps_string(&self) -> String {
        String::new()
    }
    fn is_truthy(&self) -> bool {
        true
    }
    fn ps_equals(&self, other: &Value, _case_sensitive: bool) -> bool {
        match other {
            Value::DotNetObj(o) => o
                .try_lock()
                .map(|g| g.type_name() == "System.DBNull")
                .unwrap_or(false),
            _ => false,
        }
    }
}

struct DBNullType;
impl DotNetType for DBNullType {
    fn full_name(&self) -> &'static str {
        "System.DBNull"
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["dbnull"]
    }
    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        if prop.eq_ignore_ascii_case("value") {
            Ok(wrap_obj(DBNullObj))
        } else {
            Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            })
        }
    }
}

#[derive(Debug)]
struct NullStringObj;

impl DotNetObject for NullStringObj {
    fn type_name(&self) -> &'static str {
        "System.Management.Automation.Language.NullString"
    }
    fn to_ps_string(&self) -> String {
        String::new()
    }
    fn is_truthy(&self) -> bool {
        true
    }
    fn ps_equals(&self, other: &Value, _case_sensitive: bool) -> bool {
        match other {
            Value::DotNetObj(o) => o
                .try_lock()
                .map(|g| g.type_name() == self.type_name())
                .unwrap_or(false),
            _ => false,
        }
    }
}

struct NullStringType;
impl DotNetType for NullStringType {
    fn full_name(&self) -> &'static str {
        "System.Management.Automation.Language.NullString"
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["nullstring", "management.automation.language.nullstring"]
    }
    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        if prop.eq_ignore_ascii_case("value") {
            Ok(wrap_obj(NullStringObj))
        } else {
            Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            })
        }
    }
}

#[derive(Debug)]
struct AutomationNullObj;

impl DotNetObject for AutomationNullObj {
    fn type_name(&self) -> &'static str {
        "System.Management.Automation.Internal.AutomationNull"
    }
    fn to_ps_string(&self) -> String {
        String::new()
    }
    fn is_truthy(&self) -> bool {
        false
    }
    fn is_automation_null(&self) -> bool {
        true
    }
    fn ps_equals(&self, other: &Value, _case_sensitive: bool) -> bool {
        other.is_null()
    }
    fn to_json_value(&self, _depth: usize) -> serde_json::Value {
        serde_json::Value::Null
    }
}

struct AutomationNullType;
impl DotNetType for AutomationNullType {
    fn full_name(&self) -> &'static str {
        "System.Management.Automation.Internal.AutomationNull"
    }
    fn aliases(&self) -> &'static [&'static str] {
        &[
            "automationnull",
            "management.automation.internal.automationnull",
        ]
    }
    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        if prop.eq_ignore_ascii_case("value") {
            Ok(wrap_obj(AutomationNullObj))
        } else {
            Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            })
        }
    }
}

// --- [System.Globalization.CultureInfo] ---

struct CultureInfoObj {
    name: String,
    display_name: String,
}

impl fmt::Debug for CultureInfoObj {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CultureInfo")
            .field("name", &self.name)
            .finish()
    }
}

impl CultureInfoObj {
    fn new(name: &str) -> Self {
        let display = if name.is_empty() {
            "Invariant Language (Invariant Country)".to_string()
        } else {
            name.to_string()
        };
        Self {
            name: name.to_string(),
            display_name: display,
        }
    }
}

impl DotNetObject for CultureInfoObj {
    fn type_name(&self) -> &'static str {
        "System.Globalization.CultureInfo"
    }
    fn to_ps_string(&self) -> String {
        self.name.clone()
    }
    fn get_prop(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "name" => Value::String(self.name.clone()),
            "displayname" | "englishname" | "nativename" => {
                Value::String(self.display_name.clone())
            }
            "twoletterisolanguagename" => {
                let two = if self.name.is_empty() {
                    "iv".to_string()
                } else {
                    self.name
                        .split('-')
                        .next()
                        .unwrap_or(&self.name)
                        .to_string()
                };
                Value::String(two)
            }
            "lcid" => Value::Int(if self.name.is_empty() {
                127
            } else if self.name.eq_ignore_ascii_case("en-us") {
                1033
            } else if self.name.eq_ignore_ascii_case("zh-cn") {
                2052
            } else {
                4096
            }),
            "numberformat" => Value::Object(vec![
                ("NumberDecimalSeparator".into(), Value::String(".".into())),
                ("NumberGroupSeparator".into(), Value::String(",".into())),
                ("CurrencySymbol".into(), Value::String("$".into())),
            ]),
            "textinfo" => Value::Object(vec![
                ("ListSeparator".into(), Value::String(",".into())),
                ("CultureName".into(), Value::String(self.name.clone())),
            ]),
            _ => Value::Null,
        }
    }
}

struct CultureInfoType;
impl DotNetType for CultureInfoType {
    fn full_name(&self) -> &'static str {
        "System.Globalization.CultureInfo"
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["cultureinfo", "globalization.cultureinfo"]
    }
    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "invariantculture" => Ok(wrap_obj(CultureInfoObj::new(""))),
            "currentculture" | "currentuiculture" => {
                let name = match crate::i18n::current_lang() {
                    crate::i18n::Lang::ZhCn => "zh-CN",
                    crate::i18n::Lang::En => "en-US",
                };
                Ok(wrap_obj(CultureInfoObj::new(name)))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            }),
        }
    }
    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "new" | "getcultureinfo" | "createspecificculture" => self.construct(args, ctx),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        let name = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
        Ok(wrap_obj(CultureInfoObj::new(&name)))
    }
}

// --- [version] / [System.Version] / [semver] ---

#[derive(Debug, Clone)]
struct VersionObj {
    major: i64,
    minor: i64,
    build: i64,
    revision: Option<i64>,
}

impl VersionObj {
    fn parse(raw: &str) -> Result<Self, DotNetError> {
        let trimmed = raw.trim().split('-').next().unwrap_or("").trim();
        let parts: Vec<&str> = trimmed.split('.').collect();
        if parts.len() < 2 || parts.len() > 4 {
            return Err(DotNetError::format(format!(
                "Cannot convert value \"{}\" to type \"System.Version\".",
                raw
            )));
        }
        let nums: Result<Vec<i64>, _> = parts.iter().map(|p| p.parse::<i64>()).collect();
        let nums = nums.map_err(|_| {
            DotNetError::format(format!(
                "Cannot convert value \"{}\" to type \"System.Version\".",
                raw
            ))
        })?;
        Ok(Self {
            major: nums[0],
            minor: nums[1],
            build: nums.get(2).copied().unwrap_or(-1),
            revision: nums.get(3).copied(),
        })
    }

    fn display_str(&self) -> String {
        if let Some(rev) = self.revision {
            format!(
                "{}.{}.{}.{}",
                self.major,
                self.minor,
                self.build.max(0),
                rev
            )
        } else if self.build >= 0 {
            format!("{}.{}.{}", self.major, self.minor, self.build)
        } else {
            format!("{}.{}", self.major, self.minor)
        }
    }

    fn cmp_tuple(&self) -> (i64, i64, i64, i64) {
        (
            self.major,
            self.minor,
            self.build.max(0),
            self.revision.unwrap_or(0),
        )
    }
}

impl DotNetObject for VersionObj {
    fn type_name(&self) -> &'static str {
        "System.Management.Automation.SemanticVersion"
    }

    fn to_ps_string(&self) -> String {
        self.display_str()
    }

    fn get_prop(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "major" => Value::Int(self.major),
            "minor" => Value::Int(self.minor),
            "patch" | "build" => Value::Int(self.build),
            "revision" => Value::Int(self.revision.unwrap_or(-1)),
            "prereleaselabel" | "buildlabel" => Value::String(String::new()),
            _ => Value::Null,
        }
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<super::InvokeResult, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "tostring" => Ok(super::InvokeResult::Value(Value::String(
                self.display_str(),
            ))),
            "compareto" => {
                let other_str = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let other = VersionObj::parse(&other_str)?;
                let ord = self.cmp_tuple().cmp(&other.cmp_tuple());
                let n = match ord {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                };
                Ok(super::InvokeResult::Value(Value::Int(n)))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.type_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn ps_equals(&self, other: &Value, _case_sensitive: bool) -> bool {
        self.ps_compare(other) == Some(std::cmp::Ordering::Equal)
    }

    fn ps_compare(&self, other: &Value) -> Option<std::cmp::Ordering> {
        let parsed = VersionObj::parse(&other.to_ps_string()).ok()?;
        Some(self.cmp_tuple().cmp(&parsed.cmp_tuple()))
    }

    fn is_instance_of(&self, target_lower: &str) -> bool {
        matches!(
            target_lower,
            "version"
                | "system.version"
                | "semver"
                | "semanticversion"
                | "system.management.automation.semanticversion"
        )
    }
}

struct VersionType;
impl DotNetType for VersionType {
    fn full_name(&self) -> &'static str {
        "System.Version"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &[
            "version",
            "semver",
            "system.management.automation.semanticversion",
        ]
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "new" | "parse" => self.construct(args, ctx),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match args.len() {
            0 => Ok(wrap_obj(VersionObj {
                major: 0,
                minor: 0,
                build: -1,
                revision: None,
            })),
            1 => Ok(wrap_obj(VersionObj::parse(&args[0].to_ps_string())?)),
            2 => Ok(wrap_obj(VersionObj {
                major: args[0]
                    .to_i64()
                    .ok_or_else(|| DotNetError::arg("invalid major"))?,
                minor: args[1]
                    .to_i64()
                    .ok_or_else(|| DotNetError::arg("invalid minor"))?,
                build: -1,
                revision: None,
            })),
            3 => Ok(wrap_obj(VersionObj {
                major: args[0]
                    .to_i64()
                    .ok_or_else(|| DotNetError::arg("invalid major"))?,
                minor: args[1]
                    .to_i64()
                    .ok_or_else(|| DotNetError::arg("invalid minor"))?,
                build: args[2]
                    .to_i64()
                    .ok_or_else(|| DotNetError::arg("invalid build"))?,
                revision: None,
            })),
            _ => Ok(wrap_obj(VersionObj {
                major: args[0]
                    .to_i64()
                    .ok_or_else(|| DotNetError::arg("invalid major"))?,
                minor: args[1]
                    .to_i64()
                    .ok_or_else(|| DotNetError::arg("invalid minor"))?,
                build: args[2]
                    .to_i64()
                    .ok_or_else(|| DotNetError::arg("invalid build"))?,
                revision: Some(
                    args[3]
                        .to_i64()
                        .ok_or_else(|| DotNetError::arg("invalid revision"))?,
                ),
            })),
        }
    }
}
