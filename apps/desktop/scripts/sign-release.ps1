# 修改点(S6-06): Windows 离线 Ed25519 发布密钥生成、清单组装签名与验签封装脚本
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('keygen', 'sign', 'verify')]
    [string]$Action,

    [string]$OutDir,
    [string]$KeyFile,
    [string]$PublicKey,
    [string]$EnvelopePath,
    [string]$ManifestPath,

    # 可选：在 -Action sign 且未提供 -ManifestPath 时，直接根据发布产物计算 SHA-256 组装清单
    [string]$Version,
    [string]$PublishedAt,
    [string]$InstallerFile,
    [string]$InstallerUrl,
    [string]$PortableFile,
    [string]$PortableUrl,
    [string]$NotesUrl
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path

function Invoke-ReleaseSign {
    param([string[]]$ToolArgs)
    Push-Location $repoRoot
    try {
        & cargo run --offline --locked -p hajimi-core --example release_sign -- @ToolArgs
        if ($LASTEXITCODE -ne 0) {
            throw "release_sign exited with code $LASTEXITCODE"
        }
    } finally {
        Pop-Location
    }
}

switch ($Action) {
    'keygen' {
        if ([string]::IsNullOrWhiteSpace($OutDir)) {
            throw '-OutDir is required for -Action keygen'
        }
        Invoke-ReleaseSign -ToolArgs @('keygen', '--out-dir', $OutDir)
    }

    'sign' {
        if ([string]::IsNullOrWhiteSpace($KeyFile)) {
            throw '-KeyFile is required for -Action sign'
        }
        if ([string]::IsNullOrWhiteSpace($EnvelopePath)) {
            throw '-EnvelopePath is required for -Action sign'
        }

        $tempManifest = $null
        try {
            $inputManifest = $ManifestPath
            if ([string]::IsNullOrWhiteSpace($inputManifest)) {
                foreach ($req in @('Version', 'InstallerFile', 'InstallerUrl', 'PortableFile', 'PortableUrl', 'NotesUrl')) {
                    if ([string]::IsNullOrWhiteSpace((Get-Variable -Name $req -ValueOnly))) {
                        throw "-$req is required when -ManifestPath is omitted"
                    }
                }
                if ([string]::IsNullOrWhiteSpace($PublishedAt)) {
                    $PublishedAt = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
                }
                $installerHash = (Get-FileHash -Algorithm SHA256 -Path $InstallerFile).Hash.ToLowerInvariant()
                $portableHash = (Get-FileHash -Algorithm SHA256 -Path $PortableFile).Hash.ToLowerInvariant()
                $manifestObj = [ordered]@{
                    schema_version   = 1
                    version          = $Version
                    published_at     = $PublishedAt
                    installer_url    = $InstallerUrl
                    installer_sha256 = $installerHash
                    portable_url     = $PortableUrl
                    portable_sha256  = $portableHash
                    notes_url        = $NotesUrl
                }
                $tempManifest = Join-Path ([System.IO.Path]::GetTempPath()) ("hajimi-manifest-" + [Guid]::NewGuid().ToString('N') + '.json')
                $manifestObj | ConvertTo-Json -Depth 4 | Set-Content -Path $tempManifest -Encoding utf8NoBOM
                $inputManifest = $tempManifest
            }

            Invoke-ReleaseSign -ToolArgs @(
                'sign-manifest',
                '--key-file', $KeyFile,
                '--manifest', $inputManifest,
                '--out', $EnvelopePath
            )
        } finally {
            if ($tempManifest -and (Test-Path $tempManifest)) {
                Remove-Item -Force -ErrorAction SilentlyContinue $tempManifest
            }
        }
    }

    'verify' {
        if ([string]::IsNullOrWhiteSpace($PublicKey)) {
            throw '-PublicKey is required for -Action verify'
        }
        if ([string]::IsNullOrWhiteSpace($EnvelopePath)) {
            throw '-EnvelopePath is required for -Action verify'
        }
        Invoke-ReleaseSign -ToolArgs @(
            'verify-manifest',
            '--public-key', $PublicKey,
            '--envelope', $EnvelopePath
        )
    }
}
