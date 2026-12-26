# PowerShell-rs (`pwsh-rs`)

A fast, native Rust PowerShell 7 subset engine with **transparent fallback** to system `pwsh`, designed specifically for AI agent non-interactive command execution (`pwsh -NoProfile -NonInteractive -Command "..."`).

## Implemented Tiers

- **Tier 0 (CLI, Native Glue & Fallback)**:
  - `pwsh` CLI flags (`-NoProfile`/`-nop`, `-NonInteractive`/`-noni`, `-NoLogo`, `-NoExit`/`-noe`, `-Login`/`-l`, `-ExecutionPolicy`/`-ep`, `-WorkingDirectory`/`-wd`, `-Command`/`-c`, `-EncodedCommand`/`-e`).
  - `refreshenv` (`Update-Environment`) builtin and `-Login`/`-l` startup flag to reload fresh Machine + User environment variables directly from the Windows Registry via `windows-sys`.
  - Pipeline chains (`&&`, `||`, `;`), redirections (`>`, `>>`, `2>&1`, `2>$null`, `*>`), `$env:VAR`, `$LASTEXITCODE`, `$?`, `exit N`, call operator `&`.
  - Pre-execution static preflight check with zero-side-effect transparent fallback to real `pwsh`.
- **Tier 1 (Language, Expressions & Control Flow)**:
  - Full `Value` object model (`Null`, `Bool`, `Int`, `Float`, `String`, `Array`, `Object`, `Hashtable`, `FsEntry`, `PathInfo`, `MatchInfo`, `RawBytes`).
  - Arithmetic, ranges (`1..5`, `5..1`), case-insensitive & case-sensitive comparisons (with array filtering), `-like`, `-match`, `-replace`, `-split`, `-join`, `-contains`/`-in`, ternary `?:`, null-coalescing `??`, casts (`[int]`, `[double]`, `[string]`, `[bool]`, `[PSCustomObject]`).
  - Chained member access (`$o.Name.Length`), positive/negative indexing (`$a[-1]`), `"$($expr)"` string interpolation, `@(...)`, `@{...}`, `if`/`elseif`/`else`, `foreach`, `while`, `break`/`continue`.
- **Tier 2 (Filesystem, Content & Search)**:
  - `Get-ChildItem` (`ls`/`dir`/`gci` with Win32-exact table formatting via `windows-sys 0.101.0`), `New-Item` (`mkdir`/`md`), `Remove-Item` (`rm`), `Copy-Item` (`cp`), `Move-Item` (`mv`), `Rename-Item` (`ren`).
  - `Get-Location` (`pwd`), `Set-Location` (`cd`), `Push-Location` (`pushd`), `Pop-Location` (`popd`), `Test-Path`, `Join-Path`, `Split-Path`, `Resolve-Path`.
  - `Get-Content` (`cat`, with `-Raw`, `-TotalCount`/`-Head`, `-Tail`), `Set-Content`, `Add-Content`, `Clear-Content`, `Select-String` (`sls`).
- **Tier 3 (Object Pipelines & JSON)**:
  - `Where-Object` (`where`/`?`, ScriptBlock & simplified property syntax), `ForEach-Object` (`%`, `-Begin`/`-Process`/`-End` & member shorthand), `Select-Object` (`select`), `Sort-Object` (`sort`), `Measure-Object` (`measure`).
  - `ConvertFrom-Json` (`-AsHashtable` ordered, PS 7.3), `ConvertTo-Json` (`-Depth`, `-Compress`, `-AsArray`), `Join-String`, `Out-String`, `Out-Null`, `Write-Output` (`echo`).
  - `Out-Default` top-level table/list formatting and same-type stream coalescing.
- **Tier 4 (Modern PowerShell 7.3–7.7 Native Semantics)**:
  - Windows `~` home-directory expansion for builtins & unquoted native command arguments (PS 7.5), plus `$HOME`, `$PWD`, `$IsWindows`, `$IsLinux`, `$IsMacOS`.
  - Pure raw-byte native pipes & file redirections preserving binary NUL/non-UTF-8 payloads without corruption (PS 7.4 `PSNativeCommandPreserveBytePipe`).
  - `$ErrorActionPreference = 'Stop'` and `$PSNativeCommandUseErrorActionPreference = $true` terminating error propagation (PS 7.4).
  - `Join-Path` array `-ChildPath` & multi-base `-Path` (PS 7.6), `Resolve-Path -Relative` / `-RelativeBasePath` / `-Force` (PS 7.4/7.5/7.7), and `Get-Command` (`gcm`, PS 7.7).
