use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

const HT_INDEX_THRESHOLD: usize = 8;
const HT_COMPACT_MIN_LEN: usize = 16;

/// Ordered, case-insensitive PowerShell hashtable.
/// Preserves insertion order and original key casing, lazily builds a lowercase
/// hash index once live entries exceed `HT_INDEX_THRESHOLD` so tiny tables avoid
/// allocating a HashMap, and uses tombstone slots + amortized compaction so
/// removing from the head or middle is O(1) amortized instead of O(n).
#[derive(Debug, Clone, Default)]
pub struct PsHashtable {
    entries: Vec<Option<(String, Value)>>,
    live_len: usize,
    index: Option<HashMap<String, usize>>,
}

fn live_entry_ref(slot: &Option<(String, Value)>) -> Option<&(String, Value)> {
    slot.as_ref()
}

fn live_entry_mut(slot: &mut Option<(String, Value)>) -> Option<&mut (String, Value)> {
    slot.as_mut()
}

fn live_entry_owned(slot: Option<(String, Value)>) -> Option<(String, Value)> {
    slot
}

impl PsHashtable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(cap: usize) -> Self {
        let index = if cap > HT_INDEX_THRESHOLD {
            Some(HashMap::with_capacity(cap))
        } else {
            None
        };
        Self {
            entries: Vec::with_capacity(cap),
            live_len: 0,
            index,
        }
    }

    pub fn from_entries(entries: Vec<(String, Value)>) -> Self {
        let mut ht = Self::with_capacity(entries.len());
        for (k, v) in entries {
            ht.insert(k, v);
        }
        ht
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.live_len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_len == 0
    }

    #[inline]
    pub fn iter(
        &self,
    ) -> std::iter::FilterMap<
        std::slice::Iter<'_, Option<(String, Value)>>,
        fn(&Option<(String, Value)>) -> Option<&(String, Value)>,
    > {
        self.entries.iter().filter_map(live_entry_ref)
    }

    #[inline]
    pub fn iter_mut(
        &mut self,
    ) -> std::iter::FilterMap<
        std::slice::IterMut<'_, Option<(String, Value)>>,
        fn(&mut Option<(String, Value)>) -> Option<&mut (String, Value)>,
    > {
        self.entries.iter_mut().filter_map(live_entry_mut)
    }

    pub fn into_entries(self) -> Vec<(String, Value)> {
        self.entries
            .into_iter()
            .filter_map(live_entry_owned)
            .collect()
    }

    pub fn to_entries_vec(&self) -> Vec<(String, Value)> {
        let mut out = Vec::with_capacity(self.live_len);
        for kv in self.iter() {
            out.push(kv.clone());
        }
        out
    }

    fn find_index(&self, key: &str) -> Option<usize> {
        if let Some(ref map) = self.index {
            if key.bytes().any(|b| b.is_ascii_uppercase()) {
                map.get(&key.to_ascii_lowercase()).copied()
            } else {
                map.get(key).copied()
            }
        } else {
            self.entries
                .iter()
                .position(|slot| matches!(slot, Some((k, _)) if k.eq_ignore_ascii_case(key)))
        }
    }

    #[inline]
    pub fn contains_key(&self, key: &str) -> bool {
        self.find_index(key).is_some()
    }

    #[inline]
    pub fn get(&self, key: &str) -> Option<&Value> {
        let idx = self.find_index(key)?;
        self.entries.get(idx)?.as_ref().map(|(_, v)| v)
    }

    pub fn insert(&mut self, key: String, value: Value) {
        if let Some(pos) = self.find_index(&key) {
            if let Some(slot) = &mut self.entries[pos] {
                slot.1 = value;
            }
            return;
        }
        let pos = self.entries.len();
        self.live_len += 1;
        if let Some(ref mut map) = self.index {
            map.insert(key.to_ascii_lowercase(), pos);
            self.entries.push(Some((key, value)));
        } else {
            self.entries.push(Some((key, value)));
            if self.live_len > HT_INDEX_THRESHOLD {
                self.compact_and_rebuild_index();
            }
        }
    }

    pub fn insert_unique(&mut self, key: String, value: Value) -> Result<(), String> {
        if self.contains_key(&key) {
            return Err(format!("Item with key '{}' has already been added", key));
        }
        self.insert(key, value);
        Ok(())
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let pos = self.find_index(key)?;
        let (removed_key, removed_val) = self.entries[pos].take()?;
        self.live_len -= 1;

        if let Some(ref mut map) = self.index {
            if removed_key.bytes().any(|b| b.is_ascii_uppercase()) {
                map.remove(&removed_key.to_ascii_lowercase());
            } else {
                map.remove(&removed_key);
            }
        }

        while matches!(self.entries.last(), Some(None)) {
            self.entries.pop();
        }

        if self.live_len <= HT_INDEX_THRESHOLD {
            self.index = None;
            if self.entries.len() > HT_INDEX_THRESHOLD * 2 {
                self.entries.retain(Option::is_some);
            }
        } else if self.entries.len() > HT_COMPACT_MIN_LEN && self.live_len * 2 < self.entries.len()
        {
            self.compact_and_rebuild_index();
        }

        Some(removed_val)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.live_len = 0;
        self.index = None;
    }

    fn compact_and_rebuild_index(&mut self) {
        self.entries.retain(Option::is_some);
        if self.live_len > HT_INDEX_THRESHOLD {
            let mut map = HashMap::with_capacity(self.live_len);
            for (i, slot) in self.entries.iter().enumerate() {
                if let Some((k, _)) = slot {
                    map.insert(k.to_ascii_lowercase(), i);
                }
            }
            self.index = Some(map);
        } else {
            self.index = None;
        }
    }
}

