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

    fn drive_name(self) -> &'static str {
        match self {
            Self::Hkcu => "HKCU",
            Self::Hklm => "HKLM",
            Self::Hkcr => "HKCR",
            Self::Hku => "HKU",
        }
    }
}

fn strip_prefix_ascii_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    s.get(..prefix.len())
        .filter(|pfx| pfx.eq_ignore_ascii_case(prefix))
        .and_then(|_| s.get(prefix.len()..))
}

/// Detect whether `raw` targets a PowerShell virtual provider (`Env:`, `HKCU:`, `HKLM:`, etc.).
pub fn parse_provider_path(raw: &str) -> Option<ProviderPath> {
    let trimmed = raw.trim();

    if let Some(orig_rest) = strip_prefix_ascii_ci(trimmed, "env:") {
        let clean = orig_rest.trim_start_matches(['\\', '/']);
        return Some(ProviderPath::Env {
            name: clean.to_string(),
        });
    }

    let reg_rest = strip_prefix_ascii_ci(trimmed, "registry::").unwrap_or(trimmed);

    const HIVES: &[(RegistryHive, &str)] = &[
        (RegistryHive::Hkcu, "hkcu:"),
        (RegistryHive::Hklm, "hklm:"),
        (RegistryHive::Hkcr, "hkcr:"),
        (RegistryHive::Hku, "hku:"),
        (RegistryHive::Hkcu, "hkey_current_user"),
        (RegistryHive::Hklm, "hkey_local_machine"),
        (RegistryHive::Hkcr, "hkey_classes_root"),
        (RegistryHive::Hku, "hkey_users"),
    ];

    let (hive, rest) = HIVES
        .iter()
        .find_map(|&(hive, prefix)| strip_prefix_ascii_ci(reg_rest, prefix).map(|r| (hive, r)))?;

    let subkey = rest.trim_start_matches(['\\', '/']).replace('/', "\\");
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
        push_registry_ps_properties(&mut obj_fields, hive, &subkey, &ps_prefix);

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
        attrs: crate::value::metadata_file_attrs(&meta),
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
                return Some(Ok(BuiltinResult::values(vec![Value::String(
                    "Env:\\".into(),
                )])));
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
        (BuiltinKind::TestPath, ProviderPath::Registry { hive, subkey, .. }) => Some(Ok(
            BuiltinResult::values(vec![Value::Bool(registry_key_exists(hive, &subkey))]),
        )),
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
        (BuiltinKind::RemoveItem, ProviderPath::Registry { hive, subkey, .. }) => {
            Some(delete_registry_key_cmd(hive, &subkey, &raw_path))
        }
        (BuiltinKind::NewItem, provider) => Some(run_new_provider_item(args, provider, env_map)),
        _ => None,
    }
}

pub fn run_set_item(
    args: &[EvalArg],
    cwd: &Path,
    env_map: &mut HashMap<String, (String, String)>,
) -> Result<BuiltinResult, String> {
    let parsed = parse_mutation_args(args)?;
    let path = parsed.path.unwrap_or_default();
    if path.is_empty() {
        return Ok(BuiltinResult::error(format!(
            "Set-Item: missing required parameter -Path{}",
            eol()
        )));
    }
    let Some(value) = parsed.value else {
        return Ok(BuiltinResult::error(format!(
            "Set-Item: missing required parameter -Value{}",
            eol()
        )));
    };
    if let Some(provider) = parse_provider_path(&path) {
        match provider {
            ProviderPath::Env { name } => {
                set_env_value(env_map, &name, &value)?;
                if parsed.passthru {
                    return Ok(BuiltinResult::values(vec![env_item(&name, &value)]));
                }
                return Ok(BuiltinResult::empty(true));
            }
            ProviderPath::Registry { hive, subkey, .. } => {
                if !registry_key_exists(hive, &subkey) {
                    return Ok(missing_provider_path("Set-Item", &path));
                }
                let type_name = parsed.type_name.as_deref().unwrap_or("String");
                if let Err(e) = write_registry_property(hive, &subkey, "", &value, type_name, false)
                {
                    return Ok(BuiltinResult::error(format!("Set-Item: {e}{}", eol())));
                }
                if parsed.passthru {
                    return Ok(BuiltinResult::values(vec![Value::Object(vec![
                        ("Name".into(), Value::String("(default)".into())),
                        ("Value".into(), value),
                    ])]));
                }
                return Ok(BuiltinResult::empty(true));
            }
        }
    }
    let _ = cwd;
    Ok(BuiltinResult::error(format!(
        "Set-Item: only Env: and registry providers are supported (path '{path}'){}",
        eol()
    )))
}

