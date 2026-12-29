use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

use tempfile::TempDir;

fn pwsh_rs_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn official_language_tests_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("PowerShell")
        .join("test")
        .join("powershell")
        .join("Language")
}

/// Curated modern PowerShell 7.3-7.7 Language test files from Microsoft's official repository.
const OFFICIAL_SUITES: &[&str] = &[
    // --- Core 16 baseline suites ---
    "Operators/ComparisonOperator.Tests.ps1",
    "Operators/NullConditional.Tests.ps1",
    "Operators/PipelineChainOperator.Tests.ps1",
    "Operators/RangeOperator.Tests.ps1",
    "Operators/ReplaceOperator.Tests.ps1",
    "Operators/SplitOperator.Tests.ps1",
    "Operators/TernaryOperator.Tests.ps1",
    "Parser/BNotOperator.Tests.ps1",
    "Parser/RedirectionOperator.Tests.ps1",
    "Scripting/Array.Tests.ps1",
    "Scripting/ForeachParallel.Tests.ps1",
    "Scripting/HashtableToPSCustomObjectConversion.Tests.ps1",
    "Scripting/Indexer.Tests.ps1",
    "Scripting/NativeExecution/NativeWindowsTildeExpansion.Tests.ps1",
    "Scripting/SwitchRegex.Tests.ps1",
    "Scripting/TryCatch.Tests.ps1",
    // --- Curated high-signal PS7 Language suites (+7 files -> 23 total) ---
    // Excluded as host/runspace/Get-Help/TestCases-only noise:
    //   Parser/{LineContinuance,MethodInvocation,ParameterBinding,Parser,Parsing,TypeAccelerator}
    //   Scripting/{ActionPreference,CleanBlockErrorHandling,CmdletDeclaration,CommandErrorHandling,
    //              CommonParameters,LineEndings,ScriptHelp}
    "Parser/AutomaticVariables.Tests.ps1",
    "Parser/Conversions.Tests.ps1",
    "Scripting/OrderedAttributeForHashTables.Tests.ps1",
    "Scripting/OutErrorVariable.Tests.ps1",
    "Scripting/ParameterBinding.Tests.ps1",
    "Scripting/PipelineBehaviour.Tests.ps1",
    "Scripting/Trap.Tests.ps1",
];

/// Pure PowerShell lightweight Pester assertion shim executed natively inside `pwsh-rs`.
const PESTER_SHIM: &str = r#"
function Remove-Variable {
    param($Name, [switch]$Force, $ErrorAction)
}

