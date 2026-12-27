# Produce a Windows x64 archive that does not need PowerShell or Cargo at runtime.
[CmdletBinding()]
param(
    [string]$TargetDir = 'target',
    [string]$OutputDir = 'dist',
    [switch]$Pilot
)
$ErrorActionPreference = 'Stop'
Push-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
$previousStrip = $env:CARGO_PROFILE_RELEASE_STRIP
try {
    if ((rustc -vV) -notcontains 'host: x86_64-pc-windows-gnu') {
        throw 'Use the pinned Windows x64 GNU toolchain to embed the application icon.'
    }
    $env:CARGO_PROFILE_RELEASE_STRIP = 'symbols'
    $features = if ($Pilot) { 'pilot' } else { 'desktop' }
    cargo build --release --locked --features $features --target-dir $TargetDir
    if ($LASTEXITCODE) { throw "Release build failed ($LASTEXITCODE)" }
    $binary = Join-Path $TargetDir 'release\navo.exe'
    New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
    $name = if ($Pilot) { 'Navo-pilot-windows-x64.zip' } else { 'Navo-windows-x64.zip' }
    $zip = Join-Path $OutputDir $name
    $instructions = if ($Pilot) { 'docs\PILOT.txt' } else { 'docs\START.txt' }
    Compress-Archive -LiteralPath $binary, $instructions -DestinationPath $zip -Force
    Get-FileHash -Algorithm SHA256 -LiteralPath $zip
} finally {
    $env:CARGO_PROFILE_RELEASE_STRIP = $previousStrip
    Pop-Location
}
