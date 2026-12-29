use std::collections::HashMap;
use std::env;
use std::path::{Path, PathBuf};

use crate::platform;

/// Known applets packaged in Microsoft's multi-call `coreutils.exe`
/// (from `microsoft/coreutils` Cargo.toml). Must remain sorted for binary_search.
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
    /// Leading arguments prepended before user arguments
    /// (e.g. `["ls"]`, `["ls", "-la"]`, or `[]` when directly invoking `coreutils`).
    pub prefix_args: Vec<String>,
}

/// Lazy locator for `microsoft/coreutils` multi-call binary (`coreutils.exe`).
/// Zero cost until a coreutils applet or GNU-flag fallback is actually looked up.
#[derive(Debug, Default)]
pub struct CoreutilsBridge {
    searched: bool,
    binary: Option<PathBuf>,
}

impl CoreutilsBridge {
    pub fn new() -> Self {
        Self::default()
    }

    /// Short POSIX/GNU command names that overlap with PowerShell builtin aliases.
    /// Strict PowerShell `Verb-Noun` cmdlets (e.g. `Get-ChildItem`, `Remove-Item`) are NEVER in this set.
    pub fn is_overlapped_alias(cmd_name: &str) -> bool {
        matches!(
            cmd_name.to_ascii_lowercase().as_str(),
            "ls" | "cat"
                | "rm"
                | "rmdir"
                | "cp"
                | "mv"
                | "mkdir"
                | "sort"
                | "echo"
                | "pwd"
                | "sleep"
                | "tee"
        )
    }

    pub fn is_enabled(env_map: &HashMap<String, (String, String)>) -> bool {
        match env_map.get("PS_COREUTILS") {
            Some((_, v)) => !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "off"
            ),
            None => true,
        }
    }

    pub fn prefer_coreutils(env_map: &HashMap<String, (String, String)>) -> bool {
        match env_map.get("PS_PREFER_COREUTILS") {
            Some((_, v)) => matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"),
            None => false,
        }
    }

    /// Resolve a command name against `coreutils.exe` without touching the filesystem
    /// unless the name is actually a known applet, `"coreutils"`, or a shortcut (`la`/`ll`).
    pub fn resolve(
        &mut self,
        cmd_name: &str,
        cwd: &Path,
        env_map: &HashMap<String, (String, String)>,
    ) -> Option<CoreutilsMatch> {
        if !Self::is_enabled(env_map) {
            return None;
        }
        // Only match bare command names (no path separators).
        if cmd_name.contains('\\') || cmd_name.contains('/') || cmd_name.contains(':') {
            return None;
        }

        let lower = cmd_name.to_ascii_lowercase();
        let stripped = lower.strip_suffix(".exe").unwrap_or(&lower);

        let prefix_args: Vec<String> = match stripped {
            "coreutils" => Vec::new(),
            "la" => vec!["ls".into(), "-la".into()],
            "ll" => vec!["ls".into(), "-l".into()],
            other if COREUTILS_APPLETS.binary_search(&other).is_ok() => vec![other.to_string()],
            _ => return None,
        };

        let bin = self.locate_binary(cwd, env_map)?;
        Some(CoreutilsMatch {
            binary: bin,
            prefix_args,
        })
    }

    fn locate_binary(
        &mut self,
        cwd: &Path,
        env_map: &HashMap<String, (String, String)>,
    ) -> Option<PathBuf> {
        // 1. Explicit env override `PS_COREUTILS_BIN` (always checked dynamically)
        if let Some((_, custom)) = env_map.get("PS_COREUTILS_BIN") {
            let p = PathBuf::from(custom.trim());
            if p.is_file() {
                return Some(p);
            }
        }

        if self.searched {
            return self.binary.clone();
        }
        self.searched = true;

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

        // 3. System / session PATH
        let path_env = env_map.get("PATH").map(|(_, v)| v.as_str());
        if let Some(found) = platform::resolve_executable(exe_name, cwd, path_env) {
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
