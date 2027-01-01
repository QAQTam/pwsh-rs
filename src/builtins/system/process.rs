use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use crate::i18n;
use crate::platform;
use crate::value::Value;

use crate::builtins::{
    BuiltinContext, BuiltinResult, EvalArg, eol, is_param, normalize_pipeline_input, resolve_path,
    wildcard_match,
};

use super::ErrorAction;

// =============================================================================
// Process enumeration & termination (pure Win32 ToolHelp / PSAPI / Threading)
// =============================================================================

#[derive(Debug, Clone)]
pub(super) struct ProcessRecord {
    pub(super) pid: u32,
    pub(super) parent_pid: u32,
    threads: u32,
    pub(super) name: String,
    pub(super) ws: u64,
    pm: u64,
    cpu_secs: f64,
    pub(super) path: String,
}

impl ProcessRecord {
    /// Snapshot returned by `Get-Process` and `Stop-Process -PassThru`.
    /// These nine keys are the contract `Value::to_ps_string` uses to render
    /// `System.Diagnostics.Process (ProcessName)`. Adding a key drops that
    /// string form back to `@{...}` and also misses the default table view.
    fn to_value(&self) -> Value {
        Value::Object(vec![
            ("Id".into(), Value::Int(self.pid as i64)),
            ("ProcessName".into(), Value::String(self.name.clone())),
            ("Name".into(), Value::String(self.name.clone())),
            ("ParentId".into(), Value::Int(self.parent_pid as i64)),
            ("Threads".into(), Value::Int(self.threads as i64)),
            ("WS".into(), Value::Int(self.ws as i64)),
            ("PM".into(), Value::Int(self.pm as i64)),
            ("CPU".into(), Value::Float(self.cpu_secs)),
            ("Path".into(), Value::String(self.path.clone())),
        ])
    }
}

fn strip_exe_suffix(name: &str) -> String {
    name.len()
        .checked_sub(4)
        .filter(|&cut| cut > 0)
        .and_then(|cut| name.get(cut..).zip(name.get(..cut)))
        .filter(|(suf, _)| suf.eq_ignore_ascii_case(".exe"))
        .map(|(_, stem)| stem.to_string())
        .unwrap_or_else(|| name.to_string())
}

fn process_name_matches(pattern: &str, proc_name: &str) -> bool {
    let trimmed = strip_exe_suffix(pattern);
    wildcard_match(pattern, proc_name) || wildcard_match(&trimmed, proc_name)
}

#[cfg(all(windows, target_pointer_width = "64"))]
pub(super) fn enumerate_processes() -> Result<Vec<ProcessRecord>, String> {
    match enumerate_processes_nt() {
        Ok(list) if !list.is_empty() => Ok(list),
        _ => enumerate_processes_toolhelp(),
    }
}

#[cfg(all(windows, not(target_pointer_width = "64")))]
pub(super) fn enumerate_processes() -> Result<Vec<ProcessRecord>, String> {
    enumerate_processes_toolhelp()
}

#[cfg(windows)]
pub(super) fn ensure_image_path(rec: &mut ProcessRecord) {
    if rec.path.is_empty() && rec.pid != 0 {
        rec.path = query_image_path(rec.pid);
    }
}

#[cfg(windows)]
fn query_image_path(pid: u32) -> String {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return String::new();
        }
        let mut path_buf = [0u16; 1024];
        let mut path_len = path_buf.len() as u32;
        let path = if QueryFullProcessImageNameW(h, 0, path_buf.as_mut_ptr(), &mut path_len) != 0 {
            String::from_utf16_lossy(&path_buf[..path_len as usize])
        } else {
            String::new()
        };
        CloseHandle(h);
        path
    }
}

