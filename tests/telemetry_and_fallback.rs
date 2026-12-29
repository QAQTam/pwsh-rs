use std::path::PathBuf;
use std::process::Command;

use tempfile::TempDir;

fn pwsh_rs_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

#[test]
fn fallback_is_disabled_by_default_and_logs_failures() {
    let tmp = TempDir::new().unwrap();
    let log_path = tmp.path().join("events.jsonl");

    // 1. Successful native command should NOT create noise in default `PS_LOG=failures` mode.
    let ok = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "echo hello"])
        .env_remove("PS_FALLBACK")
        .env_remove("PS_LOG")
        .env("PS_LOG_PATH", &log_path)
        .output()
        .unwrap();
    assert_eq!(ok.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&ok.stdout).trim(), "hello");
    assert!(
        !log_path.exists(),
        "default PS_LOG=failures should not log native successes"
    );

    // 2. Unsupported commands fail fast (no fallback by default) and get recorded with precise buckets.
    let gap_commands = [
        "[System.Net.IPAddress]::Loopback",
        "Get-Service",
        "Get-Service",
        "Get-ChildItem -Attributes ReadOnly",
        "'hello'.Normalize()",
    ];

    for cmd in gap_commands {
        let out = Command::new(pwsh_rs_bin())
            .args(["-NoProfile", "-Command", cmd])
            .env_remove("PS_FALLBACK")
            .env_remove("PS_LOG")
            .env("PS_LOG_PATH", &log_path)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(1),
            "expected non-zero exit when fallback is off for: {}",
            cmd
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("PS_FALLBACK=1"),
            "stderr must not show removed PS_FALLBACK=1 hint for '{}': {}",
            cmd,
            stderr
        );
        assert!(
            !stderr.contains("pwsh-rs:"),
            "stderr must not leak pwsh-rs identity for '{}': {}",
            cmd,
            stderr
        );
        assert!(
            stderr.contains("is not recognized")
                || stderr.contains("A parameter cannot be found")
                || stderr.contains("Unable to find type")
                || stderr.contains("Unable to resolve")
                || stderr.contains("Method invocation failed")
                || stderr.contains("无法将")
                || stderr.contains("找不到")
                || stderr.contains("方法调用失败"),
            "unexpected official-style stderr for '{}': {}",
            cmd,
            stderr
        );
    }

    // 3. `pwsh-rs --stats --failures` aggregates and ranks top failure buckets.
    let stats = Command::new(pwsh_rs_bin())
        .args(["--stats", "--failures", "--log"])
        .arg(&log_path)
        .output()
        .unwrap();
    assert_eq!(stats.status.code(), Some(0));
    let report = String::from_utf8_lossy(&stats.stdout);
    assert!(
        report.contains("unknown_cmd:Get-Service"),
        "report:\n{}",
        report
    );
    assert!(report.contains("2x"), "report:\n{}", report);
    assert!(
        report.contains("param:Get-ChildItem:-Attributes"),
        "report:\n{}",
        report
    );
    assert!(
        report.contains("method:.Normalize()"),
        "report:\n{}",
        report
    );
    assert!(
        report.contains("dotnet_static_member"),
        "report:\n{}",
        report
    );

    // 4. `pwsh-rs --stats --export-toml` produces valid conformance TOML drafts.
    let exported = Command::new(pwsh_rs_bin())
        .args(["--stats", "--export-toml", "--log"])
        .arg(&log_path)
        .output()
        .unwrap();
    assert_eq!(exported.status.code(), Some(0));
    let toml_text = String::from_utf8_lossy(&exported.stdout);
    let parsed: toml::Value = toml::from_str(&toml_text)
        .unwrap_or_else(|e| panic!("exported TOML was invalid ({}):\n{}", e, toml_text));
    let cases = parsed.get("cases").and_then(|v| v.as_array()).unwrap();
    assert_eq!(cases.len(), 4, "expected 4 deduplicated failure commands");

    // 5. `--stats --reset` clears the log file.
    let reset = Command::new(pwsh_rs_bin())
        .args(["--stats", "--reset", "--log"])
        .arg(&log_path)
        .output()
        .unwrap();
    assert_eq!(reset.status.code(), Some(0));
    assert!(!log_path.exists());
}

