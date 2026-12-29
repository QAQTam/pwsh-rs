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
        .env("NO_COLOR", "1")
        .output()
        .expect("failed to run pwsh-rs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn xml_cast_matches_and_myinvocation() {
    let (code, stdout, stderr) = run_pwsh(
        "$x = [xml]'<root><item id=\"9\">hello</item><item id=\"8\">world</item></root>'; \
         if ('abc123' -match '(\\d+)') { $m = $Matches[1] } else { $m = 'NO' }; \
         function Demo { $MyInvocation.MyCommand.Name }; \
         \"XML=$($x.root.item[0].InnerText)|ID=$($x.root.item[0].id)|ATTR=$($x.root.item[0].GetAttribute('id'))|MATCH=$m|FN=$(Demo)\"",
    );
    assert_eq!(code, 0, "stderr: {stderr}\nstdout: {stdout}");
    assert!(
        stdout.contains("XML=hello|ID=9|ATTR=9|MATCH=123|FN=Demo"),
        "stdout: {stdout}"
    );
}

#[test]
fn get_childitem_attributes_and_hidden() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("sub");
    fs::create_dir(&dir).unwrap();
    let visible = tmp.path().join("visible.txt");
    let hidden = tmp.path().join("hidden.txt");
    fs::write(&visible, "v").unwrap();
    fs::write(&hidden, "h").unwrap();
    #[cfg(windows)]
    set_hidden(&hidden);

    let script = format!(
        "Set-Location '{}'; \
         $dirs = @(Get-ChildItem -Attributes Directory | ForEach-Object {{ $_.Name }}) -join ','; \
         $files = @(Get-ChildItem -Attributes '!Directory' | ForEach-Object {{ $_.Name }}) -join ','; \
         $hid = @(Get-ChildItem -Hidden -Name) -join ','; \
         \"DIRS=$dirs|FILES=$files|HID=$hid\"",
        tmp.path().display()
    );
    let (code, stdout, stderr) = run_pwsh(&script);
    assert_eq!(code, 0, "stderr: {stderr}\nstdout: {stdout}");
    assert!(stdout.contains("DIRS=sub"), "stdout: {stdout}");
    let files = stdout
        .split("FILES=")
        .nth(1)
        .unwrap_or("")
        .split("|HID=")
        .next()
        .unwrap_or("");
    assert!(files.contains("visible.txt"), "stdout: {stdout}");
    assert!(!files.split(',').any(|n| n == "sub"), "stdout: {stdout}");
    #[cfg(windows)]
    assert!(stdout.contains("HID=hidden.txt"), "stdout: {stdout}");
}

#[cfg(windows)]
fn set_hidden(path: &std::path::Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let ok = unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
    assert_ne!(ok, 0, "SetFileAttributesW failed");
}

