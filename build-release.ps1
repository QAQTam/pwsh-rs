[CmdletBinding()]
param(
    [switch]$Dist
)

$ErrorActionPreference = 'Stop'

function Find-MsvcLinker {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path $vswhere) {
        $found = & $vswhere -latest -prerelease -products * -find 'VC\Tools\MSVC\**\Hostx64\x64\link.exe' 2>$null |
            Where-Object { $_ -and (Test-Path $_) } |
            Sort-Object
        if ($found) {
            return ($found | Select-Object -Last 1)
        }
    }

    $inPath = Get-Command link.exe -ErrorAction SilentlyContinue |
        Where-Object { $_.Source -match 'MSVC' } |
        Select-Object -First 1
    if ($inPath) {
        return $inPath.Source
    }

    $sysroot = (rustc --print sysroot).Trim()
    $lld = Join-Path $sysroot 'lib\rustlib\x86_64-pc-windows-msvc\bin\gcc-ld\lld-link.exe'
    if (Test-Path $lld) {
        Write-Warning "MSVC link.exe not found; falling back to rustc bundled lld-link.exe"
        return $lld
    }

    throw "Could not locate MSVC link.exe or bundled lld-link.exe."
}

$hostLine = (rustc -vV | Select-String '^host:').ToString()
if ($hostLine -notmatch 'x86_64-pc-windows-msvc') {
    throw "Expected x86_64-pc-windows-msvc toolchain, got: $hostLine"
}

$linker = Find-MsvcLinker
Write-Host "Using release linker: $linker" -ForegroundColor Cyan

$env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = $linker

Push-Location $PSScriptRoot
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }

    $exe = Join-Path $PSScriptRoot 'target\release\pwsh-rs.exe'
    $kb = [math]::Round((Get-Item $exe).Length / 1KB, 1)
    Write-Host "Built $exe ($kb KB) with official MSVC linker." -ForegroundColor Green

    if ($Dist) {
        $distDir = Join-Path (Split-Path $PSScriptRoot -Parent) 'dist'
        New-Item -ItemType Directory -Force -Path $distDir | Out-Null
        Copy-Item -Force $exe (Join-Path $distDir 'pwsh-rs.exe')

        $cu = Join-Path (Split-Path $PSScriptRoot -Parent) 'coreutils\target\release\coreutils.exe'
        if (Test-Path $cu) {
            Copy-Item -Force $cu (Join-Path $distDir 'coreutils.exe')
            & (Join-Path $distDir 'coreutils.exe') coreutils-manager refresh
            Write-Host "Bundled portable dist at: $distDir (pwsh-rs.exe + coreutils.exe + 80 hardlinked tools)" -ForegroundColor Green
        } else {
            Write-Host "Bundled pwsh-rs.exe at: $distDir (coreutils.exe not found)" -ForegroundColor Yellow
        }
    }
} finally {
    Pop-Location
}
