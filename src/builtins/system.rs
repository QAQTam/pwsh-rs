use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use crate::i18n;
use crate::platform;
use crate::value::Value;

use super::{
    BuiltinContext, BuiltinKind, BuiltinResult, EvalArg, eol, is_param, normalize_pipeline_input,
    resolve_path, wildcard_match,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ErrorAction {
    Continue,
    SilentlyContinue,
    Ignore,
    Stop,
}

impl ErrorAction {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "continue" => Some(Self::Continue),
            "silentlycontinue" => Some(Self::SilentlyContinue),
            "ignore" => Some(Self::Ignore),
            "stop" => Some(Self::Stop),
            _ => None,
        }
    }

    fn is_silent(self) -> bool {
        matches!(self, Self::SilentlyContinue | Self::Ignore)
    }
}

pub fn preflight(kind: BuiltinKind, raw_args: &[Option<String>]) -> Result<(), String> {
    match kind {
        BuiltinKind::GetProcess => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-name", "-id", "-erroraction", "-ea"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Get-Process parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::StopProcess => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-force", "-passthru"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(a, &["-id", "-name", "-inputobject", "-erroraction", "-ea"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Stop-Process parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::GetNetTcpConnection => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(
                            a,
                            &[
                                "-localaddress",
                                "-localport",
                                "-remoteaddress",
                                "-remoteport",
                                "-state",
                                "-owningprocess",
                                "-erroraction",
                                "-ea",
                            ],
                        ) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Get-NetTCPConnection parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::StartProcess => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-wait", "-passthru", "-nonewwindow"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(
                            a,
                            &[
                                "-filepath",
                                "-path",
                                "-argumentlist",
                                "-args",
                                "-workingdirectory",
                                "-windowstyle",
                                "-redirectstandardoutput",
                                "-redirectstandarderror",
                                "-redirectstandardinput",
                                "-erroraction",
                                "-ea",
                            ],
                        ) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Start-Process parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::TestNetConnection => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(
                            a,
                            &[
                                "-computername",
                                "-port",
                                "-informationlevel",
                                "-commonport",
                                "-erroraction",
                                "-ea",
                            ],
                        ) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Test-NetConnection parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::ResolveDnsName => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-dnsonly", "-quicktimeout", "-nocache"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(a, &["-name", "-type", "-server", "-erroraction", "-ea"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Resolve-DnsName parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::GetPSDrive => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-name", "-psprovider", "-scope", "-erroraction", "-ea"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Get-PSDrive parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::GetCimInstance => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(
                            a,
                            &[
                                "-classname",
                                "-class",
                                "-filter",
                                "-property",
                                "-namespace",
                                "-erroraction",
                                "-ea",
                            ],
                        ) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Get-CimInstance parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        _ => unreachable!(),
    }
}

pub fn run(
    kind: BuiltinKind,
    args: &[EvalArg],
    ctx: &mut BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    match kind {
        BuiltinKind::GetProcess => run_get_process(args),
        BuiltinKind::StopProcess => run_stop_process(args, ctx),
        BuiltinKind::GetNetTcpConnection => run_get_net_tcp_connection(args),
        BuiltinKind::TestNetConnection => run_test_net_connection(args),
        BuiltinKind::ResolveDnsName => run_resolve_dns_name(args),
        BuiltinKind::GetPSDrive => run_get_psdrive(args),
        BuiltinKind::GetCimInstance => run_get_cim_instance(args),
        BuiltinKind::StartProcess => unreachable!("Start-Process is dispatched by Executor"),
        _ => unreachable!(),
    }
}

// =============================================================================
// Process enumeration & termination (pure Win32 ToolHelp / PSAPI / Threading)
// =============================================================================

#[derive(Debug, Clone)]
struct ProcessRecord {
    pid: u32,
    parent_pid: u32,
    threads: u32,
    name: String,
    ws: u64,
    pm: u64,
    cpu_secs: f64,
    path: String,
}

impl ProcessRecord {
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
    if name.len() > 4 && name[name.len() - 4..].eq_ignore_ascii_case(".exe") {
        name[..name.len() - 4].to_string()
    } else {
        name.to_string()
    }
}

fn process_name_matches(pattern: &str, proc_name: &str) -> bool {
    let trimmed = strip_exe_suffix(pattern);
    wildcard_match(pattern, proc_name) || wildcard_match(&trimmed, proc_name)
}

#[cfg(windows)]
fn enumerate_processes() -> Result<Vec<ProcessRecord>, String> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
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
                        let k = ((kernel.dwHighDateTime as u64) << 32) | (kernel.dwLowDateTime as u64);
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

        list.sort_by(|a, b| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
                .then_with(|| a.pid.cmp(&b.pid))
        });

        Ok(list)
    }
}

