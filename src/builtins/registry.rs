use std::collections::HashMap;
use std::path::Path;

use crate::i18n;
use crate::value::Value;

use super::{BuiltinKind, BuiltinResult, EvalArg, eol, resolve_flag, resolve_path, wildcard_match};

/// Parsed PowerShell provider path (`Env:...`, `HKCU:\...`, `HKLM:\...`, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderPath {
    Env {
        /// Empty string means the root `Env:` / `Env:\`.
        name: String,
    },
    Registry {
        hive: RegistryHive,
        subkey: String,
        ps_prefix: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryHive {
    Hkcu,
    Hklm,
    Hkcr,
    Hku,
}

impl RegistryHive {
    fn display_short(self) -> &'static str {
        match self {
            Self::Hkcu => "HKEY_CURRENT_USER",
            Self::Hklm => "HKEY_LOCAL_MACHINE",
            Self::Hkcr => "HKEY_CLASSES_ROOT",
            Self::Hku => "HKEY_USERS",
        }
    }
}

/// Detect whether `raw` targets a PowerShell virtual provider (`Env:`, `HKCU:`, `HKLM:`, etc.).
pub fn parse_provider_path(raw: &str) -> Option<ProviderPath> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();

    if let Some(rest) = lower.strip_prefix("env:") {
        let orig_rest = &trimmed[4..];
        let clean = orig_rest.trim_start_matches(['\\', '/']);
        let _ = rest;
        return Some(ProviderPath::Env {
            name: clean.to_string(),
        });
    }

    let reg_rest = if let Some(after) = lower.strip_prefix("registry::") {
        let orig_after = &trimmed["registry::".len()..];
        let _ = after;
        orig_after
    } else {
        trimmed
    };
    let rl = reg_rest.to_ascii_lowercase();

    let (hive, prefix_len) = if rl.starts_with("hkcu:") {
        (RegistryHive::Hkcu, 5)
    } else if rl.starts_with("hklm:") {
        (RegistryHive::Hklm, 5)
    } else if rl.starts_with("hkcr:") {
        (RegistryHive::Hkcr, 5)
    } else if rl.starts_with("hku:") {
        (RegistryHive::Hku, 4)
    } else if rl.starts_with("hkey_current_user") {
        (RegistryHive::Hkcu, "hkey_current_user".len())
    } else if rl.starts_with("hkey_local_machine") {
        (RegistryHive::Hklm, "hkey_local_machine".len())
    } else if rl.starts_with("hkey_classes_root") {
        (RegistryHive::Hkcr, "hkey_classes_root".len())
    } else if rl.starts_with("hkey_users") {
        (RegistryHive::Hku, "hkey_users".len())
    } else {
        return None;
    };

    let subkey = reg_rest[prefix_len..]
        .trim_start_matches(['\\', '/'])
        .replace('/', "\\");
    let ps_prefix = format!(
        "Microsoft.PowerShell.Core\\Registry::{}",
        hive.display_short()
    );
    Some(ProviderPath::Registry {
        hive,
        subkey,
        ps_prefix,
    })
}

pub fn preflight(kind: BuiltinKind, raw_args: &[Option<String>]) -> Result<(), String> {
    let cmd = match kind {
        BuiltinKind::GetItemProperty => "Get-ItemProperty",
        BuiltinKind::GetItemPropertyValue => "Get-ItemPropertyValue",
        _ => unreachable!(),
    };
    const VALUES: &[&str] = &["-path", "-literalpath", "-name", "-include", "-exclude"];
    let mut i = 0;
    while i < raw_args.len() {
        if let Some(a) = &raw_args[i] {
            if a.starts_with('-') {
                if resolve_flag(a, VALUES).is_some() {
                    i += 2;
                    continue;
                }
                return Err(format!("{} parameter '{}'", cmd, a));
            }
        }
        i += 1;
    }
    Ok(())
}

