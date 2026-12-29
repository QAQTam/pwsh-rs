use std::env;

use crate::platform;

/// Supported display languages for user-facing messages and diagnostics.
/// Architecture is enum-driven with zero external crates and zero startup I/O;
/// adding new locales (e.g. `ZhTw`, `Ja`) only requires extending this enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    ZhCn,
}

/// Detect the active UI language:
/// 1. `PS_LANG` (explicit override, e.g. `zh`, `zh-CN`, `en`)
/// 2. `LC_ALL` / `LANG`
/// 3. Windows user UI language (`GetUserDefaultUILanguage`)
/// 4. Default `Lang::En`
pub fn current_lang() -> Lang {
    for var in ["PS_LANG", "LC_ALL", "LANG"] {
        if let Ok(val) = env::var(var) {
            if let Some(lang) = parse_lang_tag(&val) {
                return lang;
            }
        }
    }

    if platform::ui_lang_is_chinese() {
        Lang::ZhCn
    } else {
        Lang::En
    }
}

pub fn parse_lang_tag(raw: &str) -> Option<Lang> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    if s.starts_with("zh") || s == "cn" || s == "chinese" {
        return Some(Lang::ZhCn);
    }
    if s.starts_with("en") || s == "c" || s == "posix" {
        return Some(Lang::En);
    }
    None
}