impl FromIterator<(String, Value)> for PsHashtable {
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        let mut ht = Self::with_capacity(lower);
        for (k, v) in iter {
            ht.insert(k, v);
        }
        ht
    }
}

impl<'a> IntoIterator for &'a PsHashtable {
    type Item = &'a (String, Value);
    type IntoIter = std::iter::FilterMap<
        std::slice::Iter<'a, Option<(String, Value)>>,
        fn(&Option<(String, Value)>) -> Option<&(String, Value)>,
    >;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl IntoIterator for PsHashtable {
    type Item = (String, Value);
    type IntoIter = std::iter::FilterMap<
        std::vec::IntoIter<Option<(String, Value)>>,
        fn(Option<(String, Value)>) -> Option<(String, Value)>,
    >;
    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter().filter_map(live_entry_owned)
    }
}

/// Structured filesystem item (corresponds to System.IO.FileInfo / DirectoryInfo).
#[derive(Debug, Clone)]
pub struct FsEntry {
    pub path: PathBuf,
    pub parent: PathBuf,
    pub rel_name: String,
    pub file_name: String,
    pub is_dir: bool,
    pub len: u64,
    pub mtime: SystemTime,
    /// Win32 file attributes captured with the directory entry. `0` means unknown.
    pub attrs: u32,
}

impl FsEntry {
    pub fn mode_string(&self) -> String {
        if self.attrs != 0 {
            crate::platform::format_pwsh_mode_from_attrs(self.attrs)
        } else {
            crate::platform::format_pwsh_mode(&self.path)
        }
    }
}

/// Structured Select-String match result (corresponds to Microsoft.PowerShell.Commands.MatchInfo).
#[derive(Debug, Clone)]
pub struct MatchInfo {
    pub path: Option<String>,
    pub line_number: usize,
    pub line: String,
    pub pre_context: Vec<String>,
    pub post_context: Vec<String>,
    pub has_context: bool,
}

impl MatchInfo {
    pub fn display_line(&self) -> String {
        if !self.has_context {
            return match &self.path {
                Some(p) => format!("{}:{}:{}", p, self.line_number, self.line),
                None => self.line.clone(),
            };
        }
        let eol = if cfg!(windows) { "\r\n" } else { "\n" };
        let mut out = Vec::new();
        let pre_start = self.line_number.saturating_sub(self.pre_context.len());
        for (idx, text) in self.pre_context.iter().enumerate() {
            let ln = pre_start + idx;
            match &self.path {
                Some(p) => out.push(format!("  {}:{}:{}", p, ln, text)),
                None => out.push(format!("  {}", text)),
            }
        }
        match &self.path {
            Some(p) => out.push(format!("> {}:{}:{}", p, self.line_number, self.line)),
            None => out.push(format!("> {}", self.line)),
        }
        for (idx, text) in self.post_context.iter().enumerate() {
            let ln = self.line_number + 1 + idx;
            match &self.path {
                Some(p) => out.push(format!("  {}:{}:{}", p, ln, text)),
                None => out.push(format!("  {}", text)),
            }
        }
        out.join(eol)
    }
}

