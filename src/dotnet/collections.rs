use crate::value::{Value, ps_compare, ps_equals};

use super::{
    DotNetCtx, DotNetError, DotNetObject, DotNetRegistry, DotNetType, InvokeResult, wrap_obj,
};

pub fn register(reg: &mut DotNetRegistry) {
    reg.register(ArrayListType);
    reg.register(ListType);
    reg.register(TupleType);

    // Common .NET exception hierarchy
    const EXCEPTIONS: &[(&str, &[&str])] = &[
        ("System.Exception", &["exception"]),
        ("System.SystemException", &["systemexception"]),
        ("System.ArgumentException", &["argumentexception"]),
        ("System.ArgumentNullException", &["argumentnullexception"]),
        (
            "System.ArgumentOutOfRangeException",
            &["argumentoutofrangeexception"],
        ),
        (
            "System.InvalidOperationException",
            &["invalidoperationexception"],
        ),
        ("System.FormatException", &["formatexception"]),
        ("System.NotSupportedException", &["notsupportedexception"]),
        (
            "System.NotImplementedException",
            &["notimplementedexception"],
        ),
        ("System.DivideByZeroException", &["dividebyzeroexception"]),
        ("System.OverflowException", &["overflowexception"]),
        ("System.NullReferenceException", &["nullreferenceexception"]),
        (
            "System.IndexOutOfRangeException",
            &["indexoutofrangeexception"],
        ),
        ("System.KeyNotFoundException", &["keynotfoundexception"]),
        ("System.TimeoutException", &["timeoutexception"]),
        ("System.IO.IOException", &["io.ioexception", "ioexception"]),
        (
            "System.IO.FileNotFoundException",
            &["io.filenotfoundexception", "filenotfoundexception"],
        ),
        (
            "System.IO.DirectoryNotFoundException",
            &[
                "io.directorynotfoundexception",
                "directorynotfoundexception",
            ],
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
        "system.argumentnullexception" | "argumentnullexception" => "System.ArgumentNullException",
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

// --- [System.Collections.Generic.List[T]] ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListElemKind {
    String,
    Int,
    Double,
    Bool,
    Char,
    Object,
}

fn parse_elem_kind(arg: &str) -> ListElemKind {
    let lower = arg.trim().to_ascii_lowercase();
    if super::generic_type_arg(&lower).is_some() {
        return ListElemKind::Object;
    }
    let t = lower.strip_prefix("system.").unwrap_or(&lower);
    match t {
        "string" => ListElemKind::String,
        "int" | "int32" | "int64" | "long" | "short" | "int16" | "byte" | "uint16" | "uint32"
        | "uint64" => ListElemKind::Int,
        "double" | "float" | "single" | "decimal" => ListElemKind::Double,
        "bool" | "boolean" => ListElemKind::Bool,
        "char" => ListElemKind::Char,
        _ => ListElemKind::Object,
    }
}

fn elem_type_name(kind: ListElemKind) -> &'static str {
    match kind {
        ListElemKind::String => "System.Collections.Generic.List`1[[System.String]]",
        ListElemKind::Int => "System.Collections.Generic.List`1[[System.Int32]]",
        ListElemKind::Double => "System.Collections.Generic.List`1[[System.Double]]",
        ListElemKind::Bool => "System.Collections.Generic.List`1[[System.Boolean]]",
        ListElemKind::Char => "System.Collections.Generic.List`1[[System.Char]]",
        ListElemKind::Object => "System.Collections.Generic.List`1[[System.Object]]",
    }
}

fn kind_matches(kind: ListElemKind, arg: &str) -> bool {
    parse_elem_kind(arg) == kind
}

fn coerce_elem(kind: ListElemKind, val: Value) -> Result<Value, DotNetError> {
    match kind {
        ListElemKind::Object => Ok(val),
        ListElemKind::String => {
            if val.is_null() {
                Ok(Value::Null)
            } else {
                Ok(Value::String(val.to_ps_string()))
            }
        }
        ListElemKind::Int => val.to_i64().map(Value::Int).ok_or_else(|| {
            DotNetError::arg(format!(
                "Cannot convert '{}' to System.Int32",
                val.to_ps_string()
            ))
        }),
        ListElemKind::Double => val.to_f64().map(Value::Float).ok_or_else(|| {
            DotNetError::arg(format!(
                "Cannot convert '{}' to System.Double",
                val.to_ps_string()
            ))
        }),
        ListElemKind::Bool => Ok(Value::Bool(!val.is_null() && val.is_truthy())),
        ListElemKind::Char => {
            let s = val.to_ps_string();
            let ch = s
                .chars()
                .next()
                .ok_or_else(|| DotNetError::arg("Cannot convert value to System.Char"))?;
            Ok(Value::String(ch.to_string()))
        }
    }
}

fn collection_items(val: &Value) -> Option<Vec<Value>> {
    match val {
        Value::Array(items) => Some(items.clone()),
        Value::DotNetObj(obj) => obj.try_lock().ok().and_then(|g| g.as_items()),
        _ => None,
    }
}

fn list_from_args(kind: ListElemKind, args: &[Value]) -> Result<ListObj, DotNetError> {
    if args.is_empty() {
        return Ok(ListObj {
            kind,
            items: Vec::new(),
        });
    }
    if args.len() == 1 {
        if let Value::Int(cap) = &args[0] {
            return Ok(ListObj {
                kind,
                items: Vec::with_capacity((*cap).max(0) as usize),
            });
        }
        if let Some(items) = collection_items(&args[0]) {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(coerce_elem(kind, item)?);
            }
            return Ok(ListObj { kind, items: out });
        }
    }
    let mut items = Vec::with_capacity(args.len());
    for arg in args {
        items.push(coerce_elem(kind, arg.clone())?);
    }
    Ok(ListObj { kind, items })
}

