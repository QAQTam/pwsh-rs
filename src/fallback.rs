use std::collections::HashMap;
use std::env;
use std::io;
use std::process::{Command, Stdio};

const FALLBACK_DEPTH_ENV: &str = "PWSH_RS_FALLBACK_DEPTH";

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
    let depth = env::var(FALLBACK_DEPTH_ENV)
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0);
    if depth >= 1 {
        return Err(io::Error::other(
            "recursive fallback detected: fallback target resolved back to pwsh-rs (set PWSH_RS_FALLBACK_BIN to the real pwsh.exe)",
        ));
    }

    let pwsh_bin = env::var("PWSH_RS_FALLBACK_BIN").unwrap_or_else(|_| "pwsh".into());
    if let (Ok(self_exe), Ok(target_exe)) = (env::current_exe(), std::fs::canonicalize(&pwsh_bin)) {
        if let Ok(canon_self) = std::fs::canonicalize(self_exe) {
            if canon_self == target_exe {
                return Err(io::Error::other(
                    "recursive fallback detected: PWSH_RS_FALLBACK_BIN points to pwsh-rs itself",
                ));
            }
        }
    }

    let mut cmd = Command::new(pwsh_bin);
    cmd.args(raw_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .env(FALLBACK_DEPTH_ENV, (depth + 1).to_string());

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
