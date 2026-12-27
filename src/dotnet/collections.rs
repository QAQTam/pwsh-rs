use crate::value::{Value, ps_compare, ps_equals};

use super::{
    DotNetCtx, DotNetError, DotNetObject, DotNetRegistry, DotNetType, InvokeResult, wrap_obj,
};

pub fn register(reg: &mut DotNetRegistry) {
    reg.register(ArrayListType);
    reg.register(TupleType);

    // Common .NET exception hierarchy
    const EXCEPTIONS: &[(&str, &[&str])] = &[
        ("System.Exception", &["exception"]),
        ("System.SystemException", &["systemexception"]),
        ("System.ArgumentException", &["argumentexception"]),
        ("System.ArgumentNullException", &["argumentnullexception"]),
        ("System.ArgumentOutOfRangeException", &["argumentoutofrangeexception"]),
        ("System.InvalidOperationException", &["invalidoperationexception"]),
        ("System.FormatException", &["formatexception"]),
        ("System.NotSupportedException", &["notsupportedexception"]),
        ("System.NotImplementedException", &["notimplementedexception"]),
        ("System.DivideByZeroException", &["dividebyzeroexception"]),
        ("System.OverflowException", &["overflowexception"]),
        ("System.NullReferenceException", &["nullreferenceexception"]),
        ("System.IndexOutOfRangeException", &["indexoutofrangeexception"]),
        ("System.KeyNotFoundException", &["keynotfoundexception"]),
        ("System.TimeoutException", &["timeoutexception"]),
        ("System.IO.IOException", &["io.ioexception", "ioexception"]),
        (
            "System.IO.FileNotFoundException",
            &["io.filenotfoundexception", "filenotfoundexception"],
        ),
        (
            "System.IO.DirectoryNotFoundException",
            &["io.directorynotfoundexception", "directorynotfoundexception"],
        ),
        (
            "System.UnauthorizedAccessException",
            &["unauthorizedaccessexception"],
        ),
        (
            "System.Management.Automation.RuntimeException",
            &["runtimeexception"],
        ),
        (
            "System.Management.Automation.ItemNotFoundException",
            &["itemnotfoundexception"],
        ),
        (
            "System.Management.Automation.ActionPreferenceStopException",
            &["actionpreferencestopexception"],
        ),
        (
            "System.Management.Automation.CmdletInvocationException",
            &["cmdletinvocationexception"],
        ),
        (
            "System.Management.Automation.ParameterBindingException",
            &["parameterbindingexception"],
        ),
        (
            "System.Management.Automation.CommandNotFoundException",
            &["commandnotfoundexception"],
        ),
    ];
    for &(full, aliases) in EXCEPTIONS {
        reg.register(ExceptionType { full, aliases });
    }
}

pub fn make_exception_value(type_name: &str, message: String) -> Value {
    let static_name: &'static str = match type_name.to_ascii_lowercase().as_str() {
        "system.exception" | "exception" => "System.Exception",
        "system.systemexception" | "systemexception" => "System.SystemException",
        "system.argumentexception" | "argumentexception" => "System.ArgumentException",
        "system.argumentnullexception" | "argumentnullexception" => {
            "System.ArgumentNullException"
        }
        "system.argumentoutofrangeexception" | "argumentoutofrangeexception" => {
            "System.ArgumentOutOfRangeException"
        }
        "system.invalidoperationexception" | "invalidoperationexception" => {
            "System.InvalidOperationException"
        }
        "system.formatexception" | "formatexception" => "System.FormatException",
        "system.notsupportedexception" | "notsupportedexception" => "System.NotSupportedException",
        "system.notimplementedexception" | "notimplementedexception" => {
            "System.NotImplementedException"
        }
        "system.dividebyzeroexception" | "dividebyzeroexception" => "System.DivideByZeroException",
        "system.overflowexception" | "overflowexception" => "System.OverflowException",
        "system.nullreferenceexception" | "nullreferenceexception" => {
            "System.NullReferenceException"
        }
        "system.indexoutofrangeexception" | "indexoutofrangeexception" => {
            "System.IndexOutOfRangeException"
        }
        "system.keynotfoundexception" | "keynotfoundexception" => "System.KeyNotFoundException",
        "system.timeoutexception" | "timeoutexception" => "System.TimeoutException",
        "system.io.ioexception" | "ioexception" => "System.IO.IOException",
        "system.io.filenotfoundexception" | "filenotfoundexception" => {
            "System.IO.FileNotFoundException"
        }
        "system.io.directorynotfoundexception" | "directorynotfoundexception" => {
            "System.IO.DirectoryNotFoundException"
        }
        "system.unauthorizedaccessexception" | "unauthorizedaccessexception" => {
            "System.UnauthorizedAccessException"
        }
        "system.management.automation.itemnotfoundexception" | "itemnotfoundexception" => {
            "System.Management.Automation.ItemNotFoundException"
        }
        "system.management.automation.actionpreferencestopexception"
        | "actionpreferencestopexception" => {
            "System.Management.Automation.ActionPreferenceStopException"
        }
        "system.management.automation.cmdletinvocationexception" | "cmdletinvocationexception" => {
            "System.Management.Automation.CmdletInvocationException"
        }
        "system.management.automation.parameterbindingexception" | "parameterbindingexception" => {
            "System.Management.Automation.ParameterBindingException"
        }
        "system.management.automation.commandnotfoundexception" | "commandnotfoundexception" => {
            "System.Management.Automation.CommandNotFoundException"
        }
        _ => "System.Management.Automation.RuntimeException",
    };
    wrap_obj(ExceptionObj {
        type_name: static_name,
        message,
        inner: None,
    })
}

