#requires -Version 7
[CmdletBinding()]
param([switch]$Quick)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../../..')).Path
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
    Copy-Item -LiteralPath "$target/release/hajimi-desktop.exe" -Destination $exe
    & cargo build --release --offline --locked -p hajimi-desktop --features custom-protocol
    if ($LASTEXITCODE) { throw 'ordinary Release build' }
} finally { Pop-Location }
New-Item -ItemType File -Path "$dir/portable.flag" | Out-Null
@{schema_version=1;id='docs';name='Docs';rules=@(@{id='r';name='Sort';target_kind='both';actions=@(@{type='rename';template='sorted-{name}'})})} | ConvertTo-Json -Depth 8 | Set-Content $profileFile
@{schema_version=1;folders=@(@{id='inbox';profile_id='docs';mode='review';path=$inbox})} | ConvertTo-Json -Depth 5 | Set-Content "$data/watches.json"
'automatic' | Set-Content "$inbox/auto.txt"
'review' | Set-Content "$inbox/review.txt"
'risk' | Set-Content "$inbox/risk.pdf.exe"
New-Item -ItemType Directory -Path "$inbox/folder" | Out-Null
'nested' | Set-Content "$inbox/folder/child.txt"
$known = @{}
function Read-TreeSample([string]$State) {
    $rows = @(Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId,Name,CreationDate,PrivatePageCount,WorkingSetSize)
    $web = @(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe' AND CommandLine LIKE '%$name%'" -Property ProcessId,CreationDate,CommandLine | Where-Object { $_.CommandLine -and $_.CommandLine.Contains("$data\webview",[StringComparison]::OrdinalIgnoreCase) })
    $live = @{}; foreach ($row in $rows) { $live[$row.ProcessId] = $row.CreationDate.Ticks }
    $members = @{}
    do {
        $before = $members.Count
        foreach ($row in $rows) {
            $id=$row.ProcessId; $created=$row.CreationDate.Ticks; $parent=$row.ParentProcessId
            $child=$known.ContainsKey($parent) -and $known[$parent] -le $created -and (!$live.ContainsKey($parent) -or $live[$parent] -eq $known[$parent])
            if (($id -eq $proc.Id -and !$proc.HasExited) -or $known[$id] -eq $created -or $child -or ($web | Where-Object { $_.ProcessId -eq $id -and $_.CreationDate.Ticks -eq $created })) {
                $known[$id]=$created
                $members[$id]=[ordered]@{pid=$id;ppid=$parent;created=$created;image=$row.Name;private=[long]$row.PrivatePageCount;ws=[long]$row.WorkingSetSize}
            }
        }
    } while ($before -ne $members.Count)
    $private=0L; $ws=0L; foreach ($item in $members.Values) { $private += $item.private; $ws += $item.ws }
    $sample=[pscustomobject]@{state=$State;time=[datetimeoffset]::Now.ToString('o');processes=$members.Count;private=$private;ws=$ws;tree=@($members.Values)}
    $sample | ConvertTo-Json -Depth 6 -Compress | Add-Content "$dir/samples.jsonl"
    Write-Host "$State n=$($members.Count) Private=$private WS=$ws"
    return $sample
}
function Wait-ProbeEvent([string]$Pattern,[int]$Count=1) {
    $deadline=[datetime]::UtcNow.AddSeconds(30)
    while ([datetime]::UtcNow -lt $deadline) {
        if ($proc.HasExited) { throw "early exit $($proc.ExitCode)" }
        if ((Test-Path $events) -and @(Get-Content $events | Where-Object { $_ -match $Pattern }).Count -ge $Count) { return }
        Start-Sleep -Milliseconds 150
    }
    throw "event missing $Pattern"
}
function Invoke-ProbeStep([int]$Index) { New-Item -ItemType File -Path "$data/step-$Index" | Out-Null }
function Measure-State([string]$State,[long]$Limit) {
    if (!$Quick) { Start-Sleep -Seconds 30 }
    $count=if ($Quick) { 1 } else { 5 }; $points=@()
    for ($i=0; $i -lt $count; $i++) {
        if ($i) { Start-Sleep -Seconds 5 }
        $points += Read-TreeSample $State
        if ($proc.HasExited) { throw "host exited during $State" }
    }
    $maximum=($points | Measure-Object -Property private -Maximum).Maximum
    if (($State -eq 'tray_hidden' -and $maximum -ge $Limit) -or ($State -eq 'floating_visible' -and $maximum -gt $Limit)) { throw "$State Private Bytes gate: $maximum >=/ > $Limit" }
}
$oldPipe=$env:HAJIMI_DROP_PIPE; $env:HAJIMI_DROP_PIPE=$name; $proc=$null
try {
    $proc=Start-Process -FilePath $exe -WorkingDirectory $dir -WindowStyle Hidden -PassThru -RedirectStandardError "$dir/stderr.txt"
    Wait-ProbeEvent '^ready$'
    $second=Start-Process -FilePath $exe -WorkingDirectory $dir -WindowStyle Hidden -PassThru -RedirectStandardError "$dir/second.stderr.txt"
    if (!$second.WaitForExit(8000) -or $second.ExitCode -ne 0) { throw "single-instance exit=$($second.ExitCode)" }
    Measure-State 'tray_hidden' 20000000
    Invoke-ProbeStep 0; Wait-ProbeEvent '^floating_show hwnd=\d+ dpi=\d+ width=\d+ height=\d+ x=\d+ y=\d+ visible=True gdi=\d+ user=\d+$'
    Measure-State 'floating_visible' 60000000
    Invoke-ProbeStep 1; Wait-ProbeEvent '^floating_moved x=321 y=246$'
    $positionDeadline = [datetime]::UtcNow.AddSeconds(5)
    do {
        $saved = if (Test-Path "$data/floating.json") { Get-Content "$data/floating.json" -Raw | ConvertFrom-Json } else { $null }
        if ($saved -and $saved.position -and $saved.position[0] -eq 321 -and $saved.position[1] -eq 246) { break }
        Start-Sleep -Milliseconds 100
    } while ([datetime]::UtcNow -lt $positionDeadline)
    if (!$saved -or !$saved.position -or $saved.position[0] -ne 321 -or $saved.position[1] -ne 246) { throw 'floating position was not persisted' }
    Invoke-ProbeStep 2; Wait-ProbeEvent '^floating_hide hwnd='
    Invoke-ProbeStep 3; Wait-ProbeEvent '^floating_destroyed gdi=\d+ user=\d+$'
    Invoke-ProbeStep 4; Wait-ProbeEvent '^floating_rebuilt hwnd=\d+ dpi=\d+ width=\d+ height=\d+ x=321 y=246 visible=True gdi=\d+ user=\d+$'
    Invoke-ProbeStep 5; Wait-ProbeEvent '^route_auto submitted paths=2 preview=False$'; Wait-ProbeEvent '^native_drop paths=2 preview=false$'; Wait-ProbeEvent '^pending_previews count=0$'
    if (!(Test-Path "$inbox/sorted-auto") -or !(Test-Path "$inbox/sorted-folder/child.txt") -or (Test-Path "$inbox/auto.txt") -or (Test-Path "$inbox/folder")) { throw 'low-risk mixed file/directory batch did not apply through the shared scheduler' }
    Invoke-ProbeStep 6; Wait-ProbeEvent '^route_preview submitted paths=1 preview=True$'; Wait-ProbeEvent '^native_drop paths=1 preview=true$'; Wait-ProbeEvent '^pending_previews count=1$'; Wait-ProbeEvent '^preview_window_open id=drop-\d+-\d+ label=settings$'
    if (!(Test-Path "$inbox/review.txt")) { throw 'preview route mutated source' }
    Invoke-ProbeStep 7; Wait-ProbeEvent '^route_risk submitted paths=1 preview=True$'; Wait-ProbeEvent '^native_drop paths=1 preview=true$' 2; Wait-ProbeEvent '^pending_previews count=2$'; Wait-ProbeEvent '^preview_window_open id=drop-\d+-\d+ label=settings$' 2
    if (!(Test-Path "$inbox/review.txt") -or !(Test-Path "$inbox/risk.pdf.exe") -or (Test-Path "$inbox/sorted-review") -or (Test-Path "$inbox/sorted-risk.pdf")) { throw 'preview routing must leave both unapproved source items untouched' }
    Invoke-ProbeStep 8; Wait-ProbeEvent '^open '
    Start-Sleep -Seconds 3
    Measure-State 'settings_open' 60000000
    Invoke-ProbeStep 9; Wait-ProbeEvent '^destroyed$'
    Start-Sleep -Seconds 3
    Measure-State 'settings_closed' 20000000
    Invoke-ProbeStep 10; Wait-ProbeEvent '^open ' 2
    # Let the second WebView finish attaching before deliberately exercising its minimize path.
    Start-Sleep -Seconds 3
    Invoke-ProbeStep 11; Wait-ProbeEvent '^minimize '
    Invoke-ProbeStep 12
    if (!$proc.WaitForExit(20000) -or $proc.ExitCode -ne 0) { throw "host exit=$($proc.ExitCode)" }
    if ((Get-Content $events | Where-Object { $_ -eq 'ready' }).Count -ne 1) { throw 'single-instance host evidence missing' }
    Get-Content $events
    Write-Host "Host exit=$($proc.ExitCode); evidence retained at $dir"
} finally {
    $env:HAJIMI_DROP_PIPE=$oldPipe
    if ($proc -and !$proc.HasExited) { Invoke-ProbeStep 12; if (!$proc.WaitForExit(20000)) { $proc.Kill(); $proc.WaitForExit() } }
}
