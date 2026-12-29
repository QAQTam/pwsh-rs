use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;

use tempfile::TempDir;

fn pwsh_rs_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn run_pwsh(script: &str) -> (i32, String, String) {
    run_pwsh_env(script, &[])
}

fn run_pwsh_env(script: &str, envs: &[(&str, &str)]) -> (i32, String, String) {
    let mut cmd = Command::new(pwsh_rs_bin());
    cmd.args(["-NoProfile", "-Command", script])
        .env("PS_FALLBACK", "0")
        .env("PS_LOG", "0")
        .env("PS_LANG", "en");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("failed to run pwsh-rs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn format_table_format_list_and_get_member() {
    let (code, stdout, stderr) = run_pwsh(
        "$objs = @([PSCustomObject]@{Name='alpha'; Val=10}, [PSCustomObject]@{Name='beta'; Val=20}); \
         $t = ($objs | Format-Table -AutoSize Name, @{Name='Double'; Expression={$_.Val * 2}} | Out-String); \
         $l = ($objs[0] | Format-List * | Out-String); \
         $m = (($objs[0] | Get-Member -MemberType NoteProperty).Name -join ','); \
         \"HAS_HEADER=$($t.Contains('Double'))|HAS_40=$($t.Contains('40'))|HAS_LIST=$($l.Contains('alpha'))|MEMBERS=$m\"",
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(
        stdout.trim(),
        "HAS_HEADER=True|HAS_40=True|HAS_LIST=True|MEMBERS=Name,Val"
    );
}

#[test]
fn write_host_warning_error_and_out_file() {
    let tmp = TempDir::new().unwrap();
    let out_file = tmp.path().join("report.txt");

    let (code, stdout, stderr) = run_pwsh(&format!(
        "function Get-Val {{ Write-Host 'SIDE_HOST' -ForegroundColor Green; Write-Warning 'SIDE_WARN'; return 'REAL_VAL' }}; \
         $v = Get-Val; \
         $v | Out-File -FilePath '{}' -Encoding utf8; \
         'LINE2' | Out-File '{}' -Append; \
         \"CAPTURED=$v|FILE=$((Get-Content '{}') -join ',')\"",
        out_file.display(),
        out_file.display(),
        out_file.display()
    ));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.contains("SIDE_HOST"), "stdout: {stdout}");
    assert!(
        stdout.contains("CAPTURED=REAL_VAL|FILE=REAL_VAL,LINE2"),
        "stdout: {stdout}"
    );
    assert!(stderr.contains("WARNING: SIDE_WARN"), "stderr: {stderr}");
}

#[test]
fn compare_object_and_get_unique() {
    let (code, stdout, stderr) = run_pwsh(
        "$d = Compare-Object @('a','b','c') @('b','c','d'); \
         $summary = ($d | ForEach-Object { \"$($_.InputObject):$($_.SideIndicator)\" }) -join ','; \
         $u = (@('x','x','y','y','z') | Get-Unique) -join ','; \
         \"$summary|$u\"",
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "a:<=,d:=>|x,y,z");
}

#[test]
fn variable_cmdlets_and_new_object() {
    let (code, stdout, stderr) = run_pwsh(
        "Set-Variable -Name Foo -Value 123; \
         $a = Get-Variable Foo -ValueOnly; \
         Clear-Variable Foo; \
         $b = ($null -eq (Get-Variable Foo -ValueOnly)); \
         Remove-Variable Foo; \
         $o = New-Object PSObject -Property @{K='hello'; N=7}; \
         $sb = New-Object System.Text.StringBuilder; \
         [void]$sb.Append('ok'); \
         \"$a|$b|$($o.K)-$($o.N)|$($sb.ToString())\"",
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "123|True|hello-7|ok");
}

#[test]
fn env_and_registry_providers_plus_item_property() {
    let (code, stdout, stderr) = run_pwsh(
        "$env:PWSH_RS_PROV_TEST = 'hello_env'; \
         $t1 = Test-Path Env:PWSH_RS_PROV_TEST; \
         $v1 = (Get-Item Env:PWSH_RS_PROV_TEST).Value; \
         $cnt = (Get-ChildItem Env:PWSH_RS_PROV_*).Count; \
         Remove-Item Env:PWSH_RS_PROV_TEST; \
         $t2 = Test-Path Env:PWSH_RS_PROV_TEST; \
         $regOk = Test-Path 'HKCU:\\Environment'; \
         $regProps = Get-ItemProperty 'HKCU:\\Environment'; \
         \"$t1|$v1|$cnt|$t2|$regOk|$($null -ne $regProps.PSPath)\"",
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "True|hello_env|1|False|True|True");
}

#[test]
fn test_net_connection_and_resolve_dns_name() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let (code, stdout, stderr) = run_pwsh(&format!(
        "$r = Test-NetConnection -ComputerName 127.0.0.1 -Port {}; \
         $q = tnc 127.0.0.1 -Port {} -InformationLevel Quiet; \
         $dns = Resolve-DnsName localhost; \
         \"$($r.TcpTestSucceeded)|$q|$($dns.Count -ge 1)\"",
        port, port
    ));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "True|True|True");
    drop(listener);
}