pub fn run_item_property(
    kind: BuiltinKind,
    args: &[EvalArg],
    cwd: &Path,
) -> Result<BuiltinResult, String> {
    let cmd = match kind {
        BuiltinKind::GetItemProperty => "Get-ItemProperty",
        BuiltinKind::GetItemPropertyValue => "Get-ItemPropertyValue",
        _ => unreachable!(),
    };
    const VALUES: &[&str] = &["-path", "-literalpath", "-name", "-include", "-exclude"];

    let mut path_arg: Option<String> = None;
    let mut names: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if s.starts_with('-') {
                if let Some(vf) = resolve_flag(&s, VALUES) {
                    if i + 1 < args.len() {
                        match vf {
                            "-path" | "-literalpath" => path_arg = args[i + 1].as_str(),
                            "-name" => {
                                if let Some(list) = args[i + 1].as_str_list() {
                                    names.extend(list);
                                }
                            }
                            _ => {}
                        }
                        i += 2;
                        continue;
                    }
                }
            } else if path_arg.is_none() {
                path_arg = Some(s);
                i += 1;
                continue;
            } else {
                names.push(s);
                i += 1;
                continue;
            }
        }
        i += 1;
    }

    let raw_path = path_arg.unwrap_or_else(|| ".".to_string());
    if let Some(ProviderPath::Registry {
        hive,
        subkey,
        ps_prefix,
    }) = parse_provider_path(&raw_path)
    {
        let values = match read_registry_values(hive, &subkey) {
            Ok(v) => v,
            Err(e) => {
                return Ok(BuiltinResult::error(format!("{}: {}{}", cmd, e, eol())));
            }
        };

        if kind == BuiltinKind::GetItemPropertyValue {
            if names.is_empty() {
                return Ok(BuiltinResult::error(format!(
                    "{}: missing required parameter -Name{}",
                    cmd,
                    eol()
                )));
            }
            let mut out = Vec::new();
            for q in &names {
                if let Some((_, val)) = values.iter().find(|(k, _)| k.eq_ignore_ascii_case(q)) {
                    out.push(val.clone());
                } else {
                    return Ok(BuiltinResult::error(format!(
                        "{}: Property '{}' does not exist at path '{}'.{}",
                        cmd,
                        q,
                        raw_path,
                        eol()
                    )));
                }
            }
            return Ok(BuiltinResult::values(out));
        }

        // Get-ItemProperty: return Value::Object with requested (or all) values + PSPath/PSChildName
        let mut obj_fields: Vec<(String, Value)> = Vec::new();
        for (k, v) in &values {
            if names.is_empty() || names.iter().any(|pat| wildcard_match(pat, k)) {
                let field_name = if k.is_empty() {
                    "(default)".to_string()
                } else {
                    k.clone()
                };
                obj_fields.push((field_name, v.clone()));
            }
        }
        let full_pspath = if subkey.is_empty() {
            ps_prefix
        } else {
            format!("{}\\{}", ps_prefix, subkey)
        };
        let child_name = subkey
            .rsplit('\\')
            .next()
            .unwrap_or(hive.display_short())
            .to_string();
        obj_fields.push(("PSPath".into(), Value::String(full_pspath)));
        obj_fields.push(("PSChildName".into(), Value::String(child_name)));

        return Ok(BuiltinResult::values(vec![Value::Object(obj_fields)]));
    }

    // Filesystem fallback
    let full = resolve_path(cwd, &raw_path);
    if !full.exists() {
        return Ok(BuiltinResult::error(format!(
            "{}{}",
            i18n::err_path_not_found(cmd, &full),
            eol()
        )));
    }
    let meta = match std::fs::metadata(&full) {
        Ok(m) => m,
        Err(e) => {
            return Ok(BuiltinResult::error(format!("{}: {}{}", cmd, e, eol())));
        }
    };
    let fe = Value::FsEntry(crate::value::FsEntry {
        path: full.clone(),
        parent: full.parent().map(|p| p.to_path_buf()).unwrap_or_default(),
        rel_name: full
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        file_name: full
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        is_dir: meta.is_dir(),
        len: if meta.is_dir() { 0 } else { meta.len() },
        mtime: meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH),
    });

    if kind == BuiltinKind::GetItemPropertyValue {
        let out: Vec<Value> = names.iter().map(|n| fe.get_property(n)).collect();
        Ok(BuiltinResult::values(out))
    } else {
        Ok(BuiltinResult::values(vec![fe]))
    }
}

