$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath 'D:\Program_code\cloudflare_worker\HAJIMI-Drop'
$env:RUSTUP_HOME = 'E:\hajimi-tools\rustup'
$env:CARGO_HOME = 'E:\hajimi-tools\cargo'
$env:PATH = "E:\hajimi-tools\cargo\bin;$env:PATH"
$env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-msvc'
$here = $PSScriptRoot
$results = [ordered]@{ started = (Get-Date).ToString('o'); head = (git rev-parse HEAD) }
function Run-Gate([string]$name, [string]$command, [int]$expected = 0) {
    "COMMAND=$command" | Set-Content -Encoding UTF8 "$here/$name.txt"
    $output = & cmd /d /c "$command 2>&1"
    $code = $LASTEXITCODE
    $output | Add-Content -Encoding UTF8 "$here/$name.txt"
    $output | Write-Output
    "EXIT_CODE=$code" | Add-Content -Encoding UTF8 "$here/$name.txt"
    $results[$name] = $code
    if ($code -ne $expected) { throw "$name exited $code; expected $expected" }
}
Run-Gate 'toolchain' 'rustup show active-toolchain & rustc -Vv & cargo -V & cargo clippy -V & cargo fmt --version'
$path = Join-Path (Get-Location) 'crates/hajimi-core/src/planner.rs'
$bytes = [IO.File]::ReadAllBytes($path)
$text = [Text.Encoding]::UTF8.GetString($bytes)
$needle = 'chain.default_selected = chain.risks.is_empty();'
if (($text.Split(@($needle), [StringSplitOptions]::None)).Count -ne 2) { throw 'Mutation anchor not unique' }
try {
    [IO.File]::WriteAllText($path, $text.Replace($needle, 'chain.default_selected = !chain.risks.is_empty();'), [Text.UTF8Encoding]::new($false))
    Run-Gate 'mutation' 'cargo test -p hajimi-core --test planner_tests' 101
} finally {
    [IO.File]::WriteAllBytes($path, $bytes)
}
if ([Convert]::ToBase64String([IO.File]::ReadAllBytes($path)) -ne [Convert]::ToBase64String($bytes)) { throw 'Mutation restoration failed' }
Run-Gate 'test' 'cargo test -p hajimi-core'
Run-Gate 'clippy' 'cargo clippy -p hajimi-core --all-targets -- -D warnings'
Run-Gate 'fmt' 'cargo fmt --check'
Run-Gate 'dependencies' 'cargo tree -p hajimi-core --target all --edges normal,build,dev'
Run-Gate 'diff' 'git diff --check -- crates locales docs/handoffs/S1-07.md'
function Flatten($value, [string]$prefix, $map) {
    foreach ($p in $value.PSObject.Properties) {
        $key = if ($prefix) { "$prefix.$($p.Name)" } else { $p.Name }
        if ($p.Value -is [pscustomobject]) { Flatten $p.Value $key $map }
        else { $map[$key] = [string]$p.Value }
    }
}
$en = @{}; $zh = @{}
Flatten (Get-Content -Raw -Encoding UTF8 locales/en-US.json | ConvertFrom-Json) '' $en
Flatten (Get-Content -Raw -Encoding UTF8 locales/zh-CN.json | ConvertFrom-Json) '' $zh
if (Compare-Object @($en.Keys | Sort-Object) @($zh.Keys | Sort-Object)) { throw 'Locale keys differ' }
foreach ($key in $en.Keys) {
    $a = @([regex]::Matches($en[$key], '\{([^{}]+)\}') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
    $b = @([regex]::Matches($zh[$key], '\{([^{}]+)\}') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
    if (($a -join '|') -ne ($b -join '|')) { throw "Locale parameters differ: $key" }
}
$lines = @(Get-Content docs/handoffs/evidence/S1-07/file-hashes.sha256)
foreach ($line in $lines) {
    if ($line -notmatch '^([A-Fa-f0-9]{64})  (.+)$') { throw 'Invalid child manifest' }
    if ((Get-FileHash -Algorithm SHA256 -LiteralPath $Matches[2]).Hash -ne $Matches[1]) { throw "Child hash differs: $($Matches[2])" }
}
$source = (Get-ChildItem crates/hajimi-core/src -Filter *.rs -Recurse | ForEach-Object { Get-Content -Raw -Encoding UTF8 $_.FullName }) -join "`n"
$keys = @([regex]::Matches($source, '"((?:planner|legacy_import|risk|template|legacy_template|matcher|evaluator|action|profile)\.[a-z_]+)"') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
foreach ($key in $keys) { if (!$en.ContainsKey($key)) { throw "Missing emitted key: $key" } }
if ($en.Count -ne 71) { throw 'Expected 71 scalar leaves, including numeric schema metadata' }
$testLog = Get-Content -Raw -Encoding UTF8 "$here/test.txt"
$passed = ([regex]::Matches($testLog, 'test result: ok\. (\d+) passed; 0 failed;') | ForEach-Object { [int]$_.Groups[1].Value } | Measure-Object -Sum).Sum
if ($passed -ne 117) { throw "Unexpected passing count: $passed" }
"LOCALE_LEAF_KEYS=$($en.Count); KEY_AND_PARAMETER_SETS=equal; EMITTED_KEYS=$($keys.Count); PASSED=$passed; CHILD_HASHES=$($lines.Count); RESTORE=byte-identical; EXIT_CODE=0" | Set-Content -Encoding UTF8 "$here/audit.txt"
$results['locales'] = 0
$results['child_hashes'] = $lines.Count
$results['ended'] = (Get-Date).ToString('o')
$results | ConvertTo-Json | Set-Content -Encoding UTF8 "$here/results.json"
Write-Output 'Independent S1-07 gates completed.'
