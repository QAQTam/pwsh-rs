use std::env;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[cfg(windows)]
pub fn init_console() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetConsoleOutputCP, GetStdHandle,
        STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode, SetConsoleOutputCP,
    };

    unsafe {
        // Ensure UTF-8 console output codepage when attached to a console (65001 = CP_UTF8).
        if GetConsoleOutputCP() != 0 {
            let _ = SetConsoleOutputCP(65001);
        }

        // Enable VT100/ANSI escape processing on stdout & stderr consoles so both
        // pwsh-rs colors and child tools (cargo, git, rg) render colors cleanly everywhere.
        for std_id in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            let handle = GetStdHandle(std_id);
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                let mut mode: u32 = 0;
                if GetConsoleMode(handle, &mut mode) != 0 {
                    let _ = SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
                }
            }
        }
    }
}

#[cfg(not(windows))]
pub fn init_console() {}

/// Resolve an external executable on Windows using Win32 SearchPathW (via windows-sys 0.101.0)
/// plus PATHEXT awareness, or fallback to PATH lookup.
#[cfg(windows)]
pub fn resolve_executable(name: &str, cwd: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::SearchPathW;

    // If the command contains a path separator, resolve relative to cwd directly.
    if name.contains('\\') || name.contains('/') || name.contains(':') {
        let direct = if Path::new(name).is_absolute() {
            PathBuf::from(name)
        } else {
            cwd.join(name)
        };
        if direct.is_file() {
            return Some(direct);
        }
        for ext in pathext_list() {
            let candidate = PathBuf::from(format!("{}{}", direct.display(), ext));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        return None;
    }

    let has_ext = Path::new(name).extension().is_some();
    let exts: Vec<Option<String>> = if has_ext {
        vec![None]
    } else {
        pathext_list().into_iter().map(Some).collect()
    };

    let name_wide: Vec<u16> = std::ffi::OsStr::new(name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    for ext in exts {
        let ext_wide: Option<Vec<u16>> = ext.as_ref().map(|e| {
            std::ffi::OsStr::new(e)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        });
        let ext_ptr = ext_wide
            .as_ref()
            .map_or(std::ptr::null(), |v| v.as_ptr());

        let mut buf = vec![0u16; 32768];
        let len = unsafe {
            SearchPathW(
                std::ptr::null(),
                name_wide.as_ptr(),
                ext_ptr,
                buf.len() as u32,
                buf.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        if len > 0 && (len as usize) < buf.len() {
            let os = std::ffi::OsString::from_wide(&buf[..len as usize]);
            let p = PathBuf::from(os);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    None
}

#[cfg(not(windows))]
pub fn resolve_executable(name: &str, cwd: &Path) -> Option<PathBuf> {
    if name.contains('/') {
        let direct = if Path::new(name).is_absolute() {
            PathBuf::from(name)
        } else {
            cwd.join(name)
        };
        return direct.is_file().then_some(direct);
    }
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(windows)]
fn pathext_list() -> Vec<String> {
    let raw = env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    raw.split(';')
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

pub fn is_batch_script(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
}

pub fn is_ps1_script(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ps1"))
}

/// Returns whether a path has the Windows HIDDEN or SYSTEM attribute.
#[cfg(windows)]
pub fn is_hidden_or_system(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return false;
    }
    (attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)) != 0
}

#[cfg(not(windows))]
pub fn is_hidden_or_system(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|s| s.starts_with('.'))
}

/// Format the 5-char PowerShell `ModeWithoutHardLink` string (`d`/`l` + `a` + `r` + `h` + `s`).
#[cfg(windows)]
pub fn format_pwsh_mode(path: &Path) -> String {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
        FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
        GetFileAttributesW, INVALID_FILE_ATTRIBUTES,
    };

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return "-----".into();
    }

    let c0 = if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        'l'
    } else if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
        'd'
    } else {
        '-'
    };
    let c1 = if (attrs & FILE_ATTRIBUTE_ARCHIVE) != 0 {
        'a'
    } else {
        '-'
    };
    let c2 = if (attrs & FILE_ATTRIBUTE_READONLY) != 0 {
        'r'
    } else {
        '-'
    };
    let c3 = if (attrs & FILE_ATTRIBUTE_HIDDEN) != 0 {
        'h'
    } else {
        '-'
    };
    let c4 = if (attrs & FILE_ATTRIBUTE_SYSTEM) != 0 {
        's'
    } else {
        '-'
    };

    [c0, c1, c2, c3, c4].into_iter().collect()
}

#[cfg(not(windows))]
pub fn format_pwsh_mode(path: &Path) -> String {
    if path.is_dir() {
        "d----".into()
    } else {
        "-a---".into()
    }
}

/// Format `LastWriteTimeString` matching PowerShell 7 on Windows: `"{0,10} {1,8}"`
/// using the current Windows user locale short date & short time via Win32 APIs.
#[cfg(windows)]
pub fn format_pwsh_last_write_time(mtime: SystemTime) -> String {
    use std::time::UNIX_EPOCH;
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::Globalization::{
        DATE_SHORTDATE, GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS,
    };
    use windows_sys::Win32::System::Time::{
        FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime,
    };

    // Windows FILETIME epoch is 1601-01-01; offset from Unix epoch (1970-01-01) in 100ns ticks:
    const EPOCH_DIFF_TICKS: u64 = 116_444_736_000_000_000;

    let ticks: u64 = match mtime.duration_since(UNIX_EPOCH) {
        Ok(d) => EPOCH_DIFF_TICKS
            .saturating_add(d.as_secs().saturating_mul(10_000_000))
            .saturating_add((d.subsec_nanos() / 100) as u64),
        Err(_) => EPOCH_DIFF_TICKS,
    };

    let ft = FILETIME {
        dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };

    let mut utc_st = SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    };
    let mut st = utc_st;

    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc_st) == 0 {
            return String::new();
        }
        if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc_st, &mut st) == 0 {
            st = utc_st;
        }

        let mut date_buf = [0u16; 64];
        let date_len = GetDateFormatEx(
            std::ptr::null(),
            DATE_SHORTDATE,
            &st,
            std::ptr::null(),
            date_buf.as_mut_ptr(),
            date_buf.len() as i32,
            std::ptr::null(),
        );
        let date_str = if date_len > 1 {
            String::from_utf16_lossy(&date_buf[..(date_len as usize - 1)])
        } else {
            format!("{:04}/{:02}/{:02}", st.wYear, st.wMonth, st.wDay)
        };

        let mut time_buf = [0u16; 64];
        let time_len = GetTimeFormatEx(
            std::ptr::null(),
            TIME_NOSECONDS,
            &st,
            std::ptr::null(),
            time_buf.as_mut_ptr(),
            time_buf.len() as i32,
        );
        let time_str = if time_len > 1 {
            String::from_utf16_lossy(&time_buf[..(time_len as usize - 1)])
        } else {
            format!("{:02}:{:02}", st.wHour, st.wMinute)
        };

        format!("{:>10} {:>8}", date_str, time_str)
    }
}

#[cfg(not(windows))]
pub fn format_pwsh_last_write_time(_mtime: SystemTime) -> String {
    String::new()
}