#[cfg(all(windows, target_pointer_width = "64"))]
fn enumerate_processes_nt() -> Result<Vec<ProcessRecord>, String> {
    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *const u16,
    }

    #[repr(C)]
    struct SystemProcessInformation {
        next_entry_offset: u32,
        number_of_threads: u32,
        working_set_private_size: i64,
        hard_fault_count: u32,
        number_of_threads_high_watermark: u32,
        cycle_time: u64,
        create_time: i64,
        user_time: i64,
        kernel_time: i64,
        image_name: UnicodeString,
        base_priority: i32,
        unique_process_id: usize,
        inherited_from_unique_process_id: usize,
        handle_count: u32,
        session_id: u32,
        unique_process_key: usize,
        peak_virtual_size: usize,
        virtual_size: usize,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_page_count: usize,
        read_operation_count: i64,
        write_operation_count: i64,
        other_operation_count: i64,
        read_transfer_count: i64,
        write_transfer_count: i64,
        other_transfer_count: i64,
    }

    const _: () = {
        assert!(std::mem::offset_of!(SystemProcessInformation, user_time) == 0x28);
        assert!(std::mem::offset_of!(SystemProcessInformation, kernel_time) == 0x30);
        assert!(std::mem::offset_of!(SystemProcessInformation, image_name) == 0x38);
        assert!(std::mem::offset_of!(SystemProcessInformation, unique_process_id) == 0x50);
        assert!(std::mem::offset_of!(SystemProcessInformation, working_set_size) == 0x90);
        assert!(std::mem::offset_of!(SystemProcessInformation, pagefile_usage) == 0xB8);
    };

    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(
            system_information_class: u32,
            system_information: *mut core::ffi::c_void,
            system_information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    const SYSTEM_PROCESS_INFORMATION: u32 = 5;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC0000004u32 as i32;

    let mut cap = 1024 * 1024usize;
    let buf = loop {
        let mut buf = vec![0u8; cap];
        let mut ret_len = 0u32;
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_PROCESS_INFORMATION,
                buf.as_mut_ptr().cast(),
                cap as u32,
                &mut ret_len,
            )
        };
        if status == STATUS_INFO_LENGTH_MISMATCH {
            let need = (ret_len as usize).saturating_add(64 * 1024);
            cap = need.max(cap.saturating_mul(2));
            if cap > 64 * 1024 * 1024 {
                return Err("NtQuerySystemInformation buffer grew too large".into());
            }
            continue;
        }
        if status < 0 {
            return Err(format!("NtQuerySystemInformation failed: {status:#x}"));
        }
        break buf;
    };

    let mut list = Vec::with_capacity(256);
    let mut offset = 0usize;
    loop {
        if offset
            .checked_add(std::mem::size_of::<SystemProcessInformation>())
            .is_none_or(|end| end > buf.len())
        {
            break;
        }
        let spi = unsafe { &*buf.as_ptr().add(offset).cast::<SystemProcessInformation>() };
        let pid = spi.unique_process_id as u32;
        let raw_name = {
            let name = &spi.image_name;
            if name.buffer.is_null() || name.length < 2 {
                String::new()
            } else {
                let nchars = ((name.length as usize) / 2).min(1024);
                let slice = unsafe { std::slice::from_raw_parts(name.buffer, nchars) };
                String::from_utf16_lossy(slice)
            }
        };
        let name = if raw_name.is_empty() {
            if pid == 0 {
                "Idle".to_string()
            } else {
                "System".to_string()
            }
        } else {
            strip_exe_suffix(&raw_name)
        };
        let cpu_ticks = (spi.kernel_time as u64).saturating_add(spi.user_time as u64);
        let total_secs = cpu_ticks as f64 / 10_000_000.0;
        list.push(ProcessRecord {
            pid,
            parent_pid: spi.inherited_from_unique_process_id as u32,
            threads: spi.number_of_threads,
            name,
            ws: spi.working_set_size as u64,
            pm: spi.pagefile_usage as u64,
            cpu_secs: (total_secs * 100.0).round() / 100.0,
            path: String::new(),
        });

        let next = spi.next_entry_offset as usize;
        if next == 0 {
            break;
        }
        let Some(next_offset) = offset.checked_add(next) else {
            break;
        };
        if next_offset <= offset || next_offset >= buf.len() {
            break;
        }
        offset = next_offset;
    }

    sort_process_records(&mut list);
    Ok(list)
}

#[cfg(windows)]
fn sort_process_records(list: &mut [ProcessRecord]) {
    list.sort_by(|a, b| cmp_ignore_ascii(&a.name, &b.name).then_with(|| a.pid.cmp(&b.pid)));
}

#[cfg(windows)]
fn cmp_ignore_ascii(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|c| c.to_ascii_lowercase())
        .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

