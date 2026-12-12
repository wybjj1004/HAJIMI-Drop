param()
Set-Location -LiteralPath 'D:\Program_code\cloudflare_worker\HAJIMI-Drop'
$env:RUSTUP_HOME = 'E:\hajimi-tools\rustup'
$env:CARGO_HOME = 'E:\hajimi-tools\cargo'
$env:PATH = 'E:\hajimi-tools\cargo\bin;' + $env:PATH
$ErrorActionPreference = 'Continue'
$root = 'docs/handoffs/evidence/S1-05'
$results = @()
function Run-Check($name, $command, [scriptblock]$body) {
    $path = Join-Path $root ($name + '.txt')
    "COMMAND=$command`nSTARTED=$([DateTimeOffset]::Now.ToString('o'))" | Set-Content -Encoding UTF8 $path
    $output = & $body 2>&1
    $code = $LASTEXITCODE
    $output | Out-String -Width 240 | Add-Content -Encoding UTF8 $path
    "`nEXIT_CODE=$code`nFINISHED=$([DateTimeOffset]::Now.ToString('o'))" | Add-Content -Encoding UTF8 $path
    $script:results += [pscustomobject]@{ name=$name; command=$command; exit_code=$code }
    Get-Content -Encoding UTF8 $path -Tail 8
}
Run-Check 'toolchain-final' 'rustup show active-toolchain; rustc -Vv; cargo -V' {
    rustup show active-toolchain
    rustc -Vv
    cargo -V
}
Run-Check 'tests-final' 'cargo test -p hajimi-core' { cargo test -p hajimi-core }
Run-Check 'clippy-final' 'cargo clippy -p hajimi-core --all-targets -- -D warnings' { cargo clippy -p hajimi-core --all-targets -- -D warnings }
Run-Check 'fmt-final' 'cargo fmt --check' { cargo fmt --check }
Run-Check 'dependencies-final' 'cargo tree -p hajimi-core' { cargo tree -p hajimi-core }
Run-Check 'diff-final' 'git diff --check -- Cargo.lock crates locales' { git diff --check -- Cargo.lock crates locales }
# New files are not covered by ordinary git diff. A no-index diff exits 1 for additions.
foreach ($file in @('crates/hajimi-core/src/matcher/metadata.rs', 'crates/hajimi-core/tests/matcher_metadata_tests.rs')) {
    $bad = @(Get-Content -Encoding UTF8 $file | Where-Object { $_ -match '\s+$' })
    if ($bad.Count -ne 0) { throw "Trailing whitespace in $file" }
}
function Flatten($node, $prefix) {
    foreach ($property in $node.PSObject.Properties) {
        $key = if ($prefix) { "$prefix.$($property.Name)" } else { $property.Name }
        if ($property.Value -is [pscustomobject]) { Flatten $property.Value $key }
        else { [pscustomobject]@{ Key=$key; Value=[string]$property.Value } }
    }
}
$localePath = Join-Path $root 'locales-final.txt'
"COMMAND=recursive bilingual locale leaf-key and placeholder parity; matcher source key coverage`nSTARTED=$([DateTimeOffset]::Now.ToString('o'))" | Set-Content -Encoding UTF8 $localePath
try {
    $en = @(Flatten (Get-Content -Raw -Encoding UTF8 locales/en-US.json | ConvertFrom-Json) '')
    $zh = @(Flatten (Get-Content -Raw -Encoding UTF8 locales/zh-CN.json | ConvertFrom-Json) '')
    if (@(Compare-Object @($en.Key | Sort-Object) @($zh.Key | Sort-Object)).Count) { throw 'Locale leaf keys differ' }
    foreach ($entry in $en) {
        $other = $zh | Where-Object Key -EQ $entry.Key
        $a = @([regex]::Matches($entry.Value, '\{([^{}]+)\}') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
        $b = @([regex]::Matches($other.Value, '\{([^{}]+)\}') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
        if (($a -join '|') -cne ($b -join '|')) { throw "Placeholder mismatch: $($entry.Key)" }
    }
    $source = (Get-Content -Raw crates/hajimi-core/src/matcher/*.rs) -join "`n"
    $keys = @([regex]::Matches($source, '"(matcher\.[a-z_]+)"') | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
    foreach ($key in $keys) {
        if ($key -notin $en.Key) { throw "Missing matcher key: $key" }
    }
    "LEAF_KEYS=$($en.Count)`nMATCHER_KEYS=$($keys -join ', ')`nAll leaf keys and placeholder sets agree; all emitted matcher keys covered.`nEXIT_CODE=0" | Add-Content -Encoding UTF8 $localePath
    $results += [pscustomobject]@{ name='locales-final'; command='recursive locale parity and matcher key coverage'; exit_code=0 }
} catch {
    $_ | Out-String | Add-Content -Encoding UTF8 $localePath
    'EXIT_CODE=1' | Add-Content -Encoding UTF8 $localePath
    $results += [pscustomobject]@{ name='locales-final'; command='recursive locale parity and matcher key coverage'; exit_code=1 }
}
Get-Content -Encoding UTF8 $localePath
$results | ConvertTo-Json | Set-Content -Encoding UTF8 (Join-Path $root 'verification-results.json')
if (@($results | Where-Object exit_code -NE 0).Count) { exit 1 }
exit 0
