use std::collections::HashSet;
use std::time::Duration;

use crate::builtins::{BuiltinResult, EvalArg, eol, is_param, wildcard_match};
use crate::i18n;
use crate::value::Value;

use super::ErrorAction;
use super::process::parse_u32_list;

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

pub(super) fn run_get_net_tcp_connection(args: &[EvalArg]) -> Result<BuiltinResult, String> {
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
// Test-NetConnection (`tnc`) & Resolve-DnsName (pure std::net, zero COM/WMI)
// =============================================================================

pub(super) fn run_test_net_connection(args: &[EvalArg]) -> Result<BuiltinResult, String> {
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

pub(super) fn run_resolve_dns_name(args: &[EvalArg]) -> Result<BuiltinResult, String> {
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

