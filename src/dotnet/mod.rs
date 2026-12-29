use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use crate::value::Value;

pub mod collections;
pub mod datetime;
pub mod env;
pub mod io;
pub mod math;
pub mod primitives;
pub mod regex_type;
pub mod text;
pub mod xml;

/// Execution context passed to `.NET` static members so filesystem and environment APIs
/// stay 100% consistent with the shell's virtual `cwd` and `env_map`.
pub struct DotNetCtx<'a> {
    pub cwd: &'a Path,
    pub env_map: &'a HashMap<String, (String, String)>,
}

/// Result of invoking an instance method on a `DotNetObject`.
pub enum InvokeResult {
    Value(Value),
    /// Returns the receiver `Value::DotNetObj` itself (e.g. `StringBuilder.Append()`),
    /// constructed by the caller after releasing the object's mutex lock.
    ReturnSelf,
}

/// Structured error returned by `.NET` type/object emulation.
#[derive(Debug, Clone)]
pub enum DotNetError {
    /// Unregistered .NET type (triggers unsupported / fallback).
    UnknownType(String),
    /// Known type, but static or instance member is not implemented (triggers unsupported / fallback).
    UnknownMember { type_name: String, member: String },
    /// Type does not support `::new(...)` construction (triggers unsupported / fallback).
    NotConstructible(String),
    /// Catchable runtime .NET exception (propagated via `try`/`catch`/`trap`).
    RuntimeException { type_name: String, message: String },
}

impl DotNetError {
    pub fn runtime(type_name: impl Into<String>, message: impl Into<String>) -> Self {
        Self::RuntimeException {
            type_name: type_name.into(),
            message: message.into(),
        }
    }

    pub fn arg(message: impl Into<String>) -> Self {
        Self::runtime("System.ArgumentException", message)
    }

    pub fn format(message: impl Into<String>) -> Self {
        Self::runtime("System.FormatException", message)
    }

    pub fn io(message: impl Into<String>) -> Self {
        Self::runtime("System.IO.IOException", message)
    }

    pub fn to_fallback_reason(&self) -> Option<String> {
        match self {
            DotNetError::UnknownType(t) => Some(format!(".NET static member access '[{}]'", t)),
            DotNetError::UnknownMember { type_name, member } => Some(format!(
                ".NET static member access '[{}]::{}'",
                type_name, member
            )),
            DotNetError::NotConstructible(t) => {
                Some(format!(".NET static member access '[{}]::new()'", t))
            }
            DotNetError::RuntimeException { .. } => None,
        }
    }
}

/// Static side of an emulated `.NET` type (`[Type]::Prop`, `[Type]::Method(...)`, `[Type]::new(...)`).
pub trait DotNetType: Send + Sync {
    /// Canonical full .NET type name, e.g. `"System.IO.Path"`.
    fn full_name(&self) -> &'static str;

    /// Optional extra PowerShell type accelerators or short aliases, e.g. `&["io.path", "path"]`.
    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }

    /// Access a static property or field: `[Type]::Prop`.
    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        Err(DotNetError::UnknownMember {
            type_name: self.full_name().into(),
            member: prop.into(),
        })
    }

    /// Assign a static property or field: `[Type]::Prop = $val`.
    fn set_static_prop(
        &self,
        prop: &str,
        _val: Value,
        _ctx: &DotNetCtx<'_>,
    ) -> Result<(), DotNetError> {
        Err(DotNetError::UnknownMember {
            type_name: self.full_name().into(),
            member: prop.into(),
        })
    }

    /// Invoke a static method: `[Type]::Method(args...)`.
    /// Calls `construct(args)` automatically when `method` is `"new"`.
    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        if method.eq_ignore_ascii_case("new") {
            return self.construct(args, ctx);
        }
        Err(DotNetError::UnknownMember {
            type_name: self.full_name().into(),
            member: format!("{}()", method),
        })
    }

    /// Construct an instance via `[Type]::new(args...)`.
    fn construct(&self, _args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        Err(DotNetError::NotConstructible(self.full_name().into()))
    }

    /// Construct using the name the caller wrote, so generic types can see `List[string]`.
    fn construct_named(
        &self,
        requested_name: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        let _ = requested_name;
        self.construct(args, ctx)
    }
}

/// Instance side of an emulated `.NET` object stored inside `Value::DotNetObj`.
pub trait DotNetObject: Send + Sync + fmt::Debug {
    /// Canonical full .NET type name, e.g. `"System.Text.StringBuilder"`.
    fn type_name(&self) -> &'static str;

