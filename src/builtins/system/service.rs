use std::thread;
use std::time::{Duration, Instant};

use crate::builtins::{BuiltinContext, BuiltinResult, EvalArg, eol, is_param, wildcard_match};
use crate::value::Value;

#[derive(Debug, Clone)]
pub(super) struct ServiceRecord {
    pub name: String,
    pub display_name: String,
    pub status: String,
    pub start_type: String,
    pub pid: u32,
    pub path_name: String,
    pub dependent: Vec<ServiceRecord>,
    pub depended_on: Vec<ServiceRecord>,
}

impl ServiceRecord {
    fn to_value(&self) -> Value {
        self.to_object(true)
    }

    fn to_object(&self, include_relations: bool) -> Value {
        let mut entries = vec![
            ("Name".into(), Value::String(self.name.clone())),
            (
                "DisplayName".into(),
                Value::String(self.display_name.clone()),
            ),
            ("Status".into(), Value::String(self.status.clone())),
            ("StartType".into(), Value::String(self.start_type.clone())),
            (
                "ServiceType".into(),
                Value::String("Win32OwnProcess".into()),
            ),
            ("Id".into(), Value::Int(self.pid as i64)),
            (
                "BinaryPathName".into(),
                Value::String(self.path_name.clone()),
            ),
        ];
        if include_relations {
            entries.push((
                "DependentServices".into(),
                Value::Array(self.dependent.iter().map(|s| s.to_object(false)).collect()),
            ));
            entries.push((
                "ServicesDependedOn".into(),
                Value::Array(
                    self.depended_on
                        .iter()
                        .map(|s| s.to_object(false))
                        .collect(),
                ),
            ));
        }
        Value::Object(entries)
    }

    pub(super) fn to_cim_value(&self) -> Value {
        let start_mode = match self.start_type.as_str() {
            "Automatic" => "Auto",
            other => other,
        };
        Value::Object(vec![
            ("Name".into(), Value::String(self.name.clone())),
            (
                "DisplayName".into(),
                Value::String(self.display_name.clone()),
            ),
            ("State".into(), Value::String(self.status.clone())),
            ("StartMode".into(), Value::String(start_mode.into())),
            ("ProcessId".into(), Value::Int(self.pid as i64)),
            ("PathName".into(), Value::String(self.path_name.clone())),
        ])
    }
}

pub(super) fn run_get_service(
    args: &[EvalArg],
    ctx: &BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    dispatch(ServiceOp::Get, args, ctx)
}

pub(super) fn run_start_service(
    args: &[EvalArg],
    ctx: &BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    dispatch(ServiceOp::Start, args, ctx)
}

pub(super) fn run_stop_service(
    args: &[EvalArg],
    ctx: &BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    dispatch(ServiceOp::Stop, args, ctx)
}

pub(super) fn run_restart_service(
    args: &[EvalArg],
    ctx: &BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    dispatch(ServiceOp::Restart, args, ctx)
}

pub(super) fn enumerate_services() -> Result<Vec<ServiceRecord>, String> {
    #[cfg(windows)]
    {
        windows_impl::enumerate_all()
    }
    #[cfg(not(windows))]
    {
        Err("Service cmdlets are only supported on Windows".into())
    }
}

#[derive(Clone, Copy)]
enum ServiceOp {
    Get,
    Start,
    Stop,
    Restart,
}

fn cmd_name(op: ServiceOp) -> &'static str {
    match op {
        ServiceOp::Get => "Get-Service",
        ServiceOp::Start => "Start-Service",
        ServiceOp::Stop => "Stop-Service",
        ServiceOp::Restart => "Restart-Service",
    }
}

struct ServiceArgs {
    names: Vec<String>,
    display_names: Vec<String>,
    force: bool,
    passthru: bool,
}

