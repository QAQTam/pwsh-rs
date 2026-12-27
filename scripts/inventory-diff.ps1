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

# 2. Scan upstream PowerShell C# classes (with base-class parameter inheritance) & `[Cmdlet(...)]`
$srcDir = Join-Path $UpstreamPath 'src'
if (-not (Test-Path $srcDir)) {
    throw "Upstream PowerShell src directory not found: $srcDir"
}

$classDeclRegex = [regex]'(?m)\b(?:public|internal|abstract|sealed|partial)\s+(?:(?:abstract|sealed|partial)\s+)*class\s+(\w+)(?:<[^>]+>)?\s*(?::\s*([^{\r\n]+))?'
$cmdAttrRegex = [regex]'\[Cmdlet\s*\(\s*(?:Verbs\w+\.(\w+)|"([^"]+)")\s*,\s*(?:[^,"]+?\.)?"?([^",\)\s]+)"?'
$paramAttrRegex = [regex]'\[Parameter\b[^\]]*\][\s\S]{0,200}?\bpublic\s+(?:override\s+|virtual\s+|new\s+)?[\w<>\[\]\?\.,\s]+?\s+(\w+)\s*\{'

# Map className -> @{ Bases = [string[]]; Params = [HashSet<string>] } (merges partial classes across files)
$classes = @{}
$cmdletFiles = @()
Get-ChildItem $srcDir -Recurse -Filter '*.cs' | Where-Object { $_.FullName -notmatch '\\obj\\|\\bin\\|\\test\\' } | ForEach-Object {
    $text = Get-Content $_.FullName -Raw
    $mod = ($_.FullName -replace '.*\\src\\([^\\]+)\\.*', '$1')
    $fileParams = @()
    foreach ($pm in $paramAttrRegex.Matches($text)) {
        $fileParams += $pm.Groups[1].Value.ToLowerInvariant()
    }
    $cmList = $classDeclRegex.Matches($text)
    if ($cmList.Count -gt 0) {
        $primaryName = $cmList[0].Groups[1].Value
        if (-not $classes.ContainsKey($primaryName)) {
            $classes[$primaryName] = @{
                Bases  = New-Object System.Collections.Generic.List[string]
                Params = New-Object System.Collections.Generic.HashSet[string]
            }
        }
        $entry = $classes[$primaryName]
        if ($cmList[0].Groups[2].Success) {
            foreach ($b in ($cmList[0].Groups[2].Value -split ',')) {
                $cleanBase = ($b.Trim() -replace '<.*$', '').Trim()
                if ($cleanBase -and $cleanBase -notmatch '^I[A-Z]' -and -not $entry.Bases.Contains($cleanBase)) {
                    $entry.Bases.Add($cleanBase)
                }
            }
        }
        foreach ($p in $fileParams) {
            [void]$entry.Params.Add($p)
        }
    }
    if ($text.Contains('[Cmdlet(')) {
        $cmdletFiles += [PSCustomObject]@{
            Text      = $text
            Mod       = $mod
            ClassName = if ($cmList.Count -gt 0) { $cmList[0].Groups[1].Value } else { '' }
            Params    = $fileParams
        }
    }
}

function Get-InheritedParams([string]$className) {
    $result = New-Object System.Collections.Generic.HashSet[string]
    $visited = New-Object System.Collections.Generic.HashSet[string]
    $queue = New-Object System.Collections.Generic.Queue[string]
    if ($className) { $queue.Enqueue($className) }
    while ($queue.Count -gt 0) {
        $cur = $queue.Dequeue()
        if (-not $visited.Add($cur)) { continue }
        if ($classes.ContainsKey($cur)) {
            $info = $classes[$cur]
            foreach ($p in $info.Params) { [void]$result.Add($p) }
            foreach ($b in $info.Bases) { $queue.Enqueue($b) }
        }
    }
    return @($result | Sort-Object)
}

$upstream = @{}
foreach ($cf in $cmdletFiles) {
    $m = $cmdAttrRegex.Match($cf.Text)
    while ($m.Success) {
        $verb = if ($m.Groups[1].Success) { $m.Groups[1].Value } else { $m.Groups[2].Value }
        $noun = $m.Groups[3].Value
        $name = "$verb-$noun"
        $key = $name.ToLowerInvariant()
        if ($key -notmatch '^remove-myobjecttype' -and -not $upstream.ContainsKey($key)) {
            $allParams = Get-InheritedParams $cf.ClassName
            if ($allParams.Count -eq 0) {
                $allParams = @($cf.Params | Sort-Object -Unique)
            }
            $upstream[$key] = [PSCustomObject]@{
                Name   = $name
                Module = $cf.Mod
                Params = $allParams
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
