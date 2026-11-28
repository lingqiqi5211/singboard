[CmdletBinding()]
param([switch]$Dev)

$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '..')
try {
    cargo build --locked --release -p singboard-service
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    if ($Dev) {
        cargo run --locked -p singboard-desktop
        exit $LASTEXITCODE
    }

    cargo build --locked --release -p singboard-desktop
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $metadata = cargo metadata --format-version 1 --locked --no-deps | ConvertFrom-Json
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $releaseDir = Join-Path $metadata.target_directory 'release'
    # The updater and both existing installers use this distribution filename.
    Copy-Item (Join-Path $releaseDir 'singboard-desktop.exe') (Join-Path $releaseDir 'singboard.exe') -Force
} finally {
    Pop-Location
}