#[cfg(windows)]
fn enumerate_processes_toolhelp() -> Result<Vec<ProcessRecord>, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap.is_null() || snap == INVALID_HANDLE_VALUE {
            return Err(format!(
                "CreateToolhelp32Snapshot failed: {}",
                std::io::Error::last_os_error()
            ));
        }

        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

        let mut list = Vec::with_capacity(128);
        let mut ok = Process32FirstW(snap, &mut entry);
        while ok != 0 {
            let nul_pos = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let raw_exe = String::from_utf16_lossy(&entry.szExeFile[..nul_pos]);
            let name = strip_exe_suffix(&raw_exe);

            let mut ws: u64 = 0;
            let mut pm: u64 = 0;
            let mut cpu_secs: f64 = 0.0;
            let mut path = String::new();

            if entry.th32ProcessID != 0 {
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, entry.th32ProcessID);
                if !h.is_null() {
                    let mut pmc: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
                    pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
                    if K32GetProcessMemoryInfo(h, &mut pmc, pmc.cb) != 0 {
                        ws = pmc.WorkingSetSize as u64;
                        pm = pmc.PagefileUsage as u64;
                    }

                    let mut creation: FILETIME = std::mem::zeroed();
                    let mut exit: FILETIME = std::mem::zeroed();
                    let mut kernel: FILETIME = std::mem::zeroed();
                    let mut user: FILETIME = std::mem::zeroed();
                    if GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user) != 0 {
                        let k =
                            ((kernel.dwHighDateTime as u64) << 32) | (kernel.dwLowDateTime as u64);
                        let u = ((user.dwHighDateTime as u64) << 32) | (user.dwLowDateTime as u64);
                        let total_secs = (k + u) as f64 / 10_000_000.0;
                        cpu_secs = (total_secs * 100.0).round() / 100.0;
                    }

                    let mut path_buf = [0u16; 1024];
                    let mut path_len = path_buf.len() as u32;
                    if QueryFullProcessImageNameW(h, 0, path_buf.as_mut_ptr(), &mut path_len) != 0 {
                        path = String::from_utf16_lossy(&path_buf[..path_len as usize]);
                    }

                    CloseHandle(h);
                }
            }

            list.push(ProcessRecord {
                pid: entry.th32ProcessID,
                parent_pid: entry.th32ParentProcessID,
                threads: entry.cntThreads,
                name,
                ws,
                pm,
                cpu_secs,
                path,
            });

            ok = Process32NextW(snap, &mut entry);
        }

        CloseHandle(snap);

        sort_process_records(&mut list);

        Ok(list)
    }
}

#[cfg(not(windows))]
pub(super) fn enumerate_processes() -> Result<Vec<ProcessRecord>, String> {
    Err("Get-Process is currently only implemented on Windows".into())
}

#[cfg(windows)]
fn terminate_pid(pid: u32) -> Result<(), String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };

    if pid == 0 {
        return Err("Cannot terminate System Idle Process (PID 0)".into());
    }

    unsafe {
        let mut can_wait = true;
        let mut h = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            can_wait = false;
            h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        }
        if h.is_null() {
            return Err(format!(
                "Cannot open process {} for termination: {}",
                pid,
                std::io::Error::last_os_error()
            ));
        }

        let ok = TerminateProcess(h, 1);
        let err = if ok == 0 {
            Some(std::io::Error::last_os_error())
        } else {
            if can_wait {
                let _ = WaitForSingleObject(h, 2000);
            }
            None
        };
        CloseHandle(h);

        if let Some(e) = err {
            Err(format!("Failed to terminate process {}: {}", pid, e))
        } else {
            Ok(())
        }
    }
}

#[cfg(not(windows))]
fn terminate_pid(_pid: u32) -> Result<(), String> {
    Err("Stop-Process is currently only implemented on Windows".into())
}

pub(super) fn parse_u32_list(arg: &EvalArg, param_name: &str) -> Result<Vec<u32>, String> {
    let mut out = Vec::new();
    let Some(items) = arg.as_str_list() else {
        return Err(format!("invalid {} value", param_name));
    };
    for raw in items {
        let t = raw.trim();
        let val: u32 = t
            .parse()
            .map_err(|_| format!("invalid {} value '{}'", param_name, raw))?;
        out.push(val);
    }
    Ok(out)
}