/// Core PowerShell-rs dynamic value carried through expressions and object pipelines.
#[derive(Debug, Clone)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Array(Vec<Value>),
    /// Ordered key-value map for PSCustomObject / Select-Object / ConvertFrom-Json objects.
    Object(Vec<(String, Value)>),
    /// Hashtable (`@{ k = v }`), supports `['key']` indexing in PowerShell unlike PSCustomObject.
    Hashtable(PsHashtable),
    FsEntry(FsEntry),
    PathInfo(String),
    MatchInfo(MatchInfo),
    ScriptBlock(crate::ast::Script),
    /// PowerShell type literal (e.g. `[int]`, `[object[]]`, `[string]`).
    Type(String),
    /// Emulated .NET object instance (`[StringBuilder]`, `[ArrayList]`, `[DateTime]`, `[DBNull]`, etc.).
    DotNetObj(Arc<Mutex<dyn crate::dotnet::DotNetObject>>),
    /// Raw stdout bytes from external native processes (preserved faithfully without re-formatting).
    RawBytes(Vec<u8>),
}

impl Value {
    pub fn is_null(&self) -> bool {
        match self {
            Value::Null => true,
            Value::DotNetObj(obj) => obj
                .try_lock()
                .map(|g| g.is_automation_null())
                .unwrap_or(false),
            _ => false,
        }
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self, Value::Int(_) | Value::Float(_))
    }

    /// PowerShell truthiness rules (`LanguagePrimitives.IsTrue`).
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Bool(b) => *b,
            Value::Int(n) => *n != 0,
            Value::Float(f) => *f != 0.0 && !f.is_nan(),
            Value::String(s) => !s.is_empty(),
            Value::Array(items) => match items.len() {
                0 => false,
                1 => items[0].is_truthy(),
                _ => true,
            },
            Value::Object(_)
            | Value::Hashtable(_)
            | Value::FsEntry(_)
            | Value::PathInfo(_)
            | Value::MatchInfo(_)
            | Value::ScriptBlock(_)
            | Value::Type(_) => true,
            Value::DotNetObj(obj) => obj.lock().map(|g| g.is_truthy()).unwrap_or(true),
            Value::RawBytes(b) => !b.is_empty(),
        }
    }

    pub fn to_i64(&self) -> Option<i64> {
        match self {
            Value::Null => Some(0),
            Value::Bool(b) => Some(if *b { 1 } else { 0 }),
            Value::Int(n) => Some(*n),
            Value::Float(f) => Some(*f as i64),
            Value::String(s) => {
                let t = s.trim();
                if t.is_empty() {
                    Some(0)
                } else if let Ok(n) = t.parse::<i64>() {
                    Some(n)
                } else {
                    t.parse::<f64>().ok().map(|f| f.round() as i64)
                }
            }
            Value::DotNetObj(obj) => obj
                .try_lock()
                .ok()
                .and_then(|g| g.as_char_code().map(|c| c as i64)),
            _ => None,
        }
    }

    pub fn to_f64(&self) -> Option<f64> {
        match self {
            Value::Null => Some(0.0),
            Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            Value::Int(n) => Some(*n as f64),
            Value::Float(f) => Some(*f),
            Value::String(s) => {
                let t = s.trim();
                if t.is_empty() {
                    Some(0.0)
                } else {
                    t.parse::<f64>().ok()
                }
            }
            _ => None,
        }
    }

    /// Convert to PowerShell string representation (used in string interpolation, Write-Output, etc.).
    pub fn to_ps_string(&self) -> String {
        match self {
            Value::Null => String::new(),
            Value::Bool(true) => "True".into(),
            Value::Bool(false) => "False".into(),
            Value::Int(n) => n.to_string(),
            Value::Float(f) => format_ps_float(*f),
            Value::String(s) => s.clone(),
            Value::Array(items) => items
                .iter()
                .map(|v| v.to_ps_string())
                .collect::<Vec<_>>()
                .join(" "),
            Value::Object(entries) => {
                let is_err_record = entries.iter().any(|(k, _)| k == "ErrorType")
                    && entries.iter().any(|(k, _)| k == "FullyQualifiedErrorId");
                if is_err_record {
                    if let Some((_, msg)) = entries.iter().find(|(k, _)| k == "Message") {
                        return msg.to_ps_string();
                    }
                }
                // Get-Process / Stop-Process -PassThru project this exact property
                // set. System.Diagnostics.Process.ToString() is the type plus the
                // process name, not the property bag. Table view still uses the
                // properties themselves.
                if let Some(rendered) = diagnostics_process_display(entries) {
                    return rendered;
                }
                let inner = entries
                    .iter()
                    .map(|(k, v)| format!("{}={}", k, v.to_ps_string()))
                    .collect::<Vec<_>>()
                    .join("; ");
                format!("@{{{}}}", inner)
            }
            Value::Hashtable(ht) => {
                let inner = ht
                    .iter()
                    .map(|(k, v)| format!("{}={}", k, v.to_ps_string()))
                    .collect::<Vec<_>>()
                    .join("; ");
                format!("@{{{}}}", inner)
            }
            Value::FsEntry(e) => e.path.to_string_lossy().into_owned(),
            Value::PathInfo(p) => p.clone(),
            Value::MatchInfo(m) => m.display_line(),
            Value::ScriptBlock(_) => "<ScriptBlock>".into(),
            Value::Type(t) => t.clone(),
            Value::DotNetObj(obj) => obj.lock().map(|g| g.to_ps_string()).unwrap_or_default(),
            Value::RawBytes(b) => String::from_utf8_lossy(b).into_owned(),
        }
    }

    /// Returns `(short_name, full_name)` matching PowerShell `.GetType()` metadata.
    pub fn ps_type_info(&self) -> (&'static str, &'static str) {
        match self {
            Value::Null => ("Null", "System.Object"),
            Value::Bool(_) => ("Boolean", "System.Boolean"),
            Value::Int(n) => {
                if *n >= i32::MIN as i64 && *n <= i32::MAX as i64 {
                    ("Int32", "System.Int32")
                } else {
                    ("Int64", "System.Int64")
                }
            }
            Value::Float(_) => ("Double", "System.Double"),
            Value::String(_) => ("String", "System.String"),
            Value::Array(_) => ("Object[]", "System.Object[]"),
            Value::Object(_) => (
                "PSCustomObject",
                "System.Management.Automation.PSCustomObject",
            ),
            Value::Hashtable(_) => ("Hashtable", "System.Collections.Hashtable"),
            Value::FsEntry(e) => {
                if e.is_dir {
                    ("DirectoryInfo", "System.IO.DirectoryInfo")
                } else {
                    ("FileInfo", "System.IO.FileInfo")
                }
            }
            Value::PathInfo(_) => ("PathInfo", "System.Management.Automation.PathInfo"),
            Value::MatchInfo(_) => ("MatchInfo", "Microsoft.PowerShell.Commands.MatchInfo"),
            Value::ScriptBlock(_) => ("ScriptBlock", "System.Management.Automation.ScriptBlock"),
            Value::Type(_) => ("RuntimeType", "System.RuntimeType"),
            Value::DotNetObj(obj) => obj
                .lock()
                .map(|g| (g.short_name(), g.type_name()))
                .unwrap_or(("Object", "System.Object")),
            Value::RawBytes(_) => ("Byte[]", "System.Byte[]"),
        }
    }

    /// Case-insensitive property lookup matching PowerShell object semantics.
    pub fn get_property(&self, prop: &str) -> Value {
        let lower = prop.to_ascii_lowercase();
        if lower == "psobject" {
            let props = match self {
                Value::Object(entries) => entries
                    .iter()
                    .map(|(k, v)| {
                        Value::Object(vec![
                            ("Name".into(), Value::String(k.clone())),
                            ("Value".into(), v.clone()),
                        ])
                    })
                    .collect(),
                Value::Hashtable(ht) => ht
                    .iter()
                    .map(|(k, v)| {
                        Value::Object(vec![
                            ("Name".into(), Value::String(k.clone())),
                            ("Value".into(), v.clone()),
                        ])
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let (_, full) = self.ps_type_info();
            let type_names = match self {
                Value::Object(entries) => build_object_type_names(entries),
                _ => vec![Value::String(full.into())],
            };
            return Value::Object(vec![
                ("Properties".into(), Value::Array(props)),
                ("TypeNames".into(), Value::Array(type_names)),
            ]);
        }
        match self {
            Value::Null => match lower.as_str() {
                "count" | "length" => Value::Int(0),
                _ => Value::Null,
            },
            Value::String(s) => match lower.as_str() {
                "length" => {
                    let len = if s.is_ascii() {
                        s.len()
                    } else {
                        s.encode_utf16().count()
                    };
                    Value::Int(len as i64)
                }
                "count" => Value::Int(1),
                "guid" if s.len() == 36 => Value::String(s.clone()),
                _ => Value::Null,
            },
            Value::Int(_) | Value::Float(_) | Value::Bool(_) => match lower.as_str() {
                "count" | "length" => Value::Int(1),
                _ => Value::Null,
            },
            Value::Type(t) => match lower.as_str() {
                "fullname" => Value::String(t.clone()),
                "name" => Value::String(t.rsplit('.').next().unwrap_or(t).to_string()),
                _ => Value::Null,
            },
            Value::Array(items) => match lower.as_str() {
                "count" | "length" => Value::Int(items.len() as i64),
                _ => {
                    // PowerShell member-access enumeration: `$array.Prop` maps over elements!
                    let mut out = Vec::new();
                    for item in items {
                        let v = item.get_property(prop);
                        if !v.is_null() {
                            out.push(v);
                        }
                    }
                    match out.len() {
                        0 => Value::Null,
                        1 => out.into_iter().next().unwrap(),
                        _ => Value::Array(out),
                    }
                }
            },
            Value::Object(entries) => {
                if lower == "pstypenames" {
                    return Value::Array(build_object_type_names(entries));
                }
                if let Some((_, v)) = entries.iter().find(|(k, _)| k.eq_ignore_ascii_case(prop)) {
                    return v.clone();
                }
                if lower == "count" {
                    return Value::Int(1);
                }
                Value::Null
            }
            Value::Hashtable(ht) => {
                if let Some(v) = ht.get(prop) {
                    return v.clone();
                }
                if lower == "count" {
                    return Value::Int(ht.len() as i64);
                }
                if lower == "keys" {
                    return Value::Array(
                        ht.iter().map(|(k, _)| Value::String(k.clone())).collect(),
                    );
                }
                if lower == "values" {
                    return Value::Array(ht.iter().map(|(_, v)| v.clone()).collect());
                }
                Value::Null
            }
            Value::FsEntry(e) => match lower.as_str() {
                "name" => Value::String(e.file_name.clone()),
                "fullname" => Value::String(e.path.to_string_lossy().into_owned()),
                "length" => {
                    if e.is_dir {
                        Value::Null
                    } else {
                        Value::Int(e.len as i64)
                    }
                }
                "extension" => Value::String(
                    e.path
                        .extension()
                        .map(|x| format!(".{}", x.to_string_lossy()))
                        .unwrap_or_default(),
                ),
                "basename" => Value::String(
                    e.path
                        .file_stem()
                        .map(|x| x.to_string_lossy().into_owned())
                        .unwrap_or_else(|| e.file_name.clone()),
                ),
                "psiscontainer" => Value::Bool(e.is_dir),
                "directoryname" => Value::String(e.parent.to_string_lossy().into_owned()),
                "mode" => Value::String(e.mode_string()),
                "lastwritetime" => crate::dotnet::datetime::make_datetime_from_system_time(e.mtime),
                "creationtime" => std::fs::metadata(&e.path)
                    .and_then(|m| m.created())
                    .map(crate::dotnet::datetime::make_datetime_from_system_time)
                    .unwrap_or(Value::Null),
                "lastaccesstime" => std::fs::metadata(&e.path)
                    .and_then(|m| m.accessed())
                    .map(crate::dotnet::datetime::make_datetime_from_system_time)
                    .unwrap_or(Value::Null),
                _ => Value::Null,
            },
            Value::PathInfo(p) => match lower.as_str() {
                "path" | "providerpath" => Value::String(p.clone()),
                _ => Value::Null,
            },
            Value::MatchInfo(m) => match lower.as_str() {
                "line" => Value::String(m.line.clone()),
                "linenumber" => Value::Int(m.line_number as i64),
                "path" => Value::String(m.path.clone().unwrap_or_else(|| "InputStream".into())),
                "filename" => {
                    let fname = m
                        .path
                        .as_deref()
                        .and_then(|p| Path::new(p).file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "InputStream".into());
                    Value::String(fname)
                }
                "context" => {
                    if m.has_context {
                        Value::Object(vec![
                            (
                                "PreContext".into(),
                                Value::Array(
                                    m.pre_context.iter().cloned().map(Value::String).collect(),
                                ),
                            ),
                            (
                                "PostContext".into(),
                                Value::Array(
                                    m.post_context.iter().cloned().map(Value::String).collect(),
                                ),
                            ),
                        ])
                    } else {
                        Value::Null
                    }
                }
                _ => Value::Null,
            },
            Value::DotNetObj(obj) => obj.lock().map(|g| g.get_prop(prop)).unwrap_or(Value::Null),
            _ => Value::Null,
        }
    }

    /// Index access `$val[idx]` with PowerShell negative index and array slice `$val[0..2]` support.
    pub fn get_index(&self, idx: &Value) -> Value {
        if let Value::Array(indices) = idx {
            let mut out = Vec::with_capacity(indices.len());
            for sub in indices {
                out.push(self.get_index(sub));
            }
            return Value::Array(out);
        }
        match self {
            Value::Array(items) => {
                let Some(i) = idx.to_i64() else {
                    return Value::Null;
                };
                let len = items.len() as i64;
                let pos = if i < 0 { len + i } else { i };
                if pos >= 0 && pos < len {
                    items[pos as usize].clone()
                } else {
                    Value::Null
                }
            }
            Value::String(s) => {
                let Some(i) = idx.to_i64() else {
                    return Value::Null;
                };
                if s.is_ascii() {
                    let bytes = s.as_bytes();
                    let len = bytes.len() as i64;
                    let pos = if i < 0 { len + i } else { i };
                    if pos >= 0 && pos < len {
                        Value::String((bytes[pos as usize] as char).to_string())
                    } else {
                        Value::Null
                    }
                } else {
                    let pos = if i < 0 {
                        let len = s.encode_utf16().count() as i64;
                        len + i
                    } else {
                        i
                    };
                    if pos >= 0 {
                        match s.encode_utf16().nth(pos as usize) {
                            Some(u) => crate::dotnet::primitives::make_char_from_utf16(u),
                            None => Value::Null,
                        }
                    } else {
                        Value::Null
                    }
                }
            }
            Value::Hashtable(ht) => {
                let key = idx.to_ps_string();
                ht.get(&key).cloned().unwrap_or(Value::Null)
            }
            Value::DotNetObj(obj) => obj.lock().map(|g| g.get_index(idx)).unwrap_or(Value::Null),
            _ => Value::Null,
        }
    }

    /// Convert to `serde_json::Value` respecting PowerShell `-Depth` truncation.
    pub fn to_json_value(&self, depth: usize) -> serde_json::Value {
        match self {
            Value::Null => serde_json::Value::Null,
            Value::Bool(b) => serde_json::Value::Bool(*b),
            Value::Int(n) => serde_json::Value::Number((*n).into()),
            Value::Float(f) => serde_json::Number::from_f64(*f)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null),
            Value::String(s) => serde_json::Value::String(s.clone()),
            Value::Array(items) => {
                if depth == 0 {
                    serde_json::Value::String(self.to_ps_string())
                } else {
                    serde_json::Value::Array(
                        items.iter().map(|v| v.to_json_value(depth - 1)).collect(),
                    )
                }
            }
            Value::Object(entries) => {
                if depth == 0 {
                    serde_json::Value::String(self.to_ps_string())
                } else {
                    let mut map = serde_json::Map::new();
                    for (k, v) in entries {
                        map.insert(k.clone(), v.to_json_value(depth - 1));
                    }
                    serde_json::Value::Object(map)
                }
            }
            Value::Hashtable(ht) => {
                if depth == 0 {
                    serde_json::Value::String(self.to_ps_string())
                } else {
                    let mut map = serde_json::Map::new();
                    for (k, v) in ht.iter() {
                        map.insert(k.clone(), v.to_json_value(depth - 1));
                    }
                    serde_json::Value::Object(map)
                }
            }
            Value::FsEntry(e) => {
                if depth == 0 {
                    serde_json::Value::String(e.path.to_string_lossy().into_owned())
                } else {
                    let mut map = serde_json::Map::new();
                    map.insert(
                        "Name".into(),
                        serde_json::Value::String(e.file_name.clone()),
                    );
                    map.insert(
                        "FullName".into(),
                        serde_json::Value::String(e.path.to_string_lossy().into_owned()),
                    );
                    if !e.is_dir {
                        map.insert("Length".into(), serde_json::Value::Number(e.len.into()));
                    }
                    serde_json::Value::Object(map)
                }
            }
            Value::PathInfo(p) => {
                if depth == 0 {
                    serde_json::Value::String(p.clone())
                } else {
                    let mut map = serde_json::Map::new();
                    map.insert("Path".into(), serde_json::Value::String(p.clone()));
                    serde_json::Value::Object(map)
                }
            }
            Value::MatchInfo(m) => {
                if depth == 0 {
                    serde_json::Value::String(m.display_line())
                } else {
                    let mut map = serde_json::Map::new();
                    map.insert("Line".into(), serde_json::Value::String(m.line.clone()));
                    map.insert(
                        "LineNumber".into(),
                        serde_json::Value::Number((m.line_number as u64).into()),
                    );
                    map.insert(
                        "Path".into(),
                        serde_json::Value::String(
                            m.path.clone().unwrap_or_else(|| "InputStream".into()),
                        ),
                    );
                    serde_json::Value::Object(map)
                }
            }
            Value::ScriptBlock(_) => serde_json::Value::String("<ScriptBlock>".into()),
            Value::Type(t) => serde_json::Value::String(t.clone()),
            Value::DotNetObj(obj) => obj
                .lock()
                .map(|g| g.to_json_value(depth))
                .unwrap_or(serde_json::Value::Null),
            Value::RawBytes(b) => {
                serde_json::Value::String(String::from_utf8_lossy(b).into_owned())
            }
        }
    }

    pub fn from_json_value(j: serde_json::Value) -> Value {
        Self::from_json_value_inner(j, false)
    }

    pub fn from_json_value_as_hashtable(j: serde_json::Value) -> Value {
        Self::from_json_value_inner(j, true)
    }

    fn from_json_value_inner(j: serde_json::Value, as_hashtable: bool) -> Value {
        match j {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(b) => Value::Bool(b),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Value::Int(i)
                } else if let Some(f) = n.as_f64() {
                    Value::Float(f)
                } else {
                    Value::String(n.to_string())
                }
            }
            serde_json::Value::String(s) => Value::String(s),
            serde_json::Value::Array(arr) => Value::Array(
                arr.into_iter()
                    .map(|item| Self::from_json_value_inner(item, as_hashtable))
                    .collect(),
            ),
            serde_json::Value::Object(map) => {
                let entries: Vec<(String, Value)> = map
                    .into_iter()
                    .map(|(k, v)| (k, Self::from_json_value_inner(v, as_hashtable)))
                    .collect();
                if as_hashtable {
                    Value::Hashtable(PsHashtable::from_entries(entries))
                } else {
                    Value::Object(entries)
                }
            }
        }
    }
}