#[test]
fn version_object_error_stack_prefix_flags_and_stealth_mode() {
    let tmp = TempDir::new().unwrap();
    fs::create_dir_all(tmp.path().join("a/b")).unwrap();
    fs::write(tmp.path().join("a/b/deep.txt"), "hi").unwrap();

    // 1. $PSVersionTable.PSVersion.Major + [version] comparison + $Error stack + prefix flags (-Rec, -Dep)
    let (code, stdout, stderr) = run_pwsh(&format!(
        "$maj = $PSVersionTable.PSVersion.Major; \
         $cmp = ([version]'7.10.0' -gt [version]'7.3.0'); \
         $ge = ($PSVersionTable.PSVersion -ge [version]'7.3'); \
         $files = (Get-ChildItem '{}' -Rec -Dep 2 -File).Name -join ','; \
         Get-Content '{}' -ErrorAction SilentlyContinue; \
         $errCnt = $Error.Count; \
         \"$maj|$cmp|$ge|$files|$($errCnt -ge 1)\"",
        tmp.path().display(),
        tmp.path().join("nope.txt").display()
    ));
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "7|True|True|deep.txt|True");

    // 2. PS_STEALTH=1 aligns --version, $PSVersionTable (no Engine), and Get-Command Source
    let (code, stdout, stderr) = run_pwsh_env(
        "\"$($PSVersionTable.ContainsKey('Engine'))|$((Get-Command Get-ChildItem).Source)\"",
        &[("PS_STEALTH", "1")],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "False|Microsoft.PowerShell.Management");

    let ver_out = Command::new(pwsh_rs_bin())
        .arg("--version")
        .env("PS_STEALTH", "1")
        .env("PS_LOG", "0")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&ver_out.stdout).trim(),
        "PowerShell 7.7.0"
    );
}

#[test]
fn cmdlet_binding_psscriptroot_and_if_command_pipeline() {
    let tmp = TempDir::new().unwrap();
    let script_path = tmp.path().join("self_test.ps1");
    fs::write(
        &script_path,
        r#"[CmdletBinding()]
param(
    [switch]$Flag
)
if (Test-Path $PSScriptRoot) {
    Write-Output "ROOT_OK:$Flag:$((Split-Path $PSCommandPath -Leaf))"
}
"#,
    )
    .unwrap();

    let out = Command::new(pwsh_rs_bin())
        .args([
            "-NoProfile",
            "-File",
            script_path.to_str().unwrap(),
            "-Flag",
        ])
        .env("PS_FALLBACK", "0")
        .env("PS_LOG", "0")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "ROOT_OK:True:self_test.ps1"
    );
}