fn stealth_enabled() -> bool {
    env::var_os("PS_STEALTH").is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

pub fn repl_banner(version: &str) -> String {
    if stealth_enabled() {
        return "PowerShell 7.7.0".to_string();
    }
    match current_lang() {
        Lang::ZhCn => format!(
            "PowerShell-rs {}（原生极速模式；输入 'exit' 退出，'refreshenv' 刷新环境变量）",
            version
        ),
        Lang::En => format!(
            "PowerShell-rs {} (native mode; type 'exit' to quit, 'refreshenv' to reload env)",
            version
        ),
    }
}

pub fn refreshenv_summary(loaded: usize, updated: usize, added: usize) -> String {
    match current_lang() {
        Lang::ZhCn => format!(
            "已从 Windows 注册表刷新环境变量（共加载 {} 项，更新 {} 项，新增 {} 项）。",
            loaded, updated, added
        ),
        Lang::En => format!(
            "Refreshed environment variables from Windows Registry (loaded {}, updated {}, added {}).",
            loaded, updated, added
        ),
    }
}

pub fn format_unsupported(reason: &str) -> String {
    format_unsupported_in(reason, current_lang())
}

pub fn format_unsupported_in(reason: &str, lang: Lang) -> String {
    // 1. Unknown command -> official CommandNotFoundException wording (no pwsh-rs self-identification)
    if let Some(rest) = reason.strip_prefix("unknown command '") {
        let cmd = rest.split('\'').next().unwrap_or(rest);
        let suggestion = suggest_command(cmd);
        return match lang {
            Lang::ZhCn => {
                let mut msg = format!(
                    "{}: 无法将“{}”项识别为 cmdlet、函数、脚本文件或可运行程序的名称。\n请检查名称的拼写，如果包括路径，请确保路径正确，然后再试一次。",
                    cmd, cmd
                );
                if let Some(s) = suggestion {
                    msg.push_str(&format!("\n建议: 你是不是想输入 '{}'？", s));
                }
                msg
            }
            Lang::En => {
                let mut msg = format!(
                    "{}: The term '{}' is not recognized as a name of a cmdlet, function, script file, or executable program.\nCheck the spelling of the name, or if a path was included, verify that the path is correct and try again.",
                    cmd, cmd
                );
                if let Some(s) = suggestion {
                    msg.push_str(&format!("\nSuggestion: Did you mean '{}'?", s));
                }
                msg
            }
        };
    }

    // 2. Unsupported cmdlet parameter -> official NamedParameterNotFound wording
    if reason.contains(" parameter '") {
        let mut parts = reason.splitn(2, " parameter '");
        let cmd = parts.next().unwrap_or("").trim();
        let raw_param = parts
            .next()
            .and_then(|s| s.split('\'').next())
            .unwrap_or("");
        let param_name = raw_param.trim_start_matches('-');
        let gnu_hint = gnu_alias_for_cmdlet(cmd);
        return match lang {
            Lang::ZhCn => {
                let mut msg = format!("{}: 找不到与参数名称“{}”匹配的参数。", cmd, param_name);
                if let Some(short) = gnu_hint {
                    if raw_param.starts_with('-')
                        && raw_param.len() <= 4
                        && !raw_param.starts_with("--")
                    {
                        msg.push_str(&format!(
                            "\n提示: 如需 GNU 风格短参数，可直接使用 '{} {}'。",
                            short, raw_param
                        ));
                    }
                }
                msg
            }
            Lang::En => {
                let mut msg = format!(
                    "{}: A parameter cannot be found that matches parameter name '{}'.",
                    cmd, param_name
                );
                if let Some(short) = gnu_hint {
                    if raw_param.starts_with('-')
                        && raw_param.len() <= 4
                        && !raw_param.starts_with("--")
                    {
                        msg.push_str(&format!(
                            "\nSuggestion: For GNU-style flags, use '{} {}' directly.",
                            short, raw_param
                        ));
                    }
                }
                msg
            }
        };
    }

    // 3. Common parser syntax errors -> official ParserError wording (do not mislabel as unsupported)
    if reason.contains("unterminated double-quoted string") {
        return match lang {
            Lang::ZhCn => "ParserError: 字符串缺少终止符: \"。".into(),
            Lang::En => "ParserError: The string is missing the terminator: \".".into(),
        };
    }
    if reason.contains("unterminated single-quoted string") {
        return match lang {
            Lang::ZhCn => "ParserError: 字符串缺少终止符: '。".into(),
            Lang::En => "ParserError: The string is missing the terminator: '.".into(),
        };
    }
    if reason.contains("unterminated here-string") {
        return match lang {
            Lang::ZhCn => "ParserError: here-string 缺少终止符。".into(),
            Lang::En => "ParserError: No characters are allowed after a here-string header or the here-string is missing its terminator.".into(),
        };
    }
    if reason.starts_with("expected RParen") {
        return match lang {
            Lang::ZhCn => "ParserError: 表达式或语句中缺少右括号“)”。".into(),
            Lang::En => "ParserError: Missing closing ')' in expression.".into(),
        };
    }
    if reason.starts_with("expected ") {
        return match lang {
            Lang::ZhCn => format!("ParserError: 表达式或语句中存在意外的标记。({})", reason),
            Lang::En => format!(
                "ParserError: Unexpected token in expression or statement. ({})",
                reason
            ),
        };
    }
    if reason.starts_with("unexpected trailing token") || reason.starts_with("unexpected token") {
        return match lang {
            Lang::ZhCn => format!("ParserError: 表达式或语句中存在意外的标记。({})", reason),
            Lang::En => format!(
                "ParserError: Unexpected token in expression or statement. ({})",
                reason
            ),
        };
    }

    // 4. Method invocation
    if let Some(rest) = reason.strip_prefix("method invocation '") {
        let method = rest.split('\'').next().unwrap_or(rest);
        let clean = method.trim_start_matches('.').trim_end_matches("()");
        return match lang {
            Lang::ZhCn => format!(
                "InvalidOperation: 方法调用失败，因为对象不包含名为“{}”的方法。",
                clean
            ),
            Lang::En => format!(
                "InvalidOperation: Method invocation failed because the object does not contain a method named '{}'.",
                clean
            ),
        };
    }

    // 5. Keyword
    if let Some(rest) = reason.strip_prefix("keyword '") {
        let kw = rest.split('\'').next().unwrap_or(rest);
        return match lang {
            Lang::ZhCn => format!("ParserError: 暂不支持关键字“{}”。", kw),
            Lang::En => format!("ParserError: Keyword '{}' is not supported.", kw),
        };
    }

    // 6. Type cast
    if let Some(rest) = reason.strip_prefix("unsupported type cast '") {
        let ty = rest.split('\'').next().unwrap_or(rest);
        let clean = ty.trim_matches(|c| c == '[' || c == ']');
        return match lang {
            Lang::ZhCn => format!("InvalidOperation: 找不到类型 [{}]。", clean),
            Lang::En => format!("InvalidOperation: Unable to find type [{}].", clean),
        };
    }

    // 7. .NET static member access
    if let Some(rest) = reason.strip_prefix(".NET static member access '") {
        let target = rest.split('\'').next().unwrap_or("::");
        if let Some((ty, _member)) = target.split_once("::") {
            let clean = ty.trim_matches(|c| c == '[' || c == ']');
            return match lang {
                Lang::ZhCn => format!(
                    "InvalidOperation: 找不到类型或成员 [{}]::... ('{}')。",
                    clean, target
                ),
                Lang::En => format!(
                    "InvalidOperation: Unable to find type [{}] or static member '{}'.",
                    clean, target
                ),
            };
        }
        return match lang {
            Lang::ZhCn => format!("InvalidOperation: 无法解析静态成员 '{}'", target),
            Lang::En => format!(
                "InvalidOperation: Unable to resolve static member '{}'.",
                target
            ),
        };
    }
    if reason.contains(".NET static member access") {
        return match lang {
            Lang::ZhCn => "InvalidOperation: 无法解析指定的 .NET 静态成员（'::'）。".into(),
            Lang::En => "InvalidOperation: Unable to resolve .NET static member ('::').".into(),
        };
    }

    // 8. .ps1 script execution
    if let Some(rest) = reason.strip_prefix("PowerShell script '") {
        let path = rest.split('\'').next().unwrap_or(rest);
        return match lang {
            Lang::ZhCn => format!("NotSupportedException: 无法直接运行脚本文件 '{}'。", path),
            Lang::En => format!(
                "NotSupportedException: Running script '{}' is not supported.",
                path
            ),
        };
    }

    // 9. CLI flags / -File
    if reason.contains("-File") {
        return match lang {
            Lang::ZhCn => "NotSupportedException: 不支持当前 -File 调用形式。".into(),
            Lang::En => "NotSupportedException: This -File invocation is not supported.".into(),
        };
    }
    if let Some(rest) = reason.strip_prefix("unrecognized CLI flag '") {
        let flag = rest.split('\'').next().unwrap_or(rest);
        return match lang {
            Lang::ZhCn => format!("InvalidOperation: 无法识别的命令行参数 '{}'。", flag),
            Lang::En => format!("InvalidOperation: Unrecognized argument '{}'.", flag),
        };
    }

    match lang {
        Lang::ZhCn => format!("NotSupportedException: {}", reason),
        Lang::En => format!("NotSupportedException: {}", reason),
    }
}

pub fn err_path_not_found(cmd: &str, path: &std::path::Path) -> String {
    match current_lang() {
        Lang::ZhCn => format!(
            "{}: 找不到路径 '{}'，因为该文件或目录不存在。",
            cmd,
            path.display()
        ),
        Lang::En => format!(
            "{}: Cannot find path '{}' because it does not exist.",
            cmd,
            path.display()
        ),
    }
}

pub fn err_cannot_read_file(
    cmd: &str,
    path: &std::path::Path,
    err: &dyn std::fmt::Display,
) -> String {
    match current_lang() {
        Lang::ZhCn => format!("{}: 无法读取文件 '{}'（{}）。", cmd, path.display(), err),
        Lang::En => format!(
            "{}: The file '{}' cannot be read: {}",
            cmd,
            path.display(),
            err
        ),
    }
}

pub fn err_item_exists(cmd: &str, path: &std::path::Path) -> String {
    match current_lang() {
        Lang::ZhCn => format!("{}: 目标 '{}' 已存在。", cmd, path.display()),
        Lang::En => format!(
            "{}: An item with the specified name '{}' already exists.",
            cmd,
            path.display()
        ),
    }
}

pub fn err_json_parse(err: &dyn std::fmt::Display) -> String {
    match current_lang() {
        Lang::ZhCn => format!("ConvertFrom-Json: JSON 格式解析失败: {}", err),
        Lang::En => format!(
            "ConvertFrom-Json: Conversion from JSON failed with error: {}",
            err
        ),
    }
}

pub fn err_workdir(wd: &str, err: &dyn std::fmt::Display) -> String {
    match current_lang() {
        Lang::ZhCn => format!("Set-Location: 无法切换到工作目录 '{}': {}", wd, err),
        Lang::En => format!(
            "Set-Location: Failed to set working directory '{}': {}",
            wd, err
        ),
    }
}

pub fn err_fallback_failed(err: &dyn std::fmt::Display) -> String {
    match current_lang() {
        Lang::ZhCn => format!("pwsh: 调用系统 pwsh 失败: {}", err),
        Lang::En => format!("pwsh: Failed to invoke system pwsh: {}", err),
    }
}

pub fn err_stdin_read(err: &dyn std::fmt::Display) -> String {
    match current_lang() {
        Lang::ZhCn => format!("pwsh: 读取输入失败: {}", err),
        Lang::En => format!("pwsh: Failed to read stdin: {}", err),
    }
}

pub fn err_native_exit(program: &str, code: i32) -> String {
    match current_lang() {
        Lang::ZhCn => format!(
            "NativeCommandExitException: 程序 '{}' 返回了非零退出码: {} (0x{:08x})。",
            program, code, code as u32
        ),
        Lang::En => format!(
            "NativeCommandExitException: Program \"{}\" ended with non-zero exit code: {} (0x{:08x}).",
            program, code, code as u32
        ),
    }
}

pub fn err_command_not_found_gcm(name: &str) -> String {
    match current_lang() {
        Lang::ZhCn => format!("Get-Command: 找不到命令 '{}'。", name),
        Lang::En => format!(
            "Get-Command: The term '{}' is not recognized as a name of a cmdlet, function, script file, or executable program.{}",
            name,
            "\n    + FullyQualifiedErrorId : CommandNotFoundException,Microsoft.PowerShell.Commands.GetCommandCommand"
        ),
    }
}

fn gnu_alias_for_cmdlet(cmd: &str) -> Option<&'static str> {
    match cmd.to_ascii_lowercase().as_str() {
        "get-childitem" => Some("ls"),
        "get-content" => Some("cat"),
        "remove-item" => Some("rm"),
        "copy-item" => Some("cp"),
        "move-item" => Some("mv"),
        "new-item" => Some("mkdir"),
        "sort-object" => Some("sort"),
        "write-output" => Some("echo"),
        "get-location" => Some("pwd"),
        _ => None,
    }
}