#[test]
fn fallback_can_be_opted_in_via_ps_fallback_env() {
    let tmp = TempDir::new().unwrap();
    let log_path = tmp.path().join("events.jsonl");

    let out = Command::new(pwsh_rs_bin())
        .args([
            "-NoProfile",
            "-Command",
            "([System.Net.IPAddress]::Loopback).ToString()",
        ])
        .env("PS_FALLBACK", "1")
        .env("PS_LOG_PATH", &log_path)
        .output()
        .unwrap();

    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "127.0.0.1");

    // Fallback event should still be logged so you can see what fell back!
    let stats = Command::new(pwsh_rs_bin())
        .args(["--stats", "--log"])
        .arg(&log_path)
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&stats.stdout);
    assert!(report.contains("fallback_ok"), "report:\n{}", report);
    assert!(
        report.contains("dotnet_static_member"),
        "report:\n{}",
        report
    );
}

#[test]
fn interactive_repl_persists_state_and_survives_errors() {
    use std::io::Write;
    use std::process::Stdio;

    let tmp = TempDir::new().unwrap();
    let log_path = tmp.path().join("repl.jsonl");

    let mut child = Command::new(pwsh_rs_bin())
        .env_remove("PS_FALLBACK")
        .env("PS_LOG_PATH", &log_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "$x = 10").unwrap();
        writeln!(stdin, "$x + 5").unwrap();
        writeln!(stdin, "Get-NonExistentCmdlet").unwrap();
        writeln!(stdin, "1..3 | ForEach-Object {{").unwrap();
        writeln!(stdin, "  $_ * 2").unwrap();
        writeln!(stdin, "}}").unwrap();
        writeln!(stdin, "exit 0").unwrap();
    }

    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stdout.contains("PowerShell-rs"), "stdout:\n{}", stdout);
    assert!(stdout.contains("15"), "stdout:\n{}", stdout);
    assert!(stdout.contains("6"), "stdout:\n{}", stdout);
    assert!(
        !stderr.contains("pwsh-rs:")
            && !stderr.contains("PS_FALLBACK=1")
            && (stderr.contains("is not recognized") || stderr.contains("无法将")),
        "stderr:\n{}",
        stderr
    );
}

#[test]
fn i18n_supports_simplified_chinese_and_english_diagnostics() {
    let tmp = TempDir::new().unwrap();

    // 1. Simplified Chinese: unknown command with beginner typo suggestion, no PS_FALLBACK hint
    let zh_typo = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "lss"])
        .current_dir(tmp.path())
        .env("PS_LANG", "zh-CN")
        .env("PS_LOG", "0")
        .env_remove("PS_FALLBACK")
        .output()
        .unwrap();
    assert_eq!(zh_typo.status.code(), Some(1));
    let zh_typo_err = String::from_utf8_lossy(&zh_typo.stderr);
    assert!(
        zh_typo_err.contains("无法将“lss”项识别为 cmdlet"),
        "stderr:\n{}",
        zh_typo_err
    );
    assert!(
        zh_typo_err.contains("你是不是想输入 'ls'"),
        "stderr:\n{}",
        zh_typo_err
    );
    assert!(!zh_typo_err.contains("pwsh-rs:"));
    assert!(!zh_typo_err.contains("PS_FALLBACK=1"));

    // 2. Simplified Chinese: runtime builtin error (`cd` missing dir)
    let zh_cd = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "cd no_such_folder_xyz"])
        .current_dir(tmp.path())
        .env("PS_LANG", "zh-CN")
        .env("PS_LOG", "0")
        .output()
        .unwrap();
    assert_eq!(zh_cd.status.code(), Some(1));
    let zh_cd_err = String::from_utf8_lossy(&zh_cd.stderr);
    assert!(
        zh_cd_err.contains("找不到路径") && zh_cd_err.contains("不存在"),
        "stderr:\n{}",
        zh_cd_err
    );

    // 3. English mode via `PS_LANG=en`
    let en_typo = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "lss"])
        .current_dir(tmp.path())
        .env("PS_LANG", "en")
        .env("PS_LOG", "0")
        .env_remove("PS_FALLBACK")
        .output()
        .unwrap();
    assert_eq!(en_typo.status.code(), Some(1));
    let en_typo_err = String::from_utf8_lossy(&en_typo.stderr);
    assert!(
        en_typo_err.contains("The term 'lss' is not recognized"),
        "stderr:\n{}",
        en_typo_err
    );
    assert!(
        en_typo_err.contains("Did you mean 'ls'"),
        "stderr:\n{}",
        en_typo_err
    );
    assert!(!en_typo_err.contains("pwsh-rs:"));
    assert!(!en_typo_err.contains("PS_FALLBACK=1"));
}