- **Tier 5 (Modern Scripting, Methods & PS 7.3 `clean` Blocks)**:
  - Here-strings (`@"..."@`, `@'...'@`) and block comments (`<# ... #>`).
  - Null-coalescing assignment (`??=`), null-conditional access (`${x}?.Prop`, `${x}?[0]`, `${x}?.Method()`), `-f` composite formatting, bitwise ops (`-band`, `-bor`, `-bxor`, `-bnot`, `-shl`, `-shr`), `[ordered]@{}`.
  - Pure-Rust built-in methods on `String` (`.Trim()`, `.Split()`, `.Replace()`, `.Substring()`, `.StartsWith()`, `.EndsWith()`, `.Contains()`, `.ToLower()`, `.ToUpper()`, `.IndexOf()`, `.PadLeft()`, etc.) and `Hashtable` (`.ContainsKey()`, `.Add()`, `.Remove()`, `.Clear()`, `.Clone()`).
  - `for` (with `++`/`--`), `do/while`, `do/until`, `switch` (`-Wildcard`/`-Regex`/`-CaseSensitive`/`default`), `try / catch / finally / throw`.
  - `function` + `param(...)` (types, defaults, `[switch]`), `return`, PS 7.3 `begin / process / end / clean` pipeline blocks, and native `-File` / `.\script.ps1` execution.
- **Tier 6 (Modern Utility Cmdlets & Native Parallel Pipelines)**:
  - `ForEach-Object -Parallel` (`-ThrottleLimit`, `$using:var`) backed by zero-dep Rust OS threads (`std::thread::scope`).
  - `Get-Date` (`jiff 1.1.1`: `-Format`, `-UFormat`, `-UnixTimeSeconds`, `-AsUTC`, `-Date`, components), `Get-FileHash` (RustCrypto `sha2`/`sha1`/`md-5 0.11`: SHA256/384/512/SHA1/MD5), `Start-Sleep`, `Measure-Command`.
  - `ConvertFrom-Csv` / `ConvertTo-Csv` (`csv 1.4.0`: `-Delimiter`, `-Header`, `-UseQuotes`), `Group-Object` (`-Property`, `-NoElement`, `-AsHashTable`), `Tee-Object` (`-FilePath`, `-Append`, `-Variable`), and `Get-Item` (`gi`).

## Environment Variables & Failure Telemetry

- **`PS_FALLBACK`** (default: `0`):
  - `0` / unset: **Strict native mode (default)**. Unsupported syntax/cmdlets fail fast with a clear reason instead of silently launching `pwsh`, so missing capabilities surface immediately.
  - `1` / `true`: Opt in to transparent fallback to system `pwsh`.
- **`PS_COREUTILS`** (default: `1`): Auto-discover Microsoft's multi-call `coreutils.exe` (`PS_COREUTILS_BIN`, sibling next to `pwsh-rs.exe`, `PATH`, or workspace `../coreutils/target/release/coreutils.exe`) to seamlessly run 80 GNU utilities (`grep`, `wc`, `cut`, `head`, `tail`, `uniq`, `tr`, `seq`, `sha256sum`, `xargs`, etc.) inside PowerShell pipelines, plus `la` (`ls -la`) / `ll` (`ls -l`) shortcuts and **smart bilingual routing** for overlapping short names (`ls -la`, `rm -rf`, `cat -n`, `mkdir -p`, `cp -r`, `mv -f`, `sort -u`, `echo -n`, `pwd -P` route to `coreutils.exe`, while `ls -Recurse` / `Get-ChildItem` stay native PowerShell). Set `PS_COREUTILS=0` to disable.
- **`PS_PREFER_COREUTILS`** (default: `0`): Set to `1` / `true` to prefer GNU `coreutils.exe` by default for overlapping short aliases (`ls`, `cat`, `rm`, `cp`, `mv`, `mkdir`, `rmdir`, `sort`, `echo`, `pwd`) while keeping `Verb-Noun` cmdlets strictly PowerShell.
- **`PS_LANG`** (default: auto-detected from Windows UI language): Set `zh-CN` / `zh` for Simplified Chinese beginner-friendly diagnostics (with typo suggestions & hints) or `en` for English.
- **`PS_LOG`** (default: `failures`):
  - `failures` (default): Zero I/O on native success; automatically logs failures, unsupported gaps, and fallbacks as JSONL.
  - `all` / `1`: Log every invocation (including native hit rate & latency).
  - `0` / `off`: Disable logging completely.
- **`PS_LOG_PATH`**: Custom JSONL log file path (defaults to `%LOCALAPPDATA%\pwsh-rs\events.jsonl`).
- **`PWSH_RS_TRACE=1`**: Print per-command native/fallback trace to stderr.

## Commands

```powershell
# Inspect failure/unsupported leaderboard & recent failed commands
.\target\release\pwsh-rs.exe --stats
.\target\release\pwsh-rs.exe --stats --failures --limit 20

# Export unique captured failure commands as a conformance TOML test draft
.\target\release\pwsh-rs.exe --stats --export-toml

# Reset captured log
.\target\release\pwsh-rs.exe --stats --reset

# Run unit tests + failure telemetry tests + all differential conformance suites
cargo test -- --nocapture

# Build optimized release binary (fast dev linker)
cargo build --release

# Build official MSVC-linked release binary (overrides global mold-link.exe with VS link.exe)
.\build-release.ps1

# Build MSVC release + bundle portable dist/ (pwsh-rs.exe + coreutils.exe + 80 hardlinked tools)
.\build-release.ps1 -Dist
```
