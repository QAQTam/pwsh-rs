use std::collections::HashMap;
use std::env;
use std::io;
use std::process::{Command, Stdio};

/// Transparently delegate execution to the system's real `pwsh` executable,
/// preserving arguments, working directory, environment variables, stdio, and exit code.
pub fn run_fallback(raw_args: &[String]) -> io::Result<i32> {
    run_fallback_with_env(raw_args, None, None)
}

pub fn run_fallback_with_env(
    raw_args: &[String],
    cwd: Option<&std::path::Path>,
    extra_env: Option<&HashMap<String, Option<String>>>,
) -> io::Result<i32> {
    let pwsh_bin = env::var("PWSH_RS_FALLBACK_BIN").unwrap_or_else(|_| "pwsh".into());
    let mut cmd = Command::new(pwsh_bin);
    cmd.args(raw_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());

    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }

    if let Some(env_overrides) = extra_env {
        for (k, v) in env_overrides {
            match v {
                Some(val) => {
                    cmd.env(k, val);
                }
                None => {
                    cmd.env_remove(k);
                }
            }
        }
    }

    let mut child = cmd.spawn()?;
    let _job = crate::proc_guard::ChildJobGuard::attach(&child);
    let status = child.wait()?;
    Ok(status.code().unwrap_or(1))
}
