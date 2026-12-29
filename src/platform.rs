use std::env;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[cfg(windows)]
pub fn init_console() {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleCP, GetConsoleMode, GetConsoleOutputCP,
        GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCP, SetConsoleMode,
        SetConsoleOutputCP,
    };

    unsafe {
        // Ensure UTF-8 console input & output codepages when attached to a console (65001 = CP_UTF8).
        if GetConsoleCP() != 0 {
            let _ = SetConsoleCP(65001);
        }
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

/// Detect whether the current Windows UI language is Chinese (primary LANGID == 0x04).
#[cfg(windows)]
pub fn ui_lang_is_chinese() -> bool {
    use windows_sys::Win32::Globalization::GetUserDefaultUILanguage;
    let lang_id = unsafe { GetUserDefaultUILanguage() };
    (lang_id & 0x03FF) == 0x04
}

#[cfg(not(windows))]
pub fn ui_lang_is_chinese() -> bool {
    false
}

/// Resolve an external executable on Windows using Win32 SearchPathW (via windows-sys 0.101.0)
/// plus PATHEXT awareness, honoring dynamic session `PATH` overrides when provided.
#[cfg(windows)]
pub fn resolve_executable(name: &str, cwd: &Path, path_env: Option<&str>) -> Option<PathBuf> {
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

    let path_wide: Option<Vec<u16>> = path_env.filter(|p| !p.is_empty()).map(|p| {
        std::ffi::OsStr::new(p)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    });
    let search_path_ptr = path_wide.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());

    for ext in exts {
        let ext_wide: Option<Vec<u16>> = ext.as_ref().map(|e| {
            std::ffi::OsStr::new(e)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        });
        let ext_ptr = ext_wide.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());

        let mut buf = vec![0u16; 32768];
        let len = unsafe {
            SearchPathW(
                search_path_ptr,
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
pub fn resolve_executable(name: &str, cwd: &Path, path_env: Option<&str>) -> Option<PathBuf> {
    if name.contains('/') {
        let direct = if Path::new(name).is_absolute() {
            PathBuf::from(name)
        } else {
            cwd.join(name)
        };
        return direct.is_file().then_some(direct);
    }
    let owned = path_env
        .map(std::ffi::OsString::from)
        .or_else(|| env::var_os("PATH"))?;
    for dir in env::split_paths(&owned) {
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
    use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return false;
    }
    is_hidden_or_system_attrs(attrs)
}

#[cfg(windows)]
pub fn is_hidden_or_system_attrs(attrs: u32) -> bool {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM};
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
    use windows_sys::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        return "-----".into();
    }
    format_pwsh_mode_from_attrs(attrs)
}

#[cfg(windows)]
pub fn format_pwsh_mode_from_attrs(attrs: u32) -> String {
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
        FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
    };
    if attrs == 0 {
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

#[cfg(not(windows))]
pub fn format_pwsh_mode_from_attrs(attrs: u32) -> String {
    if attrs & 0x10 != 0 {
        "d----".into()
    } else {
        "-a---".into()
    }
}

/// Format `LastWriteTimeString` matching PowerShell 7 on Windows: `"{0,10} {1,8}"`
/// using the current Windows user locale short date & short time.
///
/// The display drops seconds, so identical local minutes share one formatted string.
/// The locale pictures are loaded once; `GetDateFormatEx` is only a fallback for
/// pictures that need month/day names.
#[cfg(windows)]
pub fn format_pwsh_last_write_time(mtime: SystemTime) -> String {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::UNIX_EPOCH;
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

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

    let mut utc_st = zero_systemtime();
    let mut st = utc_st;
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc_st) == 0 {
            return String::new();
        }
        if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc_st, &mut st) == 0 {
            st = utc_st;
        }
    }

    let key = ((st.wYear as u64) << 32)
        | ((st.wMonth as u64) << 24)
        | ((st.wDay as u64) << 16)
        | ((st.wHour as u64) << 8)
        | (st.wMinute as u64);
    static CACHE: OnceLock<Mutex<HashMap<u64, String>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.get(&key) {
            return hit.clone();
        }
    }

    let formatted = format_local_systemtime(&st);
    if let Ok(mut guard) = cache.lock() {
        if guard.len() > 8192 {
            guard.clear();
        }
        guard.insert(key, formatted.clone());
    }
    formatted
}