// --- [System.Collections.ArrayList] ---

#[derive(Debug)]
struct ArrayListObj {
    items: Vec<Value>,
}

impl DotNetObject for ArrayListObj {
    fn type_name(&self) -> &'static str {
        "System.Collections.ArrayList"
    }

    fn to_ps_string(&self) -> String {
        self.items
            .iter()
            .map(|v| v.to_ps_string())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn is_truthy(&self) -> bool {
        match self.items.len() {
            0 => false,
            1 => self.items[0].is_truthy(),
            _ => true,
        }
    }

    fn get_prop(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "count" | "length" => Value::Int(self.items.len() as i64),
            "capacity" => Value::Int(self.items.capacity() as i64),
            "isfixedsize" | "isreadonly" => Value::Bool(false),
            _ => Value::Null,
        }
    }

    fn get_index(&self, idx: &Value) -> Value {
        if let Value::Array(indices) = idx {
            return Value::Array(indices.iter().map(|i| self.get_index(i)).collect());
        }
        let Some(i) = idx.to_i64() else {
            return Value::Null;
        };
        let len = self.items.len() as i64;
        let pos = if i < 0 { len + i } else { i };
        if pos >= 0 && pos < len {
            self.items[pos as usize].clone()
        } else {
            Value::Null
        }
    }

    fn set_index(&mut self, idx: &Value, val: Value) -> Result<(), DotNetError> {
        let Some(i) = idx.to_i64() else {
            return Err(DotNetError::arg("ArrayList index must be an integer"));
        };
        let len = self.items.len() as i64;
        let pos = if i < 0 { len + i } else { i };
        if pos >= 0 && pos < len {
            self.items[pos as usize] = val;
            Ok(())
        } else {
            Err(DotNetError::runtime(
                "System.ArgumentOutOfRangeException",
                "Index was out of range.",
            ))
        }
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<InvokeResult, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "add" => {
                let item = args.first().cloned().unwrap_or(Value::Null);
                let idx = self.items.len() as i64;
                self.items.push(item);
                // .NET ArrayList.Add returns the inserted index!
                Ok(InvokeResult::Value(Value::Int(idx)))
            }
            "addrange" => {
                if let Some(a) = args.first() {
                    match a {
                        Value::Array(arr) => self.items.extend(arr.iter().cloned()),
                        Value::DotNetObj(obj) => {
                            if let Some(more) = obj.try_lock().ok().and_then(|g| g.as_items()) {
                                self.items.extend(more);
                            } else {
                                self.items.push(a.clone());
                            }
                        }
                        other => self.items.push(other.clone()),
                    }
                }
                Ok(InvokeResult::Value(Value::Null))
            }
            "insert" => {
                let idx = args.first().and_then(|v| v.to_i64()).unwrap_or(0);
                let val = args.get(1).cloned().unwrap_or(Value::Null);
                if idx < 0 || (idx as usize) > self.items.len() {
                    return Err(DotNetError::runtime(
                        "System.ArgumentOutOfRangeException",
                        "Insertion index out of range.",
                    ));
                }
                self.items.insert(idx as usize, val);
                Ok(InvokeResult::Value(Value::Null))
            }
            "remove" => {
                if let Some(target) = args.first() {
                    if let Some(pos) = self.items.iter().position(|v| ps_equals(v, target, false)) {
                        self.items.remove(pos);
                    }
                }
                Ok(InvokeResult::Value(Value::Null))
            }
            "removeat" => {
                let idx = args.first().and_then(|v| v.to_i64()).unwrap_or(-1);
                if idx < 0 || (idx as usize) >= self.items.len() {
                    return Err(DotNetError::runtime(
                        "System.ArgumentOutOfRangeException",
                        "Index out of range.",
                    ));
                }
                self.items.remove(idx as usize);
                Ok(InvokeResult::Value(Value::Null))
            }
            "clear" => {
                self.items.clear();
                Ok(InvokeResult::Value(Value::Null))
            }
            "contains" => {
                let needle = args.first().cloned().unwrap_or(Value::Null);
                Ok(InvokeResult::Value(Value::Bool(
                    self.items.iter().any(|v| ps_equals(v, &needle, false)),
                )))
            }
            "indexof" => {
                let needle = args.first().cloned().unwrap_or(Value::Null);
                let idx = self
                    .items
                    .iter()
                    .position(|v| ps_equals(v, &needle, false))
                    .map(|i| i as i64)
                    .unwrap_or(-1);
                Ok(InvokeResult::Value(Value::Int(idx)))
            }
            "lastindexof" => {
                let needle = args.first().cloned().unwrap_or(Value::Null);
                let idx = self
                    .items
                    .iter()
                    .rposition(|v| ps_equals(v, &needle, false))
                    .map(|i| i as i64)
                    .unwrap_or(-1);
                Ok(InvokeResult::Value(Value::Int(idx)))
            }
            "reverse" => {
                self.items.reverse();
                Ok(InvokeResult::Value(Value::Null))
            }
            "sort" => {
                self.items
                    .sort_by(|a, b| ps_compare(a, b, false).unwrap_or(std::cmp::Ordering::Equal));
                Ok(InvokeResult::Value(Value::Null))
            }
            "toarray" => Ok(InvokeResult::Value(Value::Array(self.items.clone()))),
            "getrange" => {
                let start = args.first().and_then(|v| v.to_i64()).unwrap_or(0).max(0) as usize;
                let count = args.get(1).and_then(|v| v.to_i64()).unwrap_or(0).max(0) as usize;
                let end = (start + count).min(self.items.len());
                let slice = if start <= self.items.len() {
                    self.items[start..end].to_vec()
                } else {
                    Vec::new()
                };
                Ok(InvokeResult::Value(wrap_obj(ArrayListObj { items: slice })))
            }
            "clone" => Ok(InvokeResult::Value(wrap_obj(ArrayListObj {
                items: self.items.clone(),
            }))),
            "tostring" => Ok(InvokeResult::Value(Value::String(self.to_ps_string()))),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.type_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn as_items(&self) -> Option<Vec<Value>> {
        Some(self.items.clone())
    }

    fn to_json_value(&self, depth: usize) -> serde_json::Value {
        if depth == 0 {
            serde_json::Value::String(self.to_ps_string())
        } else {
            serde_json::Value::Array(
                self.items
                    .iter()
                    .map(|v| v.to_json_value(depth - 1))
                    .collect(),
            )
        }
    }
}

