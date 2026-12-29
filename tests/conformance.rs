use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use serde::Deserialize;
use tempfile::TempDir;

#[derive(Debug, Deserialize)]
struct SuiteFile {
    suite: String,
    #[serde(default)]
    cases: Vec<TestCase>,
}

#[derive(Debug, Deserialize)]
struct TestCase {
    id: String,
    category: String,
    /// Either `command` (passed after `-NoProfile -NonInteractive -Command`) or explicit `args`.
    command: Option<String>,
    args: Option<Vec<String>>,
    /// "native" (must NOT fallback; runs with PWSH_RS_NO_FALLBACK=1) or "fallback" (must fallback cleanly).
    mode: String,
    #[serde(default)]
    setup_files: Vec<SetupFile>,
    #[serde(default)]
    check_files: Vec<String>,
    /// Files that must NOT exist after execution.
    #[serde(default)]
    check_missing: Vec<String>,
    /// If true, only compare whether stderr is non-empty rather than exact stderr text.
    #[serde(default)]
    relaxed_stderr: bool,
    /// Optional expected exit code override check (in addition to matching real pwsh).
    expected_exit: Option<i32>,
}

#[derive(Debug, Deserialize)]
struct SetupFile {
    path: String,
    content: String,
}

#[derive(Debug)]
struct RunResult {
    exit_code: i32,
    stdout: String,
    stderr: String,
    elapsed: Duration,
}

