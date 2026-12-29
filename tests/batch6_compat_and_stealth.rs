use std::fs;
use std::path::PathBuf;
use std::process::Command;

use tempfile::TempDir;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn run_ps_in(dir: &std::path::Path, cmd: &str, envs: &[(&str, &str)]) -> (i32, String, String) {
    let mut c = Command::new(bin());
    c.current_dir(dir)
        .args(["-NoProfile", "-NonInteractive", "-Command", cmd])
        .env("PS_FALLBACK", "0")
        .env("PS_LOG", "0")
        .env("PS_LANG", "en");
    for (k, v) in envs {
        c.env(k, v);
    }
    let out = c.output().expect("failed running pwsh-rs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn wildcard_and_array_paths_work_across_fs_content_and_search() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::write(root.join("a.toml"), "alpha=1\n").unwrap();
    fs::write(root.join("b.toml"), "beta=2\n").unwrap();
    fs::write(root.join("note.txt"), "ignore\n").unwrap();
    fs::create_dir_all(root.join("crates/one")).unwrap();
    fs::create_dir_all(root.join("crates/two")).unwrap();
    fs::create_dir_all(root.join("dst")).unwrap();
    fs::write(root.join("crates/one/Cargo.toml"), "name='one'\n").unwrap();
    fs::write(root.join("crates/two/Cargo.toml"), "name='two'\n").unwrap();

    // 1. Exact QAQHarness pattern: Get-ChildItem -Force *.toml + comma-separated array paths
    let (code, stdout, stderr) = run_ps_in(
        root,
        "Get-ChildItem -Force *.toml | Select-Object -ExpandProperty Name; '---'; (Get-ChildItem a.toml, b.toml).Name -join ','",
        &[],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec!["a.toml", "b.toml", "---", "a.toml,b.toml"]);

    // 2. Parent-directory wildcards across Test-Path, Resolve-Path, Get-Item, Get-Content, Select-String
    let (code, stdout, stderr) = run_ps_in(
        root,
        r#"
$t1 = Test-Path 'crates/*/Cargo.toml'
$t2 = Test-Path -LiteralPath 'crates/*/Cargo.toml'
$r = (Resolve-Path -Relative 'crates/*/Cargo.toml') -join ','
$gi = (Get-Item 'crates/*/Cargo.toml').Count
$gc = (Get-Content 'crates/*/Cargo.toml') -join ';'
$ss = (Select-String -Path 'crates/*/Cargo.toml' -Pattern 'name=').Count
$rec = (Get-ChildItem -Recurse *.toml).Count
"$t1|$t2|$r|$gi|$gc|$ss|$rec"
"#,
        &[],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(
        stdout.trim(),
        r"True|False|.\crates\one\Cargo.toml,.\crates\two\Cargo.toml|2|name='one';name='two'|2|4"
    );

    // 3. Copy-Item, Move-Item, Remove-Item with wildcard sources
    let (code, stdout, stderr) = run_ps_in(
        root,
        r#"
Copy-Item *.toml dst
$copied = (Get-ChildItem dst/*.toml).Count
Move-Item dst/*.toml .
Remove-Item *.txt
$leftTxt = Test-Path '*.txt'
"$copied|$leftTxt"
"#,
        &[],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "2|False");
}

#[test]
fn foreach_accepts_pipeline_and_command_iterables() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::write(root.join("one.txt"), "1").unwrap();
    fs::write(root.join("two.txt"), "2").unwrap();

    let (code, stdout, stderr) = run_ps_in(
        root,
        r#"
$arr = @('hdr', 'a', 'b')
$out1 = @()
foreach ($line in $arr | Select-Object -Skip 1) {
    $out1 += $line
}
$out2 = @()
foreach ($f in Get-ChildItem *.txt) {
    $out2 += $f.Name
}
"$($out1 -join ',')|$($out2 -join ',')"
"#,
        &[],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "a,b|one.txt,two.txt");
}

#[test]
fn diagnostics_match_official_powershell_without_leaking_pwsh_rs() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // 1. Unknown command (EN & ZH)
    let (code, _, stderr_en) = run_ps_in(root, "sed -n '1,5p' foo", &[("PS_LANG", "en")]);
    assert_eq!(code, 1);
    assert!(
        stderr_en.contains("The term 'sed' is not recognized"),
        "en: {stderr_en}"
    );
    assert!(!stderr_en.contains("pwsh-rs"), "en leaked: {stderr_en}");

    let (code, _, stderr_zh) = run_ps_in(root, "sed -n '1,5p' foo", &[("PS_LANG", "zh-CN")]);
    assert_eq!(code, 1);
    assert!(
        stderr_zh.contains("无法将“sed”项识别为 cmdlet"),
        "zh: {stderr_zh}"
    );
    assert!(!stderr_zh.contains("pwsh-rs"), "zh leaked: {stderr_zh}");

    // 2. Unknown parameter
    let (code, _, stderr_param) =
        run_ps_in(root, "Get-ChildItem -NoSuchFlag", &[("PS_LANG", "en")]);
    assert_eq!(code, 1);
    assert!(
        stderr_param
            .contains("A parameter cannot be found that matches parameter name 'NoSuchFlag'"),
        "param: {stderr_param}"
    );
    assert!(
        !stderr_param.contains("pwsh-rs"),
        "param leaked: {stderr_param}"
    );

    // 3. Unterminated string (ParserError instead of "unsupported")
    let (code, _, stderr_q) = run_ps_in(root, r#"python -c "unterminated"#, &[("PS_LANG", "en")]);
    assert_eq!(code, 1);
    assert!(
        stderr_q.contains("ParserError: The string is missing the terminator: \"."),
        "quote: {stderr_q}"
    );
    assert!(!stderr_q.contains("pwsh-rs"), "quote leaked: {stderr_q}");
}
