use std::fs;
use std::path::PathBuf;
use std::process::Command;

use tempfile::TempDir;

fn pwsh_rs_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn run_pwsh(script: &str) -> (i32, String, String) {
    let out = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", script])
        .env("PS_FALLBACK", "0")
        .env("PS_LOG", "0")
        .env("PS_LANG", "en")
        .output()
        .expect("failed to run pwsh-rs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn global_common_parameters_work_across_cmdlets() {
    let tmp = TempDir::new().unwrap();
    let missing = tmp.path().join("does_not_exist.txt");

    // 1. -ErrorAction SilentlyContinue & colon syntax -ea:SilentlyContinue
    let script = format!(
        "Get-Content '{}' -ErrorAction SilentlyContinue; \
         Get-Item '{}' -ea:SilentlyContinue; \
         Resolve-Path '{}' -ea Ignore -WarningAction SilentlyContinue -InformationAction Ignore -Verbose; \
         Write-Output 'SURVIVED'",
        missing.display(),
        missing.display(),
        missing.display()
    );
    let (code, stdout, stderr) = run_pwsh(&script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "SURVIVED");
    assert!(
        stderr.trim().is_empty(),
        "expected empty stderr, got: {stderr}"
    );

    // 2. -ea:Stop triggers try/catch on any builtin cmdlet
    let script_stop = format!(
        "try {{ Get-Content '{}' -ea:Stop; Write-Output 'BAD' }} catch {{ Write-Output 'CAUGHT' }}",
        missing.display()
    );
    let (code, stdout, stderr) = run_pwsh(&script_stop);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "CAUGHT");
}

#[test]
fn get_childitem_include_exclude_and_depth() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("src/nested")).unwrap();
    fs::create_dir_all(tmp.path().join("target")).unwrap();
    fs::write(tmp.path().join("Cargo.toml"), "pkg").unwrap();
    fs::write(tmp.path().join("README.md"), "doc").unwrap();
    fs::write(tmp.path().join("src/main.rs"), "fn main(){}").unwrap();
    fs::write(tmp.path().join("src/main.tmp"), "temp").unwrap();
    fs::write(tmp.path().join("src/nested/deep.rs"), "fn deep(){}").unwrap();
    fs::write(tmp.path().join("target/generated.rs"), "skip").unwrap();

    // -Recurse -File -Include *.rs, *.toml -Exclude target, *tmp*
    let script = format!(
        "(Get-ChildItem '{}' -Recurse -File -Include '*.rs', '*.toml' -Exclude 'target' | Select-Object -ExpandProperty Name) -join ','",
        tmp.path().display()
    );
    let (code, stdout, stderr) = run_pwsh(&script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "Cargo.toml,main.rs,deep.rs");

    // -Depth 1 excludes src/nested/deep.rs
    let script_depth = format!(
        "(Get-ChildItem '{}' -Depth 1 -File -Include '*.rs' -Exclude 'target' | Select-Object -ExpandProperty Name) -join ','",
        tmp.path().display()
    );
    let (code, stdout, stderr) = run_pwsh(&script_depth);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "main.rs");
}

#[test]
fn content_encoding_utf8bom_utf16_and_auto_bom_detection() {
    let tmp = TempDir::new().unwrap();
    let f_utf16 = tmp.path().join("u16.txt");
    let f_bom = tmp.path().join("bom.txt");

    // Write UTF-16LE with Set-Content -Encoding unicode, read back via auto BOM detection and explicit -Encoding
    let script = format!(
        "Set-Content '{}' -Value '你好pwsh-rs' -Encoding unicode; \
         Add-Content '{}' -Value 'line2' -Encoding unicode; \
         Set-Content '{}' -Value 'bom-text' -Encoding utf8bom; \
         $a = Get-Content '{}'; \
         $b = Get-Content '{}' -Raw; \
         \"$($a -join '|')|$($b.Trim())\"",
        f_utf16.display(),
        f_utf16.display(),
        f_bom.display(),
        f_utf16.display(),
        f_bom.display(),
    );
    let (code, stdout, stderr) = run_pwsh(&script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "你好pwsh-rs|line2|bom-text");

    // Verify raw file bytes really have UTF-16LE and UTF-8 BOMs
    let raw_u16 = fs::read(&f_utf16).unwrap();
    assert_eq!(&raw_u16[..2], &[0xFF, 0xFE]);
    let raw_bom = fs::read(&f_bom).unwrap();
    assert_eq!(&raw_bom[..3], &[0xEF, 0xBB, 0xBF]);
}

