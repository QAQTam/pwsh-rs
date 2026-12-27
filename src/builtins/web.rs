use std::collections::HashMap;
use std::path::Path;

use crate::value::{Value, flatten_into_stream};

use super::{BuiltinKind, BuiltinResult, EvalArg, eol, is_param, resolve_path};

pub fn preflight(kind: BuiltinKind, raw_args: &[Option<String>]) -> Result<(), String> {
    let cmd_name = match kind {
        BuiltinKind::InvokeRestMethod => "Invoke-RestMethod",
        BuiltinKind::InvokeWebRequest => "Invoke-WebRequest",
        _ => unreachable!(),
    };

    let mut i = 0;
    while i < raw_args.len() {
        if let Some(a) = &raw_args[i] {
            if a.starts_with('-') {
                if is_param(
                    a,
                    &[
                        "-skipcertificatecheck",
                        "-skiphttperrorcheck",
                        "-usebasicparsing",
                        "-passthru",
                        "-noproxy",
                    ],
                ) {
                    i += 1;
                    continue;
                }
                if is_param(
                    a,
                    &[
                        "-uri",
                        "-method",
                        "-headers",
                        "-body",
                        "-contenttype",
                        "-useragent",
                        "-outfile",
                        "-infile",
                        "-timeoutsec",
                        "-maximumredirection",
                        "-proxy",
                        "-authentication",
                        "-token",
                    ],
                ) {
                    i += 2;
                    continue;
                }
                return Err(format!("{} parameter '{}'", cmd_name, a));
            }
        }
        i += 1;
    }
    Ok(())
}

struct WebRequestOptions {
    uri: String,
    method: String,
    headers: Vec<(String, String)>,
    body: Option<Value>,
    in_file: Option<String>,
    out_file: Option<String>,
    content_type: Option<String>,
    user_agent: String,
    timeout_sec: i64,
    max_redirection: u32,
    skip_cert_check: bool,
    skip_http_error_check: bool,
    pass_thru: bool,
    no_proxy: bool,
    proxy: Option<String>,
    auth_scheme: Option<String>,
    token: Option<String>,
}

