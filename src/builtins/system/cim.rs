use crate::builtins::{BuiltinResult, EvalArg, eol, is_param, wildcard_match};
use crate::value::Value;

use super::ErrorAction;
#[cfg(windows)]
use super::process::ensure_image_path;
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
        provider_filters.is_empty() || provider_filters.iter().any(|f| wildcard_match(f, p))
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
        for (name, root) in [
            ("HKCU", "HKEY_CURRENT_USER"),
            ("HKLM", "HKEY_LOCAL_MACHINE"),
        ] {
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
        "win32_logicaldisk" => Ok(BuiltinResult::values(query_logical_disks(
            filter.as_deref(),
        ))),
        "win32_processor" => Ok(BuiltinResult::values(vec![query_processor()])),
        "win32_networkadapterconfiguration" => Ok(BuiltinResult::values(query_network_adapters(
            filter.as_deref(),
        ))),
        "win32_service" => match super::service::enumerate_services() {
            Ok(list) => {
                let vals = list
                    .into_iter()
                    .filter(|s| cim_eq_filter(filter.as_deref(), "name", &s.name))
                    .filter(|s| cim_eq_filter(filter.as_deref(), "state", &s.status))
                    .map(|s| s.to_cim_value())
                    .collect();
                Ok(BuiltinResult::values(vals))
            }
            Err(e) => {
                if ea.is_silent() {
                    Ok(BuiltinResult::empty(true))
                } else {
                    Ok(BuiltinResult::error(format!(
                        "Get-CimInstance: {e}{}",
                        eol()
                    )))
                }
            }
        },
        "win32_process" => {
            let pid_filter = filter.as_deref().and_then(parse_cim_process_id_filter);
            let procs = enumerate_processes()?;
            let mut out = Vec::new();
            for mut p in procs {
                if let Some(want_pid) = pid_filter {
                    if p.pid != want_pid {
                        continue;
                    }
                }
                #[cfg(windows)]
                ensure_image_path(&mut p);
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
            (
                ms.ullTotalPhys,
                ms.ullAvailPhys,
                ms.ullTotalPageFile,
                ms.ullAvailPageFile,
            )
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

fn cim_eq_filter(filter: Option<&str>, key: &str, value: &str) -> bool {
    let Some(raw) = filter.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    if !raw.is_ascii() {
        return true;
    }
    let lower = raw.to_ascii_lowercase();
    let key_l = key.to_ascii_lowercase();
    let Some(idx) = lower.find(&key_l) else {
        return true;
    };
    let after = raw[idx + key.len()..].trim_start();
    let Some(rest) = after.strip_prefix('=') else {
        return true;
    };
    let rest = rest.trim();
    let wanted = if let Some(body) = rest.strip_prefix('\'').or_else(|| rest.strip_prefix('"')) {
        body.split(['\'', '"']).next().unwrap_or(body).trim()
    } else {
        rest.split_whitespace().next().unwrap_or(rest)
    };
    wanted.eq_ignore_ascii_case(value)
}

fn query_logical_disks(filter: Option<&str>) -> Vec<Value> {
    #[cfg(windows)]
    {
        query_logical_disks_win(filter)
    }
    #[cfg(not(windows))]
    {
        let _ = filter;
        Vec::new()
    }
}

#[cfg(windows)]
fn query_logical_disks_win(filter: Option<&str>) -> Vec<Value> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Storage::FileSystem::{
        GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    };

    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for bit in 0..26u32 {
        if (mask & (1 << bit)) == 0 {
            continue;
        }
        let letter = (b'A' + bit as u8) as char;
        let device = format!("{letter}:");
        if !cim_eq_filter(filter, "deviceid", &device) {
            continue;
        }
        let root = format!("{letter}:\\");
        let root_w: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
        let drive_type = unsafe { GetDriveTypeW(root_w.as_ptr()) };
        if drive_type == 1 {
            continue;
        }
        let mut free_avail = 0u64;
        let mut total = 0u64;
        let mut total_free = 0u64;
        unsafe {
            GetDiskFreeSpaceExW(
                root_w.as_ptr(),
                &mut free_avail,
                &mut total,
                &mut total_free,
            );
        }
        let mut vol_name = [0u16; 128];
        let mut fs_name = [0u16; 64];
        unsafe {
            GetVolumeInformationW(
                root_w.as_ptr(),
                vol_name.as_mut_ptr(),
                vol_name.len() as u32,
                null_mut(),
                null_mut(),
                null_mut(),
                fs_name.as_mut_ptr(),
                fs_name.len() as u32,
            );
        }
        let volume = utf16_cstr(&vol_name);
        let fs = utf16_cstr(&fs_name);
        out.push(Value::Object(vec![
            ("DeviceID".into(), Value::String(device)),
            ("DriveType".into(), Value::Int(drive_type as i64)),
            ("VolumeName".into(), Value::String(volume)),
            ("FileSystem".into(), Value::String(fs)),
            ("Size".into(), Value::Int(total as i64)),
            ("FreeSpace".into(), Value::Int(total_free as i64)),
        ]));
    }
    out
}

#[cfg(windows)]
fn utf16_cstr(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn query_processor() -> Value {
    let logical = std::thread::available_parallelism()
        .map(|p| p.get() as i64)
        .unwrap_or(1);
    let (name, mhz) = read_processor_registry();
    Value::Object(vec![
        ("Name".into(), Value::String(name)),
        ("MaxClockSpeed".into(), Value::Int(mhz)),
        ("NumberOfLogicalProcessors".into(), Value::Int(logical)),
        ("NumberOfCores".into(), Value::Int(logical)),
    ])
}

fn read_processor_registry() -> (String, i64) {
    #[cfg(windows)]
    {
        read_processor_registry_win()
    }
    #[cfg(not(windows))]
    {
        (std::env::consts::ARCH.to_string(), 0)
    }
}

#[cfg(windows)]
fn read_processor_registry_win() -> (String, i64) {
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, RegCloseKey, RegOpenKeyExW,
    };

    let sub = "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0";
    let wide: Vec<u16> = sub.encode_utf16().chain(std::iter::once(0)).collect();
    let mut hkey: HKEY = null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            wide.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        return (String::new(), 0);
    }
    let name = reg_query_sz(hkey, "ProcessorNameString").unwrap_or_default();
    // Win32_Processor.MaxClockSpeed is the rated maximum, not the live
    // `~MHz` registry value (that one tracks the current frequency).
    let mhz = read_max_clock_mhz().unwrap_or(0);
    unsafe {
        RegCloseKey(hkey);
    }
    (name.trim().to_string(), mhz)
}

#[cfg(windows)]
fn read_max_clock_mhz() -> Option<i64> {
    use std::mem::size_of;
    use windows_sys::Win32::System::Power::{
        CallNtPowerInformation, PROCESSOR_POWER_INFORMATION, ProcessorInformation,
    };
    use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};

    let mut info = SYSTEM_INFO::default();
    unsafe {
        GetSystemInfo(&mut info);
    }
    let mut n = (info.dwNumberOfProcessors as usize).clamp(1, 256);
    for _ in 0..4 {
        let mut buf = vec![PROCESSOR_POWER_INFORMATION::default(); n];
        let status = unsafe {
            CallNtPowerInformation(
                ProcessorInformation,
                std::ptr::null(),
                0,
                buf.as_mut_ptr().cast(),
                (buf.len() * size_of::<PROCESSOR_POWER_INFORMATION>()) as u32,
            )
        };
        if status == 0 {
            let mhz = buf.iter().map(|p| p.MaxMhz).find(|v| *v != 0).unwrap_or(0);
            return if mhz == 0 { None } else { Some(mhz as i64) };
        }
        // STATUS_BUFFER_TOO_SMALL
        if status == 0xC0000023u32 as i32 {
            n = n.saturating_mul(2).clamp(1, 4096);
            continue;
        }
        return None;
    }
    None
}