#[test]
fn select_string_context_and_multi_path() {
    let tmp = TempDir::new().unwrap();
    let f1 = tmp.path().join("a.log");
    let f2 = tmp.path().join("b.log");
    fs::write(&f1, "L1\nL2\nHIT_ONE\nL4\nL5\n").unwrap();
    fs::write(&f2, "X1\nHIT_TWO\nX3\n").unwrap();

    // Single number -Context 1 + PreContext / PostContext properties
    let script = format!(
        "$m = Select-String -Path '{}' -Pattern 'HIT_ONE' -Context 1, 2; \
         \"$($m.LineNumber)|$($m.Line)|$($m.Context.PreContext -join ',')|$($m.Context.PostContext -join ',')\"",
        f1.display()
    );
    let (code, stdout, stderr) = run_pwsh(&script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "3|HIT_ONE|L2|L4,L5");

    // Multi-file -Path a.log, b.log + formatted context display
    let script2 = format!(
        "Select-String -Path '{}', '{}' -Pattern 'HIT_' -Context 1",
        f1.display(),
        f2.display()
    );
    let (code, stdout, stderr) = run_pwsh(&script2);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        stdout.contains("> ") && stdout.contains("HIT_ONE") && stdout.contains("HIT_TWO"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("L2")
            && stdout.contains("L4")
            && stdout.contains("X1")
            && stdout.contains("X3"),
        "stdout:\n{stdout}"
    );
}

#[test]
fn here_strings_verbatim_and_expandable() {
    let script = "\
$who = 'Agent'\n\
$raw = @'\n\
line1 $who\n\
\"quoted\" 'single'\n\
'@\n\
$exp = @\"\n\
hello $who $(1 + 2)\n\
\"@\n\
\"$($raw.Contains('$who'))|$($exp.Trim())\"\n";

    let (code, stdout, stderr) = run_pwsh(script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "True|hello Agent 3");
}

#[test]
fn select_object_calculated_properties() {
    let script = "\
$items = @(\n\
  [pscustomobject]@{ Name = 'alpha'; Size = 2048 },\n\
  [pscustomobject]@{ Name = 'beta';  Size = 5120 }\n\
)\n\
$items | Select-Object Name, @{Name='KB'; Expression={ $_.Size / 1024 }}, @{l='Upper'; e={ $_.Name.ToUpper() }} | ConvertTo-Json\n";

    let (code, stdout, stderr) = run_pwsh(script);
    assert_eq!(code, 0, "stderr: {stderr}");
    let v: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("bad json ({e}): {stdout}"));
    let arr = v.as_array().expect("expected array");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["Name"].as_str(), Some("alpha"));
    assert_eq!(arr[0]["KB"].as_f64(), Some(2.0));
    assert_eq!(arr[0]["Upper"].as_str(), Some("ALPHA"));
    assert_eq!(arr[1]["Name"].as_str(), Some("beta"));
    assert_eq!(arr[1]["KB"].as_f64(), Some(5.0));
    assert_eq!(arr[1]["Upper"].as_str(), Some("BETA"));

    // Wildcard `*` + calculated property
    let script_star = "\
[pscustomobject]@{ A = 3 } | Select-Object *, @{n='B'; e={ $_.A * 10 }} | ConvertTo-Json\n";
    let (code, stdout, stderr) = run_pwsh(script_star);
    assert_eq!(code, 0, "stderr: {stderr}");
    let obj: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(obj["A"].as_i64(), Some(3));
    assert_eq!(obj["B"].as_i64(), Some(30));
}

#[test]
fn parameter_splatting_hashtable_and_array() {
    let tmp = TempDir::new().unwrap();
    fs::write(tmp.path().join("one.rs"), "fn one()").unwrap();
    fs::write(tmp.path().join("two.txt"), "hello").unwrap();

    // 1. Hashtable splatting into builtin cmdlet (with boolean switches $true/$false)
    let script_ht = format!(
        "$p = @{{ Path = '{}'; File = $true; Directory = $false; Include = '*.rs' }}; \
         (Get-ChildItem @p | Select-Object -ExpandProperty Name) -join ','",
        tmp.path().display()
    );
    let (code, stdout, stderr) = run_pwsh(&script_ht);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "one.rs");

    // 2. Hashtable splatting into user-defined function
    let script_fn = "\
function Greet($Name, $Punct) { \"$Name$Punct\" }\n\
$g = @{ Name = 'pwsh-rs'; Punct = '!' }\n\
Greet @g\n";
    let (code, stdout, stderr) = run_pwsh(script_fn);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "pwsh-rs!");

    // 3. Array splatting into external executable
    let bin = pwsh_rs_bin();
    let script_ext = format!(
        "$a = @('-NoProfile', '-Command', 'Write-Output splatted-ok'); & '{}' @a",
        bin.display()
    );
    let (code, stdout, stderr) = run_pwsh(&script_ext);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "splatted-ok");
}