pub fn run(
    kind: BuiltinKind,
    args: &[EvalArg],
    cwd: &Path,
    env_map: &HashMap<String, (String, String)>,
    _input: &[Value],
) -> Result<BuiltinResult, String> {
    let cmd_name = match kind {
        BuiltinKind::InvokeRestMethod => "Invoke-RestMethod",
        BuiltinKind::InvokeWebRequest => "Invoke-WebRequest",
        _ => unreachable!(),
    };

    let opts = match parse_args(cmd_name, args) {
        Ok(o) => o,
        Err(msg) => return Ok(BuiltinResult::error(format!("{}: {}{}", cmd_name, msg, eol()))),
    };

    let mut uri = opts.uri.clone();
    let mut headers = opts.headers.clone();
    let mut content_type = opts.content_type.clone();

    if let (Some(scheme), Some(tok)) = (&opts.auth_scheme, &opts.token) {
        if scheme.eq_ignore_ascii_case("bearer") {
            set_or_replace_header(&mut headers, "Authorization", &format!("Bearer {}", tok));
        } else if !scheme.eq_ignore_ascii_case("none") {
            return Ok(BuiltinResult::error(format!(
                "{}: unsupported -Authentication '{}' (supported: None, Bearer){}",
                cmd_name,
                scheme,
                eol()
            )));
        }
    }

    // Resolve body bytes (or query parameters for GET/HEAD with hashtable body)
    let body_bytes: Vec<u8> = if let Some(ref in_path) = opts.in_file {
        let full = resolve_path(cwd, in_path);
        match std::fs::read(&full) {
            Ok(b) => b,
            Err(e) => {
                return Ok(BuiltinResult::error(format!(
                    "{}: failed to read -InFile '{}': {}{}",
                    cmd_name,
                    full.display(),
                    e,
                    eol()
                )));
            }
        }
    } else if let Some(ref body_val) = opts.body {
        encode_body(body_val, &opts.method, &mut uri, &mut content_type, &headers)
    } else {
        Vec::new()
    };

    if let Some(ref ct) = content_type {
        set_or_replace_header(&mut headers, "Content-Type", ct);
    }

    let response = match execute_http(
        &uri,
        &opts.method,
        &headers,
        &body_bytes,
        &opts.user_agent,
        opts.timeout_sec,
        opts.max_redirection,
        opts.skip_cert_check,
        opts.no_proxy,
        opts.proxy.as_deref(),
        env_map,
    ) {
        Ok(r) => r,
        Err(e) => {
            return Ok(BuiltinResult::error(format!(
                "{}: {}{}",
                cmd_name,
                e,
                eol()
            )));
        }
    };

    // HTTP status error check (4xx/5xx) unless -SkipHttpErrorCheck
    if response.status_code >= 400 && !opts.skip_http_error_check {
        let snippet = decode_body_text(&response.body);
        let preview = if snippet.len() > 300 {
            format!("{}...", &snippet[..snippet.floor_char_boundary(300)])
        } else {
            snippet
        };
        let detail = if preview.trim().is_empty() {
            format!(
                "{}: Response status code does not indicate success: {} ({}).{}",
                cmd_name,
                response.status_code,
                response.status_description,
                eol()
            )
        } else {
            format!(
                "{}: Response status code does not indicate success: {} ({}).{}{}{}",
                cmd_name,
                response.status_code,
                response.status_description,
                eol(),
                preview,
                eol()
            )
        };
        return Ok(BuiltinResult::error(detail));
    }

    if let Some(ref out_path) = opts.out_file {
        let full = resolve_path(cwd, out_path);
        if let Err(e) = std::fs::write(&full, &response.body) {
            return Ok(BuiltinResult::error(format!(
                "{}: failed to write -OutFile '{}': {}{}",
                cmd_name,
                full.display(),
                e,
                eol()
            )));
        }
        if !opts.pass_thru {
            return Ok(BuiltinResult::empty(true));
        }
    }

    let content_text = decode_body_text(&response.body);

    match kind {
        BuiltinKind::InvokeWebRequest => {
            let mut header_entries: Vec<(String, Value)> = Vec::new();
            for (k, v) in &response.headers {
                if let Some(existing) = header_entries
                    .iter_mut()
                    .find(|(ek, _)| ek.eq_ignore_ascii_case(k))
                {
                    match &mut existing.1 {
                        Value::Array(arr) => arr.push(Value::String(v.clone())),
                        prev => {
                            let old = prev.clone();
                            *prev = Value::Array(vec![old, Value::String(v.clone())]);
                        }
                    }
                } else {
                    header_entries.push((k.clone(), Value::String(v.clone())));
                }
            }
            let raw_content = if response.raw_headers.is_empty() {
                content_text.clone()
            } else {
                format!("{}{}", response.raw_headers, content_text)
            };
            let obj = Value::Object(vec![
                ("StatusCode".into(), Value::Int(response.status_code as i64)),
                (
                    "StatusDescription".into(),
                    Value::String(response.status_description),
                ),
                ("Content".into(), Value::String(content_text)),
                ("RawContent".into(), Value::String(raw_content)),
                (
                    "RawContentLength".into(),
                    Value::Int(response.body.len() as i64),
                ),
                ("Headers".into(), Value::Hashtable(header_entries)),
            ]);
            Ok(BuiltinResult::values(vec![obj]))
        }
        BuiltinKind::InvokeRestMethod => {
            if content_text.trim().is_empty() {
                return Ok(BuiltinResult::empty(true));
            }
            let is_json_ct = response
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                .is_some_and(|(_, v)| v.to_ascii_lowercase().contains("json"));
            let trimmed = content_text.trim_start();
            let looks_like_json = trimmed.starts_with('{') || trimmed.starts_with('[');

            if is_json_ct || looks_like_json {
                if let Ok(jv) = serde_json::from_str::<serde_json::Value>(&content_text) {
                    let val = Value::from_json_value(jv);
                    let mut out = Vec::new();
                    flatten_into_stream(val, &mut out);
                    return Ok(BuiltinResult::values(out));
                }
            }
            Ok(BuiltinResult::values(vec![Value::String(content_text)]))
        }
        _ => unreachable!(),
    }
}

