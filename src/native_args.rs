//! Native command argument passing modeled after upstream PowerShell's
//! `NativeCommandProcessor` (`$PSNativeCommandArgumentPassing`: `Standard`, `Windows`, `Legacy`)
//! and `rpsh`'s `native/arguments.rs`.

use std::path::Path;
use std::process::Command;

use crate::platform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgumentStyle {
    Standard,
    Windows,
    Legacy,
}

impl ArgumentStyle {
    pub fn default_for_platform() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Standard
        }
    }

    pub fn from_preference(raw: Option<&str>) -> Self {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("standard") => Self::Standard,
            Some("windows") => Self::Windows,
            Some("legacy") => Self::Legacy,
            _ => Self::default_for_platform(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeArg {
    pub text: String,
    pub verbatim: bool,
}

/// Upstream PowerShell legacy extension and command list (`NativeCommandProcessor.cs`).
pub fn is_legacy_target(exe_path: &Path) -> bool {
    let has_legacy_ext = exe_path.extension().is_some_and(|ext| {
        matches!(
            ext.to_string_lossy().to_ascii_lowercase().as_str(),
            "js" | "wsf" | "cmd" | "bat" | "vbs"
        )
    });
    if has_legacy_ext {
        return true;
    }
    exe_path.file_stem().is_some_and(|stem| {
        matches!(
            stem.to_string_lossy().to_ascii_lowercase().as_str(),
            "cmd" | "cscript" | "find" | "sqlcmd" | "wscript"
        )
    })
}

/// Upstream `NativeCommandParameterBinder.NeedQuotes`: returns `true` when `arg`
/// contains unquoted whitespace (tracking ASCII `"` pairs while honoring `\"`).
pub fn need_quotes_legacy(arg: &str) -> bool {
    if arg.is_empty() {
        return true;
    }
    let mut need_quotes = false;
    let mut following_backslash = false;
    let mut quote_count = 0usize;
    for ch in arg.chars() {
        if ch == '"' && !following_backslash {
            quote_count += 1;
        }
        following_backslash = ch == '\\' && !following_backslash;
        if ch.is_whitespace() && quote_count.is_multiple_of(2) {
            need_quotes = true;
            break;
        }
    }
    need_quotes
}

/// Append one argument onto a Windows legacy command line string, doubling trailing
/// backslashes before the closing quote per Win32 CRT rules (`NativeCommandParameterBinder.cs`).
pub fn append_legacy_arg(out: &mut String, arg: &str, verbatim: bool) {
    if !out.is_empty() {
        out.push(' ');
    }
    if verbatim {
        out.push_str(arg);
        return;
    }
    if need_quotes_legacy(arg) {
        out.push('"');
        out.push_str(arg);
        let trailing_backslashes = arg.chars().rev().take_while(|&c| c == '\\').count();
        for _ in 0..trailing_backslashes {
            out.push('\\');
        }
        out.push('"');
    } else {
        out.push_str(arg);
    }
}

/// Build the inner command line for `cmd.exe /d /c ...`, wrapping in outer quotes when needed
/// per `cmd.exe /c` parsing rules so paths with spaces and quoted args stay intact.
pub fn build_cmd_batch_tail(batch_path: &Path, args: &[NativeArg]) -> String {
    let mut inner = String::new();
    append_legacy_arg(&mut inner, &batch_path.to_string_lossy(), false);
    for a in args {
        append_legacy_arg(&mut inner, &a.text, a.verbatim);
    }
    let quote_count = inner.bytes().filter(|&b| b == b'"').count();
    if quote_count >= 2 && (inner.starts_with('"') || quote_count > 2) {
        format!("/d /c \"{}\"", inner)
    } else {
        format!("/d /c {}", inner)
    }
}

/// Construct a `std::process::Command` honoring `$PSNativeCommandArgumentPassing` and `--%`.
pub fn build_command(
    exe_path: &Path,
    prefix_args: &[String],
    args: &[NativeArg],
    style: ArgumentStyle,
) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        if platform::is_batch_script(exe_path) {
            let mut c = Command::new("cmd.exe");
            let tail = build_cmd_batch_tail(exe_path, args);
            c.raw_arg(tail);
            return c;
        }

        let use_legacy =
            style == ArgumentStyle::Legacy || (style == ArgumentStyle::Windows && is_legacy_target(exe_path));
        let mut c = Command::new(exe_path);
        if use_legacy {
            let mut line = String::new();
            for p in prefix_args {
                append_legacy_arg(&mut line, p, false);
            }
            for a in args {
                append_legacy_arg(&mut line, &a.text, a.verbatim);
            }
            if !line.is_empty() {
                c.raw_arg(line);
            }
            return c;
        }

        if !prefix_args.is_empty() {
            c.args(prefix_args);
        }
        for a in args {
            if a.verbatim {
                c.raw_arg(&a.text);
            } else {
                c.arg(&a.text);
            }
        }
        c
    }

    #[cfg(not(windows))]
    {
        let _ = style;
        let _ = platform::is_batch_script(exe_path);
        let mut c = Command::new(exe_path);
        if !prefix_args.is_empty() {
            c.args(prefix_args);
        }
        for a in args {
            if a.verbatim {
                for tok in a.text.split_whitespace() {
                    c.arg(tok);
                }
            } else {
                c.arg(&a.text);
            }
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_legacy_targets_case_insensitively() {
        assert!(is_legacy_target(Path::new(r"C:\tools\build.CMD")));
        assert!(is_legacy_target(Path::new(r"C:\Windows\System32\cmd.exe")));
        assert!(is_legacy_target(Path::new(r"C:\Windows\System32\FIND.EXE")));
        assert!(is_legacy_target(Path::new("script.vbs")));
        assert!(!is_legacy_target(Path::new(r"C:\bin\git.exe")));
        assert!(!is_legacy_target(Path::new(r"C:\bin\rg.exe")));
    }

    #[test]
    fn quotes_legacy_args_and_doubles_trailing_backslashes() {
        let mut line = String::new();
        append_legacy_arg(&mut line, "plain", false);
        append_legacy_arg(&mut line, r"C:\中文 目录\", false);
        append_legacy_arg(&mut line, r#"echo "a | b""#, true);
        assert_eq!(line, r#"plain "C:\中文 目录\\" echo "a | b""#);
    }

    #[test]
    fn wraps_cmd_batch_tail_when_quoted() {
        let args = vec![
            NativeArg {
                text: "hello world".into(),
                verbatim: false,
            },
            NativeArg {
                text: "ok".into(),
                verbatim: false,
            },
        ];
        assert_eq!(
            build_cmd_batch_tail(Path::new(r"C:\my dir\run.cmd"), &args),
            r#"/d /c ""C:\my dir\run.cmd" "hello world" ok""#
        );
        assert_eq!(
            build_cmd_batch_tail(
                Path::new(r"C:\bin\run.cmd"),
                &[NativeArg {
                    text: "ok".into(),
                    verbatim: false
                }]
            ),
            r#"/d /c C:\bin\run.cmd ok"#
        );
    }
}