pub(super) fn run_get_process(args: &[EvalArg]) -> Result<BuiltinResult, String> {
    let eol = eol();
    let mut name_filters: Vec<String> = Vec::new();
    let mut id_filters: Vec<u32> = Vec::new();
    let mut ea = ErrorAction::Continue;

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
            if is_param(&s, &["-id"]) && i + 1 < args.len() {
                id_filters.extend(parse_u32_list(&args[i + 1], "-Id")?);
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
            if s.starts_with('-') {
                return Err(format!("Get-Process parameter '{}'", s));
            }
        }
        if let Some(list) = args[i].as_str_list() {
            name_filters.extend(list);
        }
        i += 1;
    }

    let mut procs = enumerate_processes()?;
    let mut out = Vec::new();
    let mut errors = String::new();
    let mut all_ok = true;

    if id_filters.is_empty() && name_filters.is_empty() {
        // Full enumeration stays on the system snapshot. Image paths are resolved
        // only for filtered queries; opening every process is the slow path.
        out = procs.into_iter().map(|p| p.to_value()).collect();
        return Ok(BuiltinResult::values(out));
    }

    let mut seen_pids = HashSet::new();

    for pid in &id_filters {
        if let Some(p) = procs.iter_mut().find(|p| p.pid == *pid) {
            if seen_pids.insert(p.pid) {
                #[cfg(windows)]
                ensure_image_path(p);
                out.push(p.to_value());
            }
        } else {
            all_ok = false;
            if !ea.is_silent() {
                errors.push_str(&format!(
                    "Get-Process: {}{eol}",
                    err_process_id_not_found(*pid)
                ));
            }
        }
    }

    for pat in &name_filters {
        let mut matched_any = false;
        for p in &mut procs {
            if process_name_matches(pat, &p.name) {
                matched_any = true;
                if seen_pids.insert(p.pid) {
                    #[cfg(windows)]
                    ensure_image_path(p);
                    out.push(p.to_value());
                }
            }
        }
        let has_wildcard = pat.contains('*') || pat.contains('?');
        if !matched_any && !has_wildcard {
            all_ok = false;
            if !ea.is_silent() {
                errors.push_str(&format!(
                    "Get-Process: {}{eol}",
                    err_process_name_not_found(pat)
                ));
            }
        }
    }

    Ok(BuiltinResult {
        values: out,
        stderr: errors.into_bytes(),
        success: all_ok || ea.is_silent(),
    })
}

pub(super) fn run_stop_process(
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let eol = eol();
    let mut id_targets: Vec<u32> = Vec::new();
    let mut name_targets: Vec<String> = Vec::new();
    let mut input_objects: Vec<Value> = Vec::new();
    let mut _force = false;
    let mut pass_thru = false;
    let mut ea = ErrorAction::Continue;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-force"]) {
                _force = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-passthru"]) {
                pass_thru = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-id"]) && i + 1 < args.len() {
                id_targets.extend(parse_u32_list(&args[i + 1], "-Id")?);
                i += 2;
                continue;
            }
            if is_param(&s, &["-name"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    name_targets.extend(list);
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-inputobject"]) && i + 1 < args.len() {
                collect_input_values(&args[i + 1], &mut input_objects);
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
            if s.starts_with('-') {
                return Err(format!("Stop-Process parameter '{}'", s));
            }
        }
        // Positional argument 0 in PowerShell `Stop-Process` is `-Id`
        id_targets.extend(parse_u32_list(&args[i], "-Id")?);
        i += 1;
    }

    if !ctx.input.is_empty() {
        input_objects.extend(normalize_pipeline_input(ctx.input));
    }

    if id_targets.is_empty() && name_targets.is_empty() && input_objects.is_empty() {
        return Ok(BuiltinResult::error(format!(
            "Stop-Process: missing -Id, -Name, or pipeline process input.{eol}"
        )));
    }

    let procs = enumerate_processes()?;
    let mut targets: Vec<(u32, Option<Value>)> = Vec::new();
    let mut seen_pids = HashSet::new();
    let mut errors = String::new();
    let mut all_ok = true;

    for pid in id_targets {
        if let Some(p) = procs.iter().find(|p| p.pid == pid) {
            if seen_pids.insert(pid) {
                targets.push((pid, Some(p.to_value())));
            }
        } else {
            all_ok = false;
            if !ea.is_silent() {
                errors.push_str(&format!(
                    "Stop-Process: {}{eol}",
                    err_process_id_not_found(pid)
                ));
            }
        }
    }

    for pat in &name_targets {
        let mut matched_any = false;
        for p in &procs {
            if process_name_matches(pat, &p.name) {
                matched_any = true;
                if seen_pids.insert(p.pid) {
                    targets.push((p.pid, Some(p.to_value())));
                }
            }
        }
        let has_wildcard = pat.contains('*') || pat.contains('?');
        if !matched_any && !has_wildcard {
            all_ok = false;
            if !ea.is_silent() {
                errors.push_str(&format!(
                    "Stop-Process: {}{eol}",
                    err_process_name_not_found(pat)
                ));
            }
        }
    }

    for item in input_objects {
        if let Some(pid) = extract_pid_from_value(&item) {
            if seen_pids.insert(pid) {
                let obj = match item {
                    Value::Object(_) => Some(item),
                    _ => procs.iter().find(|p| p.pid == pid).map(|p| p.to_value()),
                };
                targets.push((pid, obj));
            }
        } else {
            all_ok = false;
            if !ea.is_silent() {
                errors.push_str(&format!(
                    "Stop-Process: cannot extract process Id from '{}'.{eol}",
                    item.to_ps_string()
                ));
            }
        }
    }

    let mut passed = Vec::new();
    for (pid, maybe_obj) in targets {
        match terminate_pid(pid) {
            Ok(()) => {
                if pass_thru {
                    if let Some(obj) = maybe_obj {
                        passed.push(obj);
                    }
                }
            }
            Err(e) => {
                all_ok = false;
                if !ea.is_silent() {
                    errors.push_str(&format!("Stop-Process: {}{eol}", e));
                }
            }
        }
    }

    Ok(BuiltinResult {
        values: passed,
        stderr: errors.into_bytes(),
        success: all_ok || ea.is_silent(),
    })
}

