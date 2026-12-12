Set-Location -LiteralPath 'D:\Program_code\cloudflare_worker\HAJIMI-Drop'
$env:RUSTUP_HOME='E:\hajimi-tools\rustup'
$env:CARGO_HOME='E:\hajimi-tools\cargo'
$env:PATH='E:\hajimi-tools\cargo\bin;'+$env:PATH
$ErrorActionPreference='Stop'
$root=(Get-Location).Path
$evidence='docs/handoffs/evidence/S1-06'
$head=(& git rev-parse HEAD).Trim()
$branch=(& git branch --show-current).Trim()
if($head -ne '932282d1e37c952c3b62d5af3290dd763c058be8' -or $branch -ne 'stage/s1-core-engine'){throw 'Unexpected Git baseline'}
$allowed=@('crates/hajimi-core/src/matcher/evaluator.rs','crates/hajimi-core/src/matcher/metadata.rs','crates/hajimi-core/src/matcher/mod.rs','crates/hajimi-core/tests/evaluator_tests.rs','locales/en-US.json','locales/zh-CN.json','docs/handoffs/S1-06.md')
$changed=@(& git diff --name-only HEAD)
$untracked=@(& git ls-files --others --exclude-standard)
foreach($path in @($changed)+@($untracked)) {
    if($path -notin $allowed -and -not $path.StartsWith('docs/handoffs/evidence/S1-06/')){throw "Out of scope change: $path"}
}
$results=Get-Content -Raw -Encoding UTF8 "$evidence/verification-results.json" | ConvertFrom-Json
if(@($results|Where-Object exit_code -NE 0).Count){throw 'Final verification has nonzero exit'}
$completed=Get-Date -Format o
$handoff=Join-Path $root 'docs/handoffs/S1-06.md'
$text=[IO.File]::ReadAllText($handoff)
$text=$text.Replace('2026-12-13T05:06:30+08:00',$completed)
[IO.File]::WriteAllText($handoff,$text,(New-Object System.Text.UTF8Encoding($false)))
$paths=@($allowed)+@(Get-ChildItem -File -Recurse $evidence | Where-Object {$_.Name -notin @('file-hashes.sha256','exit-check.txt')} | ForEach-Object {$_.FullName.Substring($root.Length+1).Replace('\','/')})
$paths=@($paths|Sort-Object -Unique)
$first=@{}
$lines=foreach($path in $paths) {
    $hash=(Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash.ToLowerInvariant()
    $first[$path]=$hash
    "$hash  $path"
}
$lines | Set-Content -Encoding UTF8 "$evidence/file-hashes.sha256"
foreach($path in $paths) {
    $hash=(Get-FileHash -Algorithm SHA256 -LiteralPath $path).Hash.ToLowerInvariant()
    if($first[$path] -cne $hash){throw "Hash changed during exit: $path"}
}
$manifestHash=(Get-FileHash -Algorithm SHA256 "$evidence/file-hashes.sha256").Hash.ToLowerInvariant()
$status=@(& git status --short)
@(
    "COMPLETION=$completed",
    "EXIT_CHECK_END=$(Get-Date -Format o)",
    "HEAD=$head",
    "BRANCH=$branch",
    'COMMAND=scope allowlist + zero final verification exits + SHA256 manifest + immediate second per-file hash verification',
    "HASHED_FILE_COUNT=$($paths.Count)",
    'SECOND_HASH_PASS=identical for every manifest file',
    "MANIFEST_SHA256=$manifestHash",
    'EXCLUSIONS=file-hashes.sha256 and exit-check.txt (self-reference avoidance)',
    'PROTECTED_TRACKED_FILES=unchanged (all tracked modifications within explicit allowlist; includes no shared .planning, prior handoffs/evidence, Cargo/model/basic changes)',
    'BACKGROUND_TASKS=no background tasks reported by manage_task list before seal; all builds and verification calls synchronous and exited',
    'NO_GIT_WRITES=no commit/branch/worktree/push/merge/tag performed',
    'FINAL_STATE=handoff sealed; no further file writes; exit IDLE for stage-master independent verification',
    'GIT_STATUS_BEGIN',
    $status,
    'GIT_STATUS_END',
    'EXIT_CODE=0'
) | Set-Content -Encoding UTF8 "$evidence/exit-check.txt"
Get-Content -Encoding UTF8 "$evidence/exit-check.txt"
exit 0
