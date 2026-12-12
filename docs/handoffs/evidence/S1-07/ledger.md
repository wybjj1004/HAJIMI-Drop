# S1-07 implementation ledger

Plan: docs/plans/stage-01-core-engine.md S1-07; binding approved spec and dispatch request. Start stage/s1-core-engine @ 8f51e6967619a48a7d9e1b41e0ab4d91c23c85bf, clean.

## Scope / sequence
- Read protocol, architecture, approved design, S1-01..06 handoffs and model/template/legacy/evaluator/matcher APIs.
- Tests first: deterministic multi-action planning, Copy branches, refreshed matching/content provenance, conflicts/risks/path safety; conservative INI import and untrusted inputs.
- Minimal implementation: two modules, exports, smallest matcher observation input extension, two locales, synthetic fixtures only.
- RED/GREEN, author five-axis review plus mutation, final full tests/clippy/fmt/locales, handoff, seal hashes and exit.
- No shared planning writes, git writes, old repository access or delegates. User-specific inline/self-review instruction supersedes generic worktree/commit/reviewer skill steps. Approved design already exists; no new product brainstorming.

## Rulings
- Use explicit supplied source snapshots, metadata/content observations, dates/counters and a caller-supplied namespace snapshot. Planner does no IO, clock, randomness or directory enumeration. Snapshot completeness is NOT authorization; executor must revalidate identities, links, destination permissions and conflicts.
- Minimal matcher extension will inject content observations into LazyFileContext while retaining existing lazy-IO API unchanged. Virtual matching path must never open the virtual target. Content observations remain bound to the original source through byte-preserving Move/Rename/Copy.
- Destination in new actions is a complete file path; legacy Move/Copy folder destinations must append {filename}. Compress leaves current source unchanged (producer); Extract without an output manifest and directory mutation are structurally refused, never fabricated as a known single output. These limits are explicit in output/handoff.
- Whole source chain is the only selection unit; steps have no independent selected field. Any risk deselects the entire chain. Unsupported actions preflight ensure_supported, including unreachable enabled rules.
- Same-plan Overwrite/TrashExisting must refuse rather than erase another action. Existing inputs are protected from destructive replacement. RenameNew uses bounded stable suffixes.
- Public search failed with 401 Unauthorized; no retry/credential workarounds. Existing repository official guide supports user-visible legacy semantics but not every wire variant. Unverified variants must be disabled with warnings; no old repository samples.

## Errors / observations
- Initial listing included nonexistent repository-root src (actual crate path used thereafter), no files changed.
- PowerShell default decoding garbled UTF-8; subsequent reads explicitly UTF-8 / read_file.

## Progress
- Preflight/read phase complete; tests next.

## RED/GREEN / debugging
- baseline cargo test: 89 passed, exit 0. red-api: missing modules/observations API, exit 101.
- red-behavior: compilable empty implementations, 17 failures (5 importer +12 planner), exit 101; failures caused missing chains/imported entries, not a compiler issue.
- first implementation run: importer 5/5 and planner 11/12, remaining readonly fixture used a /../ path rejected correctly. Root cause is test path construction, replaced parent().parent() to supply a normalized path. No weakening production traversal guard.
- red-observation-bounds: invalid hash observation accepted, 1 failure/14 pass. Added bounded validation + total work product cap (65,536 candidate-action/rule slots).
- red-audit-contracts: 2 failures/15 pass: stopped actions silently omitted; locale key absent. Added explicit NotReached for all later actions in a matched rule, added bilingual messages. Updated Delete/Extract expectations to explicit NotReached (intentional contract refinement).
- green-first: 111 passed, exit 0.
- clippy-attempt-1: exit 101, test regex compiled in loop; moved outside loops, no lint suppression. One edit exact-target mismatch made no change, then corrected using read text.
- red-review-boundaries: 2 failures/17 pass: suffix could exceed validated path length; hidden attr was copied into virtual metadata as known. Revalidate final suffix, clear created/accessed/readonly/hidden matching metadata after path-changing action. Size and modified stay a byte-preserving operation contract; future executor must preserve or reject, never pretend observed target metadata.

