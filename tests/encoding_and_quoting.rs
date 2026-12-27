use std::fs;
use std::path::PathBuf;
use std::process::Command;

use base64::Engine;
use tempfile::TempDir;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn run_ps(cmd: &str) -> (i32, String, String) {
    let out = Command::new(bin())
        .args(["-NoProfile", "-NonInteractive", "-Command", cmd])
        .env("PS_LOG", "0")
        .output()
        .expect("failed running pwsh-rs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn cjk_inputs_never_panic_on_string_slicing() {
    let (code, stdout, stderr) = run_ps(r#"Test-Path "中文""#);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "False");

    let (code, stdout, stderr) =
        run_ps(r#"Get-Process "ab测试" -ErrorAction SilentlyContinue; "PROC_OK""#);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "PROC_OK");

    let (code, stdout, stderr) =
        run_ps(r#"try { [TimeSpan]::Parse("00:00:01.中文") } catch { "TS_OK" }"#);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "TS_OK");

    let (code, stdout, stderr) = run_ps(r#"Split-Path -Path "C:\中文\a.txt" -NoQualifier"#);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), r"\中文\a.txt");

    let (code, stdout, stderr) = run_ps(r#""你好世界".IndexOf("世")"#);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "2");
}

#[test]
fn unicode_smart_quotes_and_dashes_match_upstream() {
    let (code, stdout, stderr) = run_ps("Write-Output \u{201c}你好\u{201d} \u{2018}世界\u{2019}");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.lines().collect::<Vec<_>>(), vec!["你好", "世界"]);

    let (code, stdout, stderr) = run_ps("Write-Output \u{2013}NoEnumerate 'a'");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "a");

    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().to_string_lossy();
    let (code, stdout, stderr) = run_ps(&format!(
        "Get-ChildItem \u{2013}Path '{dir}' \u{2013}Force; 'DASH_OK'"
    ));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("DASH_OK"), "stdout: {stdout}");
}

#[test]
fn stop_parsing_marker_expands_env_and_preserves_quotes() {
    let (code, stdout, stderr) =
        run_ps(r#"$env:PWSH_VERBATIM_TEST = '中文值'; Write-Output --% "a | b" %PWSH_VERBATIM_TEST% && Write-Output DONE"#);
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec![r#""a | b" 中文值"#, "DONE"]);
}

#[cfg(windows)]
#[test]
fn legacy_batch_path_with_spaces_and_quotes_runs_cleanly() {
    let tmp = TempDir::new().unwrap();
    let spaced_dir = tmp.path().join("my dir 中文");
    fs::create_dir_all(&spaced_dir).unwrap();
    let bat = spaced_dir.join("echo args.cmd");
    fs::write(&bat, "@echo off\r\necho ARG1=%~1\r\necho ARG2=%~2\r\n").unwrap();

    let script = format!(
        "& '{}' 'hello world' 'second'",
        bat.to_string_lossy()
    );
    let (code, stdout, stderr) = run_ps(&script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("ARG1=hello world"), "stdout: {stdout}");
    assert!(stdout.contains("ARG2=second"), "stdout: {stdout}");

    // Also verify cmd.exe with `--%` verbatim argument
    let (code, stdout, stderr) =
        run_ps(r#"$env:TEST_TAG = 'V42'; cmd.exe /d /c --% echo "a | b" %TEST_TAG%"#);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("a | b"), "stdout: {stdout}");
    assert!(stdout.contains("V42"), "stdout: {stdout}");
}

#[test]
fn encoded_command_and_utf8_encodings_roundtrip() {
    let payload = "Write-Output '你好 🚀 UTF16'";
    let utf16: Vec<u8> = payload
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    let b64 = base64::engine::general_purpose::STANDARD.encode(utf16);
    let out = Command::new(bin())
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &b64])
        .env("PS_LOG", "0")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "你好 🚀 UTF16");

    let tmp = TempDir::new().unwrap();
    let f_bom = tmp.path().join("bom.txt");
    let f_u16 = tmp.path().join("u16.txt");
    let script = format!(
        "Set-Content -Path '{}' -Value '你好BOM' -Encoding utf8BOM; \
         Set-Content -Path '{}' -Value '你好U16' -Encoding unicode; \
         Get-Content -Path '{}' -Raw; \
         Get-Content -Path '{}' -Raw",
        f_bom.display(),
        f_u16.display(),
        f_bom.display(),
        f_u16.display()
    );
    let (code, stdout, stderr) = run_ps(&script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("你好BOM"), "stdout: {stdout}");
    assert!(stdout.contains("你好U16"), "stdout: {stdout}");

    let bom_bytes = fs::read(&f_bom).unwrap();
    assert!(bom_bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
    let u16_bytes = fs::read(&f_u16).unwrap();
    assert!(u16_bytes.starts_with(&[0xFF, 0xFE]));
}

#[test]
fn inventory_cli_outputs_valid_json_and_tsv() {
    let out_json = Command::new(bin())
        .args(["--inventory", "--json"])
        .env("PS_LOG", "0")
        .output()
        .unwrap();
    assert_eq!(out_json.status.code(), Some(0));
    let parsed: serde_json::Value = serde_json::from_slice(&out_json.stdout).unwrap();
    let arr = parsed.as_array().expect("inventory json must be array");
    assert!(arr.len() >= 75, "expected >=75 builtins, got {}", arr.len());

    let out_tsv = Command::new(bin())
        .args(["--inventory", "--tsv"])
        .env("PS_LOG", "0")
        .output()
        .unwrap();
    assert_eq!(out_tsv.status.code(), Some(0));
    let tsv = String::from_utf8(out_tsv.stdout).unwrap();
    assert!(tsv.starts_with("name\tmodule\taliases\tswitches\tvalues\tpolicy\n"));
    assert!(tsv.contains("Get-ChildItem\tMicrosoft.PowerShell.Management\tls,dir,gci\t"));
}
