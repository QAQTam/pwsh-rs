use crate::builtins::{BuiltinResult, EvalArg, eol, is_param, wildcard_match};
use crate::value::Value;

use super::ErrorAction;
use super::process::enumerate_processes;

// =============================================================================
// Get-PSDrive (`gdr`) & Get-CimInstance (`gcim`) — pure Win32, zero COM/WMI
// =============================================================================

pub(super) fn run_get_psdrive(args: &[EvalArg]) -> Result<BuiltinResult, String> {
    let mut name_filters: Vec<String> = Vec::new();
    let mut provider_filters: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-name"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    name_filters.extend(list);
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-psprovider"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    provider_filters.extend(list);
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-scope", "-erroraction", "-ea"]) && i + 1 < args.len() {
                i += 2;
                continue;
            }
            if !s.starts_with('-') {
                if let Some(list) = args[i].as_str_list() {
                    name_filters.extend(list);
                }
                i += 1;
                continue;
            }
        }
        i += 1;
    }

    let want_provider = |p: &str| -> bool {
        provider_filters.is_empty()
            || provider_filters.iter().any(|f| wildcard_match(f, p))
    };
    let want_name = |n: &str| -> bool {
        name_filters.is_empty() || name_filters.iter().any(|f| wildcard_match(f, n))
    };

    let mut out = Vec::new();

    if want_provider("FileSystem") {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetLogicalDrives};
            let mask = unsafe { GetLogicalDrives() };
            for bit in 0..26u32 {
                if (mask & (1 << bit)) == 0 {
                    continue;
                }
                let letter = (b'A' + bit as u8) as char;
                let name = letter.to_string();
                if !want_name(&name) {
                    continue;
                }
                let root = format!("{}:\\", letter);
                let root_w: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
                let mut free_avail: u64 = 0;
                let mut total_bytes: u64 = 0;
                let mut total_free: u64 = 0;
                let ok = unsafe {
                    GetDiskFreeSpaceExW(
                        root_w.as_ptr(),
                        &mut free_avail,
                        &mut total_bytes,
                        &mut total_free,
                    )
                };
                let (used_val, free_val) = if ok != 0 {
                    (
                        Value::Int(total_bytes.saturating_sub(total_free) as i64),
                        Value::Int(free_avail as i64),
                    )
                } else {
                    (Value::Null, Value::Null)
                };
                out.push(Value::Object(vec![
                    ("Name".into(), Value::String(name)),
                    ("Used".into(), used_val),
                    ("Free".into(), free_val),
                    ("Provider".into(), Value::String("FileSystem".into())),
                    ("Root".into(), Value::String(root)),
                    ("CurrentLocation".into(), Value::String(String::new())),
                ]));
            }
        }
    }

    if want_provider("Environment") && want_name("Env") {
        out.push(Value::Object(vec![
            ("Name".into(), Value::String("Env".into())),
            ("Used".into(), Value::Null),
            ("Free".into(), Value::Null),
            ("Provider".into(), Value::String("Environment".into())),
            ("Root".into(), Value::String(String::new())),
            ("CurrentLocation".into(), Value::String(String::new())),
        ]));
    }

    if want_provider("Registry") {
        for (name, root) in [("HKCU", "HKEY_CURRENT_USER"), ("HKLM", "HKEY_LOCAL_MACHINE")] {
            if want_name(name) {
                out.push(Value::Object(vec![
                    ("Name".into(), Value::String(name.into())),
                    ("Used".into(), Value::Null),
                    ("Free".into(), Value::Null),
                    ("Provider".into(), Value::String("Registry".into())),
                    ("Root".into(), Value::String(root.into())),
                    ("CurrentLocation".into(), Value::String(String::new())),
                ]));
            }
        }
    }

    Ok(BuiltinResult::values(out))
}

pub(super) fn run_get_cim_instance(args: &[EvalArg]) -> Result<BuiltinResult, String> {
    let mut class_name: Option<String> = None;
    let mut filter: Option<String> = None;
    let mut ea = ErrorAction::Continue;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-classname", "-class"]) && i + 1 < args.len() {
                class_name = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-filter"]) && i + 1 < args.len() {
                filter = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-property", "-namespace"]) && i + 1 < args.len() {
                i += 2;
                continue;
            }
            if is_param(&s, &["-erroraction", "-ea"]) && i + 1 < args.len() {
                if let Some(mode) = args[i + 1].as_str().and_then(|m| ErrorAction::parse(&m)) {
                    ea = mode;
                }
                i += 2;
                continue;
            }
            if !s.starts_with('-') && class_name.is_none() {
                class_name = Some(s);
                i += 1;
                continue;
            }
        }
        i += 1;
    }

    let Some(cls) = class_name else {
        return Ok(BuiltinResult::error(format!(
            "Get-CimInstance: missing required parameter -ClassName{}",
            eol()
        )));
    };

    match cls.to_ascii_lowercase().as_str() {
        "win32_operatingsystem" => Ok(BuiltinResult::values(vec![query_cim_operating_system()])),
        "win32_computersystem" => Ok(BuiltinResult::values(vec![query_cim_computer_system()])),
        "win32_process" => {
            let pid_filter = filter.as_deref().and_then(parse_cim_process_id_filter);
            let procs = enumerate_processes()?;
            let mut out = Vec::new();
            for p in procs {
                if let Some(want_pid) = pid_filter {
                    if p.pid != want_pid {
                        continue;
                    }
                }
                let cmdline = query_process_command_line(p.pid).unwrap_or_default();
                out.push(Value::Object(vec![
                    ("ProcessId".into(), Value::Int(p.pid as i64)),
                    ("ParentProcessId".into(), Value::Int(p.parent_pid as i64)),
                    ("Name".into(), Value::String(format!("{}.exe", p.name))),
                    ("ExecutablePath".into(), Value::String(p.path)),
                    ("CommandLine".into(), Value::String(cmdline)),
                    ("WorkingSetSize".into(), Value::Int(p.ws as i64)),
                ]));
            }
            Ok(BuiltinResult::values(out))
        }
        other => {
            if ea.is_silent() {
                return Ok(BuiltinResult::empty(true));
            }
            Ok(BuiltinResult::error(format!(
                "Get-CimInstance: unsupported CIM class '{}'.{}",
                other,
                eol()
            )))
        }
    }
}

