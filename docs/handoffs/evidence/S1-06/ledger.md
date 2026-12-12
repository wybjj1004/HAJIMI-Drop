# S1-06 execution plan and author ledger

## Scope / contract
- Supplied stage plan and user execution instruction are the approved scope; no new design interview or agents. No Git writes, shared planning edits, dependency additions, planner/import/actions.
- Baseline: clean stage/s1-core-engine at 932282d1e37c952c3b62d5af3290dd763c058be8. Read protocol, architecture, stage plan and S1-04/05 handoffs, model, matcher and tests.
- Model requested pro; this session has no model-setting/host-model verification interface. No model switch performed or verification claimed.
- Touch evaluator.rs, evaluator_tests.rs, matcher/mod.rs exports, minimal metadata.rs observation hook, both locales, this step's handoff/evidence only. Existing matches API stays bool and shares the same lazy reducer. No runtime callers exist yet; future planner consumes original rule indices.

## Design / implementation sequence
1. [x] Baseline 75 tests and toolchain evidence.
2. [x] Tests first: ordered stop/continue, disabled invalid configs, eager enabled validation, empty/target/unknown, accurate redacted reasons, renewed path/context, lazy/cache. Record API RED then compiling behavior RED.
3. [x] Minimal Evaluator::compile(&Profile), start(), Evaluation::next_match(&LazyFileContext) -> Option<RuleMatch>. Snapshot compiled config; compile enabled rules in source order before any matching. Disabled rules not compiled. Enabling/editing needs recompile. RuleMatch only original rule_index + LocalizedMessage.
4. [x] Reasons: All count (every condition known true), None count (every condition known false), Any actual true witness index only. Observe only evaluated conditions through MetadataMatcher; never replay matching for explanation.
5. [x] GREEN full suite; five-axis self-review and real restored mutation. Final test/clippy/fmt/locales verification with raw outputs and numeric exits.
6. [x] Handoff and final seal procedure prepared; final execution/hash/scope results are authoritative in exit-check.txt. All build/test/lint calls exited synchronously, task list at 05:05:56 reported no background tasks. No writes permitted after seal succeeds.

## Review focus
- Fail-closed unknown under None/All; Any can succeed with known true despite prior unknown.
- Stop/disabled/later rules must not accidentally populate IO caches.
- Continuation must reevaluate later rules against caller's new context/path, not original candidate.
- Compile rejects invalid enabled rule even if earlier unconditional rule stops; disabled malformed rule ignored, original indices preserved.
- Reasons/errors never contain names, ids, paths, needles, EXIF values or hashes; Any must not claim unevaluated conditions matched.

## Risks / boundaries
- No atomic filesystem snapshot guarantee beyond S1-05. A new path/changed bytes requires a new LazyFileContext. Same unchanged candidate can reuse caches.
- No Linux/macOS/MSRV/fuzz/benchmark validation planned. Author review is not independent stage acceptance.

## Execution / results
- API RED cargo exit 101: expected missing Evaluator/RuleMatch exports. Behavior RED with compiling None-return skeleton: 10 failed / 2 passed, cargo exit 101. Two negative-only tests passing do not count as separate RED proof.
- First GREEN: all 87 passed (75 existing +12 new). Two subsequent tests are explicitly characterization, not fresh TDD RED: successful sensitive metadata redaction; immutable config/failed-cache refresh.
- Mutation review: inverted continuation -> 5 failures, unknown guard removal -> 3 failures, wrong Any witness -> 1 failure; each cargo 101, original bytes restored in finally. Unknown negative tests have meaningful mutation evidence. Witness mutation emitted unused-variable warning only in temporary mutant, not final source.
- First final clippy failed 101: 12 unwrap/expect warnings in NEW TEST code. Root cause: workspace explicitly warns on both and -D warnings promotes them; production compiled clean. Preserved clippy-attempt-1.txt. Converted tests to Result/?/Option equality, RAII cleanup uses if-let; no lint suppression/config changes. Suite remained 89 passed, final clippy 0.
- Final verification window 05:04:43–05:04:50 +08:00: cargo +stable test -p hajimi-core =89 passed, clippy all-targets -D warnings=0, fmt --check=0, diff --check=0, locales=0 (66 leaf keys; 9 matcher/evaluator emitted keys; exact actual reason/error params checked in Rust).
- Early evidence captures PowerShell's NativeCommandError formatting around ordinary stderr but separately records true cargo exit 101/0. Final run helper uses documented cmd /d /c stderr merge to preserve normal raw text; no environment/access boundary workaround. Outer tool may normalize nonzero script exit to 1; EXIT_CODE inside evidence is native numeric exit.

## Five-axis author review (no independent reviewer; user forbids temporary agents)
- Correctness: original index/order preserved even duplicate ids; all enabled configs compiled up front, disabled ignored; misses continue; stop is sticky; independent starts reset; exhausted slice stays exhausted. No later match prefetched. All/None reason counts cover every known evaluated condition; Any records only consumed true witness, including prior unknown. Empty identities and target checks retained. No condition replay.
- Simplicity/readability: evaluator ~110 lines, one iterator cursor, no generic pipeline/planner abstraction. Existing matcher bool API retained; one module-private observation callback around shared reducer. No orphan/dead code identified, no preexisting tests edited.
- Architecture: only matcher-owned hook plus exports, evaluator, tests, locales, own handoff/evidence. No new dependency, schema/model changes, UI, platform, file actions, import or planner. Full workspace is currently only hajimi-core, so package suite covers existing workspace member.
- Security: errors/reasons emit only fixed keys, indices/counts/stable condition types and existing redacted error_key. No raw rule ids/names/path/config/content/hash/EXIF value. Successful real metadata fixtures prove reason shapes. Action support/authorization still belongs to planning/execution; match is not permission to execute.
- Performance: compile once; stream one hit per call; matcher continues using OnceCell and bounded read implementation unchanged. Laziness tests create initially missing file then populate it after evaluation to detect accidental cache IO; real cache success/failure and renewals tested. No benchmark or resource quota for untrusted profile size/pattern count introduced.
- API choice: compiled config snapshot (not borrowing Profile) mirrors MetadataMatcher and avoids extra lifetime coupling; docs explicitly require retaining corresponding source Profile for original index resolution, and recompilation after edits. Future S1-07 must not mutate or substitute the paired profile. Current path may be supplied in a new context on each next_match; old rules are never revisited.
- No unresolved required findings. No independent review performed; stage master must inspect diff and rerun gates.
