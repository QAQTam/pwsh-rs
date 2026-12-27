use std::fs;
use std::path::PathBuf;
use std::process::Command;

use pwsh_rs::parser::{ParseOutcome, parse_script};
use tempfile::TempDir;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn run_ps(cmd: &str) -> (i32, String, String) {
    let out = Command::new(bin())
        .env("PWSH_RS_NO_FALLBACK", "1")
        .env("PS_LOG", "0")
        .args(["-NoProfile", "-NonInteractive", "-Command", cmd])
        .output()
        .expect("failed running pwsh-rs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn run_official_pwsh(cmd: &str) -> (i32, String, String) {
    let out = Command::new("pwsh")
        .args(["-NoProfile", "-NonInteractive", "-Command", cmd])
        .output()
        .expect("failed running official pwsh");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn build_release_ps1_parses_cleanly() {
    let src = include_str!("../build-release.ps1");
    match parse_script(src) {
        ParseOutcome::Ast(ast) => assert!(!ast.statements.is_empty()),
        ParseOutcome::Fallback(reason) => panic!("build-release.ps1 failed to parse: {reason}"),
    }
}

#[test]
fn regex_match_index_and_group_index_use_utf16_units() {
    let script = r#"
$m = [regex]::Match("😀a(😀)b", "a\(😀\)(b)")
$cb = "😀a😀b" -replace "b", { "$($_.Index),$($_.Length),$($_.Groups[0].Index)" }
"$($m.Index)|$($m.Length)|$($m.Groups[1].Index)|$($m.Groups[1].Length)|$cb"
"#;
    let (code, stdout, stderr) = run_ps(script);
    assert_eq!(code, 0, "stderr: {stderr}");
    let (oc, oout, oerr) = run_official_pwsh(script);
    assert_eq!(oc, 0, "official stderr: {oerr}");
    assert_eq!(stdout.trim(), oout.trim());
    assert_eq!(stdout.trim(), "2|6|7|1|😀a😀5,1,5");
}

#[test]
fn variable_scopes_match_official_pwsh() {
    let script = r#"
$private:p = "priv"
$x = "outer"
function f {
    $seen_p = if ($null -eq $p) { "NULL" } else { $p }
    $seen_x = $x
    $x += "_inner"
    $local:l = "loc"
    $script:s = "scr"
    $global:g = "glb"
    "$seen_p|$seen_x|$x|$l"
}
$r = f
$p2 = "start"
$private:p2 = "p2"
$p2 = "p2_updated"
function g2 { if ($null -eq $p2) { "NULL" } else { $p2 } }
$private:p3 = "p3"
$p3 = "p3_updated"
function g3 { if ($null -eq $p3) { "NULL" } else { $p3 } }
$braced = "${global:g}:${script:s}:${private:p}:${private:p2}"
[int]$global:cnt = "41"
& { $script:cnt++; ++$global:cnt } | Out-Null
$global:map = @{}
& { $global:map.Add("k", "v") }
"RES=$r|X=$x|L=$($null -eq $l)|S=$s|G=$g|P=$p|G2=$(g2)|P2=$p2|G3=$(g3)|P3=$p3|B=$braced|CNT=$cnt|K=$($map['k'])"
"#;
    let (code, stdout, stderr) = run_ps(script);
    assert_eq!(code, 0, "stderr: {stderr}");
    let (oc, oout, oerr) = run_official_pwsh(script);
    assert_eq!(oc, 0, "official stderr: {oerr}");
    assert_eq!(stdout.trim(), oout.trim());
}

#[test]
fn script_scope_isolates_child_ps1_but_shares_dot_source_and_global() {
    let tmp = TempDir::new().unwrap();
    let child = tmp.path().join("child.ps1");
    fs::write(
        &child,
        r#"
$before = if ($null -eq $s) { "NULL" } else { $s }
$script:s = "from_child"
$global:g = "from_child_global"
"$before|$script:s"
"#,
    )
    .unwrap();

    let driver = format!(
        r#"
$script:s = "parent_script"
$global:g = "parent_global"
$c1 = & '{p}'
$after1 = "$script:s|$global:g"
$c2 = . '{p}'
$after2 = "$script:s|$global:g"
"$c1 => $after1 => $c2 => $after2"
"#,
        p = child.to_string_lossy().replace('\'', "''")
    );

    let (code, stdout, stderr) = run_ps(&driver);
    assert_eq!(code, 0, "stderr: {stderr}");
    let (oc, oout, oerr) = run_official_pwsh(&driver);
    assert_eq!(oc, 0, "official stderr: {oerr}");
    assert_eq!(stdout.trim(), oout.trim());
}

#[test]
fn variable_cmdlets_respect_scope_parameter() {
    let script = r#"
$global:gx = "orig"
function test-vars {
    Set-Variable -Name gx -Value "child_global" -Scope Global
    Set-Variable -Name lx -Value "local_only" -Scope Local
    Set-Variable -Name px -Value "secret" -Scope Private
    $v1 = Get-Variable -Name gx -ValueOnly -Scope Global
    $v2 = Get-Variable -Name px -ValueOnly -Scope Private
    $v3 = & { if ($null -eq (Get-Variable -Name px -ValueOnly -ErrorAction SilentlyContinue)) { "HIDDEN" } else { "LEAK" } }
    $v4 = Get-Variable -Name lx -ValueOnly -Scope 1 -ErrorAction SilentlyContinue
    Remove-Variable -Name lx -Scope Local
    "$v1|$v2|$v3|$($null -eq $v4)|$($null -eq $lx)"
}
$res = test-vars
Clear-Variable -Name gx -Scope Global
"$res|AFTER=$gx"
"#;
    let (code, stdout, stderr) = run_ps(script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "child_global|secret|HIDDEN|True|True|AFTER=");
}
