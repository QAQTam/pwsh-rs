use std::path::PathBuf;

use crate::builtins::strip_verbatim_prefix;
use crate::value::Value;

use super::{DotNetCtx, DotNetError, DotNetRegistry, DotNetType};

pub fn register(reg: &mut DotNetRegistry) {
    reg.register(EnvironmentType);
    reg.register(SpecialFolderType);
    reg.register(ConsoleType);
}

struct EnvironmentType;

impl DotNetType for EnvironmentType {
    fn full_name(&self) -> &'static str {
        "System.Environment"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["environment"]
    }

    fn get_static_prop(&self, prop: &str, ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "newline" => Ok(Value::String(if cfg!(windows) {
                "\r\n".into()
            } else {
                "\n".into()
            })),
            "currentdirectory" => Ok(Value::String(
                strip_verbatim_prefix(ctx.cwd)
                    .to_string_lossy()
                    .into_owned(),
            )),
            "machinename" => {
                let name = ctx
                    .env_map
                    .get("COMPUTERNAME")
                    .or_else(|| ctx.env_map.get("HOSTNAME"))
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                Ok(Value::String(name))
            }
            "username" => {
                let name = ctx
                    .env_map
                    .get("USERNAME")
                    .or_else(|| ctx.env_map.get("USER"))
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                Ok(Value::String(name))
            }
            "userdomainname" => {
                let name = ctx
                    .env_map
                    .get("USERDOMAIN")
                    .or_else(|| ctx.env_map.get("COMPUTERNAME"))
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                Ok(Value::String(name))
            }
            "processorcount" => {
                let n = std::thread::available_parallelism()
                    .map(|p| p.get() as i64)
                    .unwrap_or(1);
                Ok(Value::Int(n))
            }
            "is64bitoperatingsystem" | "is64bitprocess" => {
                Ok(Value::Bool(cfg!(target_pointer_width = "64")))
            }
            "processid" => Ok(Value::Int(std::process::id() as i64)),
            "osversion" => {
                let platform = if cfg!(windows) { "Win32NT" } else { "Unix" };
                Ok(Value::Object(vec![
                    ("Platform".into(), Value::String(platform.into())),
                    (
                        "VersionString".into(),
                        Value::String(format!(
                            "{} {}",
                            std::env::consts::OS,
                            std::env::consts::ARCH
                        )),
                    ),
                ]))
            }
            "commandline" => {
                let cmd: String = std::env::args().collect::<Vec<_>>().join(" ");
                Ok(Value::String(cmd))
            }
            "tickcount" | "tickcount64" => {
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                Ok(Value::Int(ms))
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
            "getenvironmentvariable" => {
                let name = args.first().map(|v| v.to_ps_string()).ok_or_else(|| {
                    DotNetError::arg("GetEnvironmentVariable requires variable name")
                })?;
                if let Some(target_val) = args.get(1) {
                    let target = target_val.to_ps_string().to_ascii_lowercase();
                    match target.as_str() {
                        "process" => {}
                        "user" | "machine" => {
                            return Ok(read_registry_env_var(&name, target == "machine")
                                .map(Value::String)
                                .unwrap_or(Value::Null));
                        }
                        _ => {
                            return Err(DotNetError::arg(format!(
                                "Unknown EnvironmentVariableTarget '{}'",
                                target_val.to_ps_string()
                            )));
                        }
                    }
                }
                Ok(ctx
                    .env_map
                    .get(&name.to_ascii_uppercase())
                    .map(|(_, v)| Value::String(v.clone()))
                    .unwrap_or(Value::Null))
            }
            "getenvironmentvariables" => {
                let mut entries: Vec<(String, Value)> = ctx
                    .env_map
                    .values()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                entries.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));
                Ok(Value::Hashtable(crate::value::PsHashtable::from_entries(
                    entries,
                )))
            }
            "expandenvironmentvariables" => {
                let input = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let mut out = String::with_capacity(input.len());
                let chars: Vec<char> = input.chars().collect();
                let mut i = 0;
                while i < chars.len() {
                    if chars[i] == '%' {
                        if let Some(end_rel) = chars[i + 1..].iter().position(|&c| c == '%') {
                            let name: String = chars[i + 1..i + 1 + end_rel].iter().collect();
                            if let Some((_, val)) = ctx.env_map.get(&name.to_ascii_uppercase()) {
                                out.push_str(val);
                            } else {
                                out.push('%');
                                out.push_str(&name);
                                out.push('%');
                            }
                            i = i + 1 + end_rel + 1;
                            continue;
                        }
                    }
                    out.push(chars[i]);
                    i += 1;
                }
                Ok(Value::String(out))
            }
            "getfolderpath" => {
                let folder = args.first().map(|v| v.to_ps_string()).unwrap_or_default();
                let path = resolve_special_folder(&folder, ctx);
                Ok(Value::String(path))
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

fn resolve_special_folder(name: &str, ctx: &DotNetCtx<'_>) -> String {
    let get = |k: &str| ctx.env_map.get(k).map(|(_, v)| v.clone());
    let home = get("USERPROFILE")
        .or_else(|| get("HOME"))
        .unwrap_or_default();
    match name.to_ascii_lowercase().as_str() {
        "userprofile" => home,
        "desktop" | "desktopdirectory" => PathBuf::from(&home)
            .join("Desktop")
            .to_string_lossy()
            .into_owned(),
        "personal" | "mydocuments" => PathBuf::from(&home)
            .join("Documents")
            .to_string_lossy()
            .into_owned(),
        "applicationdata" => get("APPDATA").unwrap_or_else(|| {
            PathBuf::from(&home)
                .join("AppData")
                .join("Roaming")
                .to_string_lossy()
                .into_owned()
        }),
        "localapplicationdata" => get("LOCALAPPDATA").unwrap_or_else(|| {
            PathBuf::from(&home)
                .join("AppData")
                .join("Local")
                .to_string_lossy()
                .into_owned()
        }),
        "commonapplicationdata" => get("PROGRAMDATA").unwrap_or_default(),
        "programfiles" => get("PROGRAMFILES").unwrap_or_default(),
        "programfilesx86" => get("PROGRAMFILES(X86)").unwrap_or_default(),
        "windows" => get("WINDIR")
            .or_else(|| get("SYSTEMROOT"))
            .unwrap_or_default(),
        "system" => {
            let win = get("SYSTEMROOT")
                .or_else(|| get("WINDIR"))
                .unwrap_or_default();
            if win.is_empty() {
                String::new()
            } else {
                PathBuf::from(win)
                    .join("System32")
                    .to_string_lossy()
                    .into_owned()
            }
        }
        _ => String::new(),
    }
}

struct SpecialFolderType;

impl DotNetType for SpecialFolderType {
    fn full_name(&self) -> &'static str {
        "System.Environment+SpecialFolder"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &[
            "environment+specialfolder",
            "system.environment.specialfolder",
            "environment.specialfolder",
        ]
    }

    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        Ok(Value::String(prop.to_string()))
    }
}