/// Handle `Env:` and `HKCU:`/`HKLM:` paths when invoked via `Get-ChildItem`, `Get-Item`, `Test-Path`, `Remove-Item`.
pub fn try_run_provider_fs_builtin(
    kind: BuiltinKind,
    args: &[EvalArg],
    env_map: &mut HashMap<String, (String, String)>,
) -> Option<Result<BuiltinResult, String>> {
    // Extract first path argument (positional or -Path/-LiteralPath)
    let mut path_str: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if s.eq_ignore_ascii_case("-path") || s.eq_ignore_ascii_case("-literalpath") {
                if i + 1 < args.len() {
                    path_str = args[i + 1].as_str();
                }
                break;
            }
            if !s.starts_with('-') && path_str.is_none() {
                path_str = Some(s);
                break;
            }
        }
        i += 1;
    }

    let raw_path = path_str?;
    let provider = parse_provider_path(&raw_path)?;

    match (kind, provider) {
        (BuiltinKind::GetChildItem, ProviderPath::Env { name }) => {
            let mut items: Vec<(String, String)> = env_map
                .values()
                .filter(|(k, _)| name.is_empty() || wildcard_match(&name, k))
                .cloned()
                .collect();
            items.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
            let vals = items
                .into_iter()
                .map(|(k, v)| {
                    Value::Object(vec![
                        ("Name".into(), Value::String(k)),
                        ("Value".into(), Value::String(v)),
                    ])
                })
                .collect();
            Some(Ok(BuiltinResult::values(vals)))
        }
        (BuiltinKind::GetItem, ProviderPath::Env { name }) => {
            if name.is_empty() {
                return Some(Ok(BuiltinResult::values(vec![Value::String("Env:\\".into())])));
            }
            let mut items: Vec<(String, String)> = env_map
                .values()
                .filter(|(k, _)| wildcard_match(&name, k))
                .cloned()
                .collect();
            items.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
            if items.is_empty() {
                return Some(Ok(BuiltinResult::error(format!(
                    "Get-Item: Cannot find path 'Env:{}' because it does not exist.{}",
                    name,
                    eol()
                ))));
            }
            let vals = items
                .into_iter()
                .map(|(k, v)| {
                    Value::Object(vec![
                        ("Name".into(), Value::String(k)),
                        ("Value".into(), Value::String(v)),
                    ])
                })
                .collect();
            Some(Ok(BuiltinResult::values(vals)))
        }
        (BuiltinKind::TestPath, ProviderPath::Env { name }) => {
            let exists = if name.is_empty() {
                true
            } else {
                env_map.values().any(|(k, _)| wildcard_match(&name, k))
            };
            Some(Ok(BuiltinResult::values(vec![Value::Bool(exists)])))
        }
        (BuiltinKind::RemoveItem, ProviderPath::Env { name }) => {
            if name.is_empty() {
                return Some(Ok(BuiltinResult::error(format!(
                    "Remove-Item: cannot remove Env: root{}",
                    eol()
                ))));
            }
            let matching_keys: Vec<String> = env_map
                .iter()
                .filter(|(_, (k, _))| wildcard_match(&name, k))
                .map(|(uk, _)| uk.clone())
                .collect();
            if matching_keys.is_empty() {
                return Some(Ok(BuiltinResult::error(format!(
                    "Remove-Item: Cannot find path 'Env:{}' because it does not exist.{}",
                    name,
                    eol()
                ))));
            }
            for k in matching_keys {
                env_map.remove(&k);
            }
            Some(Ok(BuiltinResult::empty(true)))
        }
        (BuiltinKind::TestPath, ProviderPath::Registry { hive, subkey, .. }) => {
            Some(Ok(BuiltinResult::values(vec![Value::Bool(
                registry_key_exists(hive, &subkey),
            )])))
        }
        (
            BuiltinKind::GetChildItem,
            ProviderPath::Registry {
                hive,
                subkey,
                ps_prefix,
            },
        ) => match list_registry_subkeys(hive, &subkey) {
            Ok(subkeys) => {
                let vals = subkeys
                    .into_iter()
                    .map(|child| {
                        let full = if subkey.is_empty() {
                            format!("{}\\{}", hive.display_short(), child)
                        } else {
                            format!("{}\\{}\\{}", hive.display_short(), subkey, child)
                        };
                        let ps_path = if subkey.is_empty() {
                            format!("{}\\{}", ps_prefix, child)
                        } else {
                            format!("{}\\{}\\{}", ps_prefix, subkey, child)
                        };
                        Value::Object(vec![
                            ("Name".into(), Value::String(full)),
                            ("PSChildName".into(), Value::String(child)),
                            ("PSPath".into(), Value::String(ps_path)),
                        ])
                    })
                    .collect();
                Some(Ok(BuiltinResult::values(vals)))
            }
            Err(e) => Some(Ok(BuiltinResult::error(format!(
                "Get-ChildItem: {}{}",
                e,
                eol()
            )))),
        },
        (
            BuiltinKind::GetItem,
            ProviderPath::Registry {
                hive,
                subkey,
                ps_prefix,
            },
        ) => {
            if !registry_key_exists(hive, &subkey) {
                return Some(Ok(BuiltinResult::error(format!(
                    "Get-Item: Cannot find path '{}' because it does not exist.{}",
                    raw_path,
                    eol()
                ))));
            }
            let props = read_registry_values(hive, &subkey)
                .unwrap_or_default()
                .into_iter()
                .map(|(k, _)| Value::String(if k.is_empty() { "(default)".into() } else { k }))
                .collect();
            let full_name = if subkey.is_empty() {
                hive.display_short().to_string()
            } else {
                format!("{}\\{}", hive.display_short(), subkey)
            };
            let ps_path = if subkey.is_empty() {
                ps_prefix
            } else {
                format!("{}\\{}", ps_prefix, subkey)
            };
            let child = subkey
                .rsplit('\\')
                .next()
                .unwrap_or(hive.display_short())
                .to_string();
            Some(Ok(BuiltinResult::values(vec![Value::Object(vec![
                ("Name".into(), Value::String(full_name)),
                ("PSChildName".into(), Value::String(child)),
                ("PSPath".into(), Value::String(ps_path)),
                ("Property".into(), Value::Array(props)),
            ])])))
        }
        _ => None,
    }
}