#[cfg(not(windows))]
fn enumerate_processes() -> Result<Vec<ProcessRecord>, String> {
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

fn parse_u32_list(arg: &EvalArg, param_name: &str) -> Result<Vec<u32>, String> {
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

fn run_get_process(args: &[EvalArg]) -> Result<BuiltinResult, String> {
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

    let procs = enumerate_processes()?;
    let mut out = Vec::new();
    let mut errors = String::new();
    let mut all_ok = true;

    if id_filters.is_empty() && name_filters.is_empty() {
        out = procs.into_iter().map(|p| p.to_value()).collect();
        return Ok(BuiltinResult::values(out));
    }

    let mut seen_pids = HashSet::new();

    for pid in &id_filters {
        if let Some(p) = procs.iter().find(|p| p.pid == *pid) {
            if seen_pids.insert(p.pid) {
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
        for p in &procs {
            if process_name_matches(pat, &p.name) {
                matched_any = true;
                if seen_pids.insert(p.pid) {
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

fn run_stop_process(args: &[EvalArg], ctx: &mut BuiltinContext<'_>) -> Result<BuiltinResult, String> {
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
// Get-NetTCPConnection (pure iphlpapi.dll GetExtendedTcpTable, zero COM/WMI)
// =============================================================================

#[derive(Debug, Clone)]
struct TcpConnectionRecord {
    local_addr: String,
    local_port: u16,
    remote_addr: String,
    remote_port: u16,
    state: &'static str,
    owning_process: u32,
}

impl TcpConnectionRecord {
    fn to_value(&self) -> Value {
        Value::Object(vec![
            ("LocalAddress".into(), Value::String(self.local_addr.clone())),
            ("LocalPort".into(), Value::Int(self.local_port as i64)),
            ("RemoteAddress".into(), Value::String(self.remote_addr.clone())),
            ("RemotePort".into(), Value::Int(self.remote_port as i64)),
            ("State".into(), Value::String(self.state.into())),
            ("OwningProcess".into(), Value::Int(self.owning_process as i64)),
        ])
    }
}

fn tcp_state_name(state: u32) -> &'static str {
    match state {
        1 => "Closed",
        2 => "Listen",
        3 => "SynSent",
        4 => "SynReceived",
        5 => "Established",
        6 => "FinWait1",
        7 => "FinWait2",
        8 => "CloseWait",
        9 => "Closing",
        10 => "LastAck",
        11 => "TimeWait",
        12 => "DeleteTcb",
        _ => "Unknown",
    }
}

#[cfg(windows)]
fn enumerate_tcp_connections() -> Result<Vec<TcpConnectionRecord>, String> {
    let mut conns = Vec::new();
    conns.extend(enumerate_tcp_v4()?);
    // IPv6 may be disabled on rare hosts; ignore only if IPv6 stack is unavailable
    if let Ok(v6) = enumerate_tcp_v6() {
        conns.extend(v6);
    }
    conns.sort_by(|a, b| {
        a.local_port
            .cmp(&b.local_port)
            .then_with(|| a.local_addr.cmp(&b.local_addr))
            .then_with(|| a.owning_process.cmp(&b.owning_process))
    });
    Ok(conns)
}

#[cfg(windows)]
fn enumerate_tcp_v4() -> Result<Vec<TcpConnectionRecord>, String> {
    use std::net::Ipv4Addr;
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPROW_OWNER_PID, MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_ALL,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    unsafe {
        let mut size: u32 = 0;
        let _ = GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            AF_INET as u32,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        );
        if size == 0 {
            return Ok(Vec::new());
        }

        let mut buf = vec![0u8; size as usize + 1024];
        let mut ret = ERROR_INSUFFICIENT_BUFFER;
        for _ in 0..4 {
            let mut cur_size = buf.len() as u32;
            ret = GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut cur_size,
                0,
                AF_INET as u32,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            );
            if ret == NO_ERROR {
                break;
            }
            if ret == ERROR_INSUFFICIENT_BUFFER {
                buf.resize(cur_size as usize + 1024, 0);
                continue;
            }
            return Err(format!("GetExtendedTcpTable(IPv4) failed with error {}", ret));
        }
        if ret != NO_ERROR {
            return Err(format!("GetExtendedTcpTable(IPv4) failed with error {}", ret));
        }

        let table_ptr = buf.as_ptr() as *const MIB_TCPTABLE_OWNER_PID;
        let count = std::ptr::read_unaligned(std::ptr::addr_of!((*table_ptr).dwNumEntries)) as usize;
        let rows_offset = std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
        let row_size = std::mem::size_of::<MIB_TCPROW_OWNER_PID>();
        let max_rows = buf.len().saturating_sub(rows_offset) / row_size;
        let safe_count = count.min(max_rows);

        let mut out = Vec::with_capacity(safe_count);
        let rows_base = buf.as_ptr().add(rows_offset) as *const MIB_TCPROW_OWNER_PID;
        for idx in 0..safe_count {
            let row = std::ptr::read_unaligned(rows_base.add(idx));
            let local_addr = Ipv4Addr::from(row.dwLocalAddr.to_ne_bytes()).to_string();
            let remote_addr = Ipv4Addr::from(row.dwRemoteAddr.to_ne_bytes()).to_string();
            let local_port = u16::from_be(row.dwLocalPort as u16);
            let remote_port = if row.dwState == 2 {
                // Listen sockets have no active remote port
                0
            } else {
                u16::from_be(row.dwRemotePort as u16)
            };
            out.push(TcpConnectionRecord {
                local_addr,
                local_port,
                remote_addr,
                remote_port,
                state: tcp_state_name(row.dwState),
                owning_process: row.dwOwningPid,
            });
        }
        Ok(out)
    }
}

#[cfg(windows)]
fn enumerate_tcp_v6() -> Result<Vec<TcpConnectionRecord>, String> {
    use std::net::Ipv6Addr;
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID,
        TCP_TABLE_OWNER_PID_ALL,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET6;

    unsafe {
        let mut size: u32 = 0;
        let _ = GetExtendedTcpTable(
            std::ptr::null_mut(),
            &mut size,
            0,
            AF_INET6 as u32,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        );
        if size == 0 {
            return Ok(Vec::new());
        }

        let mut buf = vec![0u8; size as usize + 1024];
        let mut ret = ERROR_INSUFFICIENT_BUFFER;
        for _ in 0..4 {
            let mut cur_size = buf.len() as u32;
            ret = GetExtendedTcpTable(
                buf.as_mut_ptr().cast(),
                &mut cur_size,
                0,
                AF_INET6 as u32,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            );
            if ret == NO_ERROR {
                break;
            }
            if ret == ERROR_INSUFFICIENT_BUFFER {
                buf.resize(cur_size as usize + 1024, 0);
                continue;
            }
            return Err(format!("GetExtendedTcpTable(IPv6) failed with error {}", ret));
        }
        if ret != NO_ERROR {
            return Err(format!("GetExtendedTcpTable(IPv6) failed with error {}", ret));
        }

        let table_ptr = buf.as_ptr() as *const MIB_TCP6TABLE_OWNER_PID;
        let count = std::ptr::read_unaligned(std::ptr::addr_of!((*table_ptr).dwNumEntries)) as usize;
        let rows_offset = std::mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
        let row_size = std::mem::size_of::<MIB_TCP6ROW_OWNER_PID>();
        let max_rows = buf.len().saturating_sub(rows_offset) / row_size;
        let safe_count = count.min(max_rows);

        let mut out = Vec::with_capacity(safe_count);
        let rows_base = buf.as_ptr().add(rows_offset) as *const MIB_TCP6ROW_OWNER_PID;
        for idx in 0..safe_count {
            let row = std::ptr::read_unaligned(rows_base.add(idx));
            let local_addr = Ipv6Addr::from(row.ucLocalAddr).to_string();
            let remote_addr = Ipv6Addr::from(row.ucRemoteAddr).to_string();
            let local_port = u16::from_be(row.dwLocalPort as u16);
            let remote_port = if row.dwState == 2 {
                0
            } else {
                u16::from_be(row.dwRemotePort as u16)
            };
            out.push(TcpConnectionRecord {
                local_addr,
                local_port,
                remote_addr,
                remote_port,
                state: tcp_state_name(row.dwState),
                owning_process: row.dwOwningPid,
            });
        }
        Ok(out)
    }
}

#[cfg(not(windows))]
fn enumerate_tcp_connections() -> Result<Vec<TcpConnectionRecord>, String> {
    Err("Get-NetTCPConnection is currently only implemented on Windows".into())
}

fn run_get_net_tcp_connection(args: &[EvalArg]) -> Result<BuiltinResult, String> {
    let eol = eol();
    let mut local_addrs: Vec<String> = Vec::new();
    let mut local_ports: Vec<u16> = Vec::new();
    let mut remote_addrs: Vec<String> = Vec::new();
    let mut remote_ports: Vec<u16> = Vec::new();
    let mut states: Vec<String> = Vec::new();
    let mut owning_pids: Vec<u32> = Vec::new();
    let mut ea = ErrorAction::Continue;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-localaddress"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    local_addrs.extend(list);
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-localport"]) && i + 1 < args.len() {
                for p in parse_u32_list(&args[i + 1], "-LocalPort")? {
                    let port = u16::try_from(p)
                        .map_err(|_| format!("Get-NetTCPConnection invalid port '{}'", p))?;
                    local_ports.push(port);
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-remoteaddress"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    remote_addrs.extend(list);
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-remoteport"]) && i + 1 < args.len() {
                for p in parse_u32_list(&args[i + 1], "-RemotePort")? {
                    let port = u16::try_from(p)
                        .map_err(|_| format!("Get-NetTCPConnection invalid port '{}'", p))?;
                    remote_ports.push(port);
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-state"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    states.extend(list);
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-owningprocess"]) && i + 1 < args.len() {
                owning_pids.extend(parse_u32_list(&args[i + 1], "-OwningProcess")?);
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
                return Err(format!("Get-NetTCPConnection parameter '{}'", s));
            }
        }
        // Positional 0 is -LocalAddress
        if let Some(list) = args[i].as_str_list() {
            local_addrs.extend(list);
        }
        i += 1;
    }

    let has_filter = !local_addrs.is_empty()
        || !local_ports.is_empty()
        || !remote_addrs.is_empty()
        || !remote_ports.is_empty()
        || !states.is_empty()
        || !owning_pids.is_empty();

    let conns = enumerate_tcp_connections()?;
    let filtered: Vec<Value> = conns
        .into_iter()
        .filter(|c| {
            if !local_addrs.is_empty()
                && !local_addrs.iter().any(|p| wildcard_match(p, &c.local_addr))
            {
                return false;
            }
            if !local_ports.is_empty() && !local_ports.contains(&c.local_port) {
                return false;
            }
            if !remote_addrs.is_empty()
                && !remote_addrs
                    .iter()
                    .any(|p| wildcard_match(p, &c.remote_addr))
            {
                return false;
            }
            if !remote_ports.is_empty() && !remote_ports.contains(&c.remote_port) {
                return false;
            }
            if !states.is_empty() && !states.iter().any(|st| st.eq_ignore_ascii_case(c.state)) {
                return false;
            }
            if !owning_pids.is_empty() && !owning_pids.contains(&c.owning_process) {
                return false;
            }
            true
        })
        .map(|c| c.to_value())
        .collect();

    if filtered.is_empty() && has_filter {
        if ea.is_silent() {
            return Ok(BuiltinResult::empty(true));
        }
        let msg = match i18n::current_lang() {
            i18n::Lang::ZhCn => "Get-NetTCPConnection: 未找到符合筛选条件的 TCP 连接。".to_string(),
            i18n::Lang::En => {
                "Get-NetTCPConnection: No MSFT_NetTCPConnection objects found with the specified filter."
                    .to_string()
            }
        };
        return Ok(BuiltinResult::error(format!("{msg}{eol}")));
    }

    Ok(BuiltinResult::values(filtered))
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
        format!("System.Diagnostics.Process ({})", self.name)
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
                    let deadline = std::time::Instant::now()
                        + Duration::from_millis(timeout_ms.max(0) as u64);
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

// =============================================================================
// Test-NetConnection (`tnc`) & Resolve-DnsName (pure std::net, zero COM/WMI)
// =============================================================================

fn run_test_net_connection(args: &[EvalArg]) -> Result<BuiltinResult, String> {
    use std::net::{TcpStream, ToSocketAddrs};

    let mut host = "localhost".to_string();
    let mut host_set = false;
    let mut port: Option<u16> = None;
    let mut quiet = false;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-computername"]) && i + 1 < args.len() {
                if let Some(h) = args[i + 1].as_str() {
                    host = h;
                    host_set = true;
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-port"]) && i + 1 < args.len() {
                port = args[i + 1].as_str().and_then(|p| p.parse::<u16>().ok());
                i += 2;
                continue;
            }
            if is_param(&s, &["-commonport"]) && i + 1 < args.len() {
                if let Some(cp) = args[i + 1].as_str() {
                    port = match cp.to_ascii_uppercase().as_str() {
                        "HTTP" => Some(80),
                        "HTTPS" => Some(443),
                        "RDP" => Some(3389),
                        "SMB" => Some(445),
                        "WINRM" => Some(5985),
                        "SSH" => Some(22),
                        _ => None,
                    };
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-informationlevel"]) && i + 1 < args.len() {
                if let Some(lvl) = args[i + 1].as_str() {
                    quiet = lvl.eq_ignore_ascii_case("quiet");
                }
                i += 2;
                continue;
            }
            if !s.starts_with('-') && !host_set {
                host = s;
                host_set = true;
                i += 1;
                continue;
            }
        }
        i += 1;
    }

    let target_port = port.unwrap_or(80);
    let addrs: Vec<std::net::SocketAddr> = match (host.as_str(), target_port).to_socket_addrs() {
        Ok(it) => it.collect(),
        Err(_) => Vec::new(),
    };

    let mut resolved_ip = String::new();
    let mut succeeded = false;
    let timeout = Duration::from_secs(3);

    for addr in &addrs {
        if resolved_ip.is_empty() {
            resolved_ip = addr.ip().to_string();
        }
        if TcpStream::connect_timeout(addr, timeout).is_ok() {
            resolved_ip = addr.ip().to_string();
            succeeded = true;
            break;
        }
    }

    if quiet {
        return Ok(BuiltinResult::values(vec![Value::Bool(succeeded)]));
    }

    let obj = Value::Object(vec![
        ("ComputerName".into(), Value::String(host)),
        ("RemoteAddress".into(), Value::String(resolved_ip)),
        ("RemotePort".into(), Value::Int(target_port as i64)),
        ("TcpTestSucceeded".into(), Value::Bool(succeeded)),
    ]);
    Ok(BuiltinResult::values(vec![obj]))
}

fn run_resolve_dns_name(args: &[EvalArg]) -> Result<BuiltinResult, String> {
    use std::net::{IpAddr, ToSocketAddrs};

    let mut name: Option<String> = None;
    let mut rec_type = "A_AAAA".to_string();

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-dnsonly", "-quicktimeout", "-nocache"]) {
                i += 1;
                continue;
            }
            if is_param(&s, &["-name"]) && i + 1 < args.len() {
                name = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-type"]) && i + 1 < args.len() {
                if let Some(t) = args[i + 1].as_str() {
                    rec_type = t.to_ascii_uppercase();
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-server"]) && i + 1 < args.len() {
                i += 2;
                continue;
            }
            if !s.starts_with('-') && name.is_none() {
                name = Some(s);
                i += 1;
                continue;
            }
        }
        i += 1;
    }

    let Some(host) = name else {
        return Ok(BuiltinResult::error(format!(
            "Resolve-DnsName: missing required parameter -Name{}",
            eol()
        )));
    };

    let addrs = match (host.as_str(), 0u16).to_socket_addrs() {
        Ok(it) => it,
        Err(e) => {
            return Ok(BuiltinResult::error(format!(
                "Resolve-DnsName: {} : {}{}",
                host,
                e,
                eol()
            )));
        }
    };

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for sa in addrs {
        let ip = sa.ip();
        if !seen.insert(ip) {
            continue;
        }
        let kind_str = match ip {
            IpAddr::V4(_) => "A",
            IpAddr::V6(_) => "AAAA",
        };
        if rec_type == "A" && kind_str != "A" {
            continue;
        }
        if rec_type == "AAAA" && kind_str != "AAAA" {
            continue;
        }
        out.push(Value::Object(vec![
            ("Name".into(), Value::String(host.clone())),
            ("Type".into(), Value::String(kind_str.into())),
            ("IPAddress".into(), Value::String(ip.to_string())),
        ]));
    }
    Ok(BuiltinResult::values(out))
}

// =============================================================================
// Get-PSDrive (`gdr`) & Get-CimInstance (`gcim`) — pure Win32, zero COM/WMI
// =============================================================================

fn run_get_psdrive(args: &[EvalArg]) -> Result<BuiltinResult, String> {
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

fn run_get_cim_instance(args: &[EvalArg]) -> Result<BuiltinResult, String> {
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