fn pwsh_rs_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn run_shell(bin: &Path, args: &[String], cwd: &Path, extra_env: &[(&str, &str)]) -> RunResult {
    let start = Instant::now();
    let mut cmd = Command::new(bin);
    cmd.args(args).current_dir(cwd);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let output = cmd
        .output()
        .unwrap_or_else(|e| panic!("failed to execute {}: {}", bin.display(), e));
    let elapsed = start.elapsed();

    RunResult {
        exit_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        elapsed,
    }
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if next.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn normalize_output(s: &str, sandbox: &Path) -> String {
    let normalized = strip_ansi(&s.replace("\r\n", "\n"));
    let raw_sandbox = sandbox.to_string_lossy();
    let mut out = normalized.replace(raw_sandbox.as_ref(), "<SANDBOX>");
    if let Ok(canon) = fs::canonicalize(sandbox) {
        let canon_str = canon.to_string_lossy();
        let clean = canon_str.strip_prefix(r"\\?\").unwrap_or(&canon_str);
        out = out.replace(clean, "<SANDBOX>");
    }
    out
}

fn prepare_sandbox(setup_files: &[SetupFile]) -> TempDir {
    let dir = TempDir::new().expect("failed to create temp sandbox");
    for f in setup_files {
        let full = dir.path().join(&f.path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("failed creating parent dirs");
        }
        fs::write(&full, &f.content).expect("failed writing setup file");
    }
    dir
}

fn run_suite(toml_path: &Path) {
    let raw = fs::read_to_string(toml_path)
        .unwrap_or_else(|e| panic!("failed reading {}: {}", toml_path.display(), e));
    let suite: SuiteFile = toml::from_str(&raw)
        .unwrap_or_else(|e| panic!("failed parsing {}: {}", toml_path.display(), e));

    let rs_bin = pwsh_rs_bin();
    let pwsh_bin = PathBuf::from("pwsh");

    let mut failures = Vec::new();
    let mut native_count = 0usize;
    let mut fallback_count = 0usize;
    let mut native_rs_total = Duration::ZERO;
    let mut native_pwsh_total = Duration::ZERO;

    for case in &suite.cases {
        let args: Vec<String> = if let Some(ref explicit) = case.args {
            explicit.clone()
        } else if let Some(ref cmd) = case.command {
            vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                cmd.clone(),
            ]
        } else {
            panic!("case '{}' must define either `command` or `args`", case.id);
        };

        let rs_dir = prepare_sandbox(&case.setup_files);
        let pwsh_dir = prepare_sandbox(&case.setup_files);

        let rs_env: Vec<(&str, &str)> = match case.mode.as_str() {
            "native" => vec![("PS_FALLBACK", "0"), ("PS_LOG", "0")],
            "fallback" => vec![("PS_FALLBACK", "1"), ("PS_LOG", "0")],
            other => panic!("case '{}' has invalid mode '{}'", case.id, other),
        };

        let rs_res = run_shell(&rs_bin, &args, rs_dir.path(), &rs_env);
        let pwsh_res = run_shell(&pwsh_bin, &args, pwsh_dir.path(), &[]);

        if case.mode == "native" {
            native_count += 1;
            native_rs_total += rs_res.elapsed;
            native_pwsh_total += pwsh_res.elapsed;
        } else {
            fallback_count += 1;
        }

        let mut case_errors = Vec::new();

        if rs_res.exit_code != pwsh_res.exit_code {
            case_errors.push(format!(
                "exit_code mismatch: pwsh-rs={} vs pwsh={}\n  rs_stderr: {:?}\n  pwsh_stderr: {:?}",
                rs_res.exit_code, pwsh_res.exit_code, rs_res.stderr, pwsh_res.stderr
            ));
        }
        if let Some(exp) = case.expected_exit {
            if rs_res.exit_code != exp {
                case_errors.push(format!(
                    "expected_exit mismatch: got {} expected {}",
                    rs_res.exit_code, exp
                ));
            }
        }

        let rs_out = normalize_output(&rs_res.stdout, rs_dir.path());
        let pwsh_out = normalize_output(&pwsh_res.stdout, pwsh_dir.path());
        if rs_out != pwsh_out {
            case_errors.push(format!(
                "stdout mismatch:\n  pwsh-rs: {:?}\n  pwsh:    {:?}",
                rs_out, pwsh_out
            ));
        }

        if case.relaxed_stderr {
            if rs_res.stderr.trim().is_empty() != pwsh_res.stderr.trim().is_empty() {
                case_errors.push(format!(
                    "stderr presence mismatch:\n  pwsh-rs: {:?}\n  pwsh:    {:?}",
                    rs_res.stderr, pwsh_res.stderr
                ));
            }
        } else {
            let rs_err = normalize_output(&rs_res.stderr, rs_dir.path());
            let pwsh_err = normalize_output(&pwsh_res.stderr, pwsh_dir.path());
            if rs_err != pwsh_err {
                case_errors.push(format!(
                    "stderr mismatch:\n  pwsh-rs: {:?}\n  pwsh:    {:?}",
                    rs_err, pwsh_err
                ));
            }
        }

        for rel in &case.check_files {
            let rs_bytes = fs::read(rs_dir.path().join(rel));
            let pwsh_bytes = fs::read(pwsh_dir.path().join(rel));
            match (rs_bytes, pwsh_bytes) {
                (Ok(a), Ok(b)) => {
                    if a != b {
                        case_errors.push(format!(
                            "file '{}' byte mismatch:\n  pwsh-rs: {:?}\n  pwsh:    {:?}",
                            rel,
                            String::from_utf8_lossy(&a),
                            String::from_utf8_lossy(&b)
                        ));
                    }
                }
                (a, b) => {
                    case_errors.push(format!(
                        "file '{}' existence mismatch: pwsh-rs={:?} vs pwsh={:?}",
                        rel,
                        a.is_ok(),
                        b.is_ok()
                    ));
                }
            }
        }

        for rel in &case.check_missing {
            let rs_exists = rs_dir.path().join(rel).exists();
            let pwsh_exists = pwsh_dir.path().join(rel).exists();
            if rs_exists || pwsh_exists {
                case_errors.push(format!(
                    "path '{}' should be missing: pwsh-rs_exists={} pwsh_exists={}",
                    rel, rs_exists, pwsh_exists
                ));
            }
        }

        if !case_errors.is_empty() {
            failures.push(format!(
                "[{} / {}] ({})\n  {}\n",
                case.category,
                case.id,
                case.mode,
                case_errors.join("\n  ")
            ));
        }
    }

    if native_count > 0 {
        let avg_rs = native_rs_total.as_secs_f64() * 1000.0 / native_count as f64;
        let avg_pwsh = native_pwsh_total.as_secs_f64() * 1000.0 / native_count as f64;
        let speedup = if avg_rs > 0.0 { avg_pwsh / avg_rs } else { 0.0 };
        eprintln!(
            "\n=== Conformance Suite '{}' Summary ===\nCases: {} total ({} native, {} fallback)\nAvg latency (native cases): pwsh-rs = {:.2} ms vs pwsh = {:.2} ms ({:.1}x faster)\n",
            suite.suite,
            suite.cases.len(),
            native_count,
            fallback_count,
            avg_rs,
            avg_pwsh,
            speedup
        );
    }

    assert!(
        failures.is_empty(),
        "Conformance failures in '{}':\n\n{}",
        suite.suite,
        failures.join("\n")
    );
}

#[test]
fn conformance_tier0_core() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("conformance")
        .join("tier0_core.toml");
    run_suite(&path);
}

#[test]
fn conformance_tier2_fs() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("conformance")
        .join("tier2_fs.toml");
    run_suite(&path);
}

#[test]
fn conformance_tier1_lang() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("conformance")
        .join("tier1_lang.toml");
    run_suite(&path);
}

#[test]
fn conformance_tier3_pipeline() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("conformance")
        .join("tier3_pipeline.toml");
    run_suite(&path);
}

#[test]
fn conformance_tier4_ps73_77() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("conformance")
        .join("tier4_ps73_77.toml");
    run_suite(&path);
}

#[test]
fn conformance_tier5_scripting() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("conformance")
        .join("tier5_scripting.toml");
    run_suite(&path);
}

#[test]
fn conformance_tier6_modern_cmdlets() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("conformance")
        .join("tier6_modern_cmdlets.toml");
    run_suite(&path);
}
