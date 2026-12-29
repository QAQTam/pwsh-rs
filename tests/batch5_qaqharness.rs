use std::path::PathBuf;
use std::process::Command;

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
fn set_strictmode_and_console_streams() {
    let (code, stdout, stderr) = run_pwsh(
        "Set-StrictMode -Version Latest; \
         Set-StrictMode -Off; \
         [Console]::Out.Write('hello-'); \
         [Console]::Out.WriteLine('out-{0}', 123); \
         [Console]::Error.Write('err-'); \
         [Console]::Error.WriteLine('line-{0}', 456)",
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.replace("\r\n", "\n"), "hello-out-123\n");
    assert_eq!(stderr.replace("\r\n", "\n"), "err-line-456\n");
}

#[cfg(windows)]
#[test]
fn start_process_passthru_live_hasexited_and_exitcode() {
    let bin = pwsh_rs_bin();
    let script = format!(
        "$p = Start-Process -FilePath '{}' -ArgumentList @('-NoProfile', '-Command', 'Start-Sleep -Milliseconds 350; exit 42') -WindowStyle Hidden -PassThru; \
         $before = $p.HasExited; \
         $deadline = (Get-Date).AddSeconds(10); \
         while (-not $p.HasExited -and (Get-Date) -lt $deadline) {{ Start-Sleep -Milliseconds 50 }}; \
         \"$before|$($p.HasExited)|$($p.ExitCode)\"",
        bin.display()
    );
    let (code, stdout, stderr) = run_pwsh(&script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "False|True|42", "stdout: {stdout}");
}

#[test]
fn psboundparameters_colon_switch_deferred_casts_and_uncalled_fn() {
    let (code, stdout, stderr) = run_pwsh(
        "function Uncalled-Win32 { \
             if (-not ('FakeBroadcast' -as [type])) { Add-Type -MemberDefinition 'int x;' -Name FakeBroadcast -Namespace Win32 | Out-Null } \
             $r = [UIntPtr]::Zero; \
             [void][Win32.FakeBroadcast]::SendMessageTimeout([IntPtr]0xffff, 0x001A, [UIntPtr]::Zero, 'Environment', 2, 2000, [ref]$r) \
         } \
         function Test-Params { \
             param([string]$A = 'defA', [string]$B = 'defB', [switch]$ReadOnly) \
             \"$($PSBoundParameters.ContainsKey('A'))|$($PSBoundParameters.ContainsKey('B'))|$($PSBoundParameters.ContainsKey('ReadOnly'))|$ReadOnly\" \
         } \
         $flagT = $true; $flagF = $false; \
         (Test-Params -A 'hi' -ReadOnly:$flagT); \
         (Test-Params -ReadOnly:$flagF); \
         \"$([IntPtr]0xffff)|$([UIntPtr]7)\"",
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec!["True|False|True|True", "False|False|True|False", "65535|7"]
    );
}

#[cfg(windows)]
#[test]
fn environment_two_arg_get_and_psdrive_and_cim() {
    let (code, stdout, stderr) = run_pwsh(
        "$mp = [Environment]::GetEnvironmentVariable('Path', 'Machine'); \
         $os = Get-CimInstance Win32_OperatingSystem; \
         $cs = Get-CimInstance Win32_ComputerSystem; \
         $self = Get-CimInstance Win32_Process -Filter \"ProcessId = $([Environment]::ProcessId)\"; \
         $c = Get-PSDrive -PSProvider FileSystem | Where-Object { $_.Name -eq 'C' }; \
         \"$([bool]$mp)|$($os.TotalVisibleMemorySize -gt 0)|$($os.FreePhysicalMemory -gt 0)|$($cs.NumberOfLogicalProcessors -gt 0)|$($self.ProcessId -eq [Environment]::ProcessId)|$($self.CommandLine.Length -gt 0)|$($c.Free -gt 0)|$($c.Used -gt 0)\"",
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(
        stdout.trim(),
        "True|True|True|True|True|True|True|True",
        "stdout: {stdout}"
    );
}

#[cfg(windows)]
#[test]
fn raw_bytes_string_method_trim() {
    let (code, stdout, stderr) = run_pwsh("(& cmd /c echo hello-trim).Trim()");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "hello-trim");
}

#[cfg(windows)]
#[test]
fn harness_env_probe_cim_and_psdrive_format_and_select() {
    let (code, stdout, stderr) = run_pwsh(
        "$drive = $env:SystemDrive.TrimEnd(':'); \
         $os = Get-CimInstance Win32_OperatingSystem; \
         $cs = Get-CimInstance Win32_ComputerSystem; \
         $d = Get-PSDrive $drive; \
         Write-Output ('CPU={0} RAM_TotalGB={1:N1} RAM_FreeGB={2:N1} D_FreeGB={3:N1}' -f $cs.NumberOfLogicalProcessors, ($os.TotalVisibleMemorySize/1MB), ($os.FreePhysicalMemory/1MB), ($d.Free/1GB)); \
         Get-PSDrive $drive | Select-Object Used, Free",
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        stdout.contains("CPU=")
            && stdout.contains("RAM_TotalGB=")
            && stdout.contains("RAM_FreeGB=")
            && stdout.contains("D_FreeGB=")
            && stdout.contains("Used")
            && stdout.contains("Free"),
        "unexpected stdout: {stdout}"
    );
}