fn parse_args(cmd_name: &str, args: &[EvalArg]) -> Result<WebRequestOptions, String> {
    let mut uri: Option<String> = None;
    let mut method = "GET".to_string();
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut body: Option<Value> = None;
    let mut in_file: Option<String> = None;
    let mut out_file: Option<String> = None;
    let mut content_type: Option<String> = None;
    let mut user_agent = "pwsh-rs/0.1 (Windows; WinHTTP)".to_string();
    let mut timeout_sec: i64 = 100;
    let mut max_redirection: u32 = 50;
    let mut skip_cert_check = false;
    let mut skip_http_error_check = false;
    let mut pass_thru = false;
    let mut no_proxy = false;
    let mut proxy: Option<String> = None;
    let mut auth_scheme: Option<String> = None;
    let mut token: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-skipcertificatecheck"]) {
                skip_cert_check = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-skiphttperrorcheck"]) {
                skip_http_error_check = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-usebasicparsing"]) {
                i += 1;
                continue;
            }
            if is_param(&s, &["-passthru"]) {
                pass_thru = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-noproxy"]) {
                no_proxy = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-uri"]) && i + 1 < args.len() {
                uri = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-method"]) && i + 1 < args.len() {
                if let Some(m) = args[i + 1].as_str() {
                    method = m.trim().to_ascii_uppercase();
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-headers"]) && i + 1 < args.len() {
                if let EvalArg::Value(v) = &args[i + 1] {
                    match v {
                        Value::Hashtable(entries) | Value::Object(entries) => {
                            for (k, val) in entries {
                                set_or_replace_header(&mut headers, k, &val.to_ps_string());
                            }
                        }
                        _ => return Err("-Headers must be a hashtable or object".into()),
                    }
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-body"]) && i + 1 < args.len() {
                if let EvalArg::Value(v) = &args[i + 1] {
                    body = Some(v.clone());
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-contenttype"]) && i + 1 < args.len() {
                content_type = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-useragent"]) && i + 1 < args.len() {
                if let Some(ua) = args[i + 1].as_str() {
                    user_agent = ua;
                }
                i += 2;
                continue;
            }
            if is_param(&s, &["-outfile"]) && i + 1 < args.len() {
                out_file = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-infile"]) && i + 1 < args.len() {
                in_file = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-timeoutsec"]) && i + 1 < args.len() {
                timeout_sec = args[i + 1]
                    .as_str()
                    .and_then(|x| x.parse::<i64>().ok())
                    .ok_or_else(|| "invalid -TimeoutSec value".to_string())?;
                i += 2;
                continue;
            }
            if is_param(&s, &["-maximumredirection"]) && i + 1 < args.len() {
                max_redirection = args[i + 1]
                    .as_str()
                    .and_then(|x| x.parse::<u32>().ok())
                    .ok_or_else(|| "invalid -MaximumRedirection value".to_string())?;
                i += 2;
                continue;
            }
            if is_param(&s, &["-proxy"]) && i + 1 < args.len() {
                proxy = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-authentication"]) && i + 1 < args.len() {
                auth_scheme = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if is_param(&s, &["-token"]) && i + 1 < args.len() {
                token = args[i + 1].as_str();
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("{} parameter '{}'", cmd_name, s));
            }
            if uri.is_none() {
                uri = Some(s);
                i += 1;
                continue;
            }
        }
        i += 1;
    }

    let uri = uri.ok_or_else(|| "missing required parameter -Uri".to_string())?;

    Ok(WebRequestOptions {
        uri,
        method,
        headers,
        body,
        in_file,
        out_file,
        content_type,
        user_agent,
        timeout_sec,
        max_redirection,
        skip_cert_check,
        skip_http_error_check,
        pass_thru,
        no_proxy,
        proxy,
        auth_scheme,
        token,
    })
}