    /// Short .NET type name (default: last segment after `.`).
    fn short_name(&self) -> &'static str {
        self.type_name()
            .rsplit('.')
            .next()
            .unwrap_or(self.type_name())
    }

    /// PowerShell string conversion (`ToString()`).
    fn to_ps_string(&self) -> String;

    /// PowerShell truthiness (`LanguagePrimitives.IsTrue`).
    fn is_truthy(&self) -> bool {
        true
    }

    /// True ONLY for `[System.Management.Automation.Internal.AutomationNull]::Value`.
    fn is_automation_null(&self) -> bool {
        false
    }

    /// Case-insensitive instance property lookup.
    fn get_prop(&self, _prop: &str) -> Value {
        Value::Null
    }

    /// Case-insensitive instance property assignment.
    fn set_prop(&mut self, prop: &str, _val: Value) -> Result<(), DotNetError> {
        Err(DotNetError::UnknownMember {
            type_name: self.type_name().into(),
            member: prop.into(),
        })
    }

    /// Case-insensitive instance method invocation.
    fn invoke(&mut self, method: &str, _args: &[Value]) -> Result<InvokeResult, DotNetError> {
        if method.eq_ignore_ascii_case("tostring") {
            return Ok(InvokeResult::Value(Value::String(self.to_ps_string())));
        }
        Err(DotNetError::UnknownMember {
            type_name: self.type_name().into(),
            member: format!("{}()", method),
        })
    }

    /// Instance indexer read (`$obj[$i]`).
    fn get_index(&self, _idx: &Value) -> Value {
        Value::Null
    }

    /// Instance indexer write (`$obj[$i] = $v`).
    fn set_index(&mut self, _idx: &Value, _val: Value) -> Result<(), DotNetError> {
        Err(DotNetError::UnknownMember {
            type_name: self.type_name().into(),
            member: "[]".into(),
        })
    }

    /// Equality against another `Value` (called only when the two `Arc` pointers differ).
    fn ps_equals(&self, other: &Value, _case_sensitive: bool) -> bool {
        match other {
            Value::DotNetObj(o) => {
                if let Ok(guard) = o.try_lock() {
                    self.type_name() == guard.type_name()
                        && self.to_ps_string() == guard.to_ps_string()
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    /// Optional ordering comparison against another `Value` (e.g. `System.Version`, `DateTime`).
    fn ps_compare(&self, _other: &Value) -> Option<std::cmp::Ordering> {
        None
    }

    /// JSON serialization representation for `ConvertTo-Json`.
    fn to_json_value(&self, _depth: usize) -> serde_json::Value {
        serde_json::Value::String(self.to_ps_string())
    }

    /// If this object is an enumerable collection (e.g. `ArrayList`), return a snapshot of its items.
    fn as_items(&self) -> Option<Vec<Value>> {
        None
    }

    /// Optional UTF-16 code unit when this object is a `System.Char` surrogate.
    fn as_char_code(&self) -> Option<u16> {
        None
    }

    /// Optional exception metadata `(exception_type, message)` when this object is thrown.
    fn as_exception(&self) -> Option<(&str, String)> {
        None
    }

    /// Optional underlying ScriptBlock (e.g. `System.Text.RegularExpressions.MatchEvaluator`).
    fn as_script_block(&self) -> Option<&crate::ast::Script> {
        None
    }

    /// Optional base type chain check for `-is` / `catch [BaseType]`.
    fn is_instance_of(&self, target_lower: &str) -> bool {
        let full = self.type_name().to_ascii_lowercase();
        let short = self.short_name().to_ascii_lowercase();
        let t_short = target_lower.rsplit('.').next().unwrap_or(target_lower);
        full == target_lower || short == target_lower || short == t_short
    }
}

/// Wrap any `DotNetObject` into a `Value::DotNetObj`.
pub fn wrap_obj<T: DotNetObject + 'static>(obj: T) -> Value {
    Value::DotNetObj(Arc::new(Mutex::new(obj)))
}

/// Global case-insensitive `.NET` type registry (initialized once on first access).
pub struct DotNetRegistry {
    types: HashMap<String, Arc<dyn DotNetType>>,
}

impl DotNetRegistry {
    fn new() -> Self {
        let mut reg = Self {
            types: HashMap::new(),
        };
        primitives::register(&mut reg);
        math::register(&mut reg);
        env::register(&mut reg);
        io::register(&mut reg);
        text::register(&mut reg);
        regex_type::register(&mut reg);
        datetime::register(&mut reg);
        collections::register(&mut reg);
        xml::register(&mut reg);
        reg
    }

    pub fn register<T: DotNetType + 'static>(&mut self, ty: T) {
        let arc: Arc<dyn DotNetType> = Arc::new(ty);
        let full = arc.full_name().to_ascii_lowercase();
        self.types.insert(full.clone(), Arc::clone(&arc));

        // Auto-register without leading `system.` prefix (PowerShell implicit `System` namespace)
        if let Some(stripped) = full.strip_prefix("system.") {
            self.types
                .entry(stripped.to_string())
                .or_insert_with(|| Arc::clone(&arc));
        }

        // Auto-register explicit aliases
        for &alias in arc.aliases() {
            self.types
                .insert(alias.to_ascii_lowercase(), Arc::clone(&arc));
        }
    }

    pub fn resolve(&self, name: &str) -> Option<&Arc<dyn DotNetType>> {
        let lower = name.trim().to_ascii_lowercase();
        if let Some(t) = self.lookup(&lower) {
            return Some(t);
        }
        let base = strip_generic_args(&lower).unwrap_or(lower.as_str());
        let base = strip_arity(base);
        if base != lower {
            if let Some(t) = self.lookup(&base) {
                return Some(t);
            }
        }
        None
    }

    fn lookup(&self, lower: &str) -> Option<&Arc<dyn DotNetType>> {
        if let Some(t) = self.types.get(lower) {
            return Some(t);
        }
        if let Some(stripped) = lower.strip_prefix("system.") {
            if let Some(t) = self.types.get(stripped) {
                return Some(t);
            }
        }
        None
    }

    pub fn has_type(&self, name: &str) -> bool {
        self.resolve(name).is_some()
    }
}

fn strip_generic_args(name: &str) -> Option<&str> {
    let bytes = name.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let next = name.get(i + 1..).unwrap_or_default().trim_start();
            if next.starts_with(']') {
                i += 1;
                continue;
            }
            let base = name.get(..i).unwrap_or_default().trim();
            if base.is_empty() {
                return None;
            }
            return Some(base);
        }
        i += 1;
    }
    None
}

