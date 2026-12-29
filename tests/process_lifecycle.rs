use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;

use pwsh_rs::exec::Executor;
use pwsh_rs::parser::{ParseOutcome, parse_script};
use pwsh_rs::proc_guard::{self, ChildJobGuard};

fn global_interrupt_test_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn pwsh_rs_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn wait_for_pid_file(path: &std::path::Path, timeout: Duration) -> u32 {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Ok(text) = fs::read_to_string(path) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                if pid > 0 {
                    return pid;
                }
            }
        }
        thread::sleep(Duration::from_millis(30));
    }
    panic!("timed out waiting for PID file '{}'", path.display());
}

fn wait_until_dead(pid: u32, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if !proc_guard::is_pid_alive(pid) {
            return true;
        }
        thread::sleep(Duration::from_millis(30));
    }
    !proc_guard::is_pid_alive(pid)
}

#[cfg(windows)]
#[test]
fn job_object_terminates_both_child_and_grandchild_on_ctrl_c_interrupt() {
    let _guard = global_interrupt_test_lock().lock().unwrap();
    proc_guard::clear_interrupted();
    let tmp = TempDir::new().unwrap();
    let child_pid_file = tmp.path().join("child.pid");
    let grandchild_pid_file = tmp.path().join("grandchild.pid");

    // Child spawns grandchild (`pwsh-rs -> child pwsh-rs -> grandchild pwsh-rs sleeping 60s`).
    let grandchild_script = format!(
        "[System.IO.File]::WriteAllText('{}', [Environment]::ProcessId); Start-Sleep 60",
        grandchild_pid_file.display()
    );
    let child_script = format!(
        "[System.IO.File]::WriteAllText('{}', [Environment]::ProcessId); & '{}' -NoProfile -Command \"{}\"",
        child_pid_file.display(),
        pwsh_rs_bin().display(),
        grandchild_script
    );

    let mut child = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", &child_script])
        .env("PS_FALLBACK", "0")
        .env("PS_LOG", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let job = ChildJobGuard::attach(&child);
    assert!(
        job.is_attached(),
        "expected ChildJobGuard to attach to Win32 Job Object"
    );

    let child_pid = wait_for_pid_file(&child_pid_file, Duration::from_secs(10));
    let grandchild_pid = wait_for_pid_file(&grandchild_pid_file, Duration::from_secs(10));

    assert!(
        proc_guard::is_pid_alive(child_pid),
        "child pid {} should be alive before interrupt",
        child_pid
    );
    assert!(
        proc_guard::is_pid_alive(grandchild_pid),
        "grandchild pid {} should be alive before interrupt",
        grandchild_pid
    );

    // Simulate Ctrl+C arriving in REPL: triggers TerminateJobObject on all active jobs
    // WITHOUT killing this host process!
    proc_guard::trigger_interrupt();

    let _ = child.wait();
    drop(job);
    proc_guard::clear_interrupted();

    assert!(
        wait_until_dead(child_pid, Duration::from_secs(5)),
        "child pid {} leaked alive after Ctrl+C interrupt!",
        child_pid
    );
    assert!(
        wait_until_dead(grandchild_pid, Duration::from_secs(5)),
        "grandchild pid {} leaked alive as orphan after Ctrl+C interrupt!",
        grandchild_pid
    );
}

#[cfg(windows)]
#[test]
fn outer_pwsh_rs_hard_kill_cleans_up_grandchild_via_kill_on_job_close() {
    let tmp = TempDir::new().unwrap();
    let grandchild_pid_file = tmp.path().join("orphan_check.pid");
    let grandchild_ps1 = tmp.path().join("grandchild.ps1");

    // Outer pwsh-rs -> middle cmd.exe -> grandchild pwsh-rs sleeping 60s
    let grandchild_code = format!(
        "[System.IO.File]::WriteAllText('{}', [Environment]::ProcessId)\nStart-Sleep 60\n",
        grandchild_pid_file.display()
    );
    fs::write(&grandchild_ps1, &grandchild_code).unwrap();

    let middle_cmd_bat = tmp.path().join("middle.cmd");
    let bat_code = format!(
        "@echo off\r\n\"{}\" -NoProfile -File \"{}\"\r\n",
        pwsh_rs_bin().display(),
        grandchild_ps1.display()
    );
    fs::write(&middle_cmd_bat, &bat_code).unwrap();

    let outer_script = format!("& '{}'", middle_cmd_bat.display());

    let mut outer = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", &outer_script])
        .env("PS_FALLBACK", "0")
        .env("PS_LOG", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let grandchild_pid = wait_for_pid_file(&grandchild_pid_file, Duration::from_secs(10));
    assert!(
        proc_guard::is_pid_alive(grandchild_pid),
        "grandchild pid {} should be alive while outer pwsh-rs runs",
        grandchild_pid
    );

    // Hard-kill outer pwsh-rs (simulating abrupt termination / taskkill / terminal crash).
    // Windows kernel must close outer's Job Object handle and kill the entire subtree!
    outer.kill().unwrap();
    let _ = outer.wait();

    assert!(
        wait_until_dead(grandchild_pid, Duration::from_secs(5)),
        "grandchild pid {} survived outer pwsh-rs crash! JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE failed",
        grandchild_pid
    );
}

#[test]
fn interrupt_cancels_busy_script_and_sleep_while_executor_survives() {
    let _guard = global_interrupt_test_lock().lock().unwrap();
    proc_guard::clear_interrupted();

    // 1. Busy infinite loop interrupted within 500ms, Executor remains usable afterward
    let start = Instant::now();
    let handle = thread::spawn(|| {
        thread::sleep(Duration::from_millis(120));
        proc_guard::trigger_interrupt();
    });

    let mut exec = Executor::new();
    let ParseOutcome::Ast(loop_ast) = parse_script("$x = 0; while ($true) { $x++ }") else {
        panic!("parse failed");
    };
    let outcome = exec.execute_script(&loop_ast);
    handle.join().unwrap();

    assert!(
        start.elapsed() < Duration::from_secs(2),
        "infinite loop took too long to cancel: {:?}",
        start.elapsed()
    );
    assert_eq!(outcome, pwsh_rs::exec::ExecOutcome::Completed(1));

    // Clear interrupt like REPL loop does, verify Executor is healthy and runs next command!
    proc_guard::clear_interrupted();
    let ParseOutcome::Ast(next_ast) = parse_script("1 + 2") else {
        panic!("parse failed");
    };
    assert_eq!(
        exec.execute_script(&next_ast),
        pwsh_rs::exec::ExecOutcome::Completed(0)
    );

    // 2. Start-Sleep 30 interrupted promptly
    let sleep_start = Instant::now();
    let handle2 = thread::spawn(|| {
        thread::sleep(Duration::from_millis(120));
        proc_guard::trigger_interrupt();
    });
    let ParseOutcome::Ast(sleep_ast) = parse_script("Start-Sleep 30") else {
        panic!("parse failed");
    };
    let sleep_outcome = exec.execute_script(&sleep_ast);
    handle2.join().unwrap();
    proc_guard::clear_interrupted();

    assert!(
        sleep_start.elapsed() < Duration::from_secs(2),
        "Start-Sleep 30 took too long to cancel: {:?}",
        sleep_start.elapsed()
    );
    assert_eq!(sleep_outcome, pwsh_rs::exec::ExecOutcome::Completed(1));
}
