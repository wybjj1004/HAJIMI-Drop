#requires -Version 7
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/probe-common.ps1"
function New-SampleProcess([int]$Id,[int]$Parent,[long]$Created) {
    [pscustomobject]@{ProcessId=$Id; ParentProcessId=$Parent; CreationDate=[datetime]::new($Created); Name='test'; PrivatePageCount=100; WorkingSetSize=300}
}
$known=@{}
$rows=@((New-SampleProcess 3 2 300),(New-SampleProcess 2 1 200),(New-SampleProcess 1 0 100),(New-SampleProcess 4 0 400),(New-SampleProcess 5 0 50))
$point=Get-ProbeTree $rows $known 1 100 @($rows[3])
if (!$point.hostPresent -or $point.processes -ne 4 -or $point.private -ne 400 -or $point.ws -ne 1200) {throw 'tree totals'}
$rows=@($rows[0],(New-SampleProcess 1 0 700),(New-SampleProcess 6 1 800))
$point=Get-ProbeTree $rows $known 1 100 @()
if ($point.hostPresent -or $point.processes -ne 1 -or $point.tree[0].pid -ne 3) {throw 'reused PID or surviving descendant'}
if ((Get-ProbeTree @() $known 1 100 @()).processes) {throw 'empty tree'}
$missing=New-SampleProcess 1 0 100
$missing.PrivatePageCount=$null
$failed=$false
try { [void](Get-ProbeTree @($missing) @{} 1 100 @()) } catch { $failed=$true }
if (!$failed) {throw 'missing counter must invalidate a sample'}
foreach ($case in @(@(19999999,$false,$true),@(20000000,$false,$false),@(60000000,$true,$true),@(60000001,$true,$false))) {
    if ((Test-ProbeBudget $case[0] $case[1]) -ne $case[2]) {throw 'budget'}
}
# 修改点(回归验证): 额外覆盖未挂载盘符 Z:\，确保无对应 PSDrive 的 CI 环境也能稳定通过
if ((Get-ProbeRelease 'D:\repo' 'E:\outside') -ne 'E:\outside\release' -or (Get-ProbeRelease 'D:\repo' 'Z:\outside') -ne 'Z:\outside\release' -or (Get-ProbeRelease 'D:\repo' 'build') -ne 'D:\repo\build\release' -or (Get-ProbeRelease 'D:\repo' '') -ne 'D:\repo\target\release') {throw 'release path'}
Get-ChildItem -LiteralPath $PSScriptRoot -Filter '*.ps1' | ForEach-Object {
    $errors=$null
    [void][System.Management.Automation.Language.Parser]::ParseFile($_.FullName,[ref]$null,[ref]$errors)
    if ($errors) {throw ($errors | Out-String)}
}
Write-Host 'Probe path, attribution, residuals, budgets and syntax passed.'