fn collect_input_values(arg: &EvalArg, out: &mut Vec<Value>) {
    match arg {
        EvalArg::Value(Value::Array(items)) => out.extend(items.iter().cloned()),
        EvalArg::Value(v) => out.push(v.clone()),
        EvalArg::List(items) => out.extend(items.iter().cloned()),
        EvalArg::ScriptBlock(_) => {}
    }
}

fn extract_pid_from_value(val: &Value) -> Option<u32> {
    match val {
        Value::Int(n) if *n >= 0 => u32::try_from(*n).ok(),
        Value::String(s) => s.trim().parse::<u32>().ok(),
        Value::Object(_) | Value::Hashtable(_) => {
            let id = val.get_property("Id");
            if !id.is_null() {
                return id.to_i64().and_then(|n| u32::try_from(n).ok());
            }
            let owner = val.get_property("OwningProcess");
            if !owner.is_null() {
                return owner.to_i64().and_then(|n| u32::try_from(n).ok());
            }
            None
        }
        Value::DotNetObj(_) => {
            let id = val.get_property("Id");
            if !id.is_null() {
                id.to_i64().and_then(|n| u32::try_from(n).ok())
            } else {
                None
            }
        }
        _ => None,
    }
}

fn err_process_id_not_found(pid: u32) -> String {
    match i18n::current_lang() {
        i18n::Lang::ZhCn => format!("找不到进程标识符为 {} 的进程。", pid),
        i18n::Lang::En => format!("Cannot find a process with the process identifier {}.", pid),
    }
}

fn err_process_name_not_found(name: &str) -> String {
    match i18n::current_lang() {
        i18n::Lang::ZhCn => format!("找不到名称为 '{}' 的进程。", name),
        i18n::Lang::En => format!("Cannot find a process with the name \"{}\".", name),
    }
}

// =============================================================================
// Start-Process (start / saps)
// =============================================================================

#[derive(Debug, Clone)]
enum StartArgs {
    None,
    RawString(String),
    List(Vec<String>),
}