#[cfg(windows)]
fn zero_systemtime() -> windows_sys::Win32::Foundation::SYSTEMTIME {
    windows_sys::Win32::Foundation::SYSTEMTIME {
        wYear: 0,
        wMonth: 0,
        wDayOfWeek: 0,
        wDay: 0,
        wHour: 0,
        wMinute: 0,
        wSecond: 0,
        wMilliseconds: 0,
    }
}

#[cfg(windows)]
struct LocalePictures {
    date: String,
    time: String,
    am: String,
    pm: String,
}

#[cfg(windows)]
fn locale_pictures() -> Option<&'static LocalePictures> {
    use std::sync::OnceLock;
    static PICS: OnceLock<Option<LocalePictures>> = OnceLock::new();
    PICS.get_or_init(|| {
        // LOCALE_SSHORTDATE, LOCALE_SSHORTTIME, LOCALE_S1159, LOCALE_S2359
        let date = locale_info(0x1F)?;
        let time = locale_info(0x79)?;
        if !picture_is_numeric(&date) || !picture_is_numeric(&time) {
            return None;
        }
        Some(LocalePictures {
            date,
            time,
            am: locale_info(0x28).unwrap_or_else(|| "AM".into()),
            pm: locale_info(0x29).unwrap_or_else(|| "PM".into()),
        })
    })
    .as_ref()
}

#[cfg(windows)]
fn locale_info(lc_type: u32) -> Option<String> {
    use windows_sys::Win32::Globalization::GetLocaleInfoEx;
    unsafe {
        let n = GetLocaleInfoEx(std::ptr::null(), lc_type, std::ptr::null_mut(), 0);
        if n <= 1 {
            return None;
        }
        let mut buf = vec![0u16; n as usize];
        let n2 = GetLocaleInfoEx(std::ptr::null(), lc_type, buf.as_mut_ptr(), n);
        if n2 <= 1 {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..(n2 as usize - 1)]))
    }
}

/// Short date/time pictures we can apply without month or weekday names.
#[cfg(windows)]
fn picture_is_numeric(picture: &str) -> bool {
    let chars: Vec<char> = picture.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\'' {
            i += 1;
            while i < chars.len() && chars[i] != '\'' {
                i += 1;
            }
            i += 1;
            continue;
        }
        let c = chars[i];
        let mut j = i + 1;
        while j < chars.len() && chars[j] == c {
            j += 1;
        }
        let n = j - i;
        match c {
            'y' if n <= 4 => {}
            'M' | 'd' if n <= 2 => {}
            'H' | 'h' | 'm' | 's' | 't' if n <= 2 => {}
            'y' | 'M' | 'd' | 'H' | 'h' | 'm' | 's' | 't' | 'g' => return false,
            _ => {}
        }
        i = j;
    }
    true
}

#[cfg(windows)]
fn format_picture(
    picture: &str,
    st: &windows_sys::Win32::Foundation::SYSTEMTIME,
    am: &str,
    pm: &str,
) -> String {
    let chars: Vec<char> = picture.chars().collect();
    let mut out = String::with_capacity(picture.len() + 4);
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\'' {
            i += 1;
            while i < chars.len() && chars[i] != '\'' {
                out.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
            continue;
        }
        let c = chars[i];
        let mut j = i + 1;
        while j < chars.len() && chars[j] == c {
            j += 1;
        }
        let n = j - i;
        match c {
            'y' => {
                let y = st.wYear as u32;
                if n >= 3 {
                    out.push_str(&format!("{y:04}"));
                } else if n == 2 {
                    out.push_str(&format!("{:02}", y % 100));
                } else {
                    out.push_str(&format!("{}", y % 100));
                }
            }
            'M' => push_num(&mut out, st.wMonth, n),
            'd' => push_num(&mut out, st.wDay, n),
            'H' => push_num(&mut out, st.wHour, n),
            'h' => {
                let mut h = st.wHour % 12;
                if h == 0 {
                    h = 12;
                }
                push_num(&mut out, h, n);
            }
            'm' => push_num(&mut out, st.wMinute, n),
            's' => push_num(&mut out, st.wSecond, n),
            't' => {
                let marker = if st.wHour < 12 { am } else { pm };
                if n == 1 {
                    out.extend(marker.chars().take(1));
                } else {
                    out.push_str(marker);
                }
            }
            _ => {
                for _ in 0..n {
                    out.push(c);
                }
            }
        }
        i = j;
    }
    out
}

