use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn run_raw(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .env("PWSH_RS_NO_FALLBACK", "1")
        .env("PS_LOG", "0")
        .args(args)
        .output()
        .expect("failed running pwsh-rs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn text_format_flags_work_with_command() {
    let (code, stdout, stderr) = run_raw(&[
        "-NoProfile",
        "-NonInteractive",
        "-InputFormat",
        "Text",
        "-OutputFormat",
        "Text",
        "-Command",
        "Write-Output 'HARNESS_OK'",
    ]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "HARNESS_OK");

    let (code, stdout, stderr) = run_raw(&["-if", "text", "-of", "TEXT", "-c", "1 + 2"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "3");
}

#[test]
fn non_text_format_flags_are_rejected_without_fallback() {
    let (code, _, stderr) = run_raw(&[
        "-NoProfile",
        "-OutputFormat",
        "Xml",
        "-Command",
        "Write-Output hi",
    ]);
    assert_ne!(code, 0, "expected non-zero for -OutputFormat Xml");
    assert!(
        stderr.contains("unsupported") || stderr.contains("不支持") || !stderr.is_empty(),
        "expected diagnostic on stderr, got: {stderr:?}"
    );

    let (code, _, _) = run_raw(&[
        "-NoProfile",
        "-InputFormat",
        "XML",
        "-Command",
        "Write-Output hi",
    ]);
    assert_ne!(code, 0, "expected non-zero for -InputFormat XML");
}

#[test]
fn command_with_args_passes_literal_and_named_args() {
    let (code, stdout, stderr) = run_raw(&[
        "-NoProfile",
        "-NonInteractive",
        "-InputFormat",
        "Text",
        "-OutputFormat",
        "Text",
        "-CommandWithArgs",
        "$args -join '|'",
        "hello world",
        "-flag",
        "$literal",
        "中文参数",
    ]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "hello world|-flag|$literal|中文参数");

    let (code, stdout, stderr) =
        run_raw(&["-cwa", r#"param($a, [int]$b) "$a=$($b+1)""#, "foo", "41"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "foo=42");

    let (code, stdout, stderr) = run_raw(&["-cwa", "Write-Output $args.Count"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn command_with_args_dash_reads_stdin() {
    let mut child = Command::new(bin())
        .env("PWSH_RS_NO_FALLBACK", "1")
        .env("PS_LOG", "0")
        .args([
            "-NoProfile",
            "-InputFormat",
            "Text",
            "-OutputFormat",
            "Text",
            "-cwa",
            "-",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed spawning pwsh-rs");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"Write-Output 'STDIN_CWA'\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "STDIN_CWA");
}
