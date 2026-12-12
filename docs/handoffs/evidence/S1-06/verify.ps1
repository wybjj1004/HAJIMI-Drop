Set-Location -LiteralPath 'D:\Program_code\cloudflare_worker\HAJIMI-Drop'
$env:RUSTUP_HOME='E:\hajimi-tools\rustup'
$env:CARGO_HOME='E:\hajimi-tools\cargo'
$env:PATH='E:\hajimi-tools\cargo\bin;'+$env:PATH
$ErrorActionPreference='Stop'
$root='docs/handoffs/evidence/S1-06'
$results=@()
foreach($entry in @(
    @{name='toolchain-final'; command='rustup show active-toolchain & rustc +stable -Vv & cargo +stable -V'},
    @{name='tests-final'; command='cargo +stable test -p hajimi-core'},
    @{name='clippy-final'; command='cargo +stable clippy -p hajimi-core --all-targets -- -D warnings'},
    @{name='fmt-final'; command='cargo +stable fmt --check'},
    @{name='diff-final'; command='git diff --check'}
)) {
    & ./docs/handoffs/evidence/S1-06/run.ps1 -Name $entry.name -Command $entry.command
    $results += [pscustomobject]@{name=$entry.name; command=$entry.command; exit_code=$LASTEXITCODE}
}
function Flatten($node, $prefix) {
    foreach($property in $node.PSObject.Properties) {
        $key=if($prefix){"$prefix.$($property.Name)"}else{$property.Name}
        if($property.Value -is [pscustomobject]){Flatten $property.Value $key}
        else{[pscustomobject]@{Key=$key; Value=[string]$property.Value}}
    }
}
$lines=@("START=$(Get-Date -Format o)", 'COMMAND=recursive bilingual leaf-key/placeholder parity, emitted matcher/evaluator key coverage and Rust emission parameter integration test')
$code=0
try {
    $en=@(Flatten (Get-Content -Raw -Encoding UTF8 locales/en-US.json | ConvertFrom-Json) '')
    $zh=@(Flatten (Get-Content -Raw -Encoding UTF8 locales/zh-CN.json | ConvertFrom-Json) '')
    if(@(Compare-Object @($en.Key|Sort-Object) @($zh.Key|Sort-Object)).Count){throw 'Different leaf keys'}
    foreach($entry in $en) {
        $other=$zh|Where-Object Key -EQ $entry.Key
        $a=@([regex]::Matches($entry.Value,'\{([^{}]+)\}')|ForEach-Object{$_.Groups[1].Value}|Sort-Object -Unique)
        $b=@([regex]::Matches($other.Value,'\{([^{}]+)\}')|ForEach-Object{$_.Groups[1].Value}|Sort-Object -Unique)
        if(($a -join '|') -cne ($b -join '|')){throw "Parameter mismatch: $($entry.Key)"}
    }
    $source=(Get-Content -Raw -Encoding UTF8 crates/hajimi-core/src/matcher/*.rs)-join "`n"
    $keys=@([regex]::Matches($source,'"((?:matcher|evaluator)\.[a-z_]+)"')|ForEach-Object{$_.Groups[1].Value}|Sort-Object -Unique)
    foreach($key in $keys){if($key -notin $en.Key){throw "Missing emitted key: $key"}}
    foreach($path in @('crates/hajimi-core/src/matcher/evaluator.rs','crates/hajimi-core/tests/evaluator_tests.rs')) {
        if(@(Get-Content -Encoding UTF8 $path|Where-Object{$_ -match '\s+$'}).Count){throw "Trailing whitespace: $path"}
    }
    $lines += "LEAF_KEYS=$($en.Count)"
    $lines += "EMITTED_KEYS=$($keys -join ',')"
    $lines += 'All keys and placeholder sets agree. Actual evaluator reason/error parameter sets asserted by evaluator_tests.'
} catch {$lines += ($_|Out-String); $code=1}
$lines += "EXIT_CODE=$code"; $lines += "END=$(Get-Date -Format o)"
$lines | Set-Content -Encoding UTF8 "$root/locales-final.txt"
$lines | Write-Output
$results += [pscustomobject]@{name='locales-final'; command='recursive key/parameter parity and emission coverage'; exit_code=$code}
$results | ConvertTo-Json | Set-Content -Encoding UTF8 "$root/verification-results.json"
if(@($results|Where-Object exit_code -NE 0).Count){exit 1}
exit 0