pub fn run_start_process(
    args: &[EvalArg],
    cwd: &Path,
    env_map: &HashMap<String, (String, String)>,
) -> Result<BuiltinResult, String> {
    let eol = eol();
    let mut file_path: Option<String> = None;
    let mut arg_list = StartArgs::None;
    let mut work_dir: Option<String> = None;
    let mut wait = false;
    let mut pass_thru = false;
    let mut no_new_window = false;
    let mut window_style: Option<String> = None;
    let mut redirect_stdout: Option<String> = None;
    let mut redirect_stderr: Option<String> = None;
    let mut redirect_stdin: Option<String> = None;
    let mut ea = ErrorAction::Continue;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-wait"]) {
                wait = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-passthru"]) {
                pass_thru = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-nonewwindow"]) {
                no_new_window = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-filepath", "-path"]) && i + 1 < args.len() {
                file_path = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-argumentlist", "-args"]) && i + 1 < args.len() {
                arg_list = parse_start_args(&args[i + 1]);
                i += 2;
                continue;
            }
            if is_param(&s, &["-workingdirectory"]) && i + 1 < args.len() {
                work_dir = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-windowstyle"]) && i + 1 < args.len() {
                window_style = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-redirectstandardoutput"]) && i + 1 < args.len() {
                redirect_stdout = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-redirectstandarderror"]) && i + 1 < args.len() {
                redirect_stderr = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-redirectstandardinput"]) && i + 1 < args.len() {
                redirect_stdin = args[i + 1].as_str();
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
            if s.starts_with('-') {
                return Err(format!("Start-Process parameter '{}'", s));
            }
        }
        if file_path.is_none() {
            file_path = args[i].as_str();
        } else if matches!(arg_list, StartArgs::None) {
            arg_list = parse_start_args(&args[i]);
        }
        i += 1;
    }

    let Some(raw_file) = file_path.filter(|s| !s.trim().is_empty()) else {
        return Ok(BuiltinResult::error(format!(
            "Start-Process: missing required -FilePath argument.{eol}"
        )));
    };

    let target_cwd = match &work_dir {
        Some(wd) => {
            let resolved = resolve_path(cwd, wd);
            if !resolved.is_dir() {
                if ea.is_silent() {
                    return Ok(BuiltinResult::empty(true));
                }
                return Ok(BuiltinResult::error(format!(
                    "{}{eol}",
                    i18n::err_path_not_found("Start-Process", &resolved)
                )));
            }
            resolved
        }
        None => cwd.to_path_buf(),
    };

    let path_env = env_map.get("PATH").map(|(_, v)| v.as_str());
    let resolved_exe = {
        let direct = resolve_path(&target_cwd, &raw_file);
        if direct.is_file() {
            direct
        } else if let Some(found) = platform::resolve_executable(&raw_file, &target_cwd, path_env) {
            found
        } else {
            resolve_path(cwd, &raw_file)
        }
    };

    let mut cmd = Command::new(&resolved_exe);
    cmd.current_dir(&target_cwd);
    cmd.env_clear();
    for (k, v) in env_map.values() {
        cmd.env(k, v);
    }

    match &arg_list {
        StartArgs::None => {}
        StartArgs::RawString(raw) => {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.raw_arg(raw);
            }
            #[cfg(not(windows))]
            {
                for part in raw.split_whitespace() {
                    cmd.arg(part);
                }
            }
        }
        StartArgs::List(items) => {
            cmd.args(items);
        }
    }

    let has_any_redirect =
        redirect_stdout.is_some() || redirect_stderr.is_some() || redirect_stdin.is_some();
    let is_hidden = window_style
        .as_deref()
        .is_some_and(|w| w.eq_ignore_ascii_case("hidden"));

    if let Some(ref p) = redirect_stdin {
        let full = resolve_path(cwd, p);
        match File::open(&full) {
            Ok(f) => {
                cmd.stdin(Stdio::from(f));
            }
            Err(e) => {
                if ea.is_silent() {
                    return Ok(BuiltinResult::empty(true));
                }
                return Ok(BuiltinResult::error(format!(
                    "Start-Process: cannot open -RedirectStandardInput '{}': {}{eol}",
                    full.display(),
                    e
                )));
            }
        }
    } else if no_new_window {
        cmd.stdin(Stdio::inherit());
    } else {
        cmd.stdin(Stdio::null());
    }

    if let Some(ref p) = redirect_stdout {
        let full = resolve_path(cwd, p);
        match OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&full)
        {
            Ok(f) => {
                cmd.stdout(Stdio::from(f));
            }
            Err(e) => {
                if ea.is_silent() {
                    return Ok(BuiltinResult::empty(true));
                }
                return Ok(BuiltinResult::error(format!(
                    "Start-Process: cannot open -RedirectStandardOutput '{}': {}{eol}",
                    full.display(),
                    e
                )));
            }
        }
    } else if no_new_window {
        cmd.stdout(Stdio::inherit());
    } else {
        cmd.stdout(Stdio::null());
    }

    if let Some(ref p) = redirect_stderr {
        let full = resolve_path(cwd, p);
        match OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&full)
        {
            Ok(f) => {
                cmd.stderr(Stdio::from(f));
            }
            Err(e) => {
                if ea.is_silent() {
                    return Ok(BuiltinResult::empty(true));
                }
                return Ok(BuiltinResult::error(format!(
                    "Start-Process: cannot open -RedirectStandardError '{}': {}{eol}",
                    full.display(),
                    e
                )));
            }
        }
    } else if no_new_window {
        cmd.stderr(Stdio::inherit());
    } else {
        cmd.stderr(Stdio::null());
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        if is_hidden {
            cmd.creation_flags(CREATE_NO_WINDOW);
        } else if !no_new_window && !has_any_redirect {
            // Detached console or background launch without grabbing parent's pipes
            cmd.creation_flags(CREATE_NEW_CONSOLE);
        }
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            if ea.is_silent() {
                return Ok(BuiltinResult::empty(true));
            }
            return Ok(BuiltinResult::error(format!(
                "Start-Process: failed to start '{}': {}{eol}",
                raw_file, e
            )));
        }
    };

    let pid = child.id();
    let proc_name = resolved_exe
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| strip_exe_suffix(&raw_file));
    let exe_display = resolved_exe.to_string_lossy().into_owned();

    let mut has_exited = false;
    let mut exit_code: Option<i32> = None;

    if wait {
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    has_exited = true;
                    exit_code = status.code();
                    break;
                }
                Ok(None) => {
                    if crate::proc_guard::is_interrupted() {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Ok(BuiltinResult::empty(false));
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                Err(e) => {
                    if ea.is_silent() {
                        return Ok(BuiltinResult::empty(true));
                    }
                    return Ok(BuiltinResult::error(format!(
                        "Start-Process: wait failed for '{}': {}{eol}",
                        raw_file, e
                    )));
                }
            }
        }
    } else if let Ok(Some(status)) = child.try_wait() {
        has_exited = true;
        exit_code = status.code();
    }

    if pass_thru {
        let obj = crate::dotnet::wrap_obj(LiveProcessObj {
            pid,
            name: proc_name,
            path: exe_display,
            child: if has_exited { None } else { Some(child) },
            cached_exit: exit_code,
            has_exited,
        });
        return Ok(BuiltinResult::values(vec![obj]));
    }

    Ok(BuiltinResult::empty(true))
}