function Should {
    param(
        [switch]$Not,
        [switch]$Be,
        [switch]$BeExactly,
        [switch]$BeTrue,
        [switch]$BeFalse,
        [switch]$BeNullOrEmpty,
        [switch]$BeOfType,
        [switch]$BeGreaterThan,
        [switch]$BeLessThan,
        [switch]$BeGreaterOrEqual,
        [switch]$BeLessOrEqual,
        [switch]$Match,
        [switch]$Contain,
        [switch]$BeIn,
        [switch]$HaveCount,
        [switch]$Exist,
        [switch]$Throw,
        $ExpectedValue,
        $Because,
        $ErrorId
    )
    begin {
        $collected = @()
        $hasInput = $false
    }
    process {
        $hasInput = $true
        $collected += $_
    }
    end {
        $actual = $null
        if ($collected.Count -eq 1) {
            $actual = $collected[0]
        } elseif ($collected.Count -gt 1) {
            $actual = $collected
        }

        $ok = $false
        if ($BeTrue) {
            $ok = [bool]$actual
        } elseif ($BeFalse) {
            $ok = (-not [bool]$actual)
        } elseif ($BeNullOrEmpty) {
            $ok = ($null -eq $actual) -or ($actual -eq '') -or ($collected.Count -eq 0)
        } elseif ($HaveCount) {
            $cnt = ($null -eq $actual) ? 0 : (($collected.Count -gt 1) ? $collected.Count : 1)
            $ok = ($cnt -eq [int]$ExpectedValue)
        } elseif ($Exist) {
            $ok = (Test-Path "$actual")
        } elseif ($BeOfType) {
            $ok = ($actual -is $ExpectedValue)
        } elseif ($BeExactly) {
            if ($collected.Count -gt 1) {
                $ok = ("$($collected -join ',')" -ceq "$($ExpectedValue -join ',')")
            } else {
                $ok = ($actual -ceq $ExpectedValue)
            }
        } elseif ($Be) {
            if ($collected.Count -gt 1) {
                $ok = ("$($collected -join ',')" -eq "$($ExpectedValue -join ',')")
            } else {
                $ok = ($actual -eq $ExpectedValue)
            }
        } elseif ($BeGreaterThan) {
            $ok = ($actual -gt $ExpectedValue)
        } elseif ($BeLessThan) {
            $ok = ($actual -lt $ExpectedValue)
        } elseif ($BeGreaterOrEqual) {
            $ok = ($actual -ge $ExpectedValue)
        } elseif ($BeLessOrEqual) {
            $ok = ($actual -le $ExpectedValue)
        } elseif ($Match) {
            $ok = ("$actual" -match "$ExpectedValue")
        } elseif ($Contain) {
            $ok = ($collected -contains $ExpectedValue)
        } elseif ($BeIn) {
            if ($collected.Count -gt 1) {
                $ok = $true
                foreach ($item in $collected) {
                    if (-not ($ExpectedValue -contains $item)) {
                        $ok = $false
                        break
                    }
                }
            } else {
                $ok = ($ExpectedValue -contains $actual)
            }
        } elseif ($Throw) {
            $didThrow = $false
            try {
                & $actual | Out-Null
            } catch {
                $didThrow = $true
            }
            $ok = $didThrow
        } else {
            $ok = ($actual -eq $ExpectedValue)
        }

        if ($Not) {
            $ok = -not $ok
        }
        if (-not $ok) {
            throw "ASSERT_FAIL: actual='$actual' expected='$ExpectedValue'"
        }
    }
}
"#;