fn strip_arity(name: &str) -> String {
    if let Some(tick) = name.rfind('`') {
        let rest = name.get(tick + 1..).unwrap_or_default();
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return name.get(..tick).unwrap_or_default().to_string();
        }
    }
    name.to_string()
}

pub(crate) fn generic_type_arg(name: &str) -> Option<&str> {
    let start = name.find('[')?;
    let inner = name.get(start + 1..).unwrap_or_default();
    if inner.trim_start().starts_with(']') {
        return None;
    }
    let mut depth = 1i32;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    let arg = inner.get(..idx).unwrap_or_default().trim();
                    if arg.is_empty() {
                        return None;
                    }
                    return Some(arg);
                }
            }
            _ => {}
        }
    }
    None
}

static REGISTRY: OnceLock<DotNetRegistry> = OnceLock::new();

pub fn registry() -> &'static DotNetRegistry {
    REGISTRY.get_or_init(DotNetRegistry::new)
}

/// Returns true if `method` is a known instance method implemented on any emulated `DotNetObject`
/// so static preflight allows calling it on expressions whose dynamic type is resolved at runtime.
pub fn is_known_dotnet_instance_method(method: &str) -> bool {
    matches!(
        method.to_ascii_lowercase().as_str(),
        // StringBuilder
        "append"
            | "appendline"
            | "appendformat"
            // Encoding
            | "getbytes"
            | "getstring"
            | "getpreamble"
            | "getbytecount"
            | "getcharcount"
            // ArrayList / collections
            | "addrange"
            | "removeat"
            | "reverse"
            | "sort"
            | "toarray"
            | "getrange"
            | "contains"
            | "indexof"
            | "lastindexof"
            // Regex / WildcardPattern
            | "ismatch"
            | "match"
            | "matches"
            | "replace"
            | "split"
            | "getgroupnames"
            // DateTime / DateTimeOffset / TimeSpan
            | "adddays"
            | "addhours"
            | "addminutes"
            | "addseconds"
            | "addmilliseconds"
            | "addmonths"
            | "addyears"
            | "addticks"
            | "touniversaltime"
            | "tolocaltime"
            | "toshortdatestring"
            | "tolongdatestring"
            | "toshorttimestring"
            | "tolongtimestring"
            | "tounixtimeseconds"
            | "tounixtimemilliseconds"
            | "negate"
            | "duration"
            | "subtract"
            // Console TextWriter
            | "write"
            | "writeline"
            // Live Process
            | "waitforexit"
            | "kill"
            | "refresh"
            // Common .NET object methods
            | "equals"
            | "gethashcode"
            | "tostring"
            | "gettype"
            | "clone"
            // XmlElement / XmlDocument
            | "getattribute"
            | "getelementsbytagname"
    )
}