pub fn run_item_property_mutation(
    kind: BuiltinKind,
    args: &[EvalArg],
    _cwd: &Path,
    env_map: &mut HashMap<String, (String, String)>,
) -> Result<BuiltinResult, String> {
    let cmd = match kind {
        BuiltinKind::SetItemProperty => "Set-ItemProperty",
        BuiltinKind::NewItemProperty => "New-ItemProperty",
        BuiltinKind::RemoveItemProperty => "Remove-ItemProperty",
        _ => unreachable!(),
    };
    let parsed = parse_mutation_args(args)?;
    let path = parsed.path.unwrap_or_default();
    if path.is_empty() {
        return Ok(BuiltinResult::error(format!(
            "{cmd}: missing required parameter -Path{}",
            eol()
        )));
    }
    let names = if parsed.names.is_empty() {
        return Ok(BuiltinResult::error(format!(
            "{cmd}: missing required parameter -Name{}",
            eol()
        )));
    } else {
        parsed.names
    };

    if let Some(ProviderPath::Env { name }) = parse_provider_path(&path) {
        if !name.is_empty() {
            return Ok(BuiltinResult::error(format!(
                "{cmd}: Env: path must be the drive root when -Name is used{}",
                eol()
            )));
        }
        if matches!(kind, BuiltinKind::RemoveItemProperty) {
            for n in &names {
                env_map.remove(&n.to_ascii_uppercase());
            }
            return Ok(BuiltinResult::empty(true));
        }
        let Some(value) = parsed.value else {
            return Ok(BuiltinResult::error(format!(
                "{cmd}: missing required parameter -Value{}",
                eol()
            )));
        };
        if names.len() != 1 {
            return Ok(BuiltinResult::error(format!(
                "{cmd}: -Name accepts a single environment variable{}",
                eol()
            )));
        }
        set_env_value(env_map, &names[0], &value)?;
        if parsed.passthru {
            return Ok(BuiltinResult::values(vec![env_item(&names[0], &value)]));
        }
        return Ok(BuiltinResult::empty(true));
    }

    let Some(ProviderPath::Registry {
        hive,
        subkey,
        ps_prefix,
    }) = parse_provider_path(&path)
    else {
        return Ok(BuiltinResult::error(format!(
            "{cmd}: path '{path}' is not a registry or Env: provider path{}",
            eol()
        )));
    };

    if !registry_key_exists(hive, &subkey) {
        return Ok(missing_provider_path(cmd, &path));
    }
    if matches!(kind, BuiltinKind::RemoveItemProperty) {
        for n in &names {
            if let Err(e) = delete_registry_value(hive, &subkey, n) {
                return Ok(BuiltinResult::error(format!("{cmd}: {e}{}", eol())));
            }
        }
        return Ok(BuiltinResult::empty(true));
    }

    if names.len() != 1 {
        return Ok(BuiltinResult::error(format!(
            "{cmd}: -Name accepts a single property name{}",
            eol()
        )));
    }
    let Some(value) = parsed.value else {
        return Ok(BuiltinResult::error(format!(
            "{cmd}: missing required parameter -Value{}",
            eol()
        )));
    };
    let name = &names[0];
    if matches!(kind, BuiltinKind::NewItemProperty) && !parsed.force {
        match registry_value_exists(hive, &subkey, name) {
            Ok(true) => {
                return Ok(BuiltinResult::error(format!(
                    "{cmd}: property '{name}' already exists at path '{path}'. Use -Force to overwrite.{}",
                    eol()
                )));
            }
            Ok(false) => {}
            Err(e) => return Ok(BuiltinResult::error(format!("{cmd}: {e}{}", eol()))),
        }
    }
    let type_name = parsed.type_name.as_deref().unwrap_or("");
    if let Err(e) = write_registry_property(hive, &subkey, name, &value, type_name, false) {
        return Ok(BuiltinResult::error(format!("{cmd}: {e}{}", eol())));
    }
    if parsed.passthru {
        let full = if subkey.is_empty() {
            ps_prefix
        } else {
            format!("{ps_prefix}\\{subkey}")
        };
        return Ok(BuiltinResult::values(vec![Value::Object(vec![
            ("Name".into(), Value::String(name.clone())),
            ("Value".into(), value),
            ("PSPath".into(), Value::String(full)),
        ])]));
    }
    Ok(BuiltinResult::empty(true))
}