#[derive(Debug)]
struct LiveProcessObj {
    pid: u32,
    name: String,
    path: String,
    child: Option<std::process::Child>,
    cached_exit: Option<i32>,
    has_exited: bool,
}

impl LiveProcessObj {
    fn poll_exit(&mut self) -> (bool, Option<i32>) {
        if self.has_exited {
            return (true, self.cached_exit);
        }
        if let Some(ref mut ch) = self.child {
            if let Ok(Some(status)) = ch.try_wait() {
                self.has_exited = true;
                self.cached_exit = status.code();
                self.child = None;
                return (true, self.cached_exit);
            }
        }
        (false, None)
    }
}

impl crate::dotnet::DotNetObject for LiveProcessObj {
    fn type_name(&self) -> &'static str {
        "System.Diagnostics.Process"
    }

    fn to_ps_string(&self) -> String {
        crate::value::diagnostics_process_string(&self.name)
    }

    fn get_prop(&self, prop: &str) -> Value {
        match prop.to_ascii_lowercase().as_str() {
            "id" => Value::Int(self.pid as i64),
            "processname" | "name" => Value::String(self.name.clone()),
            "path" => Value::String(self.path.clone()),
            "hasexited" => {
                if self.has_exited {
                    Value::Bool(true)
                } else {
                    Value::Bool(!crate::proc_guard::is_pid_alive(self.pid))
                }
            }
            "exitcode" => {
                if let Some(c) = self.cached_exit {
                    Value::Int(c as i64)
                } else {
                    #[cfg(windows)]
                    {
                        query_pid_exit_code(self.pid)
                            .map(|c| Value::Int(c as i64))
                            .unwrap_or(Value::Null)
                    }
                    #[cfg(not(windows))]
                    {
                        Value::Null
                    }
                }
            }
            _ => Value::Null,
        }
    }

    fn invoke(
        &mut self,
        method: &str,
        args: &[Value],
    ) -> Result<crate::dotnet::InvokeResult, crate::dotnet::DotNetError> {
        match method.to_ascii_lowercase().as_str() {
            "refresh" => {
                self.poll_exit();
                Ok(crate::dotnet::InvokeResult::Value(Value::Null))
            }
            "waitforexit" => {
                if let Some(timeout_ms) = args.first().and_then(|v| v.to_i64()) {
                    let deadline =
                        std::time::Instant::now() + Duration::from_millis(timeout_ms.max(0) as u64);
                    loop {
                        let (exited, _) = self.poll_exit();
                        if exited {
                            return Ok(crate::dotnet::InvokeResult::Value(Value::Bool(true)));
                        }
                        if std::time::Instant::now() >= deadline {
                            return Ok(crate::dotnet::InvokeResult::Value(Value::Bool(false)));
                        }
                        thread::sleep(Duration::from_millis(15));
                    }
                } else {
                    if let Some(mut ch) = self.child.take() {
                        if let Ok(status) = ch.wait() {
                            self.has_exited = true;
                            self.cached_exit = status.code();
                        }
                    }
                    Ok(crate::dotnet::InvokeResult::Value(Value::Null))
                }
            }
            "kill" => {
                if let Some(mut ch) = self.child.take() {
                    let _ = ch.kill();
                    if let Ok(status) = ch.wait() {
                        self.has_exited = true;
                        self.cached_exit = status.code();
                    }
                } else {
                    let _ = terminate_pid(self.pid);
                    self.has_exited = true;
                }
                Ok(crate::dotnet::InvokeResult::Value(Value::Null))
            }
            "tostring" => Ok(crate::dotnet::InvokeResult::Value(Value::String(
                self.to_ps_string(),
            ))),
            _ => Err(crate::dotnet::DotNetError::UnknownMember {
                type_name: self.type_name().into(),
                member: format!("{}()", method),
            }),
        }
    }

    fn to_json_value(&self, _depth: usize) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        map.insert("Id".into(), serde_json::json!(self.pid));
        map.insert("ProcessName".into(), serde_json::json!(self.name));
        map.insert("Name".into(), serde_json::json!(self.name));
        map.insert("Path".into(), serde_json::json!(self.path));
        let exited = match self.get_prop("HasExited") {
            Value::Bool(b) => b,
            _ => false,
        };
        map.insert("HasExited".into(), serde_json::json!(exited));
        let exit_code = match self.get_prop("ExitCode") {
            Value::Int(n) => serde_json::json!(n),
            _ => serde_json::Value::Null,
        };
        map.insert("ExitCode".into(), exit_code);
        serde_json::Value::Object(map)
    }
}

