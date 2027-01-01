use std::fs;
use std::net::TcpListener;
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

#[cfg(windows)]
#[test]
fn get_process_by_id_name_wildcard_aliases_and_error_action() {
    // Query self by [Environment]::ProcessId and inspect structured fields via JSON
    let (code, stdout, stderr) =
        run_pwsh("$p = Get-Process -Id ([Environment]::ProcessId); $p | ConvertTo-Json");
    assert_eq!(code, 0, "stderr: {stderr}");
    let v: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("bad json ({e}): {stdout}"));
    assert!(v["Id"].as_i64().unwrap() > 0);
    assert_eq!(
        v["ProcessName"].as_str().unwrap().to_ascii_lowercase(),
        "pwsh-rs"
    );
    assert_eq!(v["Name"].as_str().unwrap().to_ascii_lowercase(), "pwsh-rs");
    assert!(
        v["WS"].as_i64().unwrap() > 0,
        "expected non-zero WorkingSet: {v}"
    );
    assert!(
        v["Threads"].as_i64().unwrap() > 0,
        "expected Threads > 0: {v}"
    );
    let path = v["Path"].as_str().unwrap().to_ascii_lowercase();
    assert!(path.ends_with("pwsh-rs.exe"), "unexpected Path: {path}");

    // ToString matches System.Diagnostics.Process, using our own process name.
    // Official pwsh prints `(pwsh)` because that is the host image name.
    let (code, stdout, stderr) = run_pwsh("(Get-Process -Id $PID).ToString()");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "System.Diagnostics.Process (pwsh-rs)");
    let (code, stdout, stderr) = run_pwsh("'!3!' -replace '3', (Get-Process -Id $PID)");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "!System.Diagnostics.Process (pwsh-rs)!");

    // Aliases ps / gps and .exe suffix tolerance + wildcard
    let (code, stdout, stderr) =
        run_pwsh("((ps pwsh-rs.exe).Count -ge 1) -and ((gps 'pwsh-*').Count -ge 1)");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "True");

    // Non-existent process: error by default, silent with -ea SilentlyContinue
    let (code, _, stderr) = run_pwsh("Get-Process '__definitely_not_a_real_proc_xyz__'");
    assert_ne!(code, 0);
    assert!(stderr.contains("Get-Process"), "stderr: {stderr}");

    let (code, stdout, stderr) =
        run_pwsh("Get-Process '__definitely_not_a_real_proc_xyz__' -ea SilentlyContinue");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.trim().is_empty(), "stdout: {stdout}");
    assert!(stderr.trim().is_empty(), "stderr: {stderr}");

    // Verify Get-Command & Get-Alias registration
    let (code, stdout, stderr) = run_pwsh(
        "(Get-Alias ps, gps, kill, spps, start, saps | Select-Object -ExpandProperty Definition) -join ','",
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(
        stdout.trim(),
        "Get-Process,Get-Process,Stop-Process,Stop-Process,Start-Process,Start-Process"
    );
}

#[cfg(windows)]
#[test]
fn start_process_and_stop_process_lifecycle_and_pipeline() {
    let bin = pwsh_rs_bin();
    let bin_str = bin.to_string_lossy();

    // 1. Spawn hidden background sleeper with -PassThru, verify alive, kill via pipeline
    let script = format!(
        "$p = Start-Process -FilePath '{}' -ArgumentList '-NoProfile -Command \"Start-Sleep 60\"' -WindowStyle Hidden -PassThru; \
         $alive = (Get-Process -Id $p.Id -ea SilentlyContinue).Id; \
         $killed = Get-Process -Id $p.Id | Stop-Process -Force -PassThru; \
         $after = Get-Process -Id $p.Id -ea SilentlyContinue; \
         \"$($p.Id)|$alive|$($killed.Id)|$(if ($null -eq $after) {{ 'GONE' }} else {{ 'ALIVE' }})\"",
        bin_str
    );
    let (code, stdout, stderr) = run_pwsh(&script);
    assert_eq!(code, 0, "stderr: {stderr}");
    let parts: Vec<&str> = stdout.trim().split('|').collect();
    assert_eq!(parts.len(), 4, "unexpected output: {stdout}");
    let spawned_pid: u32 = parts[0].parse().expect("valid pid");
    assert_eq!(
        parts[1], parts[0],
        "process should exist before Stop-Process"
    );
    assert_eq!(
        parts[2], parts[0],
        "Stop-Process -PassThru should return killed process"
    );
    assert_eq!(
        parts[3], "GONE",
        "process should be gone after Stop-Process"
    );
    assert!(!pwsh_rs::proc_guard::is_pid_alive(spawned_pid));

    // 2. Start-Process -Wait -WorkingDirectory -RedirectStandardOutput -PassThru
    let tmp = TempDir::new().unwrap();
    let out_file = tmp.path().join("child_out.txt");
    let script2 = format!(
        "$p = Start-Process -FilePath '{}' -ArgumentList @('-NoProfile', '-Command', '(Get-Location).Path; Write-Output hello-from-start') \
         -WorkingDirectory '{}' -RedirectStandardOutput '{}' -WindowStyle Hidden -Wait -PassThru; \
         \"$($p.HasExited)|$($p.ExitCode)\"",
        bin_str,
        tmp.path().display(),
        out_file.display()
    );
    let (code, stdout, stderr) = run_pwsh(&script2);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), "True|0");

    let captured = fs::read_to_string(&out_file).expect("read redirected stdout");
    assert!(
        captured.contains("hello-from-start"),
        "expected marker in redirected output, got: {captured}"
    );
    assert!(
        captured.to_ascii_lowercase().contains(
            &tmp.path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_ascii_lowercase()
        ),
        "expected working directory in output, got: {captured}"
    );
}

#[cfg(windows)]
#[test]
fn get_net_tcp_connection_finds_live_listener_and_joins_process() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral loopback port");
    let port = listener.local_addr().unwrap().port();
    let my_pid = std::process::id();

    // Query exact listening port + state and verify JSON fields
    let script = format!(
        "Get-NetTCPConnection -LocalPort {} -State Listen | ConvertTo-Json",
        port
    );
    let (code, stdout, stderr) = run_pwsh(&script);
    assert_eq!(code, 0, "stderr: {stderr}");
    let v: serde_json::Value =
        serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("bad json ({e}): {stdout}"));
    assert_eq!(v["LocalAddress"].as_str(), Some("127.0.0.1"));
    assert_eq!(v["LocalPort"].as_i64(), Some(port as i64));
    assert_eq!(v["State"].as_str(), Some("Listen"));
    assert_eq!(v["OwningProcess"].as_i64(), Some(my_pid as i64));

    // Classic AI-agent workflow: port -> OwningProcess -> Get-Process
    let join_script = format!(
        "Get-NetTCPConnection -LocalPort {} -State Listen | ForEach-Object {{ (Get-Process -Id $_.OwningProcess).Id }}",
        port
    );
    let (code, stdout, stderr) = run_pwsh(&join_script);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout.trim(), my_pid.to_string());

    drop(listener);

    // Filter with no match: error by default, empty + exit 0 with -ea SilentlyContinue
    let (code, _, stderr) = run_pwsh("Get-NetTCPConnection -LocalPort 1 -OwningProcess 999999");
    assert_ne!(code, 0);
    assert!(stderr.contains("Get-NetTCPConnection"), "stderr: {stderr}");

    let (code, stdout, stderr) =
        run_pwsh("Get-NetTCPConnection -LocalPort 1 -OwningProcess 999999 -ea SilentlyContinue");
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(stdout.trim().is_empty());
    assert!(stderr.trim().is_empty());
}