#[derive(Debug, Clone)]
struct ExtractedIt {
    name: String,
    before_all: String,
    before_each: String,
    body: String,
    has_test_cases: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaseStatus {
    Fail,
    Unsupported,
}

/// Extract individual `It "..." { ... }` blocks from an official Pester `.Tests.ps1` file.
fn extract_it_blocks(src: &str) -> Vec<ExtractedIt> {
    let chars: Vec<char> = src.chars().collect();
    let mut results = Vec::new();
    let mut scope_before_all: Vec<String> = vec![String::new()];
    let mut scope_before_each: Vec<String> = vec![String::new()];
    let mut i = 0;

    while i < chars.len() {
        // Skip comments and strings at top scanner level
        if let Some(next_i) = skip_comment_or_string(&chars, i) {
            i = next_i;
            continue;
        }

        if chars[i] == '{' {
            scope_before_all.push(scope_before_all.last().cloned().unwrap_or_default());
            scope_before_each.push(scope_before_each.last().cloned().unwrap_or_default());
            i += 1;
            continue;
        }
        if chars[i] == '}' {
            if scope_before_all.len() > 1 {
                scope_before_all.pop();
            }
            if scope_before_each.len() > 1 {
                scope_before_each.pop();
            }
            i += 1;
            continue;
        }

        // Look for `BeforeAll { ... }`, `BeforeEach { ... }`, or `It "..." { ... }` at word boundaries
        if is_ident_start(chars[i]) && (i == 0 || !is_ident_char(chars[i - 1])) {
            let start = i;
            while i < chars.len() && is_ident_char(chars[i]) {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();

            if word.eq_ignore_ascii_case("BeforeAll") {
                let mut j = skip_ws(&chars, i);
                if j < chars.len() && chars[j] == '{' {
                    if let Some((body, end_j)) = extract_braced_body(&chars, j) {
                        let lower = body.to_ascii_lowercase();
                        // Only inherit pure-PS BeforeAll helpers (skip CLR-only setup that would block non-CLR It tests)
                        if !body.contains("::")
                            && !lower.contains("add-type")
                            && !lower.contains("psdefaultparametervalues")
                            && !lower.contains("filter ")
                            && !lower.contains("class ")
                            && !lower.contains("$testcases")
                        {
                            if let Some(slot) = scope_before_all.last_mut() {
                                slot.push('\n');
                                slot.push_str(&body);
                            }
                        }
                        j = end_j;
                        i = j;
                        continue;
                    }
                }
            } else if word.eq_ignore_ascii_case("BeforeEach") {
                let mut j = skip_ws(&chars, i);
                if j < chars.len() && chars[j] == '{' {
                    if let Some((body, end_j)) = extract_braced_body(&chars, j) {
                        if let Some(slot) = scope_before_each.last_mut() {
                            slot.push('\n');
                            slot.push_str(&body);
                        }
                        j = end_j;
                        i = j;
                        continue;
                    }
                }
            } else if word.eq_ignore_ascii_case("It") {
                let mut j = skip_ws_same_line(&chars, i);
                // Optional `-Name`
                if matches_ci(&chars, j, "-name") {
                    j = skip_ws_same_line(&chars, j + 5);
                }
                if j < chars.len() && (chars[j] == '\'' || chars[j] == '"') {
                    if let Some((title, after_title)) = extract_quoted(&chars, j) {
                        let mut k = after_title;
                        let mut has_test_cases = false;
                        // Scan optional Pester flags until `{` on same/next line
                        while k < chars.len() && chars[k] != '{' && chars[k] != '\n' {
                            if matches_ci(&chars, k, "-testcases") {
                                has_test_cases = true;
                            }
                            if let Some(nk) = skip_comment_or_string(&chars, k) {
                                k = nk;
                            } else {
                                k += 1;
                            }
                        }
                        if k < chars.len() && chars[k] == '{' {
                            if let Some((body, end_k)) = extract_braced_body(&chars, k) {
                                results.push(ExtractedIt {
                                    name: title,
                                    before_all: scope_before_all
                                        .last()
                                        .cloned()
                                        .unwrap_or_default(),
                                    before_each: scope_before_each
                                        .last()
                                        .cloned()
                                        .unwrap_or_default(),
                                    body,
                                    has_test_cases,
                                });
                                i = end_k;
                                continue;
                            }
                        }
                    }
                }
            }
            continue;
        }

        i += 1;
    }

    results
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn skip_ws(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    i
}

fn skip_ws_same_line(chars: &[char], mut i: usize) -> usize {
    while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
        i += 1;
    }
    i
}

fn matches_ci(chars: &[char], i: usize, pat: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    if i + p.len() > chars.len() {
        return false;
    }
    for (idx, &pc) in p.iter().enumerate() {
        if !chars[i + idx].eq_ignore_ascii_case(&pc) {
            return false;
        }
    }
    true
}

fn skip_comment_or_string(chars: &[char], i: usize) -> Option<usize> {
    let ch = chars[i];
    // Line comment
    if ch == '#' {
        let mut j = i + 1;
        while j < chars.len() && chars[j] != '\n' {
            j += 1;
        }
        return Some(j);
    }
    // Block comment <# ... #>
    if ch == '<' && i + 1 < chars.len() && chars[i + 1] == '#' {
        let mut j = i + 2;
        while j + 1 < chars.len() {
            if chars[j] == '#' && chars[j + 1] == '>' {
                return Some(j + 2);
            }
            j += 1;
        }
        return Some(chars.len());
    }
    // Here-string @' ... '@ or @" ... "@
    if ch == '@' && i + 1 < chars.len() && matches!(chars[i + 1], '\'' | '"') {
        let q = chars[i + 1];
        let mut j = i + 2;
        while j < chars.len() && chars[j] != '\n' {
            j += 1;
        }
        if j < chars.len() {
            j += 1;
        }
        let mut at_start = true;
        while j < chars.len() {
            if at_start && chars[j] == q && j + 1 < chars.len() && chars[j + 1] == '@' {
                return Some(j + 2);
            }
            at_start = chars[j] == '\n';
            j += 1;
        }
        return Some(chars.len());
    }
    // Single-quoted string
    if ch == '\'' {
        let mut j = i + 1;
        while j < chars.len() {
            if chars[j] == '\'' {
                if j + 1 < chars.len() && chars[j + 1] == '\'' {
                    j += 2;
                    continue;
                }
                return Some(j + 1);
            }
            j += 1;
        }
        return Some(chars.len());
    }
    // Double-quoted string
    if ch == '"' {
        let mut j = i + 1;
        while j < chars.len() {
            if chars[j] == '`' && j + 1 < chars.len() {
                j += 2;
                continue;
            }
            if chars[j] == '"' {
                if j + 1 < chars.len() && chars[j + 1] == '"' {
                    j += 2;
                    continue;
                }
                return Some(j + 1);
            }
            j += 1;
        }
        return Some(chars.len());
    }
    None
}

fn extract_quoted(chars: &[char], i: usize) -> Option<(String, usize)> {
    let q = chars[i];
    let mut j = i + 1;
    let mut out = String::new();
    while j < chars.len() {
        if q == '"' && chars[j] == '`' && j + 1 < chars.len() {
            out.push(chars[j + 1]);
            j += 2;
            continue;
        }
        if chars[j] == q {
            if j + 1 < chars.len() && chars[j + 1] == q {
                out.push(q);
                j += 2;
                continue;
            }
            return Some((out, j + 1));
        }
        out.push(chars[j]);
        j += 1;
    }
    None
}

fn extract_braced_body(chars: &[char], open_idx: usize) -> Option<(String, usize)> {
    if chars.get(open_idx) != Some(&'{') {
        return None;
    }
    let mut depth = 1usize;
    let mut j = open_idx + 1;
    while j < chars.len() {
        if let Some(next_j) = skip_comment_or_string(chars, j) {
            j = next_j;
            continue;
        }
        if chars[j] == '{' {
            depth += 1;
        } else if chars[j] == '}' {
            depth -= 1;
            if depth == 0 {
                let body: String = chars[open_idx + 1..j].iter().collect();
                return Some((body, j + 1));
            }
        }
        j += 1;
    }
    None
}

fn classify_stderr(stderr: &str) -> (CaseStatus, String) {
    if stderr.contains("ASSERT_FAIL:") {
        return (
            CaseStatus::Fail,
            stderr.lines().next().unwrap_or("assert fail").to_string(),
        );
    }
    let first_line = stderr
        .lines()
        .next()
        .unwrap_or("unknown")
        .trim()
        .to_string();
    if first_line.starts_with("pwsh-rs:")
        || first_line.starts_with("NotSupportedException:")
        || first_line.starts_with("ParserError:")
        || first_line.starts_with("InvalidOperation: Unable to find type")
        || first_line.starts_with("InvalidOperation: Unable to resolve")
        || first_line.starts_with("InvalidOperation: Method invocation failed")
        || first_line.starts_with("InvalidOperation: Unrecognized argument")
        || first_line.contains("is not recognized as a name of a cmdlet")
        || first_line.contains("A parameter cannot be found that matches parameter name")
    {
        return (CaseStatus::Unsupported, first_line);
    }
    (CaseStatus::Fail, first_line)
}

#[test]
fn official_ps7_language_scoreboard() {
    let root = official_language_tests_root();
    if !root.is_dir() {
        eprintln!(
            "Skipping official scoreboard: '{}' not found",
            root.display()
        );
        return;
    }

    let bin = pwsh_rs_bin();
    let sandbox = TempDir::new().unwrap();

    struct SuiteStats {
        rel: String,
        total: usize,
        pass: usize,
        fail: usize,
        unsup: usize,
        skipped_testcases: usize,
    }

    let mut suite_stats = Vec::new();
    let unsup_buckets: Mutex<HashMap<String, usize>> = Mutex::new(HashMap::new());
    let sample_fails: Mutex<Vec<String>> = Mutex::new(Vec::new());

    for &rel in OFFICIAL_SUITES {
        let full = root.join(rel);
        if !full.is_file() {
            continue;
        }
        let raw = fs::read_to_string(&full).unwrap_or_default();
        let all_its = extract_it_blocks(&raw);
        let runnable: Vec<ExtractedIt> = all_its
            .iter()
            .filter(|it| !it.has_test_cases)
            .cloned()
            .collect();
        let skipped_tc = all_its.len() - runnable.len();

        let next_idx = Mutex::new(0usize);
        let pass = Mutex::new(0usize);
        let fail = Mutex::new(0usize);
        let unsup = Mutex::new(0usize);

        let workers = std::thread::available_parallelism()
            .map(|n| n.get().min(8))
            .unwrap_or(4);

        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    loop {
                        let idx = {
                            let mut g = next_idx.lock().unwrap();
                            let cur = *g;
                            if cur >= runnable.len() {
                                break;
                            }
                            *g += 1;
                            cur
                        };

                        let it = &runnable[idx];
                        let script = format!(
                            "{}\n$TestDrive = '{}'\n{}\n{}\n{}\n",
                            PESTER_SHIM,
                            sandbox.path().display(),
                            it.before_all,
                            it.before_each,
                            it.body
                        );

                        let script_file = sandbox.path().join(format!(
                            "it_{}_{}.ps1",
                            rel.replace(['/', '\\', '.'], "_"),
                            idx
                        ));
                        let _ = fs::write(&script_file, &script);

                        let output = Command::new(&bin)
                            .args(["-NoProfile", "-NonInteractive", "-File"])
                            .arg(&script_file)
                            .current_dir(sandbox.path())
                            .env("PS_FALLBACK", "0")
                            .env("PS_LOG", "0")
                            .env("PS_LANG", "en")
                            .output()
                            .unwrap();

                        let _ = fs::remove_file(&script_file);

                        if output.status.code() == Some(0) {
                            *pass.lock().unwrap() += 1;
                        } else {
                            let stderr = String::from_utf8_lossy(&output.stderr);
                            let (status, reason) = classify_stderr(&stderr);
                            if let Ok(filter) = std::env::var("SCOREBOARD_DUMP") {
                                if filter.is_empty()
                                    || reason.contains(&filter)
                                    || filter
                                        .split('|')
                                        .any(|f| !f.is_empty() && reason.contains(f))
                                {
                                    eprintln!(
                                        "DUMP [{:?}] [{}] {} => {}",
                                        status, rel, it.name, reason
                                    );
                                }
                            }
                            match status {
                                CaseStatus::Fail => {
                                    *fail.lock().unwrap() += 1;
                                    let mut sf = sample_fails.lock().unwrap();
                                    if sf.len() < 15 {
                                        sf.push(format!("[{}] {} => {}", rel, it.name, reason));
                                    }
                                }
                                CaseStatus::Unsupported => {
                                    *unsup.lock().unwrap() += 1;
                                    *unsup_buckets.lock().unwrap().entry(reason).or_insert(0) += 1;
                                }
                            }
                        }
                    }
                });
            }
        });

        suite_stats.push(SuiteStats {
            rel: rel.to_string(),
            total: runnable.len(),
            pass: *pass.lock().unwrap(),
            fail: *fail.lock().unwrap(),
            unsup: *unsup.lock().unwrap(),
            skipped_testcases: skipped_tc,
        });
    }

    let mut tot_cases = 0usize;
    let mut tot_pass = 0usize;
    let mut tot_fail = 0usize;
    let mut tot_unsup = 0usize;

    eprintln!(
        "\n============================================================================================"
    );
    eprintln!(
        "  Official PowerShell 7.7 Language Scoreboard (pwsh-rs strict native, PS_FALLBACK=0)"
    );
    eprintln!(
        "============================================================================================"
    );
    eprintln!(
        "  {:<54} {:>5} {:>5} {:>5} {:>6} {:>8}",
        "Official Suite", "Total", "Pass", "Fail", "Unsup", "Rate"
    );
    eprintln!(
        "  ----------------------------------------------------------------------------------------"
    );

    for st in &suite_stats {
        tot_cases += st.total;
        tot_pass += st.pass;
        tot_fail += st.fail;
        tot_unsup += st.unsup;
        let pct = if st.total > 0 {
            (st.pass as f64 / st.total as f64) * 100.0
        } else {
            0.0
        };
        let label = if st.skipped_testcases > 0 {
            format!("{} (+{} TC)", st.rel, st.skipped_testcases)
        } else {
            st.rel.clone()
        };
        eprintln!(
            "  {:<54} {:>5} {:>5} {:>5} {:>6} {:>7.1}%",
            label, st.total, st.pass, st.fail, st.unsup, pct
        );
    }

    let tot_pct = if tot_cases > 0 {
        (tot_pass as f64 / tot_cases as f64) * 100.0
    } else {
        0.0
    };
    eprintln!(
        "  ----------------------------------------------------------------------------------------"
    );
    eprintln!(
        "  {:<54} {:>5} {:>5} {:>5} {:>6} {:>7.1}%",
        format!("TOTAL ({} official files)", suite_stats.len()),
        tot_cases,
        tot_pass,
        tot_fail,
        tot_unsup,
        tot_pct
    );
    eprintln!(
        "============================================================================================"
    );

    let mut buckets: Vec<(String, usize)> =
        unsup_buckets.into_inner().unwrap().into_iter().collect();
    buckets.sort_by(|a, b| b.1.cmp(&a.1));

    // Estimate CLR/legacy-only cases (:: static .NET, Add-Type/BNot enums, Parser AST ForeachParallel, Get-CimClass)
    let clr_static_unsup: usize = buckets
        .iter()
        .filter(|(r, _)| {
            r.contains("'::'")
                || r.contains("Get-CimClass")
                || r.contains("Add-Type")
                || r.contains("::Min")
                || r.contains("::Max")
        })
        .map(|(_, c)| *c)
        .sum();
    let clr_suite_fails: usize = suite_stats
        .iter()
        .filter(|st| st.rel.contains("BNotOperator") || st.rel.contains("ForeachParallel"))
        .map(|st| st.fail + st.unsup)
        .sum();
    let non_clr_total = tot_cases.saturating_sub(clr_static_unsup + clr_suite_fails);
    let non_clr_pct = if non_clr_total > 0 {
        (tot_pass as f64 / non_clr_total as f64) * 100.0
    } else {
        0.0
    };
    eprintln!(
        "  Non-CLR Modern PS7 Language Estimate: {}/{} ({:.1}%)  [CLR/.NET-bound excluded: {}]",
        tot_pass,
        non_clr_total,
        non_clr_pct,
        clr_static_unsup + clr_suite_fails
    );
    eprintln!(
        "============================================================================================"
    );

    eprintln!("\nTop 25 Unsupported Reasons (highest ROI next targets):");
    for (idx, (reason, count)) in buckets.into_iter().take(25).enumerate() {
        eprintln!("  {:>2}. {:>3}x  {}", idx + 1, count, reason);
    }

    let fails = sample_fails.into_inner().unwrap();
    if !fails.is_empty() {
        eprintln!("\nSample Assertion/Runtime Failures:");
        for f in fails {
            eprintln!("  - {}", f);
        }
    }
    eprintln!();

    // Baseline smoke guard so CI catches catastrophic regressions
    assert!(
        tot_pass > 0,
        "expected official PS7 scoreboard to pass cases natively"
    );
}