fn set_or_replace_header(headers: &mut Vec<(String, String)>, name: &str, value: &str) {
    if let Some(entry) = headers
        .iter_mut()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
    {
        entry.1 = value.to_string();
    } else {
        headers.push((name.to_string(), value.to_string()));
    }
}

fn encode_body(
    val: &Value,
    method: &str,
    uri: &mut String,
    content_type: &mut Option<String>,
    headers: &[(String, String)],
) -> Vec<u8> {
    match val {
        Value::RawBytes(b) => b.clone(),
        Value::String(s) => s.as_bytes().to_vec(),
        Value::Hashtable(entries) | Value::Object(entries) => {
            if matches!(method, "GET" | "HEAD") {
                let qs = encode_form_urlencoded(entries);
                if !qs.is_empty() {
                    if uri.contains('?') {
                        uri.push('&');
                    } else {
                        uri.push('?');
                    }
                    uri.push_str(&qs);
                }
                return Vec::new();
            }
            let effective_ct = content_type.as_deref().or_else(|| {
                headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                    .map(|(_, v)| v.as_str())
            });
            if effective_ct.is_some_and(|ct| ct.to_ascii_lowercase().contains("json")) {
                let jv = val.to_json_value(10);
                serde_json::to_vec(&jv).unwrap_or_default()
            } else {
                if effective_ct.is_none() {
                    *content_type = Some("application/x-www-form-urlencoded".to_string());
                }
                encode_form_urlencoded(entries).into_bytes()
            }
        }
        other => other.to_ps_string().into_bytes(),
    }
}

fn encode_form_urlencoded(entries: &[(String, Value)]) -> String {
    let mut out = Vec::with_capacity(entries.len());
    for (k, v) in entries {
        out.push(format!(
            "{}={}",
            percent_encode(k),
            percent_encode(&v.to_ps_string())
        ));
    }
    out.join("&")
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn decode_body_text(bytes: &[u8]) -> String {
    let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(slice).into_owned()
}

struct HttpResponse {
    status_code: u32,
    status_description: String,
    raw_headers: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    h == "localhost" || h == "127.0.0.1" || h == "::1" || h.starts_with("127.")
}

fn should_bypass_proxy(host: &str, no_proxy_env: Option<&str>) -> bool {
    if is_loopback_host(host) {
        return true;
    }
    let Some(raw) = no_proxy_env else {
        return false;
    };
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    for entry in raw.split([',', ';']) {
        let pat = entry.trim().to_ascii_lowercase();
        if pat.is_empty() {
            continue;
        }
        if pat == "*" || pat == h {
            return true;
        }
        if let Some(suffix) = pat.strip_prefix('.') {
            if h == suffix || h.ends_with(&pat) {
                return true;
            }
        } else if h.ends_with(&format!(".{}", pat)) {
            return true;
        }
    }
    false
}

fn normalize_winhttp_proxy(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    stripped.trim_end_matches('/').to_string()
}

fn lookup_env<'a>(env_map: &'a HashMap<String, (String, String)>, key: &str) -> Option<&'a str> {
    env_map
        .get(&key.to_ascii_uppercase())
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.trim().is_empty())
}

