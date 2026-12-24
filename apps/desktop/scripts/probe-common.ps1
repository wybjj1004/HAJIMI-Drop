# Shared by the two isolated probes. No discovery outside the launcher's process tree
# except WebView2 processes explicitly using this fixture's unique profile directory.
function Get-ProbeRelease([string]$RepoRoot,[string]$CargoTarget) {
    if (!$CargoTarget) { $CargoTarget='target' }
    # 修改点(修复 CI 无 E 盘报错): 改用 [IO.Path]::Combine 替代 Join-Path，避免纯路径计算时依赖不存在的 PSDrive
    [IO.Path]::Combine([IO.Path]::GetFullPath($CargoTarget,$RepoRoot), 'release')
}
function Test-ProbeBudget([long]$Bytes,[bool]$Visible) {
    return $Bytes -gt 0 -and $(if ($Visible) { $Bytes -le 60000000 } else { $Bytes -lt 20000000 })
}
function Get-ProbeTree($Rows,[hashtable]$Known,[long]$RootId,[long]$RootCreated,$Web) {
    $live=@{}; $profiles=@{}; $members=@{}
    foreach ($row in $Rows) { $live[[long]$row.ProcessId]=$row.CreationDate.Ticks }
    foreach ($row in $Web) { $profiles[[long]$row.ProcessId]=$row.CreationDate.Ticks }
    # Retain identities of observed descendants even after their parents exit.
    # An unrelated live generation cannot confer membership to its children.
    do {
        $before=$members.Count
        foreach ($row in $Rows) {
            $id=[long]$row.ProcessId; $created=$row.CreationDate.Ticks; $parent=[long]$row.ParentProcessId
            if ($null -eq $created -or $members.ContainsKey($id)) { continue }
            $child=$Known.ContainsKey($parent) -and $Known[$parent] -le $created -and (!$live.ContainsKey($parent) -or $live[$parent] -eq $Known[$parent])
            if (($id -eq $RootId -and $created -eq $RootCreated) -or $Known[$id] -eq $created -or $child -or $profiles[$id] -eq $created) {
                if ($null -eq $row.PrivatePageCount -or $null -eq $row.WorkingSetSize) { throw "missing memory counter for $id" }
                $Known[$id]=$created
                $members[$id]=[ordered]@{pid=$id;ppid=$parent;created=$created;image=$row.Name;private=[long]$row.PrivatePageCount;ws=[long]$row.WorkingSetSize}
            }
        }
    } while ($before -ne $members.Count)
    $privateBytes=0L; $ws=0L
    foreach ($item in $members.Values) { $privateBytes+=$item.private; $ws+=$item.ws }
    [pscustomobject]@{hostPresent=($live[$RootId] -eq $RootCreated); processes=$members.Count; private=$privateBytes; ws=$ws;
        privateMB=$privateBytes/1e6; privateMiB=$privateBytes/1MB; wsMB=$ws/1e6; wsMiB=$ws/1MB; tree=@($members.Values)}
}
function Read-TreeSample([string]$State) {
    $time=[datetimeoffset]::Now.ToString('o')
    $rows=@(Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId,Name,CreationDate,PrivatePageCount,WorkingSetSize)
    $web=@(Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe' AND CommandLine LIKE '%$name%'" -Property ProcessId,CreationDate,CommandLine | Where-Object { $_.CommandLine -and $_.CommandLine.Contains("$data\webview",[StringComparison]::OrdinalIgnoreCase) })
    $sample=Get-ProbeTree $rows $known $proc.Id $rootCreated $web
    $sample | Add-Member -NotePropertyMembers @{state=$State;time=$time;quick=[bool]$Quick}
    $sample | ConvertTo-Json -Depth 6 -Compress | Add-Content -LiteralPath "$dir/samples.jsonl"
    Write-Host "$State n=$($sample.processes) Private=$($sample.private) WS=$($sample.ws)"
    if (!$proc.HasExited -and !$sample.hostPresent) {throw 'host identity unavailable'}
    return $sample
}
function Get-ProbeStart($Process) {
    $root=Get-CimInstance Win32_Process -Filter "ProcessId=$($Process.Id)" -Property CreationDate
    if (!$root.CreationDate -or $Process.HasExited -or [math]::Abs(($root.CreationDate-$Process.StartTime).TotalMilliseconds) -gt 1) {throw 'host creation mismatch'}
    return $root.CreationDate.Ticks
}