#[derive(Debug)]
struct ListObj {
    kind: ListElemKind,
    items: Vec<Value>,
}

impl ListObj {
    fn index_pos(&self, idx: i64) -> Option<usize> {
        let len = self.items.len() as i64;
        let pos = if idx < 0 { len + idx } else { idx };
        if pos >= 0 && pos < len {
            Some(pos as usize)
        } else {
            None
        }
    }

    fn coerce_needle(&self, val: Value) -> Value {
        coerce_elem(self.kind, val.clone()).unwrap_or(val)
    }
}

impl DotNetObject for ListObj {
    fn type_name(&self) -> &'static str {
        elem_type_name(self.kind)
    }

    fn short_name(&self) -> &'static str {
        "List`1"
    }

    fn to_ps_string(&self) -> String {
        elem_type_name(self.kind).to_string()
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
        self.index_pos(i)
            .map(|pos| self.items[pos].clone())
            .unwrap_or(Value::Null)
    }

    fn set_index(&mut self, idx: &Value, val: Value) -> Result<(), DotNetError> {
        let Some(i) = idx.to_i64() else {
            return Err(DotNetError::arg("List index must be an integer"));
        };
        let Some(pos) = self.index_pos(i) else {
            return Err(DotNetError::runtime(
                "System.ArgumentOutOfRangeException",
                "Index was out of range.",
            ));
        };
        self.items[pos] = coerce_elem(self.kind, val)?;
        Ok(())
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<InvokeResult, DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "add" => {
                let item = args.first().cloned().unwrap_or(Value::Null);
                self.items.push(coerce_elem(self.kind, item)?);
                Ok(InvokeResult::Value(Value::Null))
            }
            "addrange" => {
                if let Some(a) = args.first() {
                    if let Some(more) = collection_items(a) {
                        for item in more {
                            self.items.push(coerce_elem(self.kind, item)?);
                        }
                    } else {
                        self.items.push(coerce_elem(self.kind, a.clone())?);
                    }
                }
                Ok(InvokeResult::Value(Value::Null))
            }
            "insert" => {
                let idx = args.first().and_then(|v| v.to_i64()).unwrap_or(0);
                let val = args.get(1).cloned().unwrap_or(Value::Null);
                if idx < 0 || idx as usize > self.items.len() {
                    return Err(DotNetError::runtime(
                        "System.ArgumentOutOfRangeException",
                        "Insertion index out of range.",
                    ));
                }
                self.items
                    .insert(idx as usize, coerce_elem(self.kind, val)?);
                Ok(InvokeResult::Value(Value::Null))
            }
            "remove" => {
                if let Some(target) = args.first() {
                    let needle = self.coerce_needle(target.clone());
                    if let Some(pos) = self.items.iter().position(|v| ps_equals(v, &needle, false))
                    {
                        self.items.remove(pos);
                    }
                }
                Ok(InvokeResult::Value(Value::Null))
            }
            "removeat" => {
                let idx = args.first().and_then(|v| v.to_i64()).unwrap_or(-1);
                if idx < 0 || idx as usize >= self.items.len() {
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
                let needle = self.coerce_needle(args.first().cloned().unwrap_or(Value::Null));
                Ok(InvokeResult::Value(Value::Bool(
                    self.items.iter().any(|v| ps_equals(v, &needle, false)),
                )))
            }
            "indexof" => {
                let needle = self.coerce_needle(args.first().cloned().unwrap_or(Value::Null));
                let idx = self
                    .items
                    .iter()
                    .position(|v| ps_equals(v, &needle, false))
                    .map(|i| i as i64)
                    .unwrap_or(-1);
                Ok(InvokeResult::Value(Value::Int(idx)))
            }
            "lastindexof" => {
                let needle = self.coerce_needle(args.first().cloned().unwrap_or(Value::Null));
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
                Ok(InvokeResult::Value(wrap_obj(ListObj {
                    kind: self.kind,
                    items: slice,
                })))
            }
            "clone" => Ok(InvokeResult::Value(wrap_obj(ListObj {
                kind: self.kind,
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

    fn is_instance_of(&self, target_lower: &str) -> bool {
        let flat = target_lower.replace(' ', "");
        let base = flat.strip_prefix("system.").unwrap_or(&flat);
        let is_list = base.starts_with("collections.generic.list")
            || base.starts_with("list`1")
            || base.starts_with("list[");
        if !is_list {
            return false;
        }
        match super::generic_type_arg(&flat) {
            Some(arg) => kind_matches(self.kind, arg),
            None => true,
        }
    }
}

struct ListType;

impl DotNetType for ListType {
    fn full_name(&self) -> &'static str {
        "System.Collections.Generic.List`1"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["collections.generic.list", "generic.list"]
    }

    fn construct(&self, args: &[Value], ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        self.construct_named(self.full_name(), args, ctx)
    }

    fn construct_named(
        &self,
        requested_name: &str,
        args: &[Value],
        _ctx: &DotNetCtx<'_>,
    ) -> Result<Value, DotNetError> {
        let kind = super::generic_type_arg(requested_name)
            .map(parse_elem_kind)
            .unwrap_or(ListElemKind::Object);
        Ok(wrap_obj(list_from_args(kind, args)?))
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