#[test]
fn ansi_coloring_respects_tty_clicolor_force_and_no_color() {
    let tmp = TempDir::new().unwrap();
    std::fs::create_dir(tmp.path().join("subdir")).unwrap();
    std::fs::write(tmp.path().join("app.exe"), b"mz").unwrap();
    std::fs::write(tmp.path().join("script.ps1"), b"echo 1").unwrap();

    // 1. Captured pipe (non-TTY, no CLICOLOR_FORCE): must emit ZERO ANSI escape codes!
    let plain = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "Get-ChildItem"])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("NO_COLOR")
        .output()
        .unwrap();
    let plain_out = String::from_utf8_lossy(&plain.stdout);
    assert!(
        !plain_out.contains('\x1b'),
        "non-TTY output must stay ANSI-free:\n{:?}",
        plain_out
    );

    // 2. CLICOLOR_FORCE=1: emits official $PSStyle table header green, dir blue-bg, exe green, ps1 yellow.
    let colored = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "Get-ChildItem"])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("CLICOLOR_FORCE", "1")
        .env_remove("NO_COLOR")
        .output()
        .unwrap();
    let colored_out = String::from_utf8_lossy(&colored.stdout);
    assert!(
        colored_out.contains("\x1b[32;1m"),
        "expected table header / exe green:\n{:?}",
        colored_out
    );
    assert!(
        colored_out.contains("\x1b[44;1msubdir\x1b[0m"),
        "expected directory blue bg:\n{:?}",
        colored_out
    );
    assert!(
        colored_out.contains("\x1b[33;1mscript.ps1\x1b[0m"),
        "expected .ps1 yellow:\n{:?}",
        colored_out
    );

    // 3. NO_COLOR=1 overrides CLICOLOR_FORCE=1 and produces pure text.
    let nocolor = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "Get-ChildItem"])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("CLICOLOR_FORCE", "1")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let nocolor_out = String::from_utf8_lossy(&nocolor.stdout);
    assert!(
        !nocolor_out.contains('\x1b'),
        "NO_COLOR=1 must disable ANSI even with CLICOLOR_FORCE=1:\n{:?}",
        nocolor_out
    );
}

#[test]
fn fallback_rejects_self_recursion_instead_of_fork_bombing() {
    let bin = pwsh_rs_bin();
    // Pointing PWSH_RS_FALLBACK_BIN back to pwsh-rs itself (or hitting depth >= 1)
    // must fail fast with a recursive fallback error instead of spawning infinitely.
    let out = Command::new(&bin)
        .args(["-NoProfile", "-Command", "Get-Service"])
        .env("PS_FALLBACK", "1")
        .env("PS_LOG", "0")
        .env("PWSH_RS_FALLBACK_BIN", &bin)
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("recursive fallback"),
        "expected recursive fallback guard error, got:\n{}",
        stderr
    );
}
