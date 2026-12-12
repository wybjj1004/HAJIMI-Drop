Set-Location -LiteralPath 'D:\Program_code\cloudflare_worker\HAJIMI-Drop'
$ErrorActionPreference='Stop'
$root='docs/handoffs/evidence/S1-07'
$expected='8f51e6967619a48a7d9e1b41e0ab4d91c23c85bf'
$head=git rev-parse HEAD
if($LASTEXITCODE -ne 0 -or $head -cne $expected){throw 'HEAD mismatch'}
$branch=git branch --show-current
if($LASTEXITCODE -ne 0 -or $branch -cne 'stage/s1-core-engine'){throw 'Branch mismatch'}
$allowed=@('crates/hajimi-core/src/lib.rs','crates/hajimi-core/src/matcher/metadata.rs','crates/hajimi-core/src/matcher/mod.rs','crates/hajimi-core/src/planner.rs','crates/hajimi-core/src/legacy_import.rs','crates/hajimi-core/tests/planner_tests.rs','crates/hajimi-core/tests/legacy_import_tests.rs','crates/hajimi-core/tests/fixtures/legacy-dropit-synthetic.ini','locales/en-US.json','locales/zh-CN.json','docs/handoffs/S1-07.md')
$modified=@(git diff --name-only HEAD)
if($LASTEXITCODE -ne 0){throw 'Diff failed'}
$untracked=@(git ls-files --others --exclude-standard)
if($LASTEXITCODE -ne 0){throw 'Untracked listing failed'}
foreach($file in @($modified)+@($untracked)){
    if($file -notin $allowed -and !$file.StartsWith('docs/handoffs/evidence/S1-07/')){throw "Out-of-scope: $file"}
}
git diff --quiet -- .planning Cargo.toml Cargo.lock crates/hajimi-core/Cargo.toml crates/hajimi-core/src/model.rs docs/workflow docs/plans docs/architecture.md docs/specs
if($LASTEXITCODE -ne 0){throw 'Protected tracked files changed'}
$results=Get-Content -Raw -Encoding UTF8 "$root/verification-results.json"|ConvertFrom-Json
if(@($results|Where-Object exit_code -NE 0).Count){throw 'Verification gate failed'}
$files=@($allowed)+@(Get-ChildItem $root -Recurse -File|ForEach-Object{$_.FullName.Substring((Get-Location).Path.Length+1).Replace('\','/')})
$files=@($files|Where-Object{$_ -notmatch '/(file-hashes.sha256|exit-check.txt)$'}|Sort-Object -Unique)
$hashes=@{}
$rows=foreach($file in $files){$hash=(Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash; $hashes[$file]=$hash; "$hash  $file"}
$rows|Set-Content -Encoding UTF8 "$root/file-hashes.sha256"
foreach($file in $files){if((Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash -cne $hashes[$file]){throw "Unstable file: $file"}}
$status=git status --short
@("SEALED_AT=$(Get-Date -Format o)","HEAD=$head","BRANCH=$branch",'GIT_WRITE_OPERATIONS=none','PROTECTED_TRACKED_FILES=unchanged',"HASHED_FILES=$($files.Count)",'HASH_SECOND_PASS=identical','ALL_REQUIRED_VERIFICATION_EXIT_CODES=0','BACKGROUND_TASKS=none (tool confirmed 05:44:45; no subsequent async tasks)','BUILD_TASKS=all exited','SOURCE_DISK_ACTIONS=none','NO_EDITS_AFTER_SEAL=true','FINAL_STATE=IDLE; awaiting stage-master independent verification','EXCLUDED_SELF_REFERENTIAL_FILES=file-hashes.sha256,exit-check.txt','STATUS_BEGIN',$status,'STATUS_END','EXIT_CODE=0')|Set-Content -Encoding UTF8 "$root/exit-check.txt"
Get-Content -Encoding UTF8 "$root/exit-check.txt"
exit 0