fn parse_cim_process_id_filter(filter: &str) -> Option<u32> {
    let lower = filter.to_ascii_lowercase();
    let (_, rhs) = lower.split_once("processid")?;
    let rhs = rhs.trim_start().strip_prefix('=')?;
    let num_str: String = rhs
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    num_str.parse::<u32>().ok()
}

#[cfg(windows)]
fn query_memory_status() -> (u64, u64, u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    unsafe {
        let mut ms: MEMORYSTATUSEX = std::mem::zeroed();
        ms.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut ms) != 0 {
            (ms.ullTotalPhys, ms.ullAvailPhys, ms.ullTotalPageFile, ms.ullAvailPageFile)
        } else {
            (0, 0, 0, 0)
        }
    }
}

#[cfg(not(windows))]
fn query_memory_status() -> (u64, u64, u64, u64) {
    (0, 0, 0, 0)
}

fn query_cim_operating_system() -> Value {
    let (total_phys, avail_phys, total_virt, avail_virt) = query_memory_status();
    // WMI Win32_OperatingSystem reports memory sizes in KB (bytes / 1024).
    Value::Object(vec![
        (
            "FreePhysicalMemory".into(),
            Value::Int((avail_phys / 1024) as i64),
        ),
        (
            "TotalVisibleMemorySize".into(),
            Value::Int((total_phys / 1024) as i64),
        ),
        (
            "FreeVirtualMemory".into(),
            Value::Int((avail_virt / 1024) as i64),
        ),
        (
            "TotalVirtualMemorySize".into(),
            Value::Int((total_virt / 1024) as i64),
        ),
        (
            "Caption".into(),
            Value::String(if cfg!(windows) {
                "Microsoft Windows".into()
            } else {
                std::env::consts::OS.into()
            }),
        ),
    ])
}

fn query_cim_computer_system() -> Value {
    let (total_phys, _, _, _) = query_memory_status();
    let logical = std::thread::available_parallelism()
        .map(|p| p.get() as i64)
        .unwrap_or(1);
    let name = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_default();
    Value::Object(vec![
        ("Name".into(), Value::String(name)),
        ("NumberOfLogicalProcessors".into(), Value::Int(logical)),
        ("TotalPhysicalMemory".into(), Value::Int(total_phys as i64)),
    ])
}

#[cfg(windows)]
fn query_process_command_line(pid: u32) -> Option<String> {
    use windows_sys::Win32::Foundation::{CloseHandle, UNICODE_STRING};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(
            process_handle: *mut core::ffi::c_void,
            process_information_class: u32,
            process_information: *mut core::ffi::c_void,
            process_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC0000004u32 as i32;
    const STATUS_BUFFER_TOO_SMALL: i32 = 0xC0000023u32 as i32;

    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut needed: u32 = 0;
        let mut buf: Vec<u8> = vec![0u8; 1024];
        let mut status = NtQueryInformationProcess(
            h,
            PROCESS_COMMAND_LINE_INFORMATION,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
            &mut needed,
        );
        if (status == STATUS_INFO_LENGTH_MISMATCH || status == STATUS_BUFFER_TOO_SMALL)
            && needed > 0
            && (needed as usize) <= 1024 * 1024
        {
            buf.resize(needed as usize + 64, 0);
            status = NtQueryInformationProcess(
                h,
                PROCESS_COMMAND_LINE_INFORMATION,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut needed,
            );
        }
        CloseHandle(h);
        if status < 0 || buf.len() < std::mem::size_of::<UNICODE_STRING>() {
            return None;
        }
        let us = std::ptr::read_unaligned(buf.as_ptr() as *const UNICODE_STRING);
        if us.Buffer.is_null() || us.Length == 0 {
            return None;
        }
        let char_count = (us.Length as usize) / 2;
        let slice = std::slice::from_raw_parts(us.Buffer, char_count);
        Some(String::from_utf16_lossy(slice))
    }
}

#[cfg(not(windows))]
fn query_process_command_line(_pid: u32) -> Option<String> {
    None
}