struct MutationArgs {
    path: Option<String>,
    names: Vec<String>,
    value: Option<Value>,
    type_name: Option<String>,
    force: bool,
    passthru: bool,
}

fn arg_value(arg: &EvalArg) -> Option<Value> {
    match arg {
        EvalArg::Value(v) => Some(v.clone()),
        EvalArg::List(vs) => Some(Value::Array(vs.clone())),
        EvalArg::ScriptBlock(_) => None,
    }
}

fn parse_mutation_args(args: &[EvalArg]) -> Result<MutationArgs, String> {
    let mut path = None;
    let mut names = Vec::new();
    let mut value = None;
    let mut type_name = None;
    let mut force = false;
    let mut passthru = false;
    const VALUES: &[&str] = &[
        "-path",
        "-literalpath",
        "-name",
        "-value",
        "-type",
        "-propertytype",
        "-itemtype",
    ];
    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if s.starts_with('-') && !s.starts_with("--") {
                if resolve_flag(&s, &["-force"]).is_some() {
                    force = true;
                    i += 1;
                    continue;
                }
                if resolve_flag(&s, &["-passthru"]).is_some() {
                    passthru = true;
                    i += 1;
                    continue;
                }
                if let Some(flag) = resolve_flag(&s, VALUES) {
                    if i + 1 >= args.len() {
                        return Err(format!("missing value for {s}"));
                    }
                    match flag {
                        "-path" | "-literalpath" => path = args[i + 1].as_str(),
                        "-name" => {
                            if let Some(list) = args[i + 1].as_str_list() {
                                names.extend(list);
                            }
                        }
                        "-value" => value = arg_value(&args[i + 1]),
                        "-type" | "-propertytype" | "-itemtype" => type_name = args[i + 1].as_str(),
                        _ => {}
                    }
                    i += 2;
                    continue;
                }
                return Err(format!("unsupported argument '{s}'"));
            }
        }
        if path.is_none() {
            path = args[i].as_str();
            i += 1;
            continue;
        }
        if names.is_empty() {
            if let Some(list) = args[i].as_str_list() {
                names.extend(list);
            }
            i += 1;
            continue;
        }
        if value.is_none() {
            value = arg_value(&args[i]);
        }
        i += 1;
    }
    Ok(MutationArgs {
        path,
        names,
        value,
        type_name,
        force,
        passthru,
    })
}

fn env_item(name: &str, value: &Value) -> Value {
    Value::Object(vec![
        ("Name".into(), Value::String(name.to_string())),
        ("Value".into(), Value::String(value.to_ps_string())),
    ])
}

fn set_env_value(
    env_map: &mut HashMap<String, (String, String)>,
    name: &str,
    value: &Value,
) -> Result<(), String> {
    if name.is_empty() {
        return Err("Set-Item: missing environment variable name".into());
    }
    let key = name.to_ascii_uppercase();
    if value.is_null() || value.to_ps_string().is_empty() {
        env_map.remove(&key);
    } else {
        env_map.insert(key, (name.to_string(), value.to_ps_string()));
    }
    Ok(())
}

fn missing_provider_path(cmd: &str, path: &str) -> BuiltinResult {
    BuiltinResult::error(format!(
        "{cmd}: Cannot find path '{path}' because it does not exist.{}",
        eol()
    ))
}

fn push_registry_ps_properties(
    fields: &mut Vec<(String, Value)>,
    hive: RegistryHive,
    subkey: &str,
    ps_prefix: &str,
) {
    let full = if subkey.is_empty() {
        ps_prefix.to_string()
    } else {
        format!("{ps_prefix}\\{subkey}")
    };
    let parent = match subkey.rfind('\\') {
        Some(idx) => format!("{ps_prefix}\\{}", &subkey[..idx]),
        None => ps_prefix.to_string(),
    };
    let child = subkey
        .rsplit('\\')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(hive.display_short())
        .to_string();
    fields.push(("PSPath".into(), Value::String(full)));
    fields.push(("PSParentPath".into(), Value::String(parent)));
    fields.push(("PSChildName".into(), Value::String(child)));
    fields.push((
        "PSDrive".into(),
        Value::String(hive.drive_name().to_string()),
    ));
    fields.push((
        "PSProvider".into(),
        Value::String("Microsoft.PowerShell.Core\\Registry".into()),
    ));
}