#[cfg(windows)]
#[test]
fn registry_env_write_and_service_and_cim() {
    let key = "HKCU:\\Software\\pwsh-rs-compat-test";
    let script = format!(
        "$p = '{key}'; \
         New-Item -Path $p | Out-Null; \
         Set-ItemProperty -Path $p -Name Alpha -Value hello -Type String; \
         Set-ItemProperty -Path $p -Name Beta -Value 7 -Type DWord; \
         New-ItemProperty -Path $p -Name Gamma -Value extra -PropertyType String | Out-Null; \
         $obj = Get-ItemProperty -Path $p; \
         Remove-ItemProperty -Path $p -Name Gamma; \
         $after = Get-ItemProperty -Path $p; \
         Remove-Item -Path $p; \
         Set-Item -Path Env:PWSH_RS_COMPAT_PROBE -Value 'from-set-item'; \
         $svc = Get-Service -Name EventLog; \
         $disk = Get-CimInstance Win32_LogicalDisk | Select-Object -First 1; \
         $cpu = Get-CimInstance Win32_Processor | Select-Object -First 1; \
         $net = @(Get-CimInstance Win32_NetworkAdapterConfiguration).Count; \
         $wmi = Get-CimInstance Win32_Service -Filter \"Name='EventLog'\"; \
         \"A=$($obj.Alpha)|B=$($obj.Beta)|G=$($after.Gamma)|ENV=$env:PWSH_RS_COMPAT_PROBE|SVC=$($svc.Name)|ST=$($svc.Status)|DISK=$($disk.DeviceID)|CPU=$($cpu.NumberOfLogicalProcessors)|NET=$net|WMI=$($wmi.Name)\""
    );
    let (code, stdout, stderr) = run_pwsh(&script);
    assert_eq!(code, 0, "stderr: {stderr}\nstdout: {stdout}");
    assert!(
        stdout.contains("A=hello|B=7|G=|ENV=from-set-item|SVC=EventLog|"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("DISK="), "stdout: {stdout}");
    assert!(
        stdout.contains("WMI=EventLog"),
        "stdout: {stdout}\nstderr: {stderr}"
    );
    let (bad, _, bad_err) = run_pwsh("Start-Service -Name 'pwsh-rs-no-such-service'");
    assert_ne!(bad, 0, "missing service should fail");
    assert!(
        bad_err
            .to_ascii_lowercase()
            .contains("pwsh-rs-no-such-service")
            || bad_err.to_ascii_lowercase().contains("cannot find"),
        "stderr: {bad_err}"
    );
}

#[test]
fn service_table_uses_official_column_widths() {
    let (code, stdout, stderr) = run_pwsh(
        "$o = [PSCustomObject]@{Status='Running'; Name='EventLog'; DisplayName='Windows Event Log'; StartType='Automatic'}; \
         $hide = ($o | Format-Table -HideTableHeaders | Out-String).Trim(); \
         $ft = (($o | Format-Table | Out-String).Trim() -replace \"`r`n|`n\", '/'); \
         $long = [PSCustomObject]@{Status='Running'; Name='WinHttpAutoProxySvc'; DisplayName='Short'; StartType='Manual'}; \
         $longHide = ($long | Format-Table -HideTableHeaders | Out-String).Trim(); \
         \"HIDE=$hide|FT=$ft|LONG=$longHide\"",
    );
    assert_eq!(code, 0, "stderr: {stderr}\nstdout: {stdout}");
    let hide = "Running  EventLog           Windows Event Log";
    let ft = "Status   Name               DisplayName/------   ----               -----------/Running  EventLog           Windows Event Log";
    let long = "Running  WinHttpAutoProxyS\u{2026} Short";
    assert!(
        stdout.contains(&format!("HIDE={hide}|FT={ft}|LONG={long}")),
        "stdout: {stdout}"
    );
}

#[cfg(windows)]
#[test]
fn service_relations_and_cpu_match_official() {
    let script = "$s = Get-Service -Name EventLog; \
         $w = Get-Service -Name Wecsvc; \
         $d = Get-Service -Name Dnscache; \
         $l = Get-Service -Name LanmanWorkstation; \
         $p = Get-Service -Name Spooler; \
         $hide = ($s | Format-Table -HideTableHeaders | Out-String).Trim(); \
         $dep = (@($s.DependentServices) | ForEach-Object { $_.Name } | Sort-Object) -join ','; \
         $on = (@($w.ServicesDependedOn) | ForEach-Object { $_.Name } | Sort-Object) -join ','; \
         $dns = (@($d.ServicesDependedOn) | ForEach-Object { $_.Name } | Sort-Object) -join ','; \
         $lan = (@($l.ServicesDependedOn) | ForEach-Object { $_.Name } | Sort-Object) -join ','; \
         $sp = (@($p.ServicesDependedOn) | ForEach-Object { $_.Name } | Sort-Object) -join ','; \
         $cpu = Get-CimInstance Win32_Processor | Select-Object -First 1 Name, NumberOfLogicalProcessors, MaxClockSpeed; \
         $list = (($cpu | Format-List | Out-String).Trim() -replace \"`r`n|`n\", '/'); \
         \"HIDE=$hide|DEP=$dep|ON=$on|DNS=$dns|LAN=$lan|SP=$sp|BIN=$($s.BinaryPathName)|LIST=$list\"";
    let (code, stdout, stderr) = run_pwsh(script);
    assert_eq!(code, 0, "stderr: {stderr}\nstdout: {stdout}");
    let (ocode, ostdout, ostderr) = run_official(script);
    assert_eq!(ocode, 0, "official stderr: {ostderr}\nstdout: {ostdout}");
    assert_eq!(
        stdout.trim(),
        ostdout.trim(),
        "pwsh-rs:\n{stdout}\nofficial:\n{ostdout}"
    );
}

#[cfg(windows)]
fn run_official(script: &str) -> (i32, String, String) {
    let out = Command::new(r"C:\Program Files\PowerShell\7\pwsh.exe")
        .args(["-NoProfile", "-Command", script])
        .env("PS_FALLBACK", "0")
        .env("PS_LOG", "0")
        .env("PS_LANG", "en")
        .env("NO_COLOR", "1")
        .output()
        .expect("failed to run official pwsh");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}