/// Common commands for beginner-friendly typo suggestions ("did you mean ...?").
const COMMON_COMMANDS: &[&str] = &[
    "cd",
    "ls",
    "la",
    "ll",
    "dir",
    "pwd",
    "cat",
    "echo",
    "cp",
    "mv",
    "rm",
    "rmdir",
    "mkdir",
    "touch",
    "grep",
    "find",
    "head",
    "tail",
    "wc",
    "sort",
    "uniq",
    "cut",
    "tr",
    "seq",
    "xargs",
    "cls",
    "exit",
    "refreshenv",
    "Get-ChildItem",
    "Get-Content",
    "Set-Content",
    "Add-Content",
    "Clear-Content",
    "Get-Location",
    "Set-Location",
    "Push-Location",
    "Pop-Location",
    "Test-Path",
    "Join-Path",
    "Split-Path",
    "Resolve-Path",
    "New-Item",
    "Remove-Item",
    "Copy-Item",
    "Move-Item",
    "Rename-Item",
    "Select-String",
    "Where-Object",
    "ForEach-Object",
    "Select-Object",
    "Sort-Object",
    "Measure-Object",
    "ConvertFrom-Json",
    "ConvertTo-Json",
    "Write-Output",
    "Join-String",
    "Out-String",
    "Out-Null",
    "Get-Process",
    "Stop-Process",
    "Get-NetTCPConnection",
    "Start-Process",
    "Invoke-RestMethod",
    "Invoke-WebRequest",
    "Get-Clipboard",
    "Set-Clipboard",
    "Compress-Archive",
    "Expand-Archive",
    "Format-Table",
    "Format-List",
    "Get-Member",
    "Compare-Object",
    "Get-Unique",
    "Out-File",
    "Write-Host",
    "Write-Warning",
    "Write-Error",
    "Get-Variable",
    "Set-Variable",
    "Remove-Variable",
    "Clear-Variable",
    "New-Object",
    "Test-NetConnection",
    "Resolve-DnsName",
    "Get-ItemProperty",
    "Get-ItemPropertyValue",
    "ps",
    "kill",
    "start",
    "irm",
    "iwr",
    "gcb",
    "scb",
    "ft",
    "fl",
    "gm",
    "tnc",
];

