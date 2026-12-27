use crate::value::Value;

use super::{
    BuiltinContext, BuiltinKind, BuiltinResult, EvalArg, eol, input_to_lines, is_param,
};

pub fn preflight(kind: BuiltinKind, raw_args: &[Option<String>]) -> Result<(), String> {
    match kind {
        BuiltinKind::GetClipboard => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-raw"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(a, &["-format"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Get-Clipboard parameter '{}'", a));
                    }
                }
                i += 1;
            }
            Ok(())
        }
        BuiltinKind::SetClipboard => {
            let mut i = 0;
            while i < raw_args.len() {
                if let Some(a) = &raw_args[i] {
                    if a.starts_with('-') {
                        if is_param(a, &["-append", "-passthru"]) {
                            i += 1;
                            continue;
                        }
                        if is_param(a, &["-value"]) {
                            i += 2;
                            continue;
                        }
                        return Err(format!("Set-Clipboard parameter '{}'", a));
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
        BuiltinKind::GetClipboard => run_get_clipboard(args),
        BuiltinKind::SetClipboard => run_set_clipboard(args, ctx),
        _ => unreachable!(),
    }
}

fn run_get_clipboard(args: &[EvalArg]) -> Result<BuiltinResult, String> {
    let mut raw = false;
    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-raw"]) {
                raw = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-format"]) && i + 1 < args.len() {
                let fmt = args[i + 1].as_str().unwrap_or_default();
                if !fmt.eq_ignore_ascii_case("text") {
                    return Ok(BuiltinResult::error(format!(
                        "Get-Clipboard: unsupported -Format '{}' (only Text is supported){}",
                        fmt,
                        eol()
                    )));
                }
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("Get-Clipboard parameter '{}'", s));
            }
        }
        i += 1;
    }

    match read_clipboard_text() {
        Ok(Some(text)) => {
            if raw {
                Ok(BuiltinResult::values(vec![Value::String(text)]))
            } else {
                let lines: Vec<Value> = text
                    .split('\n')
                    .map(|l| Value::String(l.strip_suffix('\r').unwrap_or(l).to_string()))
                    .collect();
                Ok(BuiltinResult::values(lines))
            }
        }
        Ok(None) => Ok(BuiltinResult::empty(true)),
        Err(e) => Ok(BuiltinResult::error(format!(
            "Get-Clipboard: {}{}",
            e,
            eol()
        ))),
    }
}

fn run_set_clipboard(args: &[EvalArg], ctx: &mut BuiltinContext<'_>) -> Result<BuiltinResult, String> {
    let mut append = false;
    let mut pass_thru = false;
    let mut explicit_items: Vec<String> = Vec::new();
    let mut has_explicit = false;

    let mut i = 0;
    while i < args.len() {
        if let Some(s) = args[i].as_str() {
            if is_param(&s, &["-append"]) {
                append = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-passthru"]) {
                pass_thru = true;
                i += 1;
                continue;
            }
            if is_param(&s, &["-value"]) && i + 1 < args.len() {
                has_explicit = true;
                if let Some(list) = args[i + 1].as_str_list() {
                    explicit_items.extend(list);
                }
                i += 2;
                continue;
            }
            if s.starts_with('-') {
                return Err(format!("Set-Clipboard parameter '{}'", s));
            }
        }
        has_explicit = true;
        if let Some(list) = args[i].as_str_list() {
            explicit_items.extend(list);
        }
        i += 1;
    }

    let items = if has_explicit {
        explicit_items
    } else {
        input_to_lines(ctx.input)
    };

    let joined_new = items.join(eol());
    let final_text = if append {
        match read_clipboard_text() {
            Ok(Some(existing)) if !existing.is_empty() => {
                if joined_new.is_empty() {
                    existing
                } else {
                    format!("{}{}{}", existing, eol(), joined_new)
                }
            }
            _ => joined_new.clone(),
        }
    } else {
        joined_new.clone()
    };

    if let Err(e) = write_clipboard_text(&final_text) {
        return Ok(BuiltinResult::error(format!(
            "Set-Clipboard: {}{}",
            e,
            eol()
        )));
    }

    if pass_thru {
        Ok(BuiltinResult::values(
            items.into_iter().map(Value::String).collect(),
        ))
    } else {
        Ok(BuiltinResult::empty(true))
    }
}

#[cfg(windows)]
const CF_UNICODETEXT: u32 = 13;

#[cfg(windows)]
struct ClipboardGuard;

#[cfg(windows)]
impl ClipboardGuard {
    fn open() -> Result<Self, String> {
        use std::ptr::null_mut;
        use std::thread;
        use std::time::Duration;
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::System::DataExchange::OpenClipboard;

        for attempt in 0..12 {
            let ok = unsafe { OpenClipboard(null_mut()) };
            if ok != 0 {
                return Ok(Self);
            }
            if attempt < 11 {
                thread::sleep(Duration::from_millis(15));
            }
        }
        let err = unsafe { GetLastError() };
        Err(format!("OpenClipboard failed (Win32 error {})", err))
    }
}

#[cfg(windows)]
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::System::DataExchange::CloseClipboard;
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

#[cfg(windows)]
fn read_clipboard_text() -> Result<Option<String>, String> {
    use windows_sys::Win32::System::DataExchange::GetClipboardData;
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};

    let _guard = ClipboardGuard::open()?;
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if handle.is_null() {
        return Ok(None);
    }

    let ptr = unsafe { GlobalLock(handle) } as *const u16;
    if ptr.is_null() {
        return Ok(None);
    }

    let text = unsafe {
        let mut len = 0usize;
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        String::from_utf16_lossy(slice)
    };

    unsafe {
        let _ = GlobalUnlock(handle);
    }

    Ok(Some(text))
}

#[cfg(windows)]
fn write_clipboard_text(text: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{GetLastError, GlobalFree};
    use windows_sys::Win32::System::DataExchange::{EmptyClipboard, SetClipboardData};
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let byte_len = wide.len() * std::mem::size_of::<u16>();

    let _guard = ClipboardGuard::open()?;
    let emptied = unsafe { EmptyClipboard() };
    if emptied == 0 {
        let err = unsafe { GetLastError() };
        return Err(format!("EmptyClipboard failed (Win32 error {})", err));
    }

    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, byte_len) };
    if hmem.is_null() {
        let err = unsafe { GetLastError() };
        return Err(format!("GlobalAlloc failed (Win32 error {})", err));
    }

    let ptr = unsafe { GlobalLock(hmem) } as *mut u16;
    if ptr.is_null() {
        let err = unsafe { GetLastError() };
        unsafe {
            GlobalFree(hmem);
        }
        return Err(format!("GlobalLock failed (Win32 error {})", err));
    }

    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);
    }

    let res = unsafe { SetClipboardData(CF_UNICODETEXT, hmem) };
    if res.is_null() {
        let err = unsafe { GetLastError() };
        unsafe {
            GlobalFree(hmem);
        }
        return Err(format!("SetClipboardData failed (Win32 error {})", err));
    }
    // Ownership of `hmem` has transferred to the OS clipboard on success; do not free.
    Ok(())
}

#[cfg(not(windows))]
fn read_clipboard_text() -> Result<Option<String>, String> {
    Err("clipboard cmdlets are only supported on Windows".into())
}

#[cfg(not(windows))]
fn write_clipboard_text(_text: &str) -> Result<(), String> {
    Err("clipboard cmdlets are only supported on Windows".into())
}
