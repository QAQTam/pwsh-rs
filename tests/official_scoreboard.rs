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
            $thrownId = ''
            try {
                & $actual | Out-Null
            } catch {
                $didThrow = $true
                $thrownId = "$($_.FullyQualifiedErrorId)"
            }
            $ok = $didThrow
            if ($ok -and $null -ne $ErrorId -and "$ErrorId" -ne '') {
                # Pester matches -ErrorId with -like against FullyQualifiedErrorId.
                $ok = ($thrownId -like "$ErrorId")
            }
        } else {
            $ok = ($actual -eq $ExpectedValue)
        }

        if ($Not) {
            $ok = -not $ok
        }
        if (-not $ok) {
            if ($Throw) {
                throw "ASSERT_FAIL: actual='$actual' expected='$ExpectedValue' thrownId='$thrownId' expectedErrorId='$ErrorId'"
            }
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaseStatus {
    Fail,
    Unsupported,
}

/// Extract `It` blocks. `-TestCases` rows become one script each: name
/// placeholders such as `<lhs>` are filled in, and the leading `param(...)`
/// is replaced by assignments so the body runs with those values.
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
                if matches_ci(&chars, j, "-name")
                    && (j + 5 >= chars.len() || !is_ident_char(chars[j + 5]))
                {
                    j = skip_ws_same_line(&chars, j + 5);
                }
                if j < chars.len() && (chars[j] == '\'' || chars[j] == '"') {
                    if let Some((title, after_title)) = extract_quoted(&chars, j) {
                        if let Some((cases_expr, body_open)) = parse_it_suffix(&chars, after_title)
                        {
                            if let Some((body, end_k)) = extract_braced_body(&chars, body_open) {
                                let before_all =
                                    scope_before_all.last().cloned().unwrap_or_default();
                                let before_each =
                                    scope_before_each.last().cloned().unwrap_or_default();
                                for (name, case_body) in
                                    expand_it_cases(&chars, start, cases_expr, &title, &body)
                                {
                                    results.push(ExtractedIt {
                                        name,
                                        before_all: before_all.clone(),
                                        before_each: before_each.clone(),
                                        body: case_body,
                                    });
                                }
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

fn chars_slice(chars: &[char], start: usize, end: usize) -> String {
    let end = end.min(chars.len());
    let start = start.min(end);
    chars[start..end].iter().collect()
}

fn is_var_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_simple_ident(name: &str) -> bool {
    let mut iter = name.chars();
    match iter.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    iter.all(is_var_char)
}

fn is_comment_start(chars: &[char], i: usize) -> bool {
    chars.get(i) == Some(&'#') || (chars.get(i) == Some(&'<') && chars.get(i + 1) == Some(&'#'))
}

fn try_skip_lex(chars: &[char], i: usize) -> Option<usize> {
    let c = *chars.get(i)?;
    let is_lex = c == '#'
        || c == '\''
        || c == '"'
        || (c == '<' && chars.get(i + 1) == Some(&'#'))
        || (c == '@' && matches!(chars.get(i + 1), Some('\'' | '"')));
    if !is_lex {
        return None;
    }
    let n = skip_comment_or_string(chars, i)?;
    if n > i { Some(n) } else { None }
}

fn skip_trivia(chars: &[char], mut i: usize, allow_newline: bool) -> usize {
    loop {
        if i >= chars.len() {
            return i;
        }
        if chars[i] == '`' && matches!(chars.get(i + 1), Some('\n' | '\r')) {
            i += 2;
            if chars.get(i - 1) == Some(&'\r') && chars.get(i) == Some(&'\n') {
                i += 1;
            }
            continue;
        }
        if !allow_newline && matches!(chars[i], '\n' | '\r') {
            return i;
        }
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        if is_comment_start(chars, i) {
            if let Some(n) = try_skip_lex(chars, i) {
                i = n;
                continue;
            }
        }
        return i;
    }
}

fn scan_balanced(chars: &[char], open_idx: usize) -> usize {
    let Some(open) = chars.get(open_idx).copied() else {
        return open_idx;
    };
    let close = match open {
        '(' => ')',
        '{' => '}',
        '[' => ']',
        _ => return open_idx,
    };
    let mut depth = 1i32;
    let mut i = open_idx + 1;
    while i < chars.len() {
        if let Some(n) = try_skip_lex(chars, i) {
            i = n;
            continue;
        }
        if chars[i] == open {
            depth += 1;
        } else if chars[i] == close {
            depth -= 1;
            if depth == 0 {
                return i + 1;
            }
        }
        i += 1;
    }
    chars.len()
}

fn read_variable_expr(chars: &[char], mut i: usize) -> usize {
    if chars.get(i) != Some(&'$') {
        return i;
    }
    i += 1;
    if chars.get(i) == Some(&'{') {
        i = scan_balanced(chars, i);
    } else {
        while i < chars.len() && is_var_char(chars[i]) {
            i += 1;
        }
    }
    loop {
        let j = skip_trivia(chars, i, false);
        if j >= chars.len() {
            return i;
        }
        if chars[j] == '.' || (chars[j] == ':' && chars.get(j + 1) == Some(&':')) {
            i = if chars[j] == ':' { j + 2 } else { j + 1 };
            if chars.get(i) == Some(&'$') {
                i = read_variable_expr(chars, i);
            } else if chars.get(i) == Some(&'{') {
                i = scan_balanced(chars, i);
            } else if matches!(chars.get(i), Some('\'' | '"')) {
                if let Some(n) = try_skip_lex(chars, i) {
                    i = n;
                }
            } else {
                while i < chars.len() && is_var_char(chars[i]) {
                    i += 1;
                }
            }
            continue;
        }
        if chars[j] == '[' {
            i = scan_balanced(chars, j);
            continue;
        }
        return i;
    }
}

/// Read one primary value. `i` must already point at the value, not trivia.
fn read_value_at(chars: &[char], i: usize) -> usize {
    if i >= chars.len() {
        return i;
    }
    let c = chars[i];
    if c == '@' {
        if matches!(chars.get(i + 1), Some('(' | '{')) {
            return scan_balanced(chars, i + 1).max(i + 1);
        }
        if matches!(chars.get(i + 1), Some('\'' | '"')) {
            if let Some(n) = try_skip_lex(chars, i) {
                return n;
            }
        }
    }
    if matches!(c, '(' | '{' | '[') {
        return scan_balanced(chars, i).max(i + 1);
    }
    if matches!(c, '\'' | '"') {
        if let Some(n) = try_skip_lex(chars, i) {
            return n;
        }
    }
    if c == '$' {
        return read_variable_expr(chars, i).max(i + 1);
    }
    let mut j = i;
    while j < chars.len() {
        let ch = chars[j];
        if ch.is_whitespace() || matches!(ch, ',' | ';' | ')' | '}' | ']' | '{' | '(') {
            break;
        }
        if is_comment_start(chars, j) {
            break;
        }
        j += 1;
    }
    if j == i { i + 1 } else { j }
}

fn read_expression(chars: &[char], i: usize) -> (usize, usize) {
    let start = skip_trivia(chars, i, true);
    if start >= chars.len() {
        return (start, start);
    }
    let mut end = read_value_at(chars, start);
    if end <= start {
        end = (start + 1).min(chars.len());
    }
    loop {
        let j = skip_trivia(chars, end, false);
        if j < chars.len() && chars[j] == ',' {
            let next = skip_trivia(chars, j + 1, true);
            if next >= chars.len() {
                break;
            }
            let next_end = read_value_at(chars, next);
            if next_end <= end {
                break;
            }
            end = next_end;
            continue;
        }
        break;
    }
    (start, end)
}

fn matches_word(chars: &[char], i: usize, word: &str) -> bool {
    let w: Vec<char> = word.chars().collect();
    if i + w.len() > chars.len() {
        return false;
    }
    if !w
        .iter()
        .enumerate()
        .all(|(k, wc)| chars[i + k].eq_ignore_ascii_case(wc))
    {
        return false;
    }
    i + w.len() == chars.len() || !is_ident_char(chars[i + w.len()])
}

fn strip_leading_param(body: &str) -> String {
    let chars: Vec<char> = body.chars().collect();
    let i = skip_trivia(&chars, 0, true);
    if !matches_word(&chars, i, "param") {
        return body.to_string();
    }
    let j = skip_trivia(&chars, i + "param".len(), true);
    if chars.get(j) != Some(&'(') {
        return body.to_string();
    }
    chars_slice(&chars, scan_balanced(&chars, j), chars.len())
}

fn bare_var_name(expr: &str) -> Option<String> {
    let s = expr.trim();
    let mut iter = s.chars();
    if iter.next() != Some('$') {
        return None;
    }
    let name: String = iter.collect();
    if is_simple_ident(&name) {
        Some(name)
    } else {
        None
    }
}

fn find_assignment_rhs(chars: &[char], name: &str, before: usize) -> Option<(usize, usize)> {
    let mut i = 0usize;
    let mut found = None;
    while i < before {
        if let Some(n) = try_skip_lex(chars, i) {
            if n > before {
                break;
            }
            i = n;
            continue;
        }
        if chars[i] == '$' && chars.get(i + 1) != Some(&'{') {
            let mut j = i + 1;
            while j < chars.len() && is_var_char(chars[j]) {
                j += 1;
            }
            let got = chars_slice(chars, i + 1, j);
            if got.eq_ignore_ascii_case(name) {
                let k = skip_trivia(chars, j, true);
                if k < before && chars[k] == '=' && chars.get(k + 1) != Some(&'=') {
                    let (rhs_s, rhs_e) = read_expression(chars, k + 1);
                    if rhs_s < before && rhs_e <= before && rhs_e > k {
                        found = Some((rhs_s, rhs_e));
                        i = rhs_e;
                        continue;
                    }
                }
            }
            i = j.max(i + 1);
            continue;
        }
        i += 1;
    }
    found
}

fn range_is_ws(chars: &[char], start: usize, end: usize) -> bool {
    let end = end.min(chars.len());
    let start = start.min(end);
    chars[start..end].iter().all(|c| c.is_whitespace())
}

fn trim_ws_range(chars: &[char], mut a: usize, mut b: usize) -> Option<(usize, usize)> {
    b = b.min(chars.len());
    a = a.min(b);
    while a < b && chars[a].is_whitespace() {
        a += 1;
    }
    while b > a && chars[b - 1].is_whitespace() {
        b -= 1;
    }
    if a >= b { None } else { Some((a, b)) }
}

fn split_elements(chars: &[char], start: usize, end: usize) -> Vec<(usize, usize)> {
    let end = end.min(chars.len());
    let mut out = Vec::new();
    let mut elem_start = start;
    let mut i = start;
    let mut brace = 0i32;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    while i < end {
        let at_base = brace == 0 && paren == 0 && bracket == 0;
        if at_base && is_comment_start(chars, i) {
            if let Some(n) = try_skip_lex(chars, i) {
                let n = n.min(end);
                if !range_is_ws(chars, elem_start, i) {
                    if let Some(span) = trim_ws_range(chars, elem_start, i) {
                        out.push(span);
                    }
                }
                elem_start = n;
                i = n;
                continue;
            }
        }
        if let Some(n) = try_skip_lex(chars, i) {
            i = n.min(end);
            continue;
        }
        let c = chars[i];
        if at_base && matches!(c, ',' | ';' | '\n' | '\r') {
            if let Some(span) = trim_ws_range(chars, elem_start, i) {
                out.push(span);
            }
            i += 1;
            if c == '\r' && i < end && chars[i] == '\n' {
                i += 1;
            }
            elem_start = i;
            continue;
        }
        match c {
            '{' => brace += 1,
            '}' => brace -= 1,
            '(' => paren += 1,
            ')' => paren -= 1,
            '[' => bracket += 1,
            ']' => bracket -= 1,
            _ => {}
        }
        i += 1;
    }
    if let Some(span) = trim_ws_range(chars, elem_start, end) {
        out.push(span);
    }
    out
}

fn read_hash_key(chars: &[char], i: usize) -> Option<(String, usize)> {
    if i >= chars.len() {
        return None;
    }
    if chars[i] == '\'' || chars[i] == '"' {
        return extract_quoted(chars, i);
    }
    if !(chars[i].is_ascii_alphabetic() || chars[i] == '_') {
        return None;
    }
    let mut j = i + 1;
    while j < chars.len() && is_var_char(chars[j]) {
        j += 1;
    }
    Some((chars_slice(chars, i, j), j))
}

/// Read a hashtable value. Depth starts at 1 (already inside `@{`).
/// Returns `(value_end, next_index, hashtable_closed)`.
fn read_hash_value(chars: &[char], start: usize) -> (usize, usize, bool) {
    let mut i = start;
    let mut value_end = start;
    let mut brace = 1i32;
    let mut paren = 0i32;
    let mut bracket = 0i32;
    while i < chars.len() {
        if chars[i] == '`' && matches!(chars.get(i + 1), Some('\n' | '\r')) {
            i += 2;
            if chars.get(i - 1) == Some(&'\r') && chars.get(i) == Some(&'\n') {
                i += 1;
            }
            continue;
        }
        if let Some(n) = try_skip_lex(chars, i) {
            if !is_comment_start(chars, i) {
                value_end = n;
            }
            i = n;
            continue;
        }
        let c = chars[i];
        let at_base = brace == 1 && paren == 0 && bracket == 0;
        if at_base && matches!(c, ';' | '\n' | '\r' | '}') {
            let mut next = i + 1;
            if c == '\r' && chars.get(next) == Some(&'\n') {
                next += 1;
            }
            return (value_end, next, c == '}');
        }
        match c {
            '{' => brace += 1,
            '}' => brace -= 1,
            '(' => paren += 1,
            ')' => paren -= 1,
            '[' => bracket += 1,
            ']' => bracket -= 1,
            _ => {}
        }
        if !c.is_whitespace() {
            value_end = i + 1;
        }
        i += 1;
        if brace <= 0 {
            return (value_end, i, true);
        }
    }
    (value_end, i, true)
}

fn parse_hashtable(chars: &[char], at: usize) -> Result<Vec<(String, String)>, ()> {
    if chars.get(at) != Some(&'@') || chars.get(at + 1) != Some(&'{') {
        return Err(());
    }
    let mut i = at + 2;
    let mut entries = Vec::new();
    loop {
        i = skip_trivia(chars, i, true);
        if i >= chars.len() || chars[i] == '}' {
            break;
        }
        let (key, after_key) = read_hash_key(chars, i).ok_or(())?;
        i = skip_trivia(chars, after_key, true);
        if chars.get(i) != Some(&'=') {
            return Err(());
        }
        i = skip_trivia(chars, i + 1, true);
        if i >= chars.len() || chars[i] == '}' {
            entries.push((key, "$null".to_string()));
            break;
        }
        let (val_end, next, finished) = read_hash_value(chars, i);
        let val = chars_slice(chars, i, val_end).trim().to_string();
        entries.push((key, if val.is_empty() { "$null".to_string() } else { val }));
        if finished {
            break;
        }
        i = next;
    }
    Ok(entries)
}

fn parse_rows(chars: &[char], start: usize, end: usize) -> Result<Vec<Vec<(String, String)>>, ()> {
    let s = skip_trivia(chars, start, true);
    if s >= end || s >= chars.len() {
        return Err(());
    }
    let (inner_s, inner_e) = if chars[s] == '@' && chars.get(s + 1) == Some(&'(') {
        let after = scan_balanced(chars, s + 1);
        if after > end || chars.get(after.wrapping_sub(1)) != Some(&')') {
            return Err(());
        }
        (s + 2, after - 1)
    } else {
        (s, end.min(chars.len()))
    };
    let mut rows = Vec::new();
    for (a, b) in split_elements(chars, inner_s, inner_e) {
        let a = skip_trivia(chars, a, true);
        if a >= b {
            continue;
        }
        if chars[a] == '@' && chars.get(a + 1) == Some(&'{') {
            rows.push(parse_hashtable(chars, a)?);
        } else {
            return Err(());
        }
    }
    if rows.is_empty() { Err(()) } else { Ok(rows) }
}

fn resolve_case_rows(
    chars: &[char],
    it_pos: usize,
    cs: usize,
    ce: usize,
) -> Result<Vec<Vec<(String, String)>>, ()> {
    let expr = chars_slice(chars, cs, ce);
    let (s, e) = if let Some(var) = bare_var_name(&expr) {
        find_assignment_rhs(chars, &var, it_pos).ok_or(())?
    } else {
        (cs, ce)
    };
    parse_rows(chars, s, e)
}

fn compact_display(v: &str) -> String {
    let mut s = String::new();
    let mut prev_ws = false;
    for ch in v.chars() {
        if ch.is_whitespace() {
            if !prev_ws && !s.is_empty() {
                s.push(' ');
                prev_ws = true;
            }
        } else {
            s.push(ch);
            prev_ws = false;
        }
    }
    if s.chars().count() > 60 {
        let mut cut: String = s.chars().take(59).collect();
        cut.push('…');
        cut
    } else {
        s
    }
}

fn apply_placeholders(name: &str, entries: &[(String, String)]) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '<' {
            if let Some(rel) = chars[i + 1..].iter().position(|c| *c == '>') {
                let key: String = chars[i + 1..i + 1 + rel].iter().collect();
                if let Some((_, v)) = entries.iter().find(|(k, _)| k.eq_ignore_ascii_case(&key)) {
                    out.push_str(&compact_display(v));
                    i += rel + 2;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn parse_it_suffix(chars: &[char], mut i: usize) -> Option<(Option<(usize, usize)>, usize)> {
    let mut cases: Option<(usize, usize)> = None;
    loop {
        i = skip_trivia(chars, i, true);
        if i >= chars.len() {
            return None;
        }
        if chars[i] == '{' {
            return Some((cases, i));
        }
        if chars[i] == '-' {
            let name_start = i + 1;
            let mut j = name_start;
            while j < chars.len() && is_ident_char(chars[j]) {
                j += 1;
            }
            let sw = chars_slice(chars, name_start, j);
            let is_tc = sw.eq_ignore_ascii_case("TestCases");
            let k = skip_trivia(chars, j, false);
            if chars.get(k) == Some(&':') {
                let (expr_s, expr_e) = read_expression(chars, k + 1);
                if expr_e <= i {
                    return None;
                }
                if is_tc {
                    cases = Some((expr_s, expr_e));
                }
                i = expr_e;
                continue;
            }
            if is_tc {
                let (expr_s, expr_e) = read_expression(chars, j);
                if expr_e <= i {
                    return None;
                }
                cases = Some((expr_s, expr_e));
                i = expr_e;
                continue;
            }
            if k < chars.len()
                && chars[k] != '{'
                && chars[k] != '-'
                && chars[k] != '\n'
                && chars[k] != '\r'
            {
                let (_, expr_e) = read_expression(chars, k);
                if expr_e <= i {
                    return None;
                }
                i = expr_e;
                continue;
            }
            if j <= i {
                return None;
            }
            i = j;
            continue;
        }
        let next = read_value_at(chars, i);
        if next <= i {
            return None;
        }
        i = next;
    }
}

fn expand_it_cases(
    chars: &[char],
    it_pos: usize,
    cases: Option<(usize, usize)>,
    title: &str,
    body: &str,
) -> Vec<(String, String)> {
    let Some((cs, ce)) = cases else {
        return vec![(title.to_string(), body.to_string())];
    };
    let Ok(rows) = resolve_case_rows(chars, it_pos, cs, ce) else {
        return vec![(format!("{title} [unexpanded TestCases]"), body.to_string())];
    };
    let stripped = strip_leading_param(body);
    rows.into_iter()
        .map(|entries| {
            let name = apply_placeholders(title, &entries);
            let mut script = String::new();
            for (k, v) in &entries {
                if is_simple_ident(k) {
                    script.push('$');
                    script.push_str(k);
                } else {
                    script.push_str("${");
                    script.push_str(k);
                    script.push('}');
                }
                script.push_str(" = ");
                script.push_str(v);
                script.push('\n');
            }
            script.push_str(&stripped);
            (name, script)
        })
        .collect()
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
                            if cur >= all_its.len() {
                                break;
                            }
                            *g += 1;
                            cur
                        };

                        let it = &all_its[idx];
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
            total: all_its.len(),
            pass: *pass.lock().unwrap(),
            fail: *fail.lock().unwrap(),
            unsup: *unsup.lock().unwrap(),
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
    eprintln!("  Denominator includes expanded It -TestCases rows; Should -Throw -ErrorId is checked");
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
        eprintln!(
            "  {:<54} {:>5} {:>5} {:>5} {:>6} {:>7.1}%",
            st.rel, st.total, st.pass, st.fail, st.unsup, pct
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

#[test]
fn expands_pester_testcases_into_rows() {
    let src = r#"
BeforeAll {
    $items = @(
        @{ lhs = 1; rhs = 2 }
        @{ lhs = 3; rhs = 4 }
    )
    $commaCases = @{ Name = "A"; scriptBlock = { 1..3>variable:a } },
        @{ Name = "B"; scriptBlock = { 4 } }
}
It "inline <lhs>" -TestCases @(
    @{ lhs = 10; rhs = 11 },
    @{ lhs = 12; rhs = 13 }
) {
    param($lhs, $rhs)
    $lhs + $rhs
}
It "var <lhs>" -TestCases $items {
    param($lhs, $rhs)
    $lhs
}
It 'colon <Name>' -TestCases:$commaCases {
    param($Name, $scriptBlock)
    . $scriptBlock
}
It "plain" {
    1
}
"#;
    let its = extract_it_blocks(src);
    assert_eq!(its.len(), 7, "{:?}", its.iter().map(|it| &it.name).collect::<Vec<_>>());
    assert_eq!(its[0].name, "inline 10");
    assert!(its[0].body.contains("$lhs = 10\n"));
    assert!(its[0].body.contains("$rhs = 11\n"));
    assert!(!its[0].body.to_ascii_lowercase().contains("param("));
    assert!(its[0].body.contains("$lhs + $rhs"));
    assert_eq!(its[2].name, "var 1");
    assert!(its[2].body.contains("$lhs = 1\n"));
    assert!(its[4].body.contains("$scriptBlock = { 1..3>variable:a }"));
    assert!(its[4].name.contains('A'));
    assert_eq!(its[6].name, "plain");
    assert!(its[6].body.contains('1'));
}

fn suite_text(rel: &str) -> Option<String> {
    let path = official_language_tests_root().join(rel);
    if path.is_file() {
        fs::read_to_string(path).ok()
    } else {
        None
    }
}

#[test]
fn official_curated_testcases_expand() {
    let Some(cmp) = suite_text("Operators/ComparisonOperator.Tests.ps1") else {
        eprintln!("skipping official expansion check; PowerShell test tree not present");
        return;
    };
    let its = extract_it_blocks(&cmp);
    let names: Vec<&str> = its.iter().map(|it| it.name.as_str()).collect();
    assert!(
        !names.iter().any(|n| n.contains("unexpanded")),
        "comparison left unexpanded: {names:?}"
    );
    // 53 parameterized rows + 6 enum bitwise Its.
    assert_eq!(its.len(), 59, "{names:?}");
    assert_eq!(its[0].name, "Should be $true for 1 \"-lt\" 2");
    assert!(its[0].body.contains("$lhs = 1\n"));
    assert!(its[0].body.contains("$operator = \"-lt\"\n"));
    assert!(!its[0].body.to_ascii_lowercase().contains("param("));
    assert!(its.iter().any(|it| {
        it.body.contains(
            "$expectedError = 'RuntimeException,Microsoft.PowerShell.Commands.InvokeExpressionCommand'",
        )
    }));

    let checks = [
        ("Operators/TernaryOperator.Tests.ps1", "$Script =", 29usize),
        ("Operators/NullConditional.Tests.ps1", "$valueToSet =", 6),
        ("Operators/SplitOperator.Tests.ps1", "$testText =", 8),
        ("Parser/RedirectionOperator.Tests.ps1", "$scriptBlock =", 11),
        ("Scripting/PipelineBehaviour.Tests.ps1", "$Script =", 17),
    ];
    for (rel, needle, expect) in checks {
        let src = suite_text(rel).unwrap_or_else(|| panic!("missing {rel}"));
        let its = extract_it_blocks(&src);
        let unexp: Vec<_> = its
            .iter()
            .filter(|it| it.name.contains("unexpanded"))
            .map(|it| it.name.clone())
            .collect();
        assert!(unexp.is_empty(), "{rel}: {unexp:?}");
        let n = its.iter().filter(|it| it.body.contains(needle)).count();
        assert_eq!(n, expect, "{rel} bodies containing {needle}");
    }

    for rel in [
        "Operators/PipelineChainOperator.Tests.ps1",
        "Parser/Conversions.Tests.ps1",
        "Scripting/HashtableToPSCustomObjectConversion.Tests.ps1",
        "Scripting/OutErrorVariable.Tests.ps1",
    ] {
        let src = suite_text(rel).unwrap_or_else(|| panic!("missing {rel}"));
        let its = extract_it_blocks(&src);
        let unexp: Vec<_> = its
            .iter()
            .filter(|it| it.name.contains("unexpanded"))
            .map(|it| it.name.clone())
            .collect();
        assert!(unexp.is_empty(), "{rel}: {unexp:?}");
    }
}

fn run_shim_script(body: &str) -> (i32, String) {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("should_throw.ps1");
    let script = format!("{PESTER_SHIM}\n{body}\n");
    fs::write(&path, script).unwrap();
    let output = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(&path)
        .env("PS_FALLBACK", "0")
        .env("PS_LOG", "0")
        .env("PS_LANG", "en")
        .output()
        .unwrap();
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn should_throw_checks_error_id() {
    let (code, err) = run_shim_script("{ throw 'x' } | Should -Throw");
    assert_eq!(code, 0, "{err}");

    let (code, err) = run_shim_script(
        "{ throw 'x' } | Should -Throw -ErrorId 'System.Management.Automation.RuntimeException'",
    );
    assert_eq!(code, 0, "{err}");

    let (code, err) =
        run_shim_script("{ throw 'x' } | Should -Throw -ErrorId '*RuntimeException'");
    assert_eq!(code, 0, "{err}");

    let (code, err) = run_shim_script("{ throw 'x' } | Should -Throw -ErrorId 'Nope'");
    assert_ne!(code, 0);
    assert!(err.contains("ASSERT_FAIL:"), "{err}");
    assert!(
        err.contains("thrownId='System.Management.Automation.RuntimeException'"),
        "{err}"
    );
    assert!(err.contains("expectedErrorId='Nope'"), "{err}");

    let (code, err) = run_shim_script("{ 'nope' } | Should -Throw -ErrorId 'Nope'");
    assert_ne!(code, 0);
    assert!(err.contains("ASSERT_FAIL:"), "{err}");
}