## Review rulings
- Every imported association is disabled pending review, including understood basic mappings, because existing user guide does not prove all INI wire schema/action representations/priority. This preserves data without granting authority. Unknown/Delete action payloads remain opaque Unknown and cannot pass ensure_supported even if manually re-enabled. This is deliberately conservative basic migration, not a claim of complete legacy wire compatibility.
- INI section order retained but not claimed equivalent to legacy Favourite/ambiguity ordering; global warning. Semicolon/pipe alternative rules are Any, folder ** converts to folder-only *; mixed/special/exclusion/regex/fallback rules produce empty Any + warnings, never All/catch-all.
- For each matched rule all configured actions remain visible, with NotReached after terminal delete or stop. Later rules are not prefetched or called hits without matching.
- All target conflicts require whole-chain review; Overwrite/TrashExisting additionally risk.replace_existing. Same-plan replacements refused. OnError Skip is an explicit rejected step, not Ignore/success.

## Final review (author, no delegates per dispatch)
- Correctness: reviewed tests first, then all new production and integration points. Fixed chain-to-chain vacancy dependency: optional risky chain overwrote/moved target, later chain forgot existing occupancy. red-chain-reservations failed 1/1, now each chain has private virtual namespace; global reservations retain every planned touched target. No independent chain relies on another being selected/vacating a path.
- Readability: existing canonical Template/Evaluator reused; no framework, trait hierarchy, new crate dependencies or model/schema edits. Planner ~565 lines, importer ~300 lines; explicit step status and provenance supplied in source object.
- Architecture: only modules/exports + smallest observation-only LazyFileContext extension; existing lazy IO constructor and all 89 tests preserved. No production fs/shell/OS calls.
- Security: source roots protected, normalized absolute portable lexical paths, case-insensitive conservative occupancy, overlap/directory/extract refusal, unsupported preflight, whole-chain risk deselection, no importer authorization. Unknown content never falls back to virtual path IO. Input/line/entry/field/content/action/work/rename bounds.
- Performance: bounded scans, suffix cap 16,384; namespace cloned per chain to isolate selection units. No performance/DoS timing guarantee; collision-heavy worst-case scans remain deliberately simple and documented.
- Mutation evidence: risk boolean inversion exit 101 (6 failures), OR->All inversion exit 101 (2 failures); originals restored via finally. green-chain-reservations 20/20. Later namespace enumeration/case and Copy metadata tests are characterization coverage, not individually claimed RED.
- Final gates at 05:37 passed 116 total (89 existing +22 planner +5 importer), clippy/fmt/locales exit 0 before later public-wire addition; final rerun required below.

## Public static format evidence update
- Initial search provider 401 was not bypassed. Normal public GitHub REST repository search and listed raw static files succeeded with HTTP 200, no auth/anti-bot challenge.
- Existing official guide §2.2 p5 establishes ;/| OR, * files, ** folders, exclusion/fallback; §2.2 p6 action intent; prior S1-03 data reused read-only. Static wiki customize_rules fetched 200 but has no useful rule content; not used as semantic proof.
- Public fengyunkkx/DropItProfiles observed wire: Target-C40179A9D7DAD484/General-* metadata sections, State=Enabled/Disabled, Action=$0 Move (04 classification), $2 Ignore (04/09 ignore), $4 Extract (03 extract), $7 Rename (09 photo rename). $5 Open With visible in default profile but deliberately remains unsupported; no scripts authorized. These are public community examples, NOT proof of exhaustive DropIt 8.5.1 variants. Saved static evidence only; not old implementation code, no copied real fixture used as tests.
- red-public-wire failed association count 6 vs4: metadata sections were mistaken for disabled association entries. Now recognized exact metadata prefix+16 hex suffix produces profile_metadata_not_imported; observed four IDs map to single actions. All rules still disabled pending review. New inline and extended synthetic INI tests only.
- Supersedes earlier ruling 'all numeric actions unsupported' only for the four corroborated IDs. No inferred action table, version stamp, Favourite priority, encrypted profiles, advanced filters, or automatic enablement.

## Final results / completion
- Final post-public-wire gates 2026-12-13T05:44:06..05:44:15+08:00: cargo test exit 0, 117 passed/0 failed (89 existing +22 planner +6 import); clippy/fmt/diff/locales all exit 0, 71 leaf locale keys.
- Only one command backgrounded, normal completion notification received; task tool 05:44:45 reported no running tasks. No daemons, watchers, timers or writers left.
- Final scope: two modules, two tests + synthetic fixture, lib exports, metadata/mod observation extension, both locales and S1-07 own handoff/evidence. No dependency/schema/old project/shared planning changes.
- No unresolved required self-review findings; limitations are fail-closed manifests/paths and incomplete legacy variants, documented in handoff for independent acceptance. No commits/branch operations/next-stage work.
- Ready for synchronous hash seal and IDLE. Final seal is last write operation; no edits after it.