pub fn format_ps_float(f: f64) -> String {
    if f.fract() == 0.0 && f.is_finite() && f.abs() < 1e15 {
        format!("{}", f as i64)
    } else {
        f.to_string()
    }
}

/// Compare two Values following PowerShell rules (LHS drives coercion; strings case-insensitive by default).
pub fn ps_compare(lhs: &Value, rhs: &Value, case_sensitive: bool) -> Option<Ordering> {
    if let Value::DotNetObj(a) = lhs {
        if let Ok(guard) = a.try_lock() {
            if let Some(ord) = guard.ps_compare(rhs) {
                return Some(ord);
            }
        }
    }
    if let Value::DotNetObj(b) = rhs {
        if let Ok(guard) = b.try_lock() {
            if let Some(ord) = guard.ps_compare(lhs) {
                return Some(ord.reverse());
            }
        }
    }
    match (lhs, rhs) {
        (Value::Null, Value::Null) => Some(Ordering::Equal),
        (Value::Null, _) => Some(Ordering::Less),
        (_, Value::Null) => Some(Ordering::Greater),
        (Value::Bool(a), Value::Bool(b)) => Some(a.cmp(b)),
        (Value::Int(a), Value::Int(b)) => Some(a.cmp(b)),
        (Value::Int(a), Value::Float(b)) => (*a as f64).partial_cmp(b),
        (Value::Float(a), Value::Int(b)) => a.partial_cmp(&(*b as f64)),
        (Value::Float(a), Value::Float(b)) => a.partial_cmp(b),
        (Value::Int(a), _) => rhs.to_f64().and_then(|b| (*a as f64).partial_cmp(&b)),
        (Value::Float(a), _) => rhs.to_f64().and_then(|b| a.partial_cmp(&b)),
        (Value::String(a), _) => {
            let b = rhs.to_ps_string();
            if case_sensitive {
                Some(a.cmp(&b))
            } else {
                Some(a.to_lowercase().cmp(&b.to_lowercase()))
            }
        }
        _ => {
            let a = lhs.to_ps_string();
            let b = rhs.to_ps_string();
            if case_sensitive {
                Some(a.cmp(&b))
            } else {
                Some(a.to_lowercase().cmp(&b.to_lowercase()))
            }
        }
    }
}

