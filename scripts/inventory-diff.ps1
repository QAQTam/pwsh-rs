# Generate an inventory diff between `pwsh-rs --inventory --tsv` and upstream `../PowerShell/src` C# cmdlets.
# Usage: pwsh -File scripts/inventory-diff.ps1 [-UpstreamPath ..\PowerShell] [-OutDir inventory]

param(
    [string]$UpstreamPath = (Join-Path (Split-Path $PSScriptRoot -Parent) '..\PowerShell'),
    [string]$OutDir = (Join-Path (Split-Path $PSScriptRoot -Parent) 'inventory'),
    [string]$PwshRsBin = ''
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path $PSScriptRoot -Parent

if (-not $PwshRsBin) {
    $rel = Join-Path $repoRoot 'target\release\pwsh-rs.exe'
    $dbg = Join-Path $repoRoot 'target\debug\pwsh-rs.exe'
    if (Test-Path $rel) { $PwshRsBin = $rel }
    elseif (Test-Path $dbg) { $PwshRsBin = $dbg }
    else { throw 'pwsh-rs.exe not found; build with cargo build or pass -PwshRsBin' }
}

if (-not (Test-Path $OutDir)) {
    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
}

# 1. Dump implemented cmdlets & parameter names from `pwsh-rs --inventory --tsv`
$invLines = & $PwshRsBin --inventory --tsv
$rsMap = @{}
foreach ($line in $invLines | Select-Object -Skip 1) {
    if (-not $line) { continue }
    $cols = $line -split "`t"
    if ($cols.Count -lt 6) { continue }
    $key = $cols[0].ToLowerInvariant()
    $params = @()
    if ($cols[3]) { $params += ($cols[3] -split ',') | ForEach-Object { $_.TrimStart('-').ToLowerInvariant() } }
    if ($cols[4]) { $params += ($cols[4] -split ',') | ForEach-Object { $_.TrimStart('-').ToLowerInvariant() } }
    $rsMap[$key] = [PSCustomObject]@{
        Name    = $cols[0]
        Module  = $cols[1]
        Aliases = $cols[2]
        Params  = $params
        Policy  = $cols[5]
    }
}

# 2. Scan upstream PowerShell C# `[Cmdlet(...)]` declarations (handles multi-line attributes)
$srcDir = Join-Path $UpstreamPath 'src'
if (-not (Test-Path $srcDir)) {
    throw "Upstream PowerShell src directory not found: $srcDir"
}

$verbMap = @{}
$cmdAttrRegex = [regex]'\[Cmdlet\s*\(\s*(?:Verbs\w+\.(\w+)|"([^"]+)")\s*,\s*(?:[^,"]+?\.)?"?([^",\)\s]+)"?'
$paramAttrRegex = [regex]'\[Parameter\b[^\]]*\][\s\S]{0,200}?\bpublic\s+[\w<>\[\]\?\.]+\s+(\w+)\s*\{'

$upstream = @{}
Get-ChildItem $srcDir -Recurse -Filter '*.cs' | Where-Object { $_.FullName -notmatch '\\obj\\|\\bin\\|\\test\\' } | ForEach-Object {
    $text = Get-Content $_.FullName -Raw
    if (-not $text.Contains('[Cmdlet(')) { return }
    $mod = ($_.FullName -replace '.*\\src\\([^\\]+)\\.*', '$1')
    $m = $cmdAttrRegex.Match($text)
    while ($m.Success) {
        $verb = if ($m.Groups[1].Success) { $m.Groups[1].Value } else { $m.Groups[2].Value }
        $noun = $m.Groups[3].Value
        $name = "$verb-$noun"
        $key = $name.ToLowerInvariant()
        if ($key -notmatch '^remove-myobjecttype' -and -not $upstream.ContainsKey($key)) {
            $pNames = @()
            foreach ($pm in $paramAttrRegex.Matches($text)) {
                $pNames += $pm.Groups[1].Value.ToLowerInvariant()
            }
            $upstream[$key] = [PSCustomObject]@{
                Name   = $name
                Module = $mod
                Params = ($pNames | Sort-Object -Unique)
            }
        }
        $m = $m.NextMatch()
    }
}

# 3. Emit inventory/cmdlets_diff.tsv
$rows = New-Object System.Collections.Generic.List[string]
$rows.Add("name`tmodule`tstatus`tpwsh_rs_params`tmatched_params`tmissing_params_sample")

$implementedCore = 0
foreach ($key in ($upstream.Keys | Sort-Object)) {
    $up = $upstream[$key]
    if ($rsMap.ContainsKey($key)) {
        $implementedCore++
        $rs = $rsMap[$key]
        $matched = @($up.Params | Where-Object { $rs.Params -contains $_ })
        $missing = @($up.Params | Where-Object { $rs.Params -notcontains $_ })
        $sample = ($missing | Select-Object -First 8) -join ','
        $rows.Add("$($up.Name)`t$($up.Module)`timplemented`t$($rs.Params.Count)`t$($matched.Count)`t$sample")
    } else {
        $rows.Add("$($up.Name)`t$($up.Module)`tmissing`t0`t0`t")
    }
}

$extra = @()
foreach ($key in ($rsMap.Keys | Sort-Object)) {
    if (-not $upstream.ContainsKey($key)) {
        $rs = $rsMap[$key]
        $extra += $rs.Name
        $rows.Add("$($rs.Name)`t$($rs.Module)`textra`t$($rs.Params.Count)`t0`t")
    }
}

$outFile = Join-Path $OutDir 'cmdlets_diff.tsv'
[System.IO.File]::WriteAllLines($outFile, $rows, [System.Text.UTF8Encoding]::new($false))

Write-Output "=== pwsh-rs Upstream Inventory Diff ==="
Write-Output ("Upstream core cmdlets detected : " + $upstream.Count)
Write-Output ("pwsh-rs builtins total         : " + $rsMap.Count)
Write-Output ("Core cmdlets implemented       : $implementedCore / $($upstream.Count) ($([math]::Round($implementedCore * 100.0 / [math]::Max(1, $upstream.Count), 1))%)")
Write-Output ("Extra/module builtins          : " + ($extra -join ', '))
Write-Output ("Report written to              : $outFile")