#[cfg(windows)]
fn execute_http(
    uri: &str,
    method: &str,
    headers: &[(String, String)],
    body: &[u8],
    user_agent: &str,
    timeout_sec: i64,
    max_redirection: u32,
    skip_cert_check: bool,
    no_proxy: bool,
    explicit_proxy: Option<&str>,
    env_map: &HashMap<String, (String, String)>,
) -> Result<HttpResponse, String> {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::Networking::WinHttp::{
        SECURITY_FLAG_IGNORE_CERT_CN_INVALID, SECURITY_FLAG_IGNORE_CERT_DATE_INVALID,
        SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE, SECURITY_FLAG_IGNORE_UNKNOWN_CA, URL_COMPONENTS,
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
        WINHTTP_ACCESS_TYPE_NAMED_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
        WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_DECOMPRESSION_FLAG_DEFLATE,
        WINHTTP_DECOMPRESSION_FLAG_GZIP, WINHTTP_FLAG_SECURE, WINHTTP_INTERNET_SCHEME_HTTP,
        WINHTTP_INTERNET_SCHEME_HTTPS, WINHTTP_OPTION_DECOMPRESSION,
        WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS, WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_OPTION_SECURITY_FLAGS,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_RAW_HEADERS_CRLF, WINHTTP_QUERY_STATUS_CODE,
        WINHTTP_QUERY_STATUS_TEXT, WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect,
        WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable,
        WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
        WinHttpSetOption, WinHttpSetTimeouts,
    };

    struct WinHttpHandle(*mut c_void);
    impl Drop for WinHttpHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    // 1. Parse URL with WinHttpCrackUrl
    let uri_w = to_wide(uri);
    let mut comps = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        dwSchemeLength: u32::MAX,
        dwHostNameLength: u32::MAX,
        dwUrlPathLength: u32::MAX,
        dwExtraInfoLength: u32::MAX,
        ..Default::default()
    };

    let cracked = unsafe { WinHttpCrackUrl(uri_w.as_ptr(), 0, 0, &mut comps) };
    if cracked == 0 {
        let err = unsafe { GetLastError() };
        return Err(format!("invalid URI '{}' (WinHTTP error {})", uri, err));
    }

    let is_https = match comps.nScheme {
        WINHTTP_INTERNET_SCHEME_HTTPS => true,
        WINHTTP_INTERNET_SCHEME_HTTP => false,
        _ => return Err(format!("unsupported URI scheme in '{}' (only http/https supported)", uri)),
    };

    let host = if !comps.lpszHostName.is_null() && comps.dwHostNameLength > 0 {
        let slice = unsafe {
            std::slice::from_raw_parts(comps.lpszHostName, comps.dwHostNameLength as usize)
        };
        String::from_utf16_lossy(slice)
    } else {
        return Err(format!("missing host in URI '{}'", uri));
    };

    let mut path_and_query = String::new();
    if !comps.lpszUrlPath.is_null() && comps.dwUrlPathLength > 0 {
        let slice = unsafe {
            std::slice::from_raw_parts(comps.lpszUrlPath, comps.dwUrlPathLength as usize)
        };
        path_and_query.push_str(&String::from_utf16_lossy(slice));
    }
    if path_and_query.is_empty() {
        path_and_query.push('/');
    }
    if !comps.lpszExtraInfo.is_null() && comps.dwExtraInfoLength > 0 {
        let slice = unsafe {
            std::slice::from_raw_parts(comps.lpszExtraInfo, comps.dwExtraInfoLength as usize)
        };
        path_and_query.push_str(&String::from_utf16_lossy(slice));
    }

    let port = comps.nPort;

    // 2. Open WinHTTP session with proper proxy configuration
    let ua_w = to_wide(user_agent);
    let no_proxy_env = lookup_env(env_map, "NO_PROXY");

    let env_proxy = if is_https {
        lookup_env(env_map, "HTTPS_PROXY").or_else(|| lookup_env(env_map, "ALL_PROXY"))
    } else {
        lookup_env(env_map, "HTTP_PROXY").or_else(|| lookup_env(env_map, "ALL_PROXY"))
    };

    let session_ptr = if no_proxy || (explicit_proxy.is_none() && is_loopback_host(&host)) {
        unsafe { WinHttpOpen(ua_w.as_ptr(), WINHTTP_ACCESS_TYPE_NO_PROXY, null(), null(), 0) }
    } else if let Some(p) = explicit_proxy {
        let proxy_w = to_wide(&normalize_winhttp_proxy(p));
        unsafe {
            WinHttpOpen(
                ua_w.as_ptr(),
                WINHTTP_ACCESS_TYPE_NAMED_PROXY,
                proxy_w.as_ptr(),
                null(),
                0,
            )
        }
    } else if let Some(ep) = env_proxy.filter(|_| !should_bypass_proxy(&host, no_proxy_env)) {
        let proxy_w = to_wide(&normalize_winhttp_proxy(ep));
        let bypass_w = to_wide("<local>");
        unsafe {
            WinHttpOpen(
                ua_w.as_ptr(),
                WINHTTP_ACCESS_TYPE_NAMED_PROXY,
                proxy_w.as_ptr(),
                bypass_w.as_ptr(),
                0,
            )
        }
    } else {
        let ptr = unsafe {
            WinHttpOpen(
                ua_w.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                null(),
                null(),
                0,
            )
        };
        if ptr.is_null() {
            unsafe {
                WinHttpOpen(
                    ua_w.as_ptr(),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    null(),
                    null(),
                    0,
                )
            }
        } else {
            ptr
        }
    };

    if session_ptr.is_null() {
        let err = unsafe { GetLastError() };
        return Err(format!("WinHttpOpen failed (error {})", err));
    }
    let session = WinHttpHandle(session_ptr);

    // 3. Configure timeouts
    let timeout_ms: i32 = if timeout_sec <= 0 {
        0
    } else {
        (timeout_sec.saturating_mul(1000)).min(i32::MAX as i64) as i32
    };
    unsafe {
        WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
    }

    // 4. Connect
    let host_w = to_wide(&host);
    let conn_ptr = unsafe { WinHttpConnect(session.0, host_w.as_ptr(), port, 0) };
    if conn_ptr.is_null() {
        let err = unsafe { GetLastError() };
        return Err(format!("WinHttpConnect to '{}:{}' failed (error {})", host, port, err));
    }
    let conn = WinHttpHandle(conn_ptr);

    // 5. Open request
    let verb_w = to_wide(method);
    let target_w = to_wide(&path_and_query);
    let req_flags = if is_https { WINHTTP_FLAG_SECURE } else { 0 };
    let req_ptr = unsafe {
        WinHttpOpenRequest(
            conn.0,
            verb_w.as_ptr(),
            target_w.as_ptr(),
            null(),
            null(),
            null(),
            req_flags,
        )
    };
    if req_ptr.is_null() {
        let err = unsafe { GetLastError() };
        return Err(format!("WinHttpOpenRequest failed (error {})", err));
    }
    let req = WinHttpHandle(req_ptr);

    // 6. Request options: decompression, redirects, TLS cert check
    let decomp_flags: u32 = WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE;
    unsafe {
        let _ = WinHttpSetOption(
            req.0,
            WINHTTP_OPTION_DECOMPRESSION,
            (&decomp_flags as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }

    if max_redirection == 0 {
        let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        unsafe {
            let _ = WinHttpSetOption(
                req.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&policy as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    } else {
        unsafe {
            let _ = WinHttpSetOption(
                req.0,
                WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS,
                (&max_redirection as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }

    if is_https && skip_cert_check {
        let sec_flags: u32 = SECURITY_FLAG_IGNORE_UNKNOWN_CA
            | SECURITY_FLAG_IGNORE_CERT_CN_INVALID
            | SECURITY_FLAG_IGNORE_CERT_DATE_INVALID
            | SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE;
        unsafe {
            let _ = WinHttpSetOption(
                req.0,
                WINHTTP_OPTION_SECURITY_FLAGS,
                (&sec_flags as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }

    // 7. Add custom request headers
    for (name, val) in headers {
        let line = format!("{}: {}\r\n", name, val);
        let line_w = to_wide(&line);
        let ok = unsafe {
            WinHttpAddRequestHeaders(
                req.0,
                line_w.as_ptr(),
                u32::MAX,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            )
        };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("failed to add header '{}' (error {})", name, err));
        }
    }

    // 8. Send request
    let body_len = u32::try_from(body.len()).map_err(|_| "request body too large (>4GB)".to_string())?;
    let body_ptr = if body.is_empty() {
        null()
    } else {
        body.as_ptr().cast()
    };
    let sent = unsafe {
        WinHttpSendRequest(req.0, null(), 0, body_ptr, body_len, body_len, 0)
    };
    if sent == 0 {
        let err = unsafe { GetLastError() };
        return Err(format!("HTTP request to '{}' failed (WinHTTP error {})", uri, err));
    }

    // 9. Receive response
    let recv = unsafe { WinHttpReceiveResponse(req.0, null_mut()) };
    if recv == 0 {
        let err = unsafe { GetLastError() };
        return Err(format!("failed receiving response from '{}' (WinHTTP error {})", uri, err));
    }

    // 10. Query status code, status text, and raw headers
    let mut status_code: u32 = 0;
    let mut status_size = std::mem::size_of::<u32>() as u32;
    let _ = unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            (&mut status_code as *mut u32).cast(),
            &mut status_size,
            null_mut(),
        )
    };

    let status_description = query_header_string(req.0, WINHTTP_QUERY_STATUS_TEXT);
    let raw_headers = query_header_string(req.0, WINHTTP_QUERY_RAW_HEADERS_CRLF);
    let parsed_headers = parse_raw_headers(&raw_headers);

    // 11. Stream response body
    let mut resp_body = Vec::new();
    let mut chunk = Vec::new();
    loop {
        let mut avail: u32 = 0;
        let ok = unsafe { WinHttpQueryDataAvailable(req.0, &mut avail) };
        if ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("WinHttpQueryDataAvailable failed (error {})", err));
        }
        if avail == 0 {
            break;
        }
        let to_read = (avail as usize).min(64 * 1024);
        chunk.resize(to_read, 0);
        let mut bytes_read: u32 = 0;
        let read_ok = unsafe {
            WinHttpReadData(
                req.0,
                chunk.as_mut_ptr().cast(),
                to_read as u32,
                &mut bytes_read,
            )
        };
        if read_ok == 0 {
            let err = unsafe { GetLastError() };
            return Err(format!("WinHttpReadData failed (error {})", err));
        }
        if bytes_read == 0 {
            break;
        }
        resp_body.extend_from_slice(&chunk[..bytes_read as usize]);
    }

    Ok(HttpResponse {
        status_code,
        status_description,
        raw_headers,
        headers: parsed_headers,
        body: resp_body,
    })
}

#[cfg(windows)]
fn query_header_string(hrequest: *mut std::ffi::c_void, info_level: u32) -> String {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, GetLastError};
    use windows_sys::Win32::Networking::WinHttp::WinHttpQueryHeaders;

    let mut byte_len: u32 = 0;
    let ok = unsafe {
        WinHttpQueryHeaders(
            hrequest,
            info_level,
            null(),
            null_mut(),
            &mut byte_len,
            null_mut(),
        )
    };
    if ok != 0 || byte_len == 0 {
        return String::new();
    }
    let err = unsafe { GetLastError() };
    if err != ERROR_INSUFFICIENT_BUFFER {
        return String::new();
    }

    let u16_len = (byte_len as usize).div_ceil(2) + 1;
    let mut buf = vec![0u16; u16_len];
    let mut actual_bytes = (u16_len * 2) as u32;
    let ok2 = unsafe {
        WinHttpQueryHeaders(
            hrequest,
            info_level,
            null(),
            buf.as_mut_ptr().cast(),
            &mut actual_bytes,
            null_mut(),
        )
    };
    if ok2 == 0 {
        return String::new();
    }
    let units = (actual_bytes as usize) / 2;
    let end = buf[..units.min(buf.len())]
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(units.min(buf.len()));
    String::from_utf16_lossy(&buf[..end])
}

#[cfg(not(windows))]
fn execute_http(
    _uri: &str,
    _method: &str,
    _headers: &[(String, String)],
    _body: &[u8],
    _user_agent: &str,
    _timeout_sec: i64,
    _max_redirection: u32,
    _skip_cert_check: bool,
    _no_proxy: bool,
    _explicit_proxy: Option<&str>,
    _env_map: &HashMap<String, (String, String)>,
) -> Result<HttpResponse, String> {
    Err("WinHTTP is only available on Windows".into())
}

fn parse_raw_headers(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (idx, line) in raw.split("\r\n").enumerate() {
        if idx == 0 || line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            out.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    out
}
