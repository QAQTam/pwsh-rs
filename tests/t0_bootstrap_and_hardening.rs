use std::path::PathBuf;
use std::process::Command;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn run_ps(cmd: &str) -> (i32, String, String) {
    let out = Command::new(bin())
        .args(["-NoProfile", "-NonInteractive", "-Command", cmd])
        .env("PS_FALLBACK", "0")
        .env("PS_LOG", "0")
        .env("PS_LANG", "en")
        .output()
        .expect("failed running pwsh-rs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn parameter_attributes_enforce_position_alias_mandatory_pipeline_and_validation() {
    let script = r#"
function Invoke-Deploy {
    [CmdletBinding()]
    param(
        [Parameter(Position = 1)]
        [Alias('r')]
        [ValidateRange(1, 5)]
        [int]$Retries = 1,

        [Parameter(Mandatory = $true, Position = 0)]
        [Alias('e')]
        [ValidateSet('dev', 'prod')]
        [ValidateNotNullOrEmpty()]
        [string]$EnvName,

        [Parameter(ValueFromRemainingArguments = $true)]
        $Rest
    )
    "$EnvName|$Retries|$($Rest -join ',')"
}

$r1 = Invoke-Deploy 'prod' 3 'a' 'b'
$r2 = Invoke-Deploy -e dev -r 5
$e1 = try { Invoke-Deploy | Out-Null; 'NO_ERR' } catch [ParameterBindingException] { 'MISSING_MANDATORY' }
$e2 = try { Invoke-Deploy -EnvName staging | Out-Null; 'NO_ERR' } catch [ValidationMetadataException] { 'BAD_SET' }
$e3 = try { Invoke-Deploy -EnvName dev -Retries 9 | Out-Null; 'NO_ERR' } catch [ValidationMetadataException] { 'BAD_RANGE' }
$e4 = try { Invoke-Deploy -EnvName '' | Out-Null; 'NO_ERR' } catch [ValidationMetadataException] { 'EMPTY' }
"$r1;$r2;$e1;$e2;$e3;$e4"
"#;
    let (code, stdout, stderr) = run_ps(script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(
        stdout.trim(),
        "prod|3|a,b;dev|5|;MISSING_MANDATORY;BAD_SET;BAD_RANGE;EMPTY"
    );
}

#[test]
fn value_from_pipeline_binds_per_item_in_process_block() {
    let script = r#"
function Double-Item {
    param(
        [Parameter(Mandatory, ValueFromPipeline)]
        [int]$Num
    )
    process {
        $Num * 2
    }
}
$out = @(1, 2, 3) | Double-Item
$out -join ','
"#;
    let (code, stdout, stderr) = run_ps(script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "2,4,6");
}

#[test]
fn invoke_expression_honors_common_parameters() {
    let script = r#"
$r1 = Invoke-Expression '40 + 2' -OutVariable captured
Invoke-Expression 'Get-Item no_such_file_xyz_t0' -ErrorAction SilentlyContinue -ErrorVariable errOut
$ok_after = $?
"$r1|$($captured -join ',')|$ok_after|$($errOut.Count -ge 1)"
"#;
    let (code, stdout, stderr) = run_ps(script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "42|42|True|True");
}

#[test]
fn clear_host_succeeds_non_interactively() {
    let (code, stdout, stderr) = run_ps("clear; cls; Clear-Host; 'CLEAR_OK'");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "CLEAR_OK");
}

#[cfg(windows)]
#[test]
fn large_bidirectional_native_pipe_does_not_deadlock() {
    // 256 KB+ exceeds standard Win32 anonymous pipe buffers (~4-64 KB);
    // before writing stdin on a scoped thread, parent write_all + wait_with_output could deadlock.
    let script = r#"
$lines = 1..6000 | ForEach-Object { ('x' * 40) + '_' + $_ }
$out = $lines | C:\Windows\System32\sort.exe
$arr = @($out -split "`r?`n" | Where-Object { $_ })
$arr.Count
"#;
    let (code, stdout, stderr) = run_ps(script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "6000");
}
