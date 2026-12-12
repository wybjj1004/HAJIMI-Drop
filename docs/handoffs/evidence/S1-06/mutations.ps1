Set-Location -LiteralPath 'D:\Program_code\cloudflare_worker\HAJIMI-Drop'
$env:RUSTUP_HOME='E:\hajimi-tools\rustup'
$env:CARGO_HOME='E:\hajimi-tools\cargo'
$env:PATH='E:\hajimi-tools\cargo\bin;'+$env:PATH
$ErrorActionPreference='Stop'
$utf8=New-Object System.Text.UTF8Encoding($false)
$cases=@(
    @{name='mutation-continuation'; path='crates/hajimi-core/src/matcher/evaluator.rs'; from='self.stopped = !rule.continue_matching;'; to='self.stopped = rule.continue_matching;'; test='--test evaluator_tests'},
    @{name='mutation-unknown'; path='crates/hajimi-core/src/matcher/mod.rs'; from='!unknown && mode != FilterMode::Any'; to='(unknown || !unknown) && mode != FilterMode::Any'; test='--test evaluator_tests'},
    @{name='mutation-witness'; path='crates/hajimi-core/src/matcher/evaluator.rs'; from='witness = Some(index);'; to='witness = Some(0);'; test='--test evaluator_tests reasons_distinguish_all_none_and_only_actual_any_witness'}
)
foreach($case in $cases) {
    $path=Join-Path (Get-Location) $case.path
    $original=[IO.File]::ReadAllBytes($path)
    try {
        $text=[IO.File]::ReadAllText($path)
        if (-not $text.Contains($case.from)) { throw "Mutation target missing: $($case.name)" }
        [IO.File]::WriteAllText($path, $text.Replace($case.from,$case.to), $utf8)
        & ./docs/handoffs/evidence/S1-06/run.ps1 -Name $case.name -Command "cargo +stable test -p hajimi-core $($case.test)"
        $code=$LASTEXITCODE
        if ($code -ne 101) { throw "Mutation did not fail with cargo test 101: $($case.name): $code" }
    } finally {
        [IO.File]::WriteAllBytes($path,$original)
        "RESTORED_ORIGINAL_BYTES=True" | Add-Content -Encoding UTF8 "docs/handoffs/evidence/S1-06/$($case.name).txt"
    }
}
exit 0