fn parse_service_args(args: &[EvalArg], input: &[Value]) -> Result<ServiceArgs, String> {
    let mut names = Vec::new();
    let mut display_names = Vec::new();
    let mut force = false;
    let mut passthru = false;
    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-name"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    names.extend(list);
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-displayname"]) && i + 1 < args.len() {
                if let Some(list) = args[i + 1].as_str_list() {
                    display_names.extend(list);
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-force"]) {
                force = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-passthru"]) {
                passthru = true;
                i += 1;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("unsupported service argument '{s}'"));
            }
        }
        if let Some(list) = args[i].as_str_list() {
            names.extend(list);
        }
        i += 1;
    }
    for item in input {
        match item {
            Value::Object(_) | Value::Hashtable(_) | Value::DotNetObj(_) => {
                let name = item.get_property("Name");
                if !name.is_null() {
                    let s = name.to_ps_string();
                    if !s.is_empty() {
                        names.push(s);
                    }
                }
            }
            other => {
                let s = other.to_ps_string();
                if !s.is_empty() {
                    names.push(s);
                }
            }
        }
    }
    Ok(ServiceArgs {
        names,
        display_names,
        force,
        passthru,
    })
}

fn dispatch(
    op: ServiceOp,
    args: &[EvalArg],
    ctx: &BuiltinContext<'_>,
) -> Result<BuiltinResult, String> {
    let parsed = parse_service_args(args, ctx.input)?;
    #[cfg(windows)]
    {
        windows_impl::dispatch(op, parsed)
    }
    #[cfg(not(windows))]
    {
        let _ = (op, parsed);
        Ok(BuiltinResult::error(format!(
            "{}: service cmdlets are only supported on Windows{}",
            cmd_name(op),
            eol()
        )))
    }
}