fn run_new_provider_item(
    args: &[EvalArg],
    provider: ProviderPath,
    env_map: &mut HashMap<String, (String, String)>,
) -> Result<BuiltinResult, String> {
    let parsed = parse_mutation_args(args)?;
    let mut path = parsed.path.unwrap_or_default();
    if path.is_empty() {
        return Ok(BuiltinResult::error(format!(
            "New-Item: missing required parameter -Path{}",
            eol()
        )));
    }
    if let Some(name) = parsed.names.first() {
        if !path.ends_with(['\\', '/']) {
            path.push('\\');
        }
        path.push_str(name);
    }
    match parse_provider_path(&path).unwrap_or(provider) {
        ProviderPath::Env { name } => {
            if name.is_empty() {
                return Ok(BuiltinResult::error(format!(
                    "New-Item: missing environment variable name{}",
                    eol()
                )));
            }
            let exists = env_map.contains_key(&name.to_ascii_uppercase());
            if exists && !parsed.force {
                return Ok(BuiltinResult::error(format!(
                    "New-Item: An item with the specified name {} already exists.{}",
                    name,
                    eol()
                )));
            }
            let value = parsed.value.unwrap_or(Value::String(String::new()));
            set_env_value(env_map, &name, &value)?;
            Ok(BuiltinResult::values(vec![env_item(&name, &value)]))
        }
        ProviderPath::Registry {
            hive,
            subkey,
            ps_prefix,
        } => {
            if subkey.is_empty() {
                return Ok(BuiltinResult::error(format!(
                    "New-Item: refusing to recreate registry hive root{}",
                    eol()
                )));
            }
            match create_registry_key(hive, &subkey) {
                Ok(true) => {}
                Ok(false) if parsed.force => {}
                Ok(false) => {
                    return Ok(BuiltinResult::error(format!(
                        "New-Item: A key at this path already exists: {path}{}",
                        eol()
                    )));
                }
                Err(e) => return Ok(BuiltinResult::error(format!("New-Item: {e}{}", eol()))),
            }
            let mut fields = Vec::new();
            push_registry_ps_properties(&mut fields, hive, &subkey, &ps_prefix);
            Ok(BuiltinResult::values(vec![Value::Object(fields)]))
        }
    }
}

