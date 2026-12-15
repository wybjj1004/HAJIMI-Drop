#requires -Version 7.4
# Run locally with locked dependencies cached and Windows integration tests authorized.
# Includes ALL workspace tests, including Windows integration and EXIF fixtures.
[CmdletBinding()]
param()
$ErrorActionPreference='Stop'
$PSNativeCommandUseErrorActionPreference=$true
Push-Location (Resolve-Path (Join-Path $PSScriptRoot '../../..'))
try {
    & "$PSScriptRoot/test-probes.ps1"
    pnpm --dir apps/desktop test
    pnpm --dir apps/desktop build
    cargo fmt --all -- --check
    cargo build --offline --locked --workspace
    cargo clippy --offline --locked --workspace --all-targets -- -D warnings
    foreach ($features in 'lifecycle-probe','custom-protocol') {
        cargo clippy --offline --locked -p hajimi-desktop --all-targets --features $features -- -D warnings
    }
    cargo test --offline --locked --workspace -j 2
} finally { Pop-Location }
