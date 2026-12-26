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

#[test]
fn smart_bilingual_routing_gnu_flags_and_shortcuts() {
    let cu = built_coreutils_bin();
    if !cu.is_file() {
        eprintln!(
            "Skipping smart routing test: '{}' not built yet",
            cu.display()
        );
        return;
    }

    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join(".hidden"), "secret\r\n").unwrap();
    std::fs::write(tmp.path().join("notes.txt"), "beta\r\nalpha\r\nbeta\r\n").unwrap();

    // 1. `ls -la` smartly routes to `coreutils ls -la` and lists dotfiles + permissions
    let ls_la = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "ls -la"])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(
        ls_la.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&ls_la.stderr)
    );
    let ls_la_out = String::from_utf8_lossy(&ls_la.stdout);
    assert!(ls_la_out.contains(".hidden"), "stdout:\n{}", ls_la_out);
    assert!(ls_la_out.contains("notes.txt"), "stdout:\n{}", ls_la_out);

    // 2. `ls -Name` stays native PowerShell `Get-ChildItem -Name`
    let ls_ps = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "ls -Name"])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(ls_ps.status.code(), Some(0));
    let ls_ps_out = String::from_utf8_lossy(&ls_ps.stdout);
    assert!(ls_ps_out.contains("notes.txt"), "stdout:\n{}", ls_ps_out);

    // 3. Strict PowerShell Verb-Noun `Get-ChildItem -la` must NOT silently route to coreutils
    let strict_gci = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "Get-ChildItem -la"])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(strict_gci.status.code(), Some(1));
    let strict_err = String::from_utf8_lossy(&strict_gci.stderr);
    assert!(
        strict_err.contains("Get-ChildItem") && strict_err.contains("-la"),
        "stderr:\n{}",
        strict_err
    );
    assert!(!strict_err.contains("PS_FALLBACK=1"));

    // 4. `la` and `ll` convenience shortcuts work out of the box
    let la_out = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "la"])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(la_out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&la_out.stdout).contains(".hidden"));

    // 5. `mkdir -p`, `cp -r`, `rm -rf` work seamlessly via smart routing
    let fs_ops = Command::new(pwsh_rs_bin())
        .args([
            "-NoProfile",
            "-Command",
            "mkdir -p deep/a/b; cp -r deep deep_copy; rm -rf deep; Test-Path deep; Test-Path deep_copy/a/b",
        ])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(
        fs_ops.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&fs_ops.stderr)
    );
    let fs_text = String::from_utf8_lossy(&fs_ops.stdout).replace("\r\n", "\n");
    assert_eq!(fs_text, "False\nTrue\n");

    // 6. `cat -n`, `sort -u`, `echo -n` route cleanly to coreutils
    let cat_n = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "cat -n notes.txt"])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(cat_n.status.code(), Some(0));
    let cat_n_out = String::from_utf8_lossy(&cat_n.stdout);
    assert!(cat_n_out.contains("1\tbeta") || cat_n_out.contains("1  beta"), "stdout: {:?}", cat_n_out);

    let sort_u = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "Get-Content notes.txt | sort -u"])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(sort_u.status.code(), Some(0));
    let sort_u_out = String::from_utf8_lossy(&sort_u.stdout).replace("\r\n", "\n");
    assert_eq!(sort_u_out, "alpha\nbeta\n");

    let echo_n = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "echo -n hello"])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(echo_n.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&echo_n.stdout), "hello");

    // 7. `PS_PREFER_COREUTILS=1` routes bare `ls` to GNU coreutils instead of PowerShell table
    let gnu_ls = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", "ls"])
        .current_dir(tmp.path())
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .env("PS_PREFER_COREUTILS", "1")
        .output()
        .unwrap();
    assert_eq!(gnu_ls.status.code(), Some(0));
    let gnu_ls_out = String::from_utf8_lossy(&gnu_ls.stdout);
    assert!(!gnu_ls_out.contains("LastWriteTime"), "expected GNU ls, got:\n{}", gnu_ls_out);
    assert!(gnu_ls_out.contains("notes.txt"), "stdout:\n{}", gnu_ls_out);
}

#[test]
fn refreshenv_and_login_reload_windows_registry_env() {
    // Deliberately corrupt PATH and add a custom session-only variable;
    // `refreshenv` must restore PATH from Windows Registry while keeping session-only vars.
    let out = Command::new(pwsh_rs_bin())
        .args([
            "-NoProfile",
            "-Command",
            "$env:PATH = 'C:\\BogusOnly'; $env:PWSH_RS_SESSION_ONLY = 'keep_me'; refreshenv; $env:PATH; $env:PWSH_RS_SESSION_ONLY",
        ])
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Refreshed environment variables from Windows Registry")
            || stdout.contains("已从 Windows 注册表刷新环境变量"),
        "stdout:\n{}",
        stdout
    );
    assert!(
        stdout.to_ascii_lowercase().contains("system32"),
        "expected restored Windows System32 in PATH:\n{}",
        stdout
    );
    assert!(
        stdout.contains("keep_me"),
        "expected session-only env var preserved:\n{}",
        stdout
    );

    // `-Login` / `-l` refreshes from Registry at startup without printing noise
    let login_out = Command::new(pwsh_rs_bin())
        .args(["-l", "-NoProfile", "-Command", "$env:PATH"])
        .env("PATH", r"C:\BogusOnly")
        .env("PS_LOG", "0")
        .env("PS_FALLBACK", "0")
        .output()
        .unwrap();
    assert_eq!(
        login_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&login_out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&login_out.stdout)
            .to_ascii_lowercase()
            .contains("system32"),
        "expected -l to reload System32 into PATH:\n{}",
        String::from_utf8_lossy(&login_out.stdout)
    );
}
