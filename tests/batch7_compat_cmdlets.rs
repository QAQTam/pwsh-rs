use std::fs;
use std::path::PathBuf;
use std::process::Command;

use tempfile::TempDir;

fn pwsh_rs_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn official_pwsh() -> PathBuf {
    PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe")
}

fn run_pwsh(script: &str) -> (i32, String, String) {
    let out = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", script])
        .env("PS_FALLBACK", "0")
        .env("PS_LOG", "0")
        .env("PS_LANG", "en")
        .env("PS_COREUTILS", "0")
        .output()
        .expect("failed to run pwsh-rs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"),
    )
}

fn run_official(script: &str) -> Option<(i32, String, String)> {
    let bin = official_pwsh();
    if !bin.exists() {
        return None;
    }
    let out = Command::new(bin)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
        .ok()?;
    Some((
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"),
    ))
}

#[test]
fn import_export_csv_roundtrip() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("rows.csv");
    let script = format!(
        "$rows = @([pscustomobject]@{{ Name = 'a,b'; N = 1 }}, [pscustomobject]@{{ Name = 'c'; N = 2 }}); \
         $rows | Export-Csv -LiteralPath '{}' -NoTypeInformation; \
         $back = Import-Csv -LiteralPath '{}'; \
         ($back | ForEach-Object {{ \"$($_.Name)=$($_.N)\" }}) -join '|'",
        file.display(),
        file.display()
    );
    let (code, stdout, stderr) = run_pwsh(&script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "a,b=1|c=2");
    let raw = fs::read_to_string(&file).unwrap();
    assert!(raw.contains("Name"), "csv: {raw}");
}

#[test]
fn session_alias_overrides_and_remove_hides_builtin() {
    let (code, stdout, stderr) = run_pwsh(
        "Set-Alias greet Write-Output; greet hello-alias; (Get-Alias greet).Definition; \
         New-Alias greet2 Write-Output -PassThru | ForEach-Object { $_.Name }",
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(
        lines,
        ["hello-alias", "Write-Output", "greet2"],
        "stdout: {stdout}"
    );

    let (code, stdout, stderr) =
        run_pwsh("New-Alias greet Write-Output; New-Alias greet Write-Output; 'after'");
    assert!(
        stderr.to_ascii_lowercase().contains("already exists"),
        "stderr: {stderr} stdout: {stdout} code: {code}"
    );

    let (code, _stdout, stderr) = run_pwsh("Remove-Alias gal; gal");
    assert_ne!(code, 0, "removed builtin alias should fail preflight");
    assert!(
        stderr.to_ascii_lowercase().contains("gal")
            || stderr.to_ascii_lowercase().contains("unknown"),
        "stderr: {stderr}"
    );
}

#[test]
fn random_json_timespan_tempfile_and_convert_path() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("note.txt");
    fs::write(&file, "x").unwrap();
    let script = format!(
        "$a = Get-Random -SetSeed 42 -Minimum 0 -Maximum 50; \
         $b = Get-Random -Minimum 0 -Maximum 50; \
         $pick = Get-Random -InputObject @(10, 20, 30) -SetSeed 3; \
         $all = ((1..4 | Get-Random -Count 4 | Sort-Object) -join ','); \
         $ts = New-TimeSpan -Days 1 -Hours 2 -Minutes 3 -Seconds 4; \
         $tmpf = New-TemporaryFile; \
         $jsonOk = Test-Json '{{\"a\":1}}'; \
         $jsonBad = Test-Json '{{'; \
         $conv = Convert-Path -LiteralPath '{}'; \
         $res = (Resolve-Path -LiteralPath '{}').Path; \
         \"RAND=$a,$b|PICK=$pick|ALL=$all|TS=$($ts.ToString())|H=$($ts.Hours)|S=$($ts.Seconds)|TMP=$($tmpf.Name)|EXISTS=$(Test-Path -LiteralPath $tmpf.FullName)|JSON=$jsonOk,$jsonBad|PATH=$($conv -eq $res)\"; \
         Remove-Item -LiteralPath $tmpf.FullName -Force",
        file.display(),
        file.display()
    );
    let (code, stdout, stderr) = run_pwsh(&script);
    assert_eq!(code, 0, "stderr: {stderr}\nstdout: {stdout}");
    assert!(stdout.contains("TS=1.02:03:04|H=2|S=4"), "stdout: {stdout}");
    assert!(stdout.contains("ALL=1,2,3,4"), "stdout: {stdout}");
    assert!(stdout.contains("JSON=True,False"), "stdout: {stdout}");
    assert!(stdout.contains("PATH=True"), "stdout: {stdout}");
    assert!(stdout.contains("EXISTS=True"), "stdout: {stdout}");
    assert!(stdout.contains("TMP=tmp"), "stdout: {stdout}");

    let (code2, stdout2, stderr2) = run_pwsh(
        "$a = Get-Random -SetSeed 42 -Minimum 0 -Maximum 50; $b = Get-Random -Minimum 0 -Maximum 50; \"$a,$b\"",
    );
    assert_eq!(code2, 0, "stderr: {stderr2}");
    let first = stdout
        .split("|")
        .next()
        .unwrap()
        .trim_start_matches("RAND=");
    assert_eq!(stdout2.trim(), first, "seeded random drifted");
}

#[test]
fn wait_process_on_short_lived_cmd() {
    let (code, stdout, stderr) = run_pwsh(
        "$p = Start-Process -FilePath cmd.exe -ArgumentList '/d','/c','exit 0' -PassThru -WindowStyle Hidden; \
         Wait-Process -Id $p.Id -Timeout 15; \"WAITED=$($p.Id)\"",
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("WAITED="), "stdout: {stdout}");
}

#[test]
fn timespan_and_test_json_match_official_pwsh() {
    let script = "$ts = New-TimeSpan -Days 1 -Hours 2 -Minutes 3 -Seconds 4; \
                  $bad = Test-Json '{'; $ok = Test-Json '{\"a\":1}'; \
                  \"TS=$($ts.ToString())|DAYS=$($ts.Days)|JSON=$ok,$bad\"";
    let Some((ocode, oout, oerr)) = run_official(script) else {
        return;
    };
    assert_eq!(ocode, 0, "official stderr: {oerr}");
    let (code, stdout, stderr) = run_pwsh(script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), oout.trim(), "official stderr: {oerr}");
}