struct ArrayListType;

impl DotNetType for ArrayListType {
    fn full_name(&self) -> &'static str {
        "System.Collections.ArrayList"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["collections.arraylist", "arraylist"]
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        let items = match args.first() {
            None => Vec::new(),
            Some(Value::Int(cap)) => Vec::with_capacity((*cap).max(0) as usize),
            Some(Value::Array(arr)) => arr.clone(),
            Some(Value::DotNetObj(obj)) => obj
                .try_lock()
                .ok()
                .and_then(|g| g.as_items())
                .unwrap_or_default(),
            Some(other) => vec![other.clone()],
        };
        Ok(wrap_obj(ArrayListObj { items }))
    }
}

// --- [System.Tuple] ---

#[derive(Debug)]
struct TupleObj {
    items: Vec<Value>,
}

impl DotNetObject for TupleObj {
    fn type_name(&self) -> &'static str {
        "System.Tuple"
    }

    fn to_ps_string(&self) -> String {
        let inner = self
            .items
            .iter()
            .map(|v| v.to_ps_string())
            .collect::<Vec<_>>()
            .join(", ");
        format!("({})", inner)
    }

    fn get_prop(&self, prop: &str) -> Value {
        let lower = prop.to_ascii_lowercase();
        if lower == "length" {
            return Value::Int(self.items.len() as i64);
        }
        if let Some(rest) = lower.strip_prefix("item") {
            if let Ok(n) = rest.parse::<usize>() {
                if n >= 1 && n <= self.items.len() {
                    return self.items[n - 1].clone();
                }
            }
        }
        Value::Null
    }

    fn get_index(&self, idx: &Value) -> Value {
        let Some(i) = idx.to_i64() else {
            return Value::Null;
        };
        let len = self.items.len() as i64;
        let pos = if i < 0 { len + i } else { i };
        if pos >= 0 && pos < len {
            self.items[pos as usize].clone()
        } else {
            Value::Null
        }
    }

    fn ps_equals(&self, other: &Value, case_sensitive: bool) -> bool {
        if let Value::DotNetObj(o) = other {
            if let Ok(guard) = o.try_lock() {
                if guard.type_name() == "System.Tuple" {
                    let len = guard.get_prop("Length").to_i64().unwrap_or(-1);
                    if len as usize != self.items.len() {
                        return false;
                    }
                    for (idx, item) in self.items.iter().enumerate() {
                        let rhs = guard.get_prop(&format!("Item{}", idx + 1));
                        if !ps_equals(item, &rhs, case_sensitive) {
                            return false;
                        }
                    }
                    return true;
                }
            }
        }
        false
    }
}

