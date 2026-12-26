use std::path::PathBuf;
use std::process::Command;

use tempfile::TempDir;

fn pwsh_rs_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn built_coreutils_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("coreutils")
        .join("target")
        .join("release")
        .join(if cfg!(windows) {
            "coreutils.exe"
        } else {
            "coreutils"
        })
}

#[test]
fn coreutils_hybrid_powershell_and_gnu_pipelines() {
    let cu = built_coreutils_bin();
    if !cu.is_file() {
        eprintln!(
            "Skipping coreutils integration test: '{}' not built yet",
            cu.display()
        );
        return;
    }

    let tmp = TempDir::new().unwrap();
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    std::fs::write(tmp.path().join("src/main.rs"), "fn main() {}\r\n").unwrap();
    std::fs::write(tmp.path().join("src/lib.rs"), "pub fn hi() {}\r\n").unwrap();
    std::fs::write(tmp.path().join("notes.txt"), "alpha,10\r\nbeta,20\r\nbeta,20\r\ngamma,30\r\n")
        .unwrap();

    // 1. Direct `coreutils --version` works automatically via sibling discovery
    let ver = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "coreutils --version"])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(ver.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&ver.stdout).contains("coreutils"),
        "stdout: {:?}",
        String::from_utf8_lossy(&ver.stdout)
    );

    // 2. Hybrid pipeline: PowerShell `Get-ChildItem` -> GNU `grep` -> GNU `wc -l`
    let hybrid1 = Command::new(pwsh_rs_bin())
        .args([
            "-NoProfile",
            "-Command",
            "Get-ChildItem -Recurse -File -Name | grep '\\.rs$' | wc -l",
        ])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(
        hybrid1.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&hybrid1.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&hybrid1.stdout).trim(), "2");

    // 3. Hybrid pipeline: PowerShell `Get-Content` -> GNU `cut` -> GNU `uniq` -> GNU `head -n 2`
    let hybrid2 = Command::new(pwsh_rs_bin())
        .args([
            "-NoProfile",
            "-Command",
            "Get-Content notes.txt | cut -d ',' -f 1 | uniq | head -n 2",
        ])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(
        hybrid2.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&hybrid2.stderr)
    );
    let out2 = String::from_utf8_lossy(&hybrid2.stdout).replace("\r\n", "\n");
    assert_eq!(out2, "alpha\nbeta\n");

    // 4. GNU `seq` -> PowerShell `Where-Object` -> PowerShell `Measure-Object -Sum`
    let hybrid3 = Command::new(pwsh_rs_bin())
        .args([
            "-NoProfile",
            "-Command",
            "(seq 1 5 | Where-Object { [int]$_ -ge 3 } | Measure-Object -Sum).Sum",
        ])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(
        hybrid3.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&hybrid3.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&hybrid3.stdout).trim(), "12");

    // 5. `PS_COREUTILS=0` cleanly disables the bridge (strict native mode rejects `wc`)
    let disabled = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "wc -l notes.txt"])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .env("PS_COREUTILS", "0")
        .output()
        .unwrap();
    assert_eq!(disabled.status.code(), Some(1));
}
