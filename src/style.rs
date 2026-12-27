use std::env;
use std::io::IsTerminal;
use std::path::Path;

use crate::platform;

/// Official PowerShell 7 `$PSStyle` ANSI escape sequences
/// (mirrored from `PowerShell/src/System.Management.Automation/FormatAndOutput/common/PSStyle.cs`).
pub const RESET: &str = "\x1b[0m";
pub const TABLE_HEADER: &str = "\x1b[32;1m";
pub const FORMAT_ACCENT: &str = "\x1b[32;1m";
pub const ERROR: &str = "\x1b[31;1m";
pub const WARNING: &str = "\x1b[33;1m";
pub const CYAN: &str = "\x1b[36m";
pub const BRIGHT_CYAN: &str = "\x1b[36;1m";
pub const DIM: &str = "\x1b[2m";

// Official `$PSStyle.FileInfo` defaults:
pub const FILE_DIRECTORY: &str = "\x1b[44;1m";
pub const FILE_SYMLINK: &str = "\x1b[36;1m";
pub const FILE_EXECUTABLE: &str = "\x1b[32;1m";
pub const FILE_ARCHIVE: &str = "\x1b[31;1m";
pub const FILE_PS_SCRIPT: &str = "\x1b[33;1m";

/// Determine whether ANSI colors should be emitted on stdout.
/// Respects `NO_COLOR` (always off), `CLICOLOR_FORCE=1` (always on),
/// and otherwise auto-detects via `std::io::stdout().is_terminal()`.
pub fn stdout_color_enabled() -> bool {
    if is_no_color_set() {
        return false;
    }
    if is_force_color_set() {
        return true;
    }
    std::io::stdout().is_terminal()
}

/// Determine whether ANSI colors should be emitted on stderr.
pub fn stderr_color_enabled() -> bool {
    if is_no_color_set() {
        return false;
    }
    if is_force_color_set() {
        return true;
    }
    std::io::stderr().is_terminal()
}

fn is_no_color_set() -> bool {
    env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

fn is_force_color_set() -> bool {
    env::var_os("CLICOLOR_FORCE").is_some_and(|v| v != "0" && !v.is_empty())
}

pub fn paint(text: &str, code: &str, enabled: bool) -> String {
    if enabled && !code.is_empty() {
        format!("{code}{text}{RESET}")
    } else {
        text.to_string()
    }
}

/// Map PowerShell `[ConsoleColor]` names to ANSI foreground SGR parameter numbers.
pub fn console_fg_sgr(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "black" => Some("30"),
        "darkblue" => Some("34"),
        "darkgreen" => Some("32"),
        "darkcyan" => Some("36"),
        "darkred" => Some("31"),
        "darkmagenta" => Some("35"),
        "darkyellow" => Some("33"),
        "gray" | "grey" => Some("37"),
        "darkgray" | "darkgrey" => Some("90"),
        "blue" => Some("94"),
        "green" => Some("92"),
        "cyan" => Some("96"),
        "red" => Some("91"),
        "magenta" => Some("95"),
        "yellow" => Some("93"),
        "white" => Some("97"),
        _ => None,
    }
}

/// Map PowerShell `[ConsoleColor]` names to ANSI background SGR parameter numbers.
pub fn console_bg_sgr(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "black" => Some("40"),
        "darkblue" => Some("44"),
        "darkgreen" => Some("42"),
        "darkcyan" => Some("46"),
        "darkred" => Some("41"),
        "darkmagenta" => Some("45"),
        "darkyellow" => Some("43"),
        "gray" | "grey" => Some("47"),
        "darkgray" | "darkgrey" => Some("100"),
        "blue" => Some("104"),
        "green" => Some("102"),
        "cyan" => Some("106"),
        "red" => Some("101"),
        "magenta" => Some("105"),
        "yellow" => Some("103"),
        "white" => Some("107"),
        _ => None,
    }
}

/// Pick the official `$PSStyle.FileInfo` ANSI prefix for a filesystem entry.
pub fn fs_entry_color(path: &Path, is_dir: bool) -> Option<&'static str> {
    let mode = platform::format_pwsh_mode(path);
    if mode.starts_with('l') {
        return Some(FILE_SYMLINK);
    }
    if is_dir {
        return Some(FILE_DIRECTORY);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("exe" | "com" | "cmd" | "bat") => Some(FILE_EXECUTABLE),
        Some("zip" | "tgz" | "gz" | "tar" | "nupkg" | "cab" | "7z") => Some(FILE_ARCHIVE),
        Some("ps1" | "psd1" | "psm1" | "ps1xml") => Some(FILE_PS_SCRIPT),
        _ => None,
    }
}