pub fn ps_equals(lhs: &Value, rhs: &Value, case_sensitive: bool) -> bool {
    if lhs.is_null() && rhs.is_null() {
        return true;
    }
    if lhs.is_null() || rhs.is_null() {
        return false;
    }
    match (lhs, rhs) {
        (Value::DotNetObj(a), Value::DotNetObj(b)) => {
            if Arc::ptr_eq(a, b) {
                return true;
            }
            a.lock()
                .map(|ga| ga.ps_equals(rhs, case_sensitive))
                .unwrap_or(false)
        }
        (Value::DotNetObj(a), _) => a
            .lock()
            .map(|ga| ga.ps_equals(rhs, case_sensitive))
            .unwrap_or(false),
        (_, Value::DotNetObj(b)) => b
            .lock()
            .map(|gb| gb.ps_equals(lhs, case_sensitive))
            .unwrap_or(false),
        (Value::Bool(a), b) => *a == b.is_truthy(),
        _ => ps_compare(lhs, rhs, case_sensitive) == Some(Ordering::Equal),
    }
}

/// Expand top-level arrays when streaming into a PowerShell pipeline (PowerShell auto-enumeration).
pub fn flatten_into_stream(val: Value, stream: &mut Vec<Value>) {
    match val {
        Value::Null => {}
        Value::Array(items) => {
            for item in items {
                stream.push(item);
            }
        }
        Value::DotNetObj(ref obj) => {
            if let Ok(guard) = obj.lock() {
                if guard.is_automation_null() {
                    return;
                }
                if let Some(items) = guard.as_items() {
                    drop(guard);
                    for item in items {
                        stream.push(item);
                    }
                    return;
                }
            }
            stream.push(val);
        }
        other => stream.push(other),
    }
}

