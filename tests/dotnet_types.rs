use std::path::PathBuf;
use std::process::Command;

use tempfile::TempDir;

fn pwsh_rs_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_pwsh-rs"))
}

fn run_ps(cmd: &str, cwd: &std::path::Path) -> (i32, String, String) {
    let out = Command::new(pwsh_rs_bin())
        .args(["-NoProfile", "-Command", cmd])
        .current_dir(cwd)
        .env("PS_FALLBACK", "0")
        .env("PS_LOG", "0")
        .env("PS_LANG", "en")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"),
    )
}

#[test]
fn dotnet_primitives_math_and_sentinels() {
    let tmp = TempDir::new().unwrap();
    let script = r#"
        $a = [System.Math]::Sqrt(81)
        $b = [Math]::Max(12, 42)
        $c = [string]::Join('-', @('a', 'b', 'c'))
        $d = [string]::IsNullOrWhiteSpace('   ')
        $e = [int]::MaxValue
        $t = [Math]
        $f = $t::Abs(-7)
        $g = ($null -eq [System.Management.Automation.Internal.AutomationNull]::Value)
        $h = ($null -eq [System.DBNull]::Value)
        $i = ([System.Management.Automation.Internal.AutomationNull]::Value ?? 'fallback')
        $j = (@([System.Management.Automation.Internal.AutomationNull]::Value).Count)
        "$a|$b|$c|$d|$e|$f|$g|$h|$i|$j"
    "#;
    let (code, stdout, stderr) = run_ps(script, tmp.path());
    assert_eq!(code, 0, "stderr: {}", stderr);
    assert_eq!(
        stdout.trim(),
        "9|42|a-b-c|True|2147483647|7|True|False|fallback|0"
    );
}

#[test]
fn dotnet_io_text_regex_and_datetime() {
    let tmp = TempDir::new().unwrap();
    let script = r#"
        $p = [System.IO.Path]::Combine($PWD.Path, 'sub', 'demo.txt')
        [System.IO.Directory]::CreateDirectory([System.IO.Path]::GetDirectoryName($p)) | Out-Null
        [System.IO.File]::WriteAllText($p, 'hello pwsh-rs')
        $read = [System.IO.File]::ReadAllText($p)
        $ext = [System.IO.Path]::GetExtension($p)

        $bytes = [System.Text.Encoding]::UTF8.GetBytes($read)
        $b64 = [Convert]::ToBase64String($bytes)
        $roundtrip = [System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($b64))

        $sb = [System.Text.StringBuilder]::new('hi')
        $chained = $sb.Append(' ').Append('world').ToString()

        $escaped = [regex]::Escape('a.b+c?')
        $wc = [WildcardPattern]::Escape('a*b?c')
        $rx = [regex]::new('(\d+)', [RegexOptions]::IgnoreCase)
        $m = $rx.Match('ver 77 ok').Groups[1].Value

        $dt = [datetime]::new(2026, 12, 27).AddDays(4)
        $ts = [timespan]::FromMinutes(90)
        $g = [guid]::NewGuid().ToString('N')

        $u = [uri]::new('https://example.com:8443/api/v1?x=1')
        "$roundtrip|$ext|$chained|$escaped|$wc|$m|$($dt.ToString('yyyy-MM-dd'))|$($ts.TotalHours)|$($g.Length)|$($u.Host):$($u.Port)"
    "#;
    let (code, stdout, stderr) = run_ps(script, tmp.path());
    assert_eq!(code, 0, "stderr: {}", stderr);
    assert_eq!(
        stdout.trim(),
        "hello pwsh-rs|.txt|hi world|a\\.b\\+c\\?|a`*b`?c|77|2026-12-31|1.5|32|example.com:8443"
    );
}

