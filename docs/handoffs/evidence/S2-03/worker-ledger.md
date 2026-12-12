# S2-03 worker ledger

Scope: only fs_ops, integration tests, core module export, bilingual message, handoff/evidence. Baseline branch stage/s2-platform-executor; HEAD ef3ae21f689b12f400f3f19a4ac377ab3ae3bfc6; clean. No commits, other sessions, old repository, platform changes, or controller planning changes.

Read: session protocol, Stage 2 plan, architecture, approved design safety requirements, S2-01/S2-02 handoffs, core planner/snapshot/model/errors/i18n/tests. Applied brainstorming as execution of already-approved scoped design; TDD, ponytail, executing-plans, planning-with-files (worker ledger only; controller owns shared plan).

## Plan
1. RED: API/behavior tests with exclusive real-filesystem fixtures and injected operations.
2. GREEN: OwnedArtifacts and safe rename/copy/verify/publish/delete algorithms.
3. Expand fault/race boundary tests, self-review, final full verification.
4. Hash final files; write handoff; ensure no background tasks and stop.

## Rulings
- Standard Rust has no portable atomic no-replace directory rename, no portable reparse/file identity or conditional unlink. Therefore core accepts an explicit filesystem platform capability trait with strict no-follow/identity/no-replace contracts; no unsafe std fallback or forged production adapter. This step will not edit frozen platform implementations. Integration tests provide a real-filesystem fixture adapter with deterministic mutation hooks; it is NOT a production race-safe adapter and does NOT demonstrate a second physical disk.
- Copy path is explicitly selectable and always exercised with actual byte streaming and SHA256 readback. Manifest contains real mtime and identity observations, not planner snapshots. Per-entry guarded removal only; never recursive deletion.

## Errors
- Initial exploration shell used unsupported brace expansion; PowerShell parser exit 1 before any command. Corrected explicit comma-separated paths; no repository mutation.

## Progress / review
- API RED 01 exit 101 (missing fs_ops); behavior RED 02 exit 101 (1 pass,17 fail). Minimal stub archived before implementation.
- First implementation 03: 8 pass,10 fail. Diagnosed with 04: joining empty relative path appends a trailing separator to file roots on Windows (InvalidFilename 123). Fixed all root joins in core + fixture adapter; 05 green 18/18.
- Expanded actual filesystem mutation/cleanup tests 06 green 29/29. Windows junction fixture created without permissions changes; symlink_metadata rejects it; no link traversal.
- Self-review found directory metadata restore could touch a replaced owned root; regression 07 RED exit101. Validate original creation identity before mtime mutation; cleanup also checks owned ancestors before touching children. 08 green 34/34.
- cargo fmt exit0; first clippy 09 exit0. Expanded 10 green36/36.
- Mutation experiment 11 (SHA comparison inverted, corruption test only) stayed green because independent final manifest verification still detects corruption; no claim it was caught at the first verification gate. Full suite 12 catches inversion: exit101,17 pass/19 fail. Original bytes restored in finally both times.
- Self-review found lexical destination containment cannot reject identity aliases. Regression 13 RED exit101 (move wrongly succeeded); added destination ancestor identity comparison; platform remains responsible for action-time namespace exclusion/aliases.
- Further regression cases after initial GREEN characterize already-existing safeguards; no production code was added for those green-first cases. Core algorithm was behavior-RED before implementation; identity fixes each RED separately.
- Scope review: existing callers none (new module); lib export + locales only existing code changes. No new dependencies; no Cargo changes; platform files unchanged. No archive/ledger/executor/undo.

## Platform boundary (required downstream work, not implemented here)
No production adapter is provided, intentionally fail-closed. Tests use real bytes/dirs, actual rename, actual mtime, SHA256 streaming, deterministic failure injection; fixture path identity map and check+act are NOT secure native identity/exclusion. Do not deploy this fixture or mistake successful tests for native Windows race safety. A production adapter must implement no-follow identities + no-replace publication + checked source unlink while retaining target under exclusion, or return Unsupported. No real second disk, Unix execution, crash/power-loss durability, native ACL/reparse race stress, MSRV1.80 test, or OS version matrix verified. Manifest hashing is synchronous; cancellation occurs at documented checkpoints, not inside initial/final hash reads. Limits 128 depth / 65536 entries fail Unsupported. Repeated manifest hashing trades I/O for safety, no performance claims.

## Final verification
- Final required commands 14/15/16/17 all exit0 at 07:04:57–07:05:13 +08:00: fs_ops37, workspace178=141+37, clippy clean, fmt check clean; git diff --check exit0.
- toolchain rustc/cargo1.100.1. Entire locale key/parameter parity test ran in workspace suite.
- 07:06:05 fixture prefix read-only audit found no hajimi-s2-03-* temporary directories. 07:06:40 manage_task(list): no background tasks. One verification command was async and completed exit0; no daemons.
- Final handoff states core algorithms complete but production platform authority adapter absent (intentional fail-closed integration boundary). No claim of second physical volume or native race proof. No further build/test after final hashes.