/// `System.Diagnostics.Process.ToString()`: `System.Diagnostics.Process (name)`.
pub(crate) fn diagnostics_process_string(name: &str) -> String {
    format!("System.Diagnostics.Process ({name})")
}

/// The Get-Process snapshot is a fixed 9-property bag (see `ProcessRecord::to_value`).
/// Anything else, including a `Select-Object` projection, stays a normal object string.
fn diagnostics_process_display(entries: &[(String, Value)]) -> Option<String> {
    if entries.len() != 9 {
        return None;
    }
    let mut seen_id = false;
    let mut seen_name = false;
    let mut seen_parent = false;
    let mut seen_threads = false;
    let mut seen_ws = false;
    let mut seen_pm = false;
    let mut seen_cpu = false;
    let mut seen_path = false;
    let mut process_name: Option<&str> = None;
    for (k, v) in entries {
        match k.to_ascii_lowercase().as_str() {
            "id" => seen_id = true,
            "processname" => {
                let Value::String(name) = v else {
                    return None;
                };
                process_name = Some(name.as_str());
            }
            "name" => seen_name = true,
            "parentid" => seen_parent = true,
            "threads" => seen_threads = true,
            "ws" => seen_ws = true,
            "pm" => seen_pm = true,
            "cpu" => seen_cpu = true,
            "path" => seen_path = true,
            _ => return None,
        }
    }
    if seen_id
        && seen_name
        && seen_parent
        && seen_threads
        && seen_ws
        && seen_pm
        && seen_cpu
        && seen_path
    {
        Some(diagnostics_process_string(process_name.unwrap_or("")))
    } else {
        None
    }
}

