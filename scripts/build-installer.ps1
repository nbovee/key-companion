<#
.SYNOPSIS
    Builds release binaries and compiles the Inno Setup installer for Key Companion.

.DESCRIPTION
    Reads the workspace version from Cargo.toml, builds `cargo build --release --workspace`
    (unless `-SkipBuild` is specified), locates Inno Setup (`ISCC.exe`), and compiles
    `installer\key-companion.iss` into `target\installer\KeyCompanion-Setup-<version>.exe`.

.PARAMETER SkipBuild
    Skip `cargo build --release --workspace` and package the existing release binaries.
#>
[CmdletBinding()]
param(
    [switch]$SkipBuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$CargoToml = Join-Path $RepoRoot "Cargo.toml"
$IssPath = Join-Path $RepoRoot "installer\key-companion.iss"

function Get-WorkspaceVersion {
    $match = Select-String -Path $CargoToml -Pattern '^\s*version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if ($match) {
        return $match.Matches[0].Groups[1].Value
    }
    throw "Could not read workspace version from $CargoToml"
}

function Find-Iscc {
    $onPath = Get-Command "ISCC.exe" -ErrorAction SilentlyContinue
    if ($onPath) {
        return $onPath.Source
    }
    $candidates = @(
        (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe"),
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe"
    )
    foreach ($candidate in $candidates) {
        if (Test-Path $candidate) {
            return $candidate
        }
    }
    throw "Inno Setup (ISCC.exe) was not found. Install it with: winget install --id JRSoftware.InnoSetup --scope user"
}

$Version = Get-WorkspaceVersion
$Iscc = Find-Iscc

if (-not $SkipBuild) {
    Write-Host "Building Key Companion v$Version (release)..."
    Push-Location $RepoRoot
    try {
        & cargo build --release --workspace
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
}

foreach ($bin in @("key-companion-gui.exe", "key-companion.exe")) {
    $path = Join-Path $RepoRoot "target\release\$bin"
    if (-not (Test-Path $path)) {
        throw "Release binary not found: $path (re-run without -SkipBuild)"
    }
}

Write-Host "Compiling Inno Setup installer for v$Version..."
& $Iscc "/DMyAppVersion=$Version" $IssPath
if ($LASTEXITCODE -ne 0) {
    throw "ISCC.exe failed with exit code $LASTEXITCODE"
}

$OutputExe = Join-Path $RepoRoot "target\installer\KeyCompanion-Setup-$Version.exe"
$SizeMB = [Math]::Round((Get-Item $OutputExe).Length / 1MB, 2)
Write-Host ""
Write-Host "Built installer: $OutputExe ($SizeMB MB)"
