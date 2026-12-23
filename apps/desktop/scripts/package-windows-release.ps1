# 修改点(1.0.1 发行): Windows 发行打包脚本（默认版本升至 1.0.1，NSIS .exe 支持覆盖安装 + 便携 .zip + 无探针断言 + SHA256SUMS.txt）
param(
    [string]$Version = '1.0.1',
    [string]$OutDir = '',
    [switch]$SkipNsis
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$desktopDir = Join-Path $repoRoot 'apps\desktop'
$targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repoRoot 'target' }
$releaseDir = Join-Path $targetRoot 'release'
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $repoRoot "dist\release-$Version"
}

function Assert-NoProbeMarker {
    param(
        [Parameter(Mandatory = $true)][string]$BinaryPath,
        [Parameter(Mandatory = $true)][string[]]$ForbiddenAsciiMarkers
    )
    if (-not (Test-Path $BinaryPath)) {
        throw "Release binary missing: $BinaryPath"
    }
    $bytes = [System.IO.File]::ReadAllBytes($BinaryPath)
    $ascii = [System.Text.Encoding]::ASCII.GetString($bytes)
    foreach ($marker in $ForbiddenAsciiMarkers) {
        if ($ascii.Contains($marker)) {
            throw "Release hygiene violation: '$marker' found in $BinaryPath"
        }
    }
    Write-Host "[OK] Probe-free assertion passed for $(Split-Path -Leaf $BinaryPath)"
}

Push-Location $repoRoot
try {
    Write-Host "==> [1/5] Building frontend production bundle"
    & pnpm --dir $desktopDir build
    if ($LASTEXITCODE -ne 0) { throw "frontend build failed ($LASTEXITCODE)" }

    Write-Host "==> [2/5] Building Release CLI (hajimi-drop.exe, no probe-pipe)"
    & cargo build --offline --locked --release -p hajimi-cli
    if ($LASTEXITCODE -ne 0) { throw "hajimi-cli release build failed ($LASTEXITCODE)" }

    if (-not $SkipNsis) {
        Write-Host "==> [3/5] Building Desktop Release + NSIS installer (no lifecycle-probe)"
        Push-Location $desktopDir
        try {
            & pnpm tauri build --bundles nsis -- --offline --locked
            if ($LASTEXITCODE -ne 0) { throw "tauri NSIS build failed ($LASTEXITCODE)" }
        } finally {
            Pop-Location
        }
    } else {
        Write-Host "==> [3/5] Building Desktop Release binary (custom-protocol, -SkipNsis)"
        & cargo build --offline --locked --release -p hajimi-desktop --features custom-protocol
        if ($LASTEXITCODE -ne 0) { throw "hajimi-desktop release build failed ($LASTEXITCODE)" }
    }

    $desktopExe = Join-Path $releaseDir 'hajimi-desktop.exe'
    $cliExe = Join-Path $releaseDir 'hajimi-drop.exe'

    Write-Host "==> [4/5] Verifying Release binaries exclude lifecycle-probe / probe-pipe"
    Assert-NoProbeMarker -BinaryPath $desktopExe -ForbiddenAsciiMarkers @('isolated probe required', 'lifecycle-probe')
    Assert-NoProbeMarker -BinaryPath $cliExe -ForbiddenAsciiMarkers @('HAJIMI_DROP_PIPE', 'probe-pipe')

    Write-Host "==> [5/5] Assembling dist artifacts & SHA256SUMS.txt in $OutDir"
    if (Test-Path $OutDir) {
        Remove-Item -Recurse -Force $OutDir
    }
    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

    $artifacts = [System.Collections.Generic.List[string]]::new()

    if (-not $SkipNsis) {
        $nsisDir = Join-Path $releaseDir 'bundle\nsis'
        $nsisFiles = @(Get-ChildItem -Path $nsisDir -Filter '*.exe' -ErrorAction Stop | Sort-Object LastWriteTime -Descending)
        if ($nsisFiles.Count -eq 0) {
            throw "No NSIS installer .exe found under $nsisDir"
        }
        $installerSrc = $nsisFiles[0]
        $installerDst = Join-Path $OutDir $installerSrc.Name
        Copy-Item -Path $installerSrc.FullName -Destination $installerDst -Force
        $artifacts.Add($installerDst)
    }

    $stageDir = Join-Path ([System.IO.Path]::GetTempPath()) ("hajimi-portable-stage-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $stageDir | Out-Null
    try {
        Copy-Item -Path $desktopExe -Destination (Join-Path $stageDir 'hajimi-desktop.exe') -Force
        Copy-Item -Path $cliExe -Destination (Join-Path $stageDir 'hajimi-drop.exe') -Force
        Set-Content -Path (Join-Path $stageDir 'portable.flag') -Value "portable-mode=true" -Encoding utf8NoBOM
        Copy-Item -Path (Join-Path $repoRoot 'README.md') -Destination (Join-Path $stageDir 'README.md') -Force
        Copy-Item -Path (Join-Path $repoRoot 'LICENSE') -Destination (Join-Path $stageDir 'LICENSE') -Force

        $portableZip = Join-Path $OutDir "HAJIMI-Drop-$Version-windows-x64-portable.zip"
        Compress-Archive -Path (Join-Path $stageDir '*') -DestinationPath $portableZip -CompressionLevel Optimal -Force
        $artifacts.Add($portableZip)
    } finally {
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $stageDir
    }

    $sumLines = [System.Collections.Generic.List[string]]::new()
    foreach ($file in $artifacts) {
        $hash = (Get-FileHash -Algorithm SHA256 -Path $file).Hash.ToLowerInvariant()
        $leaf = Split-Path -Leaf $file
        $sumLines.Add("$hash  $leaf")
    }
    $sumsPath = Join-Path $OutDir 'SHA256SUMS.txt'
    $sumLines | Set-Content -Path $sumsPath -Encoding utf8NoBOM

    # 即时复核 SHA256SUMS.txt 与磁盘文件 100% 匹配
    foreach ($line in Get-Content -Path $sumsPath) {
        if ($line -match '^([0-9a-f]{64})  (.+)$') {
            $expected = $matches[1]
            $targetFile = Join-Path $OutDir $matches[2]
            $actual = (Get-FileHash -Algorithm SHA256 -Path $targetFile).Hash.ToLowerInvariant()
            if ($actual -ne $expected) {
                throw "SHA256 mismatch for $($matches[2]): expected $expected got $actual"
            }
        } else {
            throw "Malformed SHA256SUMS line: $line"
        }
    }

    Write-Host "==> Release packaging complete:"
    Get-ChildItem -Path $OutDir | Format-Table Name, Length, LastWriteTime -AutoSize
} finally {
    Pop-Location
}