#[cfg(windows)]
fn push_num(out: &mut String, value: u16, width: usize) {
    if width <= 1 {
        out.push_str(&value.to_string());
    } else {
        out.push_str(&format!("{value:02}"));
    }
}

#[cfg(windows)]
fn format_local_systemtime(st: &windows_sys::Win32::Foundation::SYSTEMTIME) -> String {
    use windows_sys::Win32::Globalization::{
        DATE_SHORTDATE, GetDateFormatEx, GetTimeFormatEx, TIME_NOSECONDS,
    };

    if let Some(pics) = locale_pictures() {
        let date_str = format_picture(&pics.date, st, &pics.am, &pics.pm);
        let time_str = format_picture(&pics.time, st, &pics.am, &pics.pm);
        return format!("{:>10} {:>8}", date_str, time_str);
    }

    unsafe {
        let mut date_buf = [0u16; 64];
        let date_len = GetDateFormatEx(
            std::ptr::null(),
            DATE_SHORTDATE,
            st,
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
            st,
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

/// Summary of an environment refresh from the Windows Registry.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RefreshStats {
    pub added: usize,
    pub updated: usize,
    pub total_loaded: usize,
}

/// Reload Machine + User environment variables from the Windows Registry into `env_map`,
/// combining `Machine PATH + User PATH` (Windows Explorer semantics) and expanding `%VAR%`
/// references while preserving session-only variables not present in the registry.
#[cfg(windows)]
pub fn refresh_env_from_registry(
    env_map: &mut std::collections::HashMap<String, (String, String)>,
) -> Result<RefreshStats, String> {
    use std::collections::{HashMap, HashSet};
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    let machine = read_reg_env_key(
        HKEY_LOCAL_MACHINE,
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
    )?;
    let user = read_reg_env_key(HKEY_CURRENT_USER, r"Environment").unwrap_or_default();

    // Merge Machine -> User (preserving original key casing), combining PATH.
    let mut merged: HashMap<String, (String, String, bool)> = HashMap::new();
    let mut machine_path: Option<String> = None;
    let mut user_path: Option<String> = None;

    for (name, val, is_expand) in machine {
        let upper = name.to_ascii_uppercase();
        if upper == "PATH" {
            machine_path = Some(val);
        } else {
            merged.insert(upper, (name, val, is_expand));
        }
    }

    for (name, val, is_expand) in user {
        let upper = name.to_ascii_uppercase();
        if upper == "PATH" {
            user_path = Some(val);
        } else {
            merged.insert(upper, (name, val, is_expand));
        }
    }

    // Build combined PATH = Machine PATH + User PATH (case-insensitive deduplication).
    if machine_path.is_some() || user_path.is_some() {
        let mut combined_segments = Vec::new();
        let mut seen = HashSet::new();
        for raw_path in [machine_path.as_deref(), user_path.as_deref()]
            .into_iter()
            .flatten()
        {
            for seg in raw_path.split(';') {
                let trimmed = seg.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let key = trimmed.trim_end_matches('\\').to_ascii_lowercase();
                if seen.insert(key) {
                    combined_segments.push(trimmed.to_string());
                }
            }
        }
        let path_name = env_map
            .get("PATH")
            .map(|(k, _)| k.clone())
            .unwrap_or_else(|| "Path".to_string());
        merged.insert(
            "PATH".to_string(),
            (path_name, combined_segments.join(";"), true),
        );
    }

    // Expand `%VAR%` references up to 4 passes against freshly merged registry values,
    // falling back to existing session env (e.g. `%SystemRoot%`, `%USERPROFILE%`).
    let mut lookup: HashMap<String, String> = env_map
        .iter()
        .map(|(k, (_, v))| (k.clone(), v.clone()))
        .collect();
    for (k, (_, v, _)) in &merged {
        lookup.insert(k.clone(), v.clone());
    }

    for _ in 0..4 {
        let mut changed = false;
        let snapshot = lookup.clone();
        for (k, (_, v, is_expand)) in merged.iter_mut() {
            if *is_expand && v.contains('%') {
                let expanded = expand_percent_vars(v, &snapshot);
                if expanded != *v {
                    *v = expanded.clone();
                    lookup.insert(k.clone(), expanded);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let mut stats = RefreshStats {
        added: 0,
        updated: 0,
        total_loaded: merged.len(),
    };

    for (upper, (orig_name, val, _)) in merged {
        match env_map.get(&upper) {
            None => {
                env_map.insert(upper, (orig_name, val));
                stats.added += 1;
            }
            Some((_, existing)) if existing != &val => {
                env_map.insert(upper, (orig_name, val));
                stats.updated += 1;
            }
            Some(_) => {}
        }
    }

    Ok(stats)
}

#[cfg(windows)]
fn read_reg_env_key(
    root: windows_sys::Win32::System::Registry::HKEY,
    subkey: &str,
) -> Result<Vec<(String, String, bool)>, String> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE, RegCloseKey, RegEnumValueW,
        RegOpenKeyExW,
    };

    let subkey_wide: Vec<u16> = std::ffi::OsStr::new(subkey)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut hkey: HKEY = std::ptr::null_mut();
    let status = unsafe { RegOpenKeyExW(root, subkey_wide.as_ptr(), 0, KEY_READ, &mut hkey) };
    if status != ERROR_SUCCESS {
        return Err(format!(
            "failed to open registry key '{}' (code {})",
            subkey, status
        ));
    }

    let mut entries = Vec::new();
    let mut index: u32 = 0;
    let mut name_buf = vec![0u16; 16384];
    let mut data_buf = vec![0u8; 65536];

    loop {
        let mut name_len = name_buf.len() as u32;
        let mut data_len = data_buf.len() as u32;
        let mut val_type: REG_VALUE_TYPE = 0;

        let res = unsafe {
            RegEnumValueW(
                hkey,
                index,
                name_buf.as_mut_ptr(),
                &mut name_len,
                std::ptr::null_mut(),
                &mut val_type,
                data_buf.as_mut_ptr(),
                &mut data_len,
            )
        };

        if res == ERROR_NO_MORE_ITEMS {
            break;
        }
        index += 1;
        if res != ERROR_SUCCESS {
            continue;
        }
        if val_type != REG_SZ && val_type != REG_EXPAND_SZ {
            continue;
        }

        let name = std::ffi::OsString::from_wide(&name_buf[..name_len as usize])
            .to_string_lossy()
            .into_owned();
        if name.is_empty() {
            continue;
        }

        let u16_count = (data_len as usize) / 2;
        let mut u16s = Vec::with_capacity(u16_count);
        for chunk in data_buf[..u16_count * 2].chunks_exact(2) {
            u16s.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        while u16s.last() == Some(&0) {
            u16s.pop();
        }
        let val = String::from_utf16_lossy(&u16s);
        entries.push((name, val, val_type == REG_EXPAND_SZ));
    }

    unsafe {
        RegCloseKey(hkey);
    }

    Ok(entries)
}

pub fn expand_percent_vars(
    input: &str,
    lookup: &std::collections::HashMap<String, String>,
) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some((before, after_open)) = rest.split_once('%') {
        out.push_str(before);
        if let Some((var_name, after_close)) = after_open.split_once('%')
            && !var_name.is_empty()
            && let Some(val) = lookup.get(&var_name.to_ascii_uppercase())
        {
            out.push_str(val);
            rest = after_close;
            continue;
        }
        out.push('%');
        rest = after_open;
    }
    out.push_str(rest);
    out
}

#[cfg(not(windows))]
pub fn refresh_env_from_registry(
    _env_map: &mut std::collections::HashMap<String, (String, String)>,
) -> Result<RefreshStats, String> {
    Ok(RefreshStats::default())
}