fn build_object_type_names(entries: &[(String, Value)]) -> Vec<Value> {
    let mut names = Vec::with_capacity(3);
    if let Some((_, v)) = entries
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("pstypename"))
    {
        let s = v.to_ps_string();
        if !s.is_empty() {
            names.push(Value::String(s));
        }
    }
    names.push(Value::String(
        "System.Management.Automation.PSCustomObject".into(),
    ));
    names.push(Value::String("System.Object".into()));
    names
}

pub fn metadata_file_attrs(meta: &std::fs::Metadata) -> u32 {
    #[cfg(windows)]
    {
        std::os::windows::fs::MetadataExt::file_attributes(meta)
    }
    #[cfg(not(windows))]
    {
        if meta.is_dir() { 0x10 } else { 0x20 }
    }
}

pub fn make_fs_entry(path: &Path, root: &Path) -> Option<FsEntry> {
    let meta = std::fs::metadata(path).ok()?;
    make_fs_entry_from_meta(path, root, &meta)
}

pub fn make_fs_entry_from_meta(
    path: &Path,
    root: &Path,
    meta: &std::fs::Metadata,
) -> Option<FsEntry> {
    let file_name = path.file_name()?.to_string_lossy().into_owned();
    let rel_name = path
        .strip_prefix(root)
        .map(|r| r.to_string_lossy().into_owned())
        .unwrap_or_else(|_| file_name.clone());
    let parent = path.parent().unwrap_or(root).to_path_buf();
    let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    Some(FsEntry {
        path: path.to_path_buf(),
        parent,
        rel_name,
        file_name,
        is_dir: meta.is_dir(),
        len: meta.len(),
        mtime,
        attrs: metadata_file_attrs(meta),
    })
}
