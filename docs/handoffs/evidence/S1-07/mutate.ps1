Set-Location -LiteralPath 'D:\Program_code\cloudflare_worker\HAJIMI-Drop'
$path='crates/hajimi-core/src/planner.rs'
$utf8=New-Object System.Text.UTF8Encoding($false)
$original=[IO.File]::ReadAllText((Join-Path (Get-Location) $path))
try {
    $mutant=$original.Replace('chain.default_selected = chain.risks.is_empty();', 'chain.default_selected = !chain.risks.is_empty();')
    if($mutant -ceq $original){throw 'Mutation target not found'}
    [IO.File]::WriteAllText((Join-Path (Get-Location) $path),$mutant,$utf8)
    & ./docs/handoffs/evidence/S1-07/run.ps1 -Name mutation-chain-risk -Command 'cargo +stable test -p hajimi-core --test planner_tests'
    $riskExit=$LASTEXITCODE
} finally { [IO.File]::WriteAllText((Join-Path (Get-Location) $path),$original,$utf8) }
$path='crates/hajimi-core/src/legacy_import.rs'
$original=[IO.File]::ReadAllText((Join-Path (Get-Location) $path))
try {
    $mutant=$original.Replace('filter_mode: FilterMode::Any,','filter_mode: FilterMode::All,')
    if($mutant -ceq $original){throw 'Mutation target not found'}
    [IO.File]::WriteAllText((Join-Path (Get-Location) $path),$mutant,$utf8)
    & ./docs/handoffs/evidence/S1-07/run.ps1 -Name mutation-import-or -Command 'cargo +stable test -p hajimi-core --test legacy_import_tests'
    $orExit=$LASTEXITCODE
} finally { [IO.File]::WriteAllText((Join-Path (Get-Location) $path),$original,$utf8) }
if($riskExit -ne 101 -or $orExit -ne 101){throw "Unexpected mutation exit: $riskExit / $orExit"}
'Both mutations caught, originals restored.'