// --- [System.Console] ---

struct ConsoleType;

impl DotNetType for ConsoleType {
    fn full_name(&self) -> &'static str {
        "System.Console"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["console"]
    }

    fn get_static_prop(&self, prop: &str, _ctx: &DotNetCtx<'_>) -> Result<Value, DotNetError> {
        use std::io::IsTerminal;
        match prop.to_ascii_lowercase().as_str() {
            "outputencoding" | "inputencoding" => Ok(super::text::make_utf8_encoding(false)),
            "isoutputredirected" => Ok(Value::Bool(!std::io::stdout().is_terminal())),
            "isinputredirected" => Ok(Value::Bool(!std::io::stdin().is_terminal())),
            "iserrorredirected" => Ok(Value::Bool(!std::io::stderr().is_terminal())),
            "error" => Ok(super::wrap_obj(ConsoleWriterObj { is_err: true })),
            "out" => Ok(super::wrap_obj(ConsoleWriterObj { is_err: false })),
            "title" => Ok(Value::String(String::new())),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: prop.into(),
            }),
        }
    }

    fn set_static_prop(
        &self,
        prop: &str,
        _val: Value,
        _ctx: &DotNetCtx<'_>,
    ) -> Result<(), DotNetError> {
        match prop.to_ascii_lowercase().as_str() {
            "outputencoding" | "inputencoding" => {
                crate::platform::init_console();
                Ok(())
            }
            "title" | "foregroundcolor" | "backgroundcolor" | "treatcontrolcasinput" => Ok(()),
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
        use std::io::Write;
        match method.to_ascii_lowercase().as_str() {
            "writeline" => {
                let text = match args {
                    [] => String::new(),
                    [single] => single.to_ps_string(),
                    [fmt, rest @ ..] => crate::methods::format_ps_string(&fmt.to_ps_string(), rest)
                        .unwrap_or_else(|_| fmt.to_ps_string()),
                };
                let _ = writeln!(std::io::stdout(), "{}", text);
                let _ = std::io::stdout().flush();
                Ok(Value::Null)
            }
            "write" => {
                let text = match args {
                    [] => String::new(),
                    [single] => single.to_ps_string(),
                    [fmt, rest @ ..] => crate::methods::format_ps_string(&fmt.to_ps_string(), rest)
                        .unwrap_or_else(|_| fmt.to_ps_string()),
                };
                let _ = write!(std::io::stdout(), "{}", text);
                let _ = std::io::stdout().flush();
                Ok(Value::Null)
            }
            "resetcolor" => Ok(Value::Null),
            "clear" => {
                let _ = write!(std::io::stdout(), "\x1b[2J\x1b[H");
                let _ = std::io::stdout().flush();
                Ok(Value::Null)
            }
            _ => Err(DotNetError::UnknownMember {
                type_name: self.full_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

#[derive(Debug)]
struct ConsoleWriterObj {
    is_err: bool,
}

impl super::DotNetObject for ConsoleWriterObj {
    fn type_name(&self) -> &'static str {
        "System.IO.TextWriter"
    }

    fn to_ps_string(&self) -> String {
        if self.is_err {
            "System.IO.TextWriter+SyncTextWriter(stderr)".into()
        } else {
            "System.IO.TextWriter+SyncTextWriter(stdout)".into()
        }
    }

    fn invoke(&mut self, method: &str, args: &[Value]) -> Result<super::InvokeResult, DotNetError> {
        use std::io::Write;
        let format_args = |args: &[Value]| -> String {
            match args {
                [] => String::new(),
                [single] => single.to_ps_string(),
                [fmt, rest @ ..] => crate::methods::format_ps_string(&fmt.to_ps_string(), rest)
                    .unwrap_or_else(|_| fmt.to_ps_string()),
            }
        };
        match method.to_ascii_lowercase().as_str() {
            "writeline" => {
                let text = format_args(args);
                if self.is_err {
                    let _ = writeln!(std::io::stderr(), "{}", text);
                    let _ = std::io::stderr().flush();
                } else {
                    let _ = writeln!(std::io::stdout(), "{}", text);
                    let _ = std::io::stdout().flush();
                }
                Ok(super::InvokeResult::Value(Value::Null))
            }
            "write" => {
                let text = format_args(args);
                if self.is_err {
                    let _ = write!(std::io::stderr(), "{}", text);
                    let _ = std::io::stderr().flush();
                } else {
                    let _ = write!(std::io::stdout(), "{}", text);
                    let _ = std::io::stdout().flush();
                }
                Ok(super::InvokeResult::Value(Value::Null))
            }
            "flush" => {
                if self.is_err {
                    let _ = std::io::stderr().flush();
                } else {
                    let _ = std::io::stdout().flush();
                }
                Ok(super::InvokeResult::Value(Value::Null))
            }
            "tostring" => Ok(super::InvokeResult::Value(Value::String(
                self.to_ps_string(),
            ))),
            _ => Err(DotNetError::UnknownMember {
                type_name: self.type_name().into(),
                member: format!("{}()", method),
            }),
        }
    }
}

#[cfg(windows)]
fn read_registry_env_var(name: &str, machine: bool) -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ, RegCloseKey,
        RegOpenKeyExW, RegQueryValueExW,
    };

    let (root, subkey): (HKEY, &str) = if machine {
        (
            HKEY_LOCAL_MACHINE,
            r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        )
    } else {
        (HKEY_CURRENT_USER, "Environment")
    };

    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let name_w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(root, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) != 0 || hkey.is_null() {
            return None;
        }
        let mut vtype: u32 = 0;
        let mut size: u32 = 0;
        let rc = RegQueryValueExW(
            hkey,
            name_w.as_ptr(),
            std::ptr::null_mut(),
            &mut vtype,
            std::ptr::null_mut(),
            &mut size,
        );
        if rc != 0 || size == 0 || (vtype != REG_SZ && vtype != REG_EXPAND_SZ) {
            RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let rc2 = RegQueryValueExW(
            hkey,
            name_w.as_ptr(),
            std::ptr::null_mut(),
            &mut vtype,
            buf.as_mut_ptr(),
            &mut size,
        );
        RegCloseKey(hkey);
        if rc2 != 0 {
            return None;
        }
        let u16s: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let end = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
        Some(String::from_utf16_lossy(&u16s[..end]))
    }
}

#[cfg(not(windows))]
fn read_registry_env_var(_name: &str, _machine: bool) -> Option<String> {
    None
}