struct TupleType;

impl DotNetType for TupleType {
    fn full_name(&self) -> &'static str {
        "System.Tuple"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["tuple"]
    }

    fn invoke_static(
        &self,
        method: &str,
        args: &[Value],
        ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "create" | "new" => self.construct(args, ctx),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        if args.is_empty() || args.len() > 8 {
            return Err(DotNetError::arg("Tuple::Create expects 1 to 8 arguments"));
        }
        Ok(wrap_obj(TupleObj {
            items: args.to_vec(),
        }))
    }
}

// --- [System.Exception] hierarchy ---

#[derive(Debug)]
struct ExceptionObj {
    type_name: &'static str,
    message: String,
    inner: Option<Value>,
}

impl DotNetObject for ExceptionObj {
    fn type_name(&self) -> &'static str {
        self.type_name
    }

    fn to_ps_string(&self) -> String {
        if self.message.is_empty() {
            self.type_name.to_string()
        } else {
            format!("{}: {}", self.type_name, self.message)
        }
    }

    fn get_prop(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "message" => Value::String(self.message.clone()),
            "innerexception" => self.inner.clone().unwrap_or(Value::Null),
            "hresult" => Value::Int(-2146233088),
            "source" | "stacktrace" => Value::Null,
            _ => Value::Null,
        }
    }

    fn as_exception(&self) -> Option<(&str, String)> {
        Some((self.type_name, self.message.clone()))
    }

    fn is_instance_of(&self, target_lower: &str) -> bool {
        let t_short = target_lower.rsplit('.').next().unwrap_or(target_lower);
        if matches!(t_short, "exception" | "object") {
            return true;
        }
        if t_short == "systemexception" && self.type_name != "System.Exception" {
            return true;
        }
        if t_short == "argumentexception"
            && matches!(
                self.type_name,
                "System.ArgumentNullException" | "System.ArgumentOutOfRangeException"
            )
        {
            return true;
        }
        if t_short == "ioexception"
            && matches!(
                self.type_name,
                "System.IO.FileNotFoundException" | "System.IO.DirectoryNotFoundException"
            )
        {
            return true;
        }
        let full = self.type_name.to_ascii_lowercase();
        let short = self.short_name().to_ascii_lowercase();
        full == target_lower || short == target_lower || short == t_short
    }
}

struct ExceptionType {
    full: &'static str,
    aliases: &'static [&'static str],
}

impl DotNetType for ExceptionType {
    fn full_name(&self) -> &'static str {
        self.full
    }

    fn aliases(&self) -> &'static [&'static str] {
        self.aliases
    }

    fn construct(&self, args: &[Value], _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        let message = args
            .first()
            .map(|v| v.to_ps_string())
            .unwrap_or_else(|| format!("Exception of type '{}' was thrown.", self.full));
        let inner = args.get(1).cloned();
        Ok(wrap_obj(ExceptionObj {
            type_name: self.full,
            message,
            inner,
        }))
    }
}
