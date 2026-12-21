<#
.SYNOPSIS
    Builds a patched opendeck-akp03 Windows binary with real Key Down/Up & Long Press
    support enabled for MiraBox/FHOOU N3 V2 (VID=0x6602, PID=0x1002) running HSV293N3en_keydown.bin.
.DESCRIPTION
    Copies upstream opendeck-akp03 source to a temporary staging directory, applies
    firmware_patch/opendeck-akp03-v2-press.patch cleanly via `git apply`, builds the
    release binary via `cargo build --release`, and copies the resulting executable
    into firmware_patch/out/opendeck-akp03-win.exe. Does NOT modify refs/ or OpenDeck.
#>
[CmdletBinding()]
param(
    [string]$SourceDir = "",
    [string]$OutDir = ""
)

$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot  = Split-Path -Parent $ScriptDir
$PatchFile = Join-Path $ScriptDir "opendeck-akp03-v2-press.patch"

if (-not $OutDir) {
    $OutDir = Join-Path $ScriptDir "out"
}

if (-not $SourceDir) {
    $candidates = @(
        (Join-Path $RepoRoot "refs\opendeck-akp03")
    )
    foreach ($c in $candidates) {
        if (Test-Path (Join-Path $c "Cargo.toml")) {
            $SourceDir = $c
            break
        }
    }
}

if (-not $SourceDir -or -not (Test-Path (Join-Path $SourceDir "Cargo.toml"))) {
    throw "Could not find opendeck-akp03 source directory. Pass -SourceDir <path>."
}

$StageDir = Join-Path ([System.IO.Path]::GetTempPath()) ("opendeck-akp03-v2-press-" + [Guid]::NewGuid().ToString("N"))
try {
    Write-Host "Staging opendeck-akp03 from $SourceDir -> $StageDir"
    Copy-Item -Path $SourceDir -Destination $StageDir -Recurse -Force

    Push-Location $StageDir
    try {
        Write-Host "Applying patch $PatchFile"
        git apply --check --ignore-whitespace $PatchFile
        if ($LASTEXITCODE -ne 0) { throw "git apply --check failed with exit code $LASTEXITCODE" }
        git apply --ignore-whitespace $PatchFile
        if ($LASTEXITCODE -ne 0) { throw "git apply failed with exit code $LASTEXITCODE" }

        Write-Host "Building release binary (cargo build --release)..."
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed with exit code $LASTEXITCODE" }
    } finally {
        Pop-Location
    }

    New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
    $BuiltExe = Join-Path $StageDir "target\release\opendeck-akp03.exe"
    $DestExe  = Join-Path $OutDir "opendeck-akp03-win.exe"
    Copy-Item -Path $BuiltExe -Destination $DestExe -Force
    Write-Host "Built patched plugin binary: $DestExe"
} finally {
    if (Test-Path $StageDir) {
        Remove-Item -Path $StageDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