#[cfg(windows)]
fn hive_to_hkey(hive: RegistryHive) -> windows_sys::Win32::System::Registry::HKEY {
    use windows_sys::Win32::System::Registry::{
        HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, HKEY_USERS,
    };
    match hive {
        RegistryHive::Hkcu => HKEY_CURRENT_USER,
        RegistryHive::Hklm => HKEY_LOCAL_MACHINE,
        RegistryHive::Hkcr => HKEY_CLASSES_ROOT,
        RegistryHive::Hku => HKEY_USERS,
    }
}

#[cfg(windows)]
fn registry_key_exists(hive: RegistryHive, subkey: &str) -> bool {
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY, KEY_READ, RegCloseKey, RegOpenKeyExW};

    let wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey: HKEY = null_mut();
    let status = unsafe { RegOpenKeyExW(hive_to_hkey(hive), wide.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status == ERROR_SUCCESS {
        unsafe {
            RegCloseKey(hkey);
        }
        true
    } else {
        false
    }
}

#[cfg(windows)]
fn list_registry_subkeys(hive: RegistryHive, subkey: &str) -> Result<Vec<String>, String> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, KEY_READ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
    };

    let wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey: HKEY = null_mut();
    let status = unsafe { RegOpenKeyExW(hive_to_hkey(hive), wide.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS {
        return Err(format!(
            "Cannot find registry key '{}\\{}' (code {})",
            hive.display_short(),
            subkey,
            status
        ));
    }

    let mut out = Vec::new();
    let mut idx = 0u32;
    let mut name_buf = vec![0u16; 512];
    loop {
        let mut name_len = name_buf.len() as u32;
        let res = unsafe {
            RegEnumKeyExW(
                hkey,
                idx,
                name_buf.as_mut_ptr(),
                &mut name_len,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        if res == ERROR_NO_MORE_ITEMS {
            break;
        }
        if res == ERROR_SUCCESS {
            out.push(String::from_utf16_lossy(&name_buf[..name_len as usize]));
        }
        idx += 1;
    }
    unsafe {
        RegCloseKey(hkey);
    }
    out.sort_by_key(|s| s.to_ascii_lowercase());
    Ok(out)
}

#[cfg(windows)]
fn read_registry_values(hive: RegistryHive, subkey: &str) -> Result<Vec<(String, Value)>, String> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegEnumValueW, RegOpenKeyExW,
    };

    let wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey: HKEY = null_mut();
    let status = unsafe { RegOpenKeyExW(hive_to_hkey(hive), wide.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS {
        return Err(format!(
            "Cannot find registry key '{}\\{}' (code {})",
            hive.display_short(),
            subkey,
            status
        ));
    }

    let mut out = Vec::new();
    let mut idx = 0u32;
    let mut name_buf = vec![0u16; 1024];
    let mut data_buf = vec![0u8; 4096];

    loop {
        let mut name_len = name_buf.len() as u32;
        let mut data_len = data_buf.len() as u32;
        let mut val_type: REG_VALUE_TYPE = 0;

        let mut res = unsafe {
            RegEnumValueW(
                hkey,
                idx,
                name_buf.as_mut_ptr(),
                &mut name_len,
                null_mut(),
                &mut val_type,
                data_buf.as_mut_ptr(),
                &mut data_len,
            )
        };
        if res == ERROR_MORE_DATA {
            data_buf.resize(data_len as usize + 64, 0);
            name_len = name_buf.len() as u32;
            data_len = data_buf.len() as u32;
            res = unsafe {
                RegEnumValueW(
                    hkey,
                    idx,
                    name_buf.as_mut_ptr(),
                    &mut name_len,
                    null_mut(),
                    &mut val_type,
                    data_buf.as_mut_ptr(),
                    &mut data_len,
                )
            };
        }
        if res == ERROR_NO_MORE_ITEMS {
            break;
        }
        if res == ERROR_SUCCESS {
            let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
            let data = &data_buf[..data_len as usize];
            let val = decode_reg_value(val_type, data);
            out.push((name, val));
        }
        idx += 1;
    }

    unsafe {
        RegCloseKey(hkey);
    }
    Ok(out)
}

#[cfg(windows)]
fn decode_reg_value(val_type: u32, data: &[u8]) -> Value {
    use windows_sys::Win32::System::Registry::{
        REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_QWORD, REG_SZ,
    };
    match val_type {
        REG_SZ | REG_EXPAND_SZ => {
            let u16s: Vec<u16> = data
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
            Value::String(String::from_utf16_lossy(&u16s[..end]))
        }
        REG_DWORD if data.len() >= 4 => {
            Value::Int(u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as i64)
        }
        REG_QWORD if data.len() >= 8 => Value::Int(i64::from_le_bytes([
            data[0], data[1], data[2], data[3], data[4], data[5], data[6], data[7],
        ])),
        REG_MULTI_SZ => {
            let u16s: Vec<u16> = data
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let items: Vec<Value> = u16s
                .split(|&c| c == 0)
                .filter(|s| !s.is_empty())
                .map(|s| Value::String(String::from_utf16_lossy(s)))
                .collect();
            Value::Array(items)
        }
        REG_BINARY => Value::RawBytes(data.to_vec()),
        _ => Value::String(String::from_utf8_lossy(data).into_owned()),
    }
}

#[cfg(not(windows))]
fn registry_key_exists(_hive: RegistryHive, _subkey: &str) -> bool {
    false
}

#[cfg(not(windows))]
fn list_registry_subkeys(_hive: RegistryHive, _subkey: &str) -> Result<Vec<String>, String> {
    Err("Registry provider is only supported on Windows".into())
}

#[cfg(not(windows))]
fn read_registry_values(
    _hive: RegistryHive,
    _subkey: &str,
) -> Result<Vec<(String, Value)>, String> {
    Err("Registry provider is only supported on Windows".into())
}