fn delete_registry_key_cmd(
    hive: RegistryHive,
    subkey: &str,
    raw_path: &str,
) -> Result<BuiltinResult, String> {
    match delete_registry_key(hive, subkey) {
        Ok(()) => Ok(BuiltinResult::empty(true)),
        Err(e) => Ok(BuiltinResult::error(format!(
            "Remove-Item: {e} ('{raw_path}'){}",
            eol()
        ))),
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
    let status =
        unsafe { RegOpenKeyExW(hive_to_hkey(hive), wide.as_ptr(), 0, KEY_READ, &mut hkey) };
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
    let status =
        unsafe { RegOpenKeyExW(hive_to_hkey(hive), wide.as_ptr(), 0, KEY_READ, &mut hkey) };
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
    let status =
        unsafe { RegOpenKeyExW(hive_to_hkey(hive), wide.as_ptr(), 0, KEY_READ, &mut hkey) };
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

#[cfg(windows)]
fn write_registry_property(
    hive: RegistryHive,
    subkey: &str,
    name: &str,
    value: &Value,
    type_name: &str,
    create_key: bool,
) -> Result<(), String> {
    use std::ptr::null;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, RegCloseKey, RegCreateKeyExW,
        RegOpenKeyExW, RegSetValueExW,
    };

    let (reg_type, data) = encode_reg_value(type_name, value)?;
    let wide_key: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let wide_name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey: HKEY = std::ptr::null_mut();
    let status = if create_key {
        unsafe {
            RegCreateKeyExW(
                hive_to_hkey(hive),
                wide_key.as_ptr(),
                0,
                null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                null(),
                &mut hkey,
                std::ptr::null_mut(),
            )
        }
    } else {
        unsafe {
            RegOpenKeyExW(
                hive_to_hkey(hive),
                wide_key.as_ptr(),
                0,
                KEY_READ | KEY_WRITE,
                &mut hkey,
            )
        }
    };
    if status != ERROR_SUCCESS {
        return Err(format!(
            "Cannot open registry key '{}\\{subkey}' (code {status})",
            hive.display_short()
        ));
    }
    let set_status = unsafe {
        RegSetValueExW(
            hkey,
            wide_name.as_ptr(),
            0,
            reg_type,
            data.as_ptr(),
            data.len() as u32,
        )
    };
    unsafe {
        RegCloseKey(hkey);
    }
    if set_status != ERROR_SUCCESS {
        return Err(format!(
            "Cannot set registry value '{name}' (code {set_status})"
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn encode_reg_value(type_name: &str, value: &Value) -> Result<(u32, Vec<u8>), String> {
    use windows_sys::Win32::System::Registry::{
        REG_BINARY, REG_DWORD, REG_EXPAND_SZ, REG_MULTI_SZ, REG_QWORD, REG_SZ,
    };
    let kind = type_name.trim().to_ascii_lowercase();
    let kind = if kind.is_empty() {
        match value {
            Value::Int(n) if *n >= 0 && *n <= u32::MAX as i64 => "dword",
            Value::Int(_) => "qword",
            Value::Array(_) => "multistring",
            Value::RawBytes(_) => "binary",
            _ => "string",
        }
    } else {
        kind.as_str()
    };
    match kind {
        "string" | "sz" | "reg_sz" => Ok((REG_SZ, encode_utf16z(&value.to_ps_string()))),
        "expandstring" | "expand_sz" | "reg_expand_sz" => {
            Ok((REG_EXPAND_SZ, encode_utf16z(&value.to_ps_string())))
        }
        "dword" | "u32" | "int" | "reg_dword" => {
            let n = value
                .to_i64()
                .ok_or_else(|| format!("cannot convert '{}' to DWord", value.to_ps_string()))?;
            if n < 0 || n > u32::MAX as i64 {
                return Err(format!("DWord value {n} is out of range"));
            }
            Ok((REG_DWORD, (n as u32).to_le_bytes().to_vec()))
        }
        "qword" | "u64" | "long" | "reg_qword" => {
            let n = value
                .to_i64()
                .ok_or_else(|| format!("cannot convert '{}' to QWord", value.to_ps_string()))?;
            Ok((REG_QWORD, n.to_le_bytes().to_vec()))
        }
        "binary" | "reg_binary" | "byte[]" => Ok((REG_BINARY, encode_binary(value)?)),
        "multistring" | "multi_sz" | "reg_multi_sz" | "string[]" => {
            Ok((REG_MULTI_SZ, encode_multi_sz(value)))
        }
        other => Err(format!(
            "unsupported registry type '{other}' (String, ExpandString, DWord, QWord, Binary, MultiString)"
        )),
    }
}

#[cfg(windows)]
fn encode_utf16z(s: &str) -> Vec<u8> {
    let mut units: Vec<u16> = s.encode_utf16().collect();
    units.push(0);
    units.iter().flat_map(|u| u.to_le_bytes()).collect()
}

#[cfg(windows)]
fn encode_binary(value: &Value) -> Result<Vec<u8>, String> {
    match value {
        Value::RawBytes(b) => Ok(b.clone()),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let n = item
                    .to_i64()
                    .ok_or_else(|| "Binary value must be a byte array".to_string())?;
                if !(0..=255).contains(&n) {
                    return Err(format!("byte value {n} is out of range"));
                }
                out.push(n as u8);
            }
            Ok(out)
        }
        Value::Int(n) if (0..=255).contains(n) => Ok(vec![*n as u8]),
        other => Ok(other.to_ps_string().into_bytes()),
    }
}

#[cfg(windows)]
fn encode_multi_sz(value: &Value) -> Vec<u8> {
    let parts: Vec<String> = match value {
        Value::Array(items) => items.iter().map(Value::to_ps_string).collect(),
        other => vec![other.to_ps_string()],
    };
    let mut units = Vec::new();
    for part in parts {
        units.extend(part.encode_utf16());
        units.push(0);
    }
    units.push(0);
    units.iter().flat_map(|u| u.to_le_bytes()).collect()
}

#[cfg(windows)]
fn registry_value_exists(hive: RegistryHive, subkey: &str, name: &str) -> Result<bool, String> {
    use std::ptr::null;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, KEY_QUERY_VALUE, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
    };

    let wide_key: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let wide_name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            hive_to_hkey(hive),
            wide_key.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return Ok(false);
    }
    let mut data_len = 0u32;
    let q = unsafe {
        RegQueryValueExW(
            hkey,
            wide_name.as_ptr(),
            null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut data_len,
        )
    };
    unsafe {
        RegCloseKey(hkey);
    }
    if q == ERROR_FILE_NOT_FOUND {
        Ok(false)
    } else if q == ERROR_SUCCESS || q == windows_sys::Win32::Foundation::ERROR_MORE_DATA {
        Ok(true)
    } else {
        Err(format!("registry query for '{name}' failed (code {q})"))
    }
}

#[cfg(windows)]
fn delete_registry_value(hive: RegistryHive, subkey: &str, name: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, KEY_SET_VALUE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    };

    let wide_key: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let wide_name: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            hive_to_hkey(hive),
            wide_key.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(format!(
            "Cannot open registry key '{}\\{subkey}' (code {status})",
            hive.display_short()
        ));
    }
    let del = unsafe { RegDeleteValueW(hkey, wide_name.as_ptr()) };
    unsafe {
        RegCloseKey(hkey);
    }
    if del == ERROR_SUCCESS || del == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!("Cannot remove property '{name}' (code {del})"))
    }
}