#[cfg(windows)]
fn query_pid_exit_code(pid: u32) -> Option<i32> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const STILL_ACTIVE: u32 = 259;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(h, &mut code);
        CloseHandle(h);
        if ok != 0 && code != STILL_ACTIVE {
            Some(code as i32)
        } else {
            None
        }
    }
}

fn parse_start_args(arg: &EvalArg) -> StartArgs {
    match arg {
        EvalArg::Value(Value::Array(items)) => {
            StartArgs::List(items.iter().map(|v| v.to_ps_string()).collect())
        }
        EvalArg::Value(v) => StartArgs::RawString(v.to_ps_string()),
        EvalArg::List(items) => {
            if items.len() == 1 {
                StartArgs::RawString(items[0].to_ps_string())
            } else {
                StartArgs::List(items.iter().map(|v| v.to_ps_string()).collect())
            }
        }
        EvalArg::ScriptBlock(_) => StartArgs::None,
    }
}

pub(super) fn run_wait_process(
    args: &[EvalArg],
    ctx: &BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    use std::time::Instant;

    let eol = eol();
    let mut ids: Vec<u32> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    let mut timeout: Option<Duration> = None;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-id"]) && i + 1 < args.len() {
                ids.extend(parse_u32_list(&args[i + 1], "Id")?);
                i += 2;
                continue;
            }
            if is_param(&s, &["-name"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    names.extend(list);
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-timeout"]) && i + 1 < args.len() {
                let secs = args[i + 1]
                    .as_str()
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .ok_or_else(|| "Wait-Process: invalid -Timeout value".to_string())?;
                if secs < 0.0 {
                    return Ok(BuiltinResult::error(format!(
                        "Wait-Process: Timeout cannot be negative.{eol}"
                    )));
                }
                timeout = Some(Duration::from_secs_f64(secs));
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("Wait-Process unsupported arg '{s}'"));
            }
            if let Ok(id) = s.trim().parse::<u32>() {
                ids.push(id);
            }
        } else if let EvalArg::Value(v) = &args[i] {
            if let Some(id) = v.get_property("Id").to_i64() {
                ids.push(id as u32);
            }
        }
        i += 1;
    }
    for val in ctx.input {
        if let Some(id) = val.get_property("Id").to_i64() {
            ids.push(id as u32);
        }
    }
    if !names.is_empty() {
        let procs = enumerate_processes()?;
        for name in &names {
            let mut matched = false;
            for proc in &procs {
                if process_name_matches(name, &proc.name) {
                    ids.push(proc.pid);
                    matched = true;
                }
            }
            if !matched {
                return Ok(BuiltinResult::error(format!(
                    "Wait-Process: Cannot find a process with the name '{name}'.{eol}"
                )));
            }
        }
    }
    if ids.is_empty() {
        return Ok(BuiltinResult::error(format!(
            "Wait-Process: Missing process Id or Name.{eol}"
        )));
    }

    let started = Instant::now();
    for id in ids {
        if !crate::proc_guard::is_pid_alive(id) {
            return Ok(BuiltinResult::error(format!(
                "Wait-Process: Cannot find a process with the process identifier {id}.{eol}"
            )));
        }
        loop {
            if !crate::proc_guard::is_pid_alive(id) {
                break;
            }
            if let Some(limit) = timeout
                && started.elapsed() >= limit
            {
                return Ok(BuiltinResult::error(format!(
                    "Wait-Process: The wait timed out before process {id} exited.{eol}"
                )));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    Ok(BuiltinResult::empty(true))
}
