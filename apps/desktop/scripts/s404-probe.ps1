#requires -Version 7
[CmdletBinding()]
param([switch]$Quick)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../../..')).Path
. "$PSScriptRoot/probe-common.ps1"
$release = Get-ProbeRelease $repo $env:CARGO_TARGET_DIR
$target = Join-Path $repo 'target'
$name = 's404-' + [guid]::NewGuid().ToString('N')
$dir = (New-Item -ItemType Directory -Path (Join-Path $target $name)).FullName
$data = (New-Item -ItemType Directory -Path "$dir/data").FullName
$inbox = (New-Item -ItemType Directory -Path "$dir/inbox").FullName
$events = "$data/events.txt"
$profileFile = "$data/profile.json"
$exe = "$dir/hajimi-desktop.exe"
Write-Host "Evidence: $dir"
Push-Location $repo
try {
    & pnpm --dir apps/desktop build
    if ($LASTEXITCODE) { throw 'frontend build' }
    & cargo build --release --offline --locked -p hajimi-desktop --features lifecycle-probe
    if ($LASTEXITCODE) { throw 'isolated Release probe build' }
    Copy-Item -LiteralPath "$release/hajimi-desktop.exe" -Destination $exe
    & cargo build --release --offline --locked -p hajimi-desktop --features custom-protocol
    if ($LASTEXITCODE) { throw 'ordinary Release build' }
} finally { Pop-Location }
New-Item -ItemType File -Path "$dir/portable.flag" | Out-Null
New-Item -ItemType File -Path "$data/check-floating-saves" | Out-Null
@{schema_version=1;id='docs';name='Docs';rules=@(@{id='r';name='Sort';target_kind='both';actions=@(@{type='rename';template='sorted-{name}'})})} | ConvertTo-Json -Depth 8 | Set-Content $profileFile
@{schema_version=1;folders=@(@{id='inbox';profile_id='docs';mode='review';path=$inbox})} | ConvertTo-Json -Depth 5 | Set-Content "$data/watches.json"
'automatic' | Set-Content "$inbox/auto.txt"
'review' | Set-Content "$inbox/review.txt"
'risk' | Set-Content "$inbox/risk.pdf.exe"
New-Item -ItemType Directory -Path "$inbox/folder" | Out-Null
'nested' | Set-Content "$inbox/folder/child.txt"
$known = @{}
function Wait-ProbeEvent([string]$Pattern,[int]$Count=1) {
    $deadline=[datetime]::UtcNow.AddSeconds(30)
    while ([datetime]::UtcNow -lt $deadline) {
        if ($proc.HasExited) { throw "early exit $($proc.ExitCode)" }
        if ((Test-Path $events) -and @(Get-Content $events | Where-Object { $_ -match $Pattern }).Count -ge $Count) { return }
        Start-Sleep -Milliseconds 150
    }
    throw "event missing $Pattern"
}
function Invoke-ProbeStep([int]$Index) {
    New-Item -ItemType File -Path "$data/step-$Index" -Force | Out-Null
    [void](Read-TreeSample "transition_$Index")
}
function Measure-State([string]$State,[bool]$Visible=$false) {
    if (!$Quick) { Start-Sleep -Seconds 30 }
    $count=if ($Quick) { 1 } else { 5 }; $points=@()
    for ($i=0; $i -lt $count; $i++) {
        if ($i) {
            $remaining=5100-$clock.ElapsedMilliseconds
            if ($remaining -gt 0) { Start-Sleep -Milliseconds $remaining }
        }
        $clock=[Diagnostics.Stopwatch]::StartNew()
        $point=Read-TreeSample $State
        if ($proc.HasExited -or !$point.hostPresent) { throw "host exited during $State" }
        if ($State -eq 'settings_open') {
            if ($point.processes -lt 2) { throw 'missing WebView tree' }
        } elseif ($point.processes -ne 1) { throw "unexpected descendants during $State" }
        $points+=$point
    }
    $maximum=[long]($points | Measure-Object -Property private -Maximum).Maximum
    $wsMax=[long]($points | Measure-Object -Property ws -Maximum).Maximum
    [pscustomobject]@{state=$State; quick=[bool]$Quick; count=$count; floatingVisible=$Visible;
        private=$maximum;privateMB=$maximum/1e6;privateMiB=$maximum/1MB;ws=$wsMax;wsMB=$wsMax/1e6;wsMiB=$wsMax/1MB} |
        ConvertTo-Json -Compress | Add-Content -LiteralPath "$dir/maxima.jsonl"
    if ($State -ne 'settings_open' -and !(Test-ProbeBudget $maximum $Visible)) { throw "$State Private Bytes gate: $maximum" }
}
$oldPipe=$env:HAJIMI_DROP_PIPE; $env:HAJIMI_DROP_PIPE=$name; $proc=$null
try {
    $proc=Start-Process -FilePath $exe -WorkingDirectory $dir -WindowStyle Hidden -PassThru -RedirectStandardError "$dir/stderr.txt"
    $rootCreated=Get-ProbeStart $proc
    [void](Read-TreeSample 'startup')
    Wait-ProbeEvent '^ready$'
    $second=Start-Process -FilePath $exe -WorkingDirectory $dir -WindowStyle Hidden -PassThru -RedirectStandardError "$dir/second.stderr.txt"
    if (!$second.WaitForExit(8000) -or $second.ExitCode -ne 0) { throw "single-instance exit=$($second.ExitCode)" }
    Wait-ProbeEvent '^floating_initially_hidden$'
    Measure-State 'tray_hidden'
    Invoke-ProbeStep 0; Wait-ProbeEvent '^floating_show hwnd=\d+ dpi=\d+ width=\d+ height=\d+ x=\d+ y=\d+ visible=True gdi=\d+ user=\d+$'
    Measure-State 'floating_visible' $true
    Invoke-ProbeStep 1; Wait-ProbeEvent '^floating_moved x=321 y=246$'
    $positionDeadline = [datetime]::UtcNow.AddSeconds(5)
    do {
        $saved = if (Test-Path "$data/floating.json") { Get-Content "$data/floating.json" -Raw | ConvertFrom-Json } else { $null }
        if ($saved -and $saved.position -and $saved.position[0] -eq 321 -and $saved.position[1] -eq 246) { break }
        Start-Sleep -Milliseconds 100
    } while ([datetime]::UtcNow -lt $positionDeadline)
    if (!$saved -or !$saved.position -or $saved.position[0] -ne 321 -or $saved.position[1] -ne 246) { throw 'floating position was not persisted' }
    Invoke-ProbeStep 2; Wait-ProbeEvent '^floating_hide hwnd=.* visible=false '
    Wait-ProbeEvent '^floating_saved visible=false x=321 y=246 opacity=54$'
    Wait-ProbeEvent '^floating_paint center=[0-9a-f]{6} beside=[0-9a-f]{6} alpha=224$'
    Wait-ProbeEvent '^floating_saved visible=true x=321 y=246 opacity=88$'
    Invoke-ProbeStep 3; Wait-ProbeEvent '^floating_destroyed gdi=\d+ user=\d+$'
    Measure-State 'floating_destroyed'
    Invoke-ProbeStep 4; Wait-ProbeEvent '^floating_rebuilt hwnd=\d+ dpi=\d+ width=\d+ height=\d+ x=321 y=246 visible=True gdi=\d+ user=\d+$'
    Invoke-ProbeStep 5; Wait-ProbeEvent '^route_auto submitted paths=2 preview=False$'; Wait-ProbeEvent '^native_drop paths=2 preview=false$'; Wait-ProbeEvent '^pending_previews count=0$'
    if (!(Test-Path "$inbox/sorted-auto") -or !(Test-Path "$inbox/sorted-folder/child.txt") -or (Test-Path "$inbox/auto.txt") -or (Test-Path "$inbox/folder")) { throw 'low-risk mixed file/directory batch did not apply through the shared scheduler' }
    Invoke-ProbeStep 6; Wait-ProbeEvent '^route_preview submitted paths=1 preview=True$'; Wait-ProbeEvent '^native_drop paths=1 preview=true$'; Wait-ProbeEvent '^pending_previews count=1$'; Wait-ProbeEvent '^preview_window_open id=drop-\d+-\d+ label=settings$'
    if (!(Test-Path "$inbox/review.txt")) { throw 'preview route mutated source' }
    Invoke-ProbeStep 7; Wait-ProbeEvent '^route_risk submitted paths=1 preview=True$'; Wait-ProbeEvent '^native_drop paths=1 preview=true$' 2; Wait-ProbeEvent '^pending_previews count=2$'; Wait-ProbeEvent '^preview_window_open id=drop-\d+-\d+ label=settings$' 2
    if (!(Test-Path "$inbox/review.txt") -or !(Test-Path "$inbox/risk.pdf.exe") -or (Test-Path "$inbox/sorted-review") -or (Test-Path "$inbox/sorted-risk.pdf")) { throw 'preview routing must leave both unapproved source items untouched' }
    Invoke-ProbeStep 8; Wait-ProbeEvent '^open '
    if ($Quick) { Start-Sleep -Seconds 3 }
    Measure-State 'settings_open' $true
    Invoke-ProbeStep 9; Wait-ProbeEvent '^destroyed$'
    if ($Quick) { Start-Sleep -Seconds 3 }
    Wait-ProbeEvent '^settings_closed floating_visible=true$'
    Measure-State 'settings_closed' $true
    Invoke-ProbeStep 10; Wait-ProbeEvent '^open ' 2
    # Let the second WebView finish attaching before deliberately exercising its minimize path.
    Start-Sleep -Seconds 3
    Invoke-ProbeStep 11; Wait-ProbeEvent '^minimize '
    Wait-ProbeEvent '^destroyed$' 2
    [void](Read-TreeSample 'minimized')
    Invoke-ProbeStep 12
    if (!$proc.WaitForExit(20000)) { throw "host exit timeout" }
    $proc.ExitCode | Set-Content "$dir/exit.txt"
    Start-Sleep -Seconds 5
    if ((Read-TreeSample 'after_exit').processes -ne 0) {throw 'residual process'}
    if ($proc.ExitCode -ne 0) {throw "host exit=$($proc.ExitCode)"}
    if (!(Select-String -LiteralPath $events -Pattern '^shutdown true true$' -Quiet)) {throw 'service/icon cleanup'}
    if ((Get-Content $events | Where-Object { $_ -eq 'ready' }).Count -ne 1) { throw 'single-instance host evidence missing' }
    Get-Content $events
    Write-Host "Host exit=$($proc.ExitCode); evidence retained at $dir"
} finally {
    $env:HAJIMI_DROP_PIPE=$oldPipe
    if ($second -and !$second.HasExited) { $second.Kill(); $second.WaitForExit() }
    if ($proc -and !$proc.HasExited) { New-Item -ItemType File -Path "$data/step-12" -Force | Out-Null; if (!$proc.WaitForExit(20000)) { $proc.Kill(); $proc.WaitForExit() } }
}