#[cfg(windows)]
fn create_registry_key(hive: RegistryHive, subkey: &str) -> Result<bool, String> {
    use std::ptr::null;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, KEY_READ, KEY_WRITE, REG_CREATED_NEW_KEY, REG_OPTION_NON_VOLATILE, RegCloseKey,
        RegCreateKeyExW,
    };

    let wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey: HKEY = std::ptr::null_mut();
    let mut disposition = 0u32;
    let status = unsafe {
        RegCreateKeyExW(
            hive_to_hkey(hive),
            wide.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_READ | KEY_WRITE,
            null(),
            &mut hkey,
            &mut disposition,
        )
    };
    if !hkey.is_null() {
        unsafe {
            RegCloseKey(hkey);
        }
    }
    if status != ERROR_SUCCESS {
        return Err(format!(
            "Cannot create registry key '{}\\{subkey}' (code {status})",
            hive.display_short()
        ));
    }
    Ok(disposition == REG_CREATED_NEW_KEY)
}

#[cfg(windows)]
fn delete_registry_key(hive: RegistryHive, subkey: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::RegDeleteKeyW;

    if subkey.is_empty() {
        return Err("refusing to delete a registry hive root".into());
    }
    let wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let status = unsafe { RegDeleteKeyW(hive_to_hkey(hive), wide.as_ptr()) };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!(
            "Cannot remove registry key '{}\\{subkey}' (code {status})",
            hive.display_short()
        ))
    }
}

#[cfg(not(windows))]
fn write_registry_property(
    _hive: RegistryHive,
    _subkey: &str,
    _name: &str,
    _value: &Value,
    _type_name: &str,
    _create_key: bool,
) -> Result<(), String> {
    Err("Registry provider is only supported on Windows".into())
}

#[cfg(not(windows))]
fn registry_value_exists(_hive: RegistryHive, _subkey: &str, _name: &str) -> Result<bool, String> {
    Err("Registry provider is only supported on Windows".into())
}

#[cfg(not(windows))]
fn delete_registry_value(_hive: RegistryHive, _subkey: &str, _name: &str) -> Result<(), String> {
    Err("Registry provider is only supported on Windows".into())
}

#[cfg(not(windows))]
fn create_registry_key(_hive: RegistryHive, _subkey: &str) -> Result<bool, String> {
    Err("Registry provider is only supported on Windows".into())
}

#[cfg(not(windows))]
fn delete_registry_key(_hive: RegistryHive, _subkey: &str) -> Result<(), String> {
    Err("Registry provider is only supported on Windows".into())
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