fn has_wildcard(pat: &str) -> bool {
    pat.chars().any(|c| c == '*' || c == '?' || c == '[')
}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use std::collections::HashMap;
    use std::ptr::null;
    use windows_sys::Win32::Foundation::{
        ERROR_DEPENDENT_SERVICES_RUNNING, ERROR_MORE_DATA, ERROR_SERVICE_ALREADY_RUNNING,
        ERROR_SERVICE_DOES_NOT_EXIST, GetLastError,
    };
    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, ControlService, ENUM_SERVICE_STATUS_PROCESSW, ENUM_SERVICE_STATUSW,
        EnumDependentServicesW, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW,
        QUERY_SERVICE_CONFIGW, QueryServiceConfigW, QueryServiceStatus, QueryServiceStatusEx,
        SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE,
        SC_STATUS_PROCESS_INFO, SERVICE_ACTIVE, SERVICE_AUTO_START, SERVICE_BOOT_START,
        SERVICE_CONTINUE_PENDING, SERVICE_CONTROL_STOP, SERVICE_DEMAND_START, SERVICE_DISABLED,
        SERVICE_ENUMERATE_DEPENDENTS, SERVICE_PAUSE_PENDING, SERVICE_PAUSED, SERVICE_QUERY_CONFIG,
        SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING,
        SERVICE_STATE_ALL, SERVICE_STATUS, SERVICE_STATUS_PROCESS, SERVICE_STOP,
        SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_SYSTEM_START, SERVICE_WIN32, StartServiceW,
    };

    struct ScHandle(SC_HANDLE);
    impl Drop for ScHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseServiceHandle(self.0);
                }
            }
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn pwstr_to_string(p: *const u16) -> String {
        if p.is_null() {
            return String::new();
        }
        unsafe {
            let mut len = 0usize;
            while *p.add(len) != 0 && len < 32768 {
                len += 1;
            }
            String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
        }
    }

    fn last_error(prefix: &str) -> String {
        let code = unsafe { GetLastError() };
        format!("{prefix} (Win32 {code})")
    }

    fn open_scm() -> Result<ScHandle, String> {
        let h = unsafe {
            OpenSCManagerW(
                null(),
                null(),
                SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE,
            )
        };
        if h.is_null() {
            Err(last_error("OpenSCManagerW failed"))
        } else {
            Ok(ScHandle(h))
        }
    }

    fn state_name(state: u32) -> &'static str {
        match state {
            SERVICE_STOPPED => "Stopped",
            SERVICE_START_PENDING => "StartPending",
            SERVICE_STOP_PENDING => "StopPending",
            SERVICE_RUNNING => "Running",
            SERVICE_CONTINUE_PENDING => "ContinuePending",
            SERVICE_PAUSE_PENDING => "PausePending",
            SERVICE_PAUSED => "Paused",
            _ => "Unknown",
        }
    }

    fn start_type_name(kind: u32) -> &'static str {
        match kind {
            SERVICE_BOOT_START => "Boot",
            SERVICE_SYSTEM_START => "System",
            SERVICE_AUTO_START => "Automatic",
            SERVICE_DEMAND_START => "Manual",
            SERVICE_DISABLED => "Disabled",
            _ => "Unknown",
        }
    }

    pub(super) fn dispatch(op: ServiceOp, parsed: ServiceArgs) -> Result<BuiltinResult, String> {
        let scm = match open_scm() {
            Ok(h) => h,
            Err(e) => {
                return Ok(BuiltinResult::error(format!(
                    "{}: {}{}",
                    cmd_name(op),
                    e,
                    eol()
                )));
            }
        };
        let selected = match select_services(&scm, op, &parsed) {
            Ok(v) => v,
            Err(e) => {
                return Ok(BuiltinResult::error(format!(
                    "{}: {}{}",
                    cmd_name(op),
                    e,
                    eol()
                )));
            }
        };
        if selected.is_empty() {
            return Ok(BuiltinResult::values(Vec::new()));
        }
        match op {
            ServiceOp::Get => Ok(BuiltinResult::values(
                selected.into_iter().map(|s| s.to_value()).collect(),
            )),
            ServiceOp::Start | ServiceOp::Stop | ServiceOp::Restart => {
                let mut out = Vec::new();
                for svc in selected {
                    if let Err(e) = change_service(&scm, &svc.name, op, parsed.force) {
                        return Ok(BuiltinResult::error(format!(
                            "{}: {}{}",
                            cmd_name(op),
                            e,
                            eol()
                        )));
                    }
                    if parsed.passthru {
                        if let Ok(updated) = query_one(&scm, &svc.name) {
                            out.push(updated.to_value());
                        }
                    }
                }
                Ok(BuiltinResult::values(out))
            }
        }
    }

    fn select_services(
        scm: &ScHandle,
        op: ServiceOp,
        parsed: &ServiceArgs,
    ) -> Result<Vec<ServiceRecord>, String> {
        let exact_only = parsed.display_names.is_empty()
            && !parsed.names.is_empty()
            && parsed.names.iter().all(|n| !has_wildcard(n));
        if exact_only {
            let mut out = Vec::new();
            for name in &parsed.names {
                out.push(query_one(scm, name)?);
            }
            return Ok(out);
        }
        let all = enumerate_all()?;
        if parsed.names.is_empty() && parsed.display_names.is_empty() {
            return Ok(all);
        }
        let mut out = Vec::new();
        let mut missing_exact = Vec::new();
        for name in &parsed.names {
            let hits: Vec<_> = all
                .iter()
                .filter(|s| wildcard_match(name, &s.name))
                .cloned()
                .collect();
            if hits.is_empty() && !has_wildcard(name) {
                missing_exact.push(name.clone());
            }
            out.extend(hits);
        }
        for display in &parsed.display_names {
            let hits: Vec<_> = all
                .iter()
                .filter(|s| wildcard_match(display, &s.display_name))
                .cloned()
                .collect();
            if hits.is_empty() && !has_wildcard(display) {
                missing_exact.push(display.clone());
            }
            out.extend(hits);
        }
        if !missing_exact.is_empty() {
            return Err(format!(
                "Cannot find any service with service name '{}'",
                missing_exact.join(", ")
            ));
        }
        if matches!(op, ServiceOp::Start | ServiceOp::Stop | ServiceOp::Restart) && out.is_empty() {
            return Err("Cannot find any service matching the specified criteria".into());
        }
        Ok(out)
    }

    pub(super) fn enumerate_all() -> Result<Vec<ServiceRecord>, String> {
        let scm = open_scm()?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut needed = 0u32;
        let mut count = 0u32;
        let mut resume = 0u32;
        loop {
            let ok = unsafe {
                EnumServicesStatusExW(
                    scm.0,
                    SC_ENUM_PROCESS_INFO,
                    SERVICE_WIN32,
                    SERVICE_STATE_ALL,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut needed,
                    &mut count,
                    &mut resume,
                    null(),
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_MORE_DATA {
                    let new_len = (needed as usize).saturating_add(4096).max(buf.len() * 2);
                    buf.resize(new_len, 0);
                    resume = 0;
                    continue;
                }
                return Err(last_error("EnumServicesStatusExW failed"));
            }
            break;
        }
        let entries = unsafe {
            std::slice::from_raw_parts(
                buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW,
                count as usize,
            )
        };
        let mut rows: Vec<(ServiceRecord, Vec<String>, Vec<String>)> =
            Vec::with_capacity(entries.len());
        for ent in entries {
            let name = pwstr_to_string(ent.lpServiceName);
            let display = pwstr_to_string(ent.lpDisplayName);
            let status = state_name(ent.ServiceStatusProcess.dwCurrentState).to_string();
            let pid = ent.ServiceStatusProcess.dwProcessId;
            let (start_type, path_name, _, dep_names, dependent_names) =
                query_relations(&scm, &name).unwrap_or_default();
            rows.push((
                ServiceRecord {
                    name,
                    display_name: display,
                    status,
                    start_type,
                    pid,
                    path_name,
                    dependent: Vec::new(),
                    depended_on: Vec::new(),
                },
                dep_names,
                dependent_names,
            ));
        }
        rows.sort_by(|a, b| {
            a.0.name
                .to_ascii_lowercase()
                .cmp(&b.0.name.to_ascii_lowercase())
        });
        let mut resolver = RelationResolver::default();
        for (rec, _, _) in &rows {
            resolver.seed(rec);
        }
        for (rec, dep_names, dependent_names) in &mut rows {
            rec.depended_on = resolver.resolve_depended_on(&scm, dep_names);
            rec.dependent = resolver.resolve_names(&scm, dependent_names);
        }
        Ok(rows.into_iter().map(|(rec, _, _)| rec).collect())
    }

    fn query_one(scm: &ScHandle, name: &str) -> Result<ServiceRecord, String> {
        let w = wide(name);
        let access = SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG;
        let h = unsafe { OpenServiceW(scm.0, w.as_ptr(), access) };
        if h.is_null() {
            let err = unsafe { GetLastError() };
            if err == ERROR_SERVICE_DOES_NOT_EXIST {
                return Err(format!(
                    "Cannot find any service with service name '{name}'"
                ));
            }
            return Err(last_error(&format!("OpenServiceW '{name}' failed")));
        }
        let svc = ScHandle(h);
        let st = query_status_process(&svc)
            .ok_or_else(|| last_error(&format!("QueryServiceStatus '{name}' failed")))?;
        let (start_type, path_name, display, dep_names, dependent_names) =
            query_relations(scm, name).unwrap_or_default();
        let mut rec = ServiceRecord {
            name: name.to_string(),
            display_name: if display.is_empty() {
                name.to_string()
            } else {
                display
            },
            status: state_name(st.dwCurrentState).into(),
            start_type,
            pid: st.dwProcessId,
            path_name,
            dependent: Vec::new(),
            depended_on: Vec::new(),
        };
        let mut resolver = RelationResolver::default();
        rec.depended_on = resolver.resolve_depended_on(scm, &dep_names);
        rec.dependent = resolver.resolve_names(scm, &dependent_names);
        Ok(rec)
    }

    struct RawConfig {
        start_type: String,
        path_name: String,
        display_name: String,
        dependencies: Vec<String>,
    }

    fn read_raw_config(svc: &ScHandle) -> Option<RawConfig> {
        let mut needed = 0u32;
        unsafe {
            QueryServiceConfigW(svc.0, std::ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u8; needed as usize + 8];
        let ok = unsafe {
            QueryServiceConfigW(
                svc.0,
                buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW,
                buf.len() as u32,
                &mut needed,
            )
        };
        if ok == 0 {
            return None;
        }
        let cfg = unsafe { &*(buf.as_ptr() as *const QUERY_SERVICE_CONFIGW) };
        Some(RawConfig {
            start_type: start_type_name(cfg.dwStartType).to_string(),
            path_name: pwstr_to_string(cfg.lpBinaryPathName),
            display_name: pwstr_to_string(cfg.lpDisplayName),
            dependencies: multi_sz(cfg.lpDependencies as *const u16),
        })
    }

    fn query_relations(
        scm: &ScHandle,
        name: &str,
    ) -> Option<(String, String, String, Vec<String>, Vec<String>)> {
        let svc = open_service(
            scm,
            name,
            SERVICE_QUERY_CONFIG | SERVICE_ENUMERATE_DEPENDENTS,
        )
        .or_else(|| open_service(scm, name, SERVICE_QUERY_CONFIG))?;
        let raw = read_raw_config(&svc)?;
        let dependents = dependent_names_in_state(&svc, SERVICE_STATE_ALL).unwrap_or_default();
        Some((
            raw.start_type,
            raw.path_name,
            raw.display_name,
            raw.dependencies,
            dependents,
        ))
    }

    fn open_service(scm: &ScHandle, name: &str, access: u32) -> Option<ScHandle> {
        let w = wide(name);
        let h = unsafe { OpenServiceW(scm.0, w.as_ptr(), access) };
        if h.is_null() { None } else { Some(ScHandle(h)) }
    }

    fn query_status_process(svc: &ScHandle) -> Option<SERVICE_STATUS_PROCESS> {
        let mut needed = 0u32;
        let mut buf = vec![0u8; std::mem::size_of::<SERVICE_STATUS_PROCESS>()];
        let ok = unsafe {
            QueryServiceStatusEx(
                svc.0,
                SC_STATUS_PROCESS_INFO,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut needed,
            )
        };
        if ok == 0 {
            return None;
        }
        Some(unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const SERVICE_STATUS_PROCESS) })
    }

    fn query_shallow(scm: &ScHandle, name: &str) -> Option<ServiceRecord> {
        let svc = open_service(scm, name, SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG)?;
        let st = query_status_process(&svc)?;
        let raw = read_raw_config(&svc).unwrap_or(RawConfig {
            start_type: String::new(),
            path_name: String::new(),
            display_name: String::new(),
            dependencies: Vec::new(),
        });
        Some(ServiceRecord {
            name: name.to_string(),
            display_name: if raw.display_name.is_empty() {
                name.to_string()
            } else {
                raw.display_name
            },
            status: state_name(st.dwCurrentState).into(),
            start_type: raw.start_type,
            pid: st.dwProcessId,
            path_name: raw.path_name,
            dependent: Vec::new(),
            depended_on: Vec::new(),
        })
    }

    fn multi_sz(p: *const u16) -> Vec<String> {
        if p.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        unsafe {
            let mut cur = p;
            loop {
                if *cur == 0 {
                    break;
                }
                let s = pwstr_to_string(cur);
                if s.is_empty() {
                    break;
                }
                let advance = s.encode_utf16().count() + 1;
                cur = cur.add(advance);
                out.push(s);
            }
        }
        out
    }

    fn services_in_group(scm: &ScHandle, group: &str) -> Vec<String> {
        let group_w = wide(group);
        let mut buf = vec![0u8; 64 * 1024];
        let mut needed = 0u32;
        let mut count = 0u32;
        let mut resume = 0u32;
        loop {
            let ok = unsafe {
                EnumServicesStatusExW(
                    scm.0,
                    SC_ENUM_PROCESS_INFO,
                    SERVICE_WIN32,
                    SERVICE_STATE_ALL,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    &mut needed,
                    &mut count,
                    &mut resume,
                    group_w.as_ptr(),
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_MORE_DATA {
                    let new_len = (needed as usize).saturating_add(4096).max(buf.len() * 2);
                    buf.resize(new_len, 0);
                    resume = 0;
                    continue;
                }
                return Vec::new();
            }
            break;
        }
        let entries = unsafe {
            std::slice::from_raw_parts(
                buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW,
                count as usize,
            )
        };
        entries
            .iter()
            .map(|e| pwstr_to_string(e.lpServiceName))
            .filter(|s| !s.is_empty())
            .collect()
    }

    #[derive(Default)]
    struct RelationResolver {
        cache: HashMap<String, ServiceRecord>,
    }

    impl RelationResolver {
        fn seed(&mut self, rec: &ServiceRecord) {
            let mut shallow = rec.clone();
            shallow.dependent.clear();
            shallow.depended_on.clear();
            self.cache.insert(rec.name.to_ascii_lowercase(), shallow);
        }

        fn resolve_depended_on(&mut self, scm: &ScHandle, names: &[String]) -> Vec<ServiceRecord> {
            let mut expanded = Vec::new();
            for name in names {
                if let Some(group) = name.strip_prefix('+') {
                    for member in services_in_group(scm, group) {
                        if !expanded.iter().any(|e: &String| e == &member) {
                            expanded.push(member);
                        }
                    }
                } else if !name.is_empty() && !expanded.iter().any(|e| e == name) {
                    expanded.push(name.clone());
                }
            }
            self.resolve_names(scm, &expanded)
        }

        fn resolve_names(&mut self, scm: &ScHandle, names: &[String]) -> Vec<ServiceRecord> {
            names
                .iter()
                .filter(|n| !n.is_empty())
                .map(|n| self.resolve_one(scm, n))
                .collect()
        }

        fn resolve_one(&mut self, scm: &ScHandle, spelled: &str) -> ServiceRecord {
            let key = spelled.to_ascii_lowercase();
            if let Some(found) = self.cache.get(&key) {
                let mut rec = found.clone();
                rec.name = spelled.to_string();
                rec.dependent.clear();
                rec.depended_on.clear();
                return rec;
            }
            let rec = query_shallow(scm, spelled).unwrap_or_else(|| ServiceRecord {
                name: spelled.to_string(),
                display_name: String::new(),
                status: String::new(),
                start_type: String::new(),
                pid: 0,
                path_name: String::new(),
                dependent: Vec::new(),
                depended_on: Vec::new(),
            });
            self.cache.insert(key, rec.clone());
            rec
        }
    }

    fn change_service(
        scm: &ScHandle,
        name: &str,
        op: ServiceOp,
        force: bool,
    ) -> Result<(), String> {
        match op {
            ServiceOp::Start => start_service(scm, name),
            ServiceOp::Stop => stop_service(scm, name, force, 0),
            ServiceOp::Restart => {
                let current = query_one(scm, name)?;
                if current.status != "Stopped" {
                    stop_service(scm, name, force, 0)?;
                }
                start_service(scm, name)
            }
            ServiceOp::Get => Ok(()),
        }
    }

    fn open_for(scm: &ScHandle, name: &str, access: u32) -> Result<ScHandle, String> {
        let w = wide(name);
        let h = unsafe { OpenServiceW(scm.0, w.as_ptr(), access) };
        if h.is_null() {
            let err = unsafe { GetLastError() };
            if err == ERROR_SERVICE_DOES_NOT_EXIST {
                return Err(format!(
                    "Cannot find any service with service name '{name}'"
                ));
            }
            return Err(last_error(&format!("OpenServiceW '{name}' failed")));
        }
        Ok(ScHandle(h))
    }

    fn start_service(scm: &ScHandle, name: &str) -> Result<(), String> {
        let svc = open_for(scm, name, SERVICE_START | SERVICE_QUERY_STATUS)?;
        let mut st = SERVICE_STATUS::default();
        if unsafe { QueryServiceStatus(svc.0, &mut st) } == 0 {
            return Err(last_error(&format!("QueryServiceStatus '{name}' failed")));
        }
        if st.dwCurrentState == SERVICE_RUNNING {
            return Err(format!(
                "Service '{name}' cannot be started because it is already running"
            ));
        }
        let ok = unsafe { StartServiceW(svc.0, 0, std::ptr::null()) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_SERVICE_ALREADY_RUNNING {
                return Err(format!(
                    "Service '{name}' cannot be started because it is already running"
                ));
            }
            return Err(last_error(&format!("StartService '{name}' failed")));
        }
        wait_for(&svc, SERVICE_RUNNING, Duration::from_secs(20), name)
    }

    fn stop_service(scm: &ScHandle, name: &str, force: bool, depth: u32) -> Result<(), String> {
        if depth > 8 {
            return Err(format!(
                "Service '{name}' dependent stop recursion exceeded"
            ));
        }
        let svc = open_for(
            scm,
            name,
            SERVICE_STOP | SERVICE_QUERY_STATUS | SERVICE_ENUMERATE_DEPENDENTS,
        )?;
        let mut st = SERVICE_STATUS::default();
        if unsafe { QueryServiceStatus(svc.0, &mut st) } == 0 {
            return Err(last_error(&format!("QueryServiceStatus '{name}' failed")));
        }
        if st.dwCurrentState == SERVICE_STOPPED {
            return Err(format!(
                "Service '{name}' cannot be stopped because it is not started"
            ));
        }
        let mut status = SERVICE_STATUS::default();
        let ok = unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            if err == ERROR_DEPENDENT_SERVICES_RUNNING && force {
                for dep in dependent_names(&svc)? {
                    stop_service(scm, &dep, true, depth + 1)?;
                }
                let ok2 = unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) };
                if ok2 == 0 {
                    return Err(last_error(&format!(
                        "ControlService STOP '{name}' failed after stopping dependents"
                    )));
                }
            } else {
                return Err(last_error(&format!("ControlService STOP '{name}' failed")));
            }
        }
        wait_for(&svc, SERVICE_STOPPED, Duration::from_secs(20), name)
    }

    fn dependent_names(svc: &ScHandle) -> Result<Vec<String>, String> {
        dependent_names_in_state(svc, SERVICE_ACTIVE)
    }

    fn dependent_names_in_state(svc: &ScHandle, state: u32) -> Result<Vec<String>, String> {
        let mut needed = 0u32;
        let mut count = 0u32;
        let mut buf = vec![0u8; 4096];
        loop {
            let ok = unsafe {
                EnumDependentServicesW(
                    svc.0,
                    state,
                    buf.as_mut_ptr() as *mut ENUM_SERVICE_STATUSW,
                    buf.len() as u32,
                    &mut needed,
                    &mut count,
                )
            };
            if ok == 0 {
                let err = unsafe { GetLastError() };
                if err == ERROR_MORE_DATA {
                    buf.resize(needed as usize + 64, 0);
                    continue;
                }
                return Err(last_error("EnumDependentServicesW failed"));
            }
            break;
        }
        let entries = unsafe {
            std::slice::from_raw_parts(buf.as_ptr() as *const ENUM_SERVICE_STATUSW, count as usize)
        };
        Ok(entries
            .iter()
            .map(|e| pwstr_to_string(e.lpServiceName))
            .filter(|s| !s.is_empty())
            .collect())
    }

    fn wait_for(svc: &ScHandle, desired: u32, timeout: Duration, name: &str) -> Result<(), String> {
        let started = Instant::now();
        loop {
            let mut st = SERVICE_STATUS::default();
            if unsafe { QueryServiceStatus(svc.0, &mut st) } == 0 {
                return Err(last_error(&format!("QueryServiceStatus '{name}' failed")));
            }
            if st.dwCurrentState == desired {
                return Ok(());
            }
            if started.elapsed() > timeout {
                return Err(format!(
                    "Timed out waiting for service '{name}' to reach {} (current {})",
                    state_name(desired),
                    state_name(st.dwCurrentState)
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}