fn suggest_command(input: &str) -> Option<&'static str> {
    let lower = input.to_ascii_lowercase();
    if lower == "cd.." {
        return Some("cd ..");
    }
    let max_dist = if lower.len() <= 3 { 1 } else { 2 };
    let mut best: Option<(&'static str, usize)> = None;
    for &cand in COMMON_COMMANDS {
        let c_lower = cand.to_ascii_lowercase();
        if c_lower == lower {
            continue;
        }
        let d = edit_distance(&lower, &c_lower);
        if d <= max_dist {
            if best.is_none_or(|(_, bd)| d < bd) {
                best = Some((cand, d));
            }
        }
    }
    best.map(|(s, _)| s)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut curr = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_zh_and_en_without_fallback_hint() {
        let zh = format_unsupported_in(
            "unknown command 'lss' (may be cmdlet/alias/function)",
            Lang::ZhCn,
        );
        assert!(zh.contains("无法将“lss”项识别为 cmdlet"), "zh:\n{}", zh);
        assert!(zh.contains("你是不是想输入 'ls'"), "zh:\n{}", zh);
        assert!(!zh.contains("pwsh-rs:"));
        assert!(!zh.contains("PS_FALLBACK=1"));

        let zh_param = format_unsupported_in("Get-ChildItem parameter '-la'", Lang::ZhCn);
        assert!(
            zh_param.contains("找不到与参数名称“la”匹配的参数"),
            "zh:\n{}",
            zh_param
        );
        assert!(zh_param.contains("ls -la"), "zh:\n{}", zh_param);
        assert!(!zh_param.contains("pwsh-rs:"));

        let en = format_unsupported_in(
            "unknown command 'cd..' (may be cmdlet/alias/function)",
            Lang::En,
        );
        assert!(en.contains("The term 'cd..' is not recognized"));
        assert!(en.contains("Did you mean 'cd ..'"));
        assert!(!en.contains("pwsh-rs:"));
        assert!(!en.contains("PS_FALLBACK=1"));

        let parse_en = format_unsupported_in("unterminated double-quoted string", Lang::En);
        assert_eq!(
            parse_en,
            "ParserError: The string is missing the terminator: \"."
        );
        assert!(!parse_en.contains("pwsh-rs:"));
    }
}