#[test]
fn dotnet_collections_and_typed_exceptions() {
    let tmp = TempDir::new().unwrap();
    let script = r#"
        $list = [System.Collections.ArrayList]::new()
        $idx0 = $list.Add('beta')
        $idx1 = $list.Add('alpha')
        $list.Sort()
        $joined = $list -join ','

        $tup = [Tuple]::Create('k', 99)

        $caught = ''
        try {
            throw [System.ArgumentNullException]::new('missing param')
        } catch [System.ArgumentException] {
            $caught = "ARG:$($_.Exception.Message)"
        } catch {
            $caught = 'OTHER'
        }

        "$idx0|$idx1|$joined|$($tup.Item1)=$($tup.Item2)|$caught"
    "#;
    let (code, stdout, stderr) = run_ps(script, tmp.path());
    assert_eq!(code, 0, "stderr: {}", stderr);
    assert_eq!(stdout.trim(), "0|1|alpha,beta|k=99|ARG:missing param");
}

#[test]
fn dotnet_replace_substitution_and_generic_list() {
    let tmp = TempDir::new().unwrap();
    let script = r#"
        $a = 'PRICE' -replace 'PRICE', '$5.00'
        $b = 'TAG' -replace 'TAG', '$env:PATH'
        $c = 'foo-bar' -replace '(\w+)-(\w+)', '$5.00'
        $d = 'foo-bar' -replace '(\w+)-(\w+)', '$env:PATH'
        $e = 'foo-bar' -replace '(\w+)-(\w+)', '$2-$1'
        $f = 'PRICE' -replace 'PRICE', '$$5.00'
        $g = 'abc' -replace 'b', '$0'
        $h = 'abc' -replace 'b', '$&'
        $i = 'ab' -replace '(a)(b)', '$12'
        $j = 'abc' -replace 'a(b)c', '$+'
        $k = 'ac' -replace 'a(b)?c', 'x$1y'
        $m = 'foo-bar' -replace '(?<a>\w+)-(?<b>\w+)', '${b}-${a}'
        $n = 'foo' -replace 'foo', '${bar}'
        $before = 'abc' -replace 'b', '$`'
        $after = 'abc' -replace 'b', ('$' + "'")
        $rx = [regex]::Replace('PRICE', 'PRICE', '$5.00')
        $l = New-Object System.Collections.Generic.List[string]
        $r1 = $l.Add('hello')
        $l.Add('world')
        $l[1] = 'WORLD'
        $l2 = [System.Collections.Generic.List[int]]::new()
        $l2.Add(3)
        $l2.Add('4')
        $x = 'abcd'
        $ch = Write-Output $x[1]
        $bare = Write-Output foo[0]
        $q = Write-Output "abc"[0]
        $tn = Write-Output System.Collections.Generic.List[string]
        $addNull = if ($null -eq $r1) { 'yes' } else { 'no' }
        "$a|$b|$c|$d|$e|$f|$g|$h|$i|$j|$k|$m|$n|$before|$after|$rx|$addNull|$($l.Count)|$($l -join ',')|$($l2 -join ',')|$ch|$bare|$q|$tn|$($l.GetType().Name)"
    "#;
    let (code, stdout, stderr) = run_ps(script, tmp.path());
    assert_eq!(code, 0, "stderr: {}", stderr);
    assert_eq!(
        stdout.trim(),
        "$5.00|$env:PATH|$5.00|$env:PATH|bar-foo|$5.00|abc|abc|$12|b|xy|bar-foo|${bar}|aac|acc|$5.00|yes|2|hello,WORLD|3,4|b|foo[0]|a|System.Collections.Generic.List[string]|List`1"
    );
}

#[test]
fn dotnet_console_static_chained_typed_and_multi_assign() {
    let tmp = TempDir::new().unwrap();
    let script = r#"
        $OutputEncoding = [Console]::InputEncoding = [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
        [int]$n = '42'
        $x, $y, $rest = 1, 2, 3, 4
        $ver = $PSVersionTable.PSEdition
        "$n|$x|$y|$($rest -join ',')|$ver|$($OutputEncoding.WebName)"
    "#;
    let (code, stdout, stderr) = run_ps(script, tmp.path());
    assert_eq!(code, 0, "stderr: {}", stderr);
    assert_eq!(stdout.trim(), "42|1|2|3,4|Core|utf-8");
}
