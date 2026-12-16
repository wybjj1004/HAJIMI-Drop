#requires -Version 7
[CmdletBinding()]
param([switch]$Quick)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../../..')).Path
. "$PSScriptRoot/probe-common.ps1"
$release = Get-ProbeRelease $repo $env:CARGO_TARGET_DIR
$target = Join-Path $repo 'target'
$name = 's403-' + [guid]::NewGuid().ToString('N')
$dir = (New-Item -ItemType Directory -Path (Join-Path $target $name)).FullName
$data = (New-Item -ItemType Directory -Path "$dir/data").FullName
$inbox = (New-Item -ItemType Directory -Path "$dir/inbox").FullName
$events = "$data/events.txt"
$profileFile = "$data/profile.json"
$exe = "$dir/hajimi-desktop.exe"
$cli = "$dir/hajimi-drop.exe"
Write-Host $dir
Push-Location $repo
try {
    & pnpm --dir apps/desktop build
    if ($LASTEXITCODE) { throw 'frontend build' }
    & cargo build --release --offline --locked -p hajimi-cli -p hajimi-desktop --features hajimi-desktop/lifecycle-probe,hajimi-cli/probe-pipe
    if ($LASTEXITCODE) { throw 'probe build' }
    Copy-Item -LiteralPath "$release/hajimi-desktop.exe" -Destination $exe
    Copy-Item -LiteralPath "$release/hajimi-drop.exe" -Destination $cli
    # Restore ordinary release binaries (without probe features) before exercising the private copies.
    & cargo build --release --offline --locked -p hajimi-cli -p hajimi-desktop --features hajimi-desktop/custom-protocol
    if ($LASTEXITCODE) { throw 'release build' }
} finally { Pop-Location }
New-Item -ItemType File -Path "$dir/portable.flag" | Out-Null
@{schema_version=1;id='docs';name='Docs';rules=@(@{id='r';name='Sort';actions=@(@{type='rename';template='sorted.txt'})})} | ConvertTo-Json -Depth 8 | Set-Content $profileFile
@{schema_version=1;folders=@(@{id='inbox';profile_id='docs';mode='review';path=$inbox})} | ConvertTo-Json -Depth 5 | Set-Content "$data/watches.json"
$known = @{}
function Wait-ProbeEvent([string]$Pattern,[int]$Count=1) {
    $deadline = [datetime]::UtcNow.AddSeconds(30)
    while ([datetime]::UtcNow -lt $deadline) {
        if ($proc.HasExited) {throw "early exit $($proc.ExitCode)"}
        if ((Test-Path $events) -and @(Get-Content $events | Where-Object {$_ -match $Pattern}).Count -ge $Count) {return}
        Start-Sleep -Milliseconds 150
    }
    throw "event missing $Pattern"
}
function Invoke-ProbeStep([int]$Index) { New-Item -ItemType File -Path "$data/step-$Index" -Force | Out-Null }
function Measure-TrayState([string]$State) {
    if (!$Quick) { Start-Sleep -Seconds 30 }
    $n = if ($Quick) {1} else {5}
    for ($i=0; $i -lt $n; $i++) {
        if ($i) {Start-Sleep -Milliseconds 5100}
        $point = Read-TreeSample $State
        if ($proc.HasExited -or $point.processes -ne 1 -or $point.private -le 0 -or $point.private -ge 20000000) { throw "tray gate $State" }
    }
}
function Invoke-Apply([string]$Config,[string]$Source,[int]$Code,[string]$Pattern) {
    $output = & $cli run --config $Config --apply $Source 2>&1 | Out-String
    $actual = $LASTEXITCODE
    Add-Content "$dir/cli.txt" "exit=$actual $output"
    if ($actual -ne $Code -or $output -notmatch $Pattern) {throw "apply exit=$actual $output"}
}
$oldPipe = $env:HAJIMI_DROP_PIPE
$env:HAJIMI_DROP_PIPE = $name
$proc = $null
$second = $null
try {
    $proc = Start-Process -FilePath $exe -WorkingDirectory $dir -WindowStyle Hidden -PassThru -RedirectStandardError "$dir/stderr.txt"
    $rootCreated=Get-ProbeStart $proc
    [void](Read-TreeSample 'startup')
    Wait-ProbeEvent '^ready$'
    $second = Start-Process -FilePath $exe -WorkingDirectory $dir -WindowStyle Hidden -PassThru
    if (!$second.WaitForExit(8000) -or $second.ExitCode -ne 0) {throw 'second instance'}
    Add-Content "$dir/cli.txt" "second pid=$($second.Id) exit=$($second.ExitCode)"
    Measure-TrayState 'tray_initial'
    foreach ($round in 1,2) {
        Invoke-ProbeStep (2*$round-2)
        Wait-ProbeEvent '^open ' $round
        Start-Sleep -Seconds 3
        if ((Read-TreeSample "settings_$round").processes -lt 2) {throw 'no WebView descendants'}
        Invoke-ProbeStep (2*$round-1)
        Wait-ProbeEvent '^destroyed$' $round
        Start-Sleep -Seconds 4
        if ($round -eq 1) {
            'sample' | Set-Content "$dir/中文 文件.txt"
            Invoke-Apply $profileFile "$dir/中文 文件.txt" 0 '"outcome":\{"Applied"'
            Wait-ProbeEvent '^reply RunPaths .*Applied'
            if ((Get-Content "$dir/sorted.txt") -ne 'sample') {throw 'rename'}
            'review' | Set-Content "$dir/sample.pdf.exe"
            Invoke-Apply $profileFile "$dir/sample.pdf.exe" 1 'NeedsReview'
            Wait-ProbeEvent '^reply RunPaths .*NeedsReview'
            Wait-ProbeEvent '^notice 1 0 true$'
            Copy-Item -LiteralPath $profileFile -Destination "$dir/other.json"
            'keep' | Set-Content "$dir/other.txt"
            Invoke-Apply "$dir/other.json" "$dir/other.txt" 1 'ipc.profile_mismatch'
            Wait-ProbeEvent '^reply Rejected .*ProfileMismatch'
            if (!(Test-Path "$dir/sample.pdf.exe") -or !(Test-Path "$dir/other.txt")) {throw 'unexpected mutation'}
            'live' | Set-Content "$inbox/live.txt"
            Wait-ProbeEvent '^notice 1 0 true$' 2
            Measure-TrayState 'tray_after_close'
        } else { Measure-TrayState 'tray_after_minimize' }
    }
    Invoke-ProbeStep 4
    if (!$proc.WaitForExit(15000) -or $proc.ExitCode -ne 0) {throw 'host exit'}
    Start-Sleep -Seconds 5
    if ((Read-TreeSample 'after_exit').processes -ne 0) {throw 'residual process'}
    if (!(Select-String -Path $events -Pattern '^shutdown true true$' -Quiet)) {throw 'service/icon cleanup'}
    if (@(Get-Content $events | Where-Object {$_ -eq 'ready'}).Count -ne 1) {throw 'multiple hosts'}
    Get-Content $events
    Add-Content "$dir/cli.txt" "host pid=$($proc.Id) exit=$($proc.ExitCode)"
} finally {
    $env:HAJIMI_DROP_PIPE = $oldPipe
    if ($second -and !$second.HasExited) { $second.Kill(); $second.WaitForExit() }
    if ($proc -and !$proc.HasExited) {
        Invoke-ProbeStep 4
        if (!$proc.WaitForExit(20000)) { $proc.Kill(); $proc.WaitForExit() }
    }
}