#[cfg(windows)]
fn reg_query_sz(hkey: windows_sys::Win32::System::Registry::HKEY, name: &str) -> Option<String> {
    use std::ptr::null;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::RegQueryValueExW;

    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let mut data_len = 0u32;
    let mut kind = 0u32;
    let q = unsafe {
        RegQueryValueExW(
            hkey,
            wide.as_ptr(),
            null(),
            &mut kind,
            std::ptr::null_mut(),
            &mut data_len,
        )
    };
    if (q != ERROR_SUCCESS && q != windows_sys::Win32::Foundation::ERROR_MORE_DATA) || data_len == 0
    {
        return None;
    }
    let mut buf = vec![0u8; data_len as usize + 2];
    let q = unsafe {
        RegQueryValueExW(
            hkey,
            wide.as_ptr(),
            null(),
            &mut kind,
            buf.as_mut_ptr(),
            &mut data_len,
        )
    };
    if q != ERROR_SUCCESS {
        return None;
    }
    let units: Vec<u16> = buf[..data_len as usize]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&c| c != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

fn query_network_adapters(filter: Option<&str>) -> Vec<Value> {
    #[cfg(windows)]
    {
        query_network_adapters_win(filter)
    }
    #[cfg(not(windows))]
    {
        let _ = filter;
        Vec::new()
    }
}

#[cfg(windows)]
fn query_network_adapters_win(filter: Option<&str>) -> Vec<Value> {
    use windows_sys::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
    use windows_sys::Win32::NetworkManagement::IpHelper::{GetAdaptersInfo, IP_ADAPTER_INFO};

    let mut needed = 0u32;
    let first = unsafe { GetAdaptersInfo(std::ptr::null_mut(), &mut needed) };
    if first != ERROR_BUFFER_OVERFLOW && first != 0 {
        return Vec::new();
    }
    if needed == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; needed as usize + 64];
    let status = unsafe { GetAdaptersInfo(buf.as_mut_ptr() as *mut IP_ADAPTER_INFO, &mut needed) };
    if status != 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut cursor = buf.as_ptr() as *const IP_ADAPTER_INFO;
    let mut guard = 0;
    while !cursor.is_null() && guard < 64 {
        guard += 1;
        let adapter = unsafe { &*cursor };
        let description = i8_cstr(&adapter.Description);
        if !cim_eq_filter(filter, "description", &description) {
            cursor = adapter.Next;
            continue;
        }
        let ips = ip_addr_list(&adapter.IpAddressList);
        let gateways = ip_addr_list(&adapter.GatewayList);
        let mac = mac_string(&adapter.Address, adapter.AddressLength);
        let ip_enabled = ips.iter().any(|v| v.to_ps_string() != "0.0.0.0");
        out.push(Value::Object(vec![
            ("Description".into(), Value::String(description)),
            ("Index".into(), Value::Int(adapter.Index as i64)),
            ("MACAddress".into(), Value::String(mac)),
            ("DHCPEnabled".into(), Value::Bool(adapter.DhcpEnabled != 0)),
            ("IPEnabled".into(), Value::Bool(ip_enabled)),
            ("IPAddress".into(), Value::Array(ips)),
            ("DefaultIPGateway".into(), Value::Array(gateways)),
        ]));
        cursor = adapter.Next;
    }
    out
}

#[cfg(windows)]
fn i8_cstr(buf: &[i8]) -> String {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(windows)]
fn mac_string(addr: &[u8], len: u32) -> String {
    let n = (len as usize).min(addr.len());
    if n == 0 {
        return String::new();
    }
    addr[..n]
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join("-")
}

#[cfg(windows)]
fn ip_addr_list(
    first: &windows_sys::Win32::NetworkManagement::IpHelper::IP_ADDR_STRING,
) -> Vec<Value> {
    let mut out = Vec::new();
    let mut node = Some(first);
    let mut guard = 0;
    while let Some(cur) = node {
        if guard > 32 {
            break;
        }
        guard += 1;
        let text = i8_cstr(&cur.IpAddress.String);
        if !text.is_empty() {
            out.push(Value::String(text));
        }
        node = if cur.Next.is_null() {
            None
        } else {
            Some(unsafe { &*cur.Next })
        };
    }
    out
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
