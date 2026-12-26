use std::env;
use std::path::{Path, PathBuf};

use crate::platform;

/// Known applets packaged in Microsoft's multi-call `coreutils.exe`
/// (from `microsoft/coreutils` Cargo.toml).
const COREUTILS_APPLETS: &[&str] = &[
    "arch",
    "b2sum",
    "base32",
    "base64",
    "basename",
    "basenc",
    "cat",
    "cksum",
    "comm",
    "coreutils-manager",
    "cp",
    "csplit",
    "cut",
    "date",
    "df",
    "dirname",
    "du",
    "echo",
    "env",
    "expr",
    "factor",
    "false",
    "find",
    "fmt",
    "fold",
    "grep",
    "head",
    "hostname",
    "join",
    "link",
    "ln",
    "ls",
    "md5sum",
    "mkdir",
    "mktemp",
    "mv",
    "nl",
    "nproc",
    "numfmt",
    "od",
    "paste",
    "pathchk",
    "pr",
    "printenv",
    "printf",
    "ptx",
    "pwd",
    "readlink",
    "realpath",
    "rm",
    "rmdir",
    "seq",
    "sha1sum",
    "sha224sum",
    "sha256sum",
    "sha384sum",
    "sha512sum",
    "shuf",
    "sleep",
    "sort",
    "split",
    "stat",
    "sum",
    "tac",
    "tail",
    "tee",
    "touch",
    "tr",
    "true",
    "truncate",
    "tsort",
    "unexpand",
    "uniq",
    "unlink",
    "uptime",
    "wc",
    "xargs",
    "yes",
];

#[derive(Debug, Clone)]
pub struct CoreutilsMatch {
    pub binary: PathBuf,
    /// `Some(applet)` when invoking `coreutils.exe <applet> ...`; `None` when user directly invoked `coreutils ...`.
    pub applet: Option<String>,
}

/// Lazy locator for `microsoft/coreutils` multi-call binary (`coreutils.exe`).
/// Zero cost until an unknown command is actually looked up.
#[derive(Debug, Default)]
pub struct CoreutilsBridge {
    searched: bool,
    binary: Option<PathBuf>,
}

impl CoreutilsBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_enabled() -> bool {
        match env::var("PS_COREUTILS") {
            Ok(v) => !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off"),
            Err(_) => true,
        }
    }

    /// Resolve a command name against `coreutils.exe` without touching the filesystem
    /// unless the name is actually a known applet or `"coreutils"`.
    pub fn resolve(&mut self, cmd_name: &str, cwd: &Path) -> Option<CoreutilsMatch> {
        if !Self::is_enabled() {
            return None;
        }
        // Only match bare command names (no path separators).
        if cmd_name.contains('\\') || cmd_name.contains('/') || cmd_name.contains(':') {
            return None;
        }

        let lower = cmd_name.to_ascii_lowercase();
        let stripped = lower.strip_suffix(".exe").unwrap_or(&lower);

        let is_direct = stripped == "coreutils";
        let is_applet = !is_direct && COREUTILS_APPLETS.binary_search(&stripped).is_ok();
        if !is_direct && !is_applet {
            return None;
        }

        let bin = self.locate_binary(cwd)?;
        Some(CoreutilsMatch {
            binary: bin,
            applet: if is_direct {
                None
            } else {
                Some(stripped.to_string())
            },
        })
    }

    fn locate_binary(&mut self, cwd: &Path) -> Option<PathBuf> {
        if self.searched {
            return self.binary.clone();
        }
        self.searched = true;

        // 1. Explicit env override `PS_COREUTILS_BIN`
        if let Ok(custom) = env::var("PS_COREUTILS_BIN") {
            let p = PathBuf::from(custom.trim());
            if p.is_file() {
                self.binary = Some(p.clone());
                return Some(p);
            }
        }

        let exe_name = if cfg!(windows) {
            "coreutils.exe"
        } else {
            "coreutils"
        };

        // 2. Sibling next to current `pwsh-rs.exe`
        if let Ok(cur_exe) = env::current_exe() {
            if let Some(dir) = cur_exe.parent() {
                let sibling = dir.join(exe_name);
                if sibling.is_file() {
                    self.binary = Some(sibling.clone());
                    return Some(sibling);
                }
            }
        }

        // 3. System PATH
        if let Some(found) = platform::resolve_executable(exe_name, cwd) {
            self.binary = Some(found.clone());
            return Some(found);
        }

        // 4. Development workspace sibling (`<root>/coreutils/target/{release,debug}/coreutils.exe`)
        if let Ok(cur_exe) = env::current_exe() {
            let mut ancestor = cur_exe.parent();
            for _ in 0..5 {
                let Some(dir) = ancestor else { break };
                for profile in ["release", "debug"] {
                    let cand = dir
                        .join("coreutils")
                        .join("target")
                        .join(profile)
                        .join(exe_name);
                    if cand.is_file() {
                        self.binary = Some(cand.clone());
                        return Some(cand);
                    }
                }
                ancestor = dir.parent();
            }
        }

        None
    }
}
