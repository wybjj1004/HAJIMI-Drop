# S2-05 author self-review (five axes)

No independent reviewer/session was launched, as required. This is author review, not independent approval.

## Correctness
- Read tests first, then entire ledger and limited derives/export/manifest/locale diffs. Queries bind every variable; literal instr basename matching avoids LIKE wildcard ambiguity/injection. Time [from,to), empty window allowed, reversed window invalid. Deterministic timestamp/id tie order, page 1..500 and checked offset.
- Real disk reopen retains u64::MAX size, i128 nanos, native manifest identity, SystemTime, SHA256 and all seven ActionSpec variants. NULL verification remains NULL, failed+committed outcome stays distinct from success; old intent event remains unchanged. Same-run foreign key + strictly earlier ID protects audit links (found self-reference bug, red test, fixed and mutation-proven).
- Record+suppression is one IMMEDIATE transaction; bad expiry fails AFTER event INSERT, transaction Drop rolls it back while old history remains. Invalid run/linked run and duplicate review do not replace prior data. Suppression [created,expiry) and exact rule/path. Summary/decision updates conditional, no second terminal update. Recovery events may be appended after terminal run by design.
- Empty v0 only -> v1. Transactional DDL+version; locked initializer returns bounded Busy then retries safely; snapshot preflight prevents mixed-version/emptiness read. Future/negative/nonempty unversioned rejected before persistent PRAGMA, byte preservation tested. Incomplete v1 rejected, not rebuilt.

## Readability / minimality
- Reuse serde, ActionSpec, LocalizedMessage, SourceSnapshot, Manifest. No generic repository/migration framework, pool, async runtime, executor or undo. One connection per Ledger, no exposed raw connection. Only added serde derives to existing data structs; no filesystem algorithm changes.
- JSON payload version is tied to database schema v1. Preserve nullable evidence/target and immutable event IDs; don't overload UI prose. Public API fields and comments explicitly describe intent/outcome linkage and crash ambiguity.

## Architecture / security
- No core->platform dependency, no OS-specific imports, no shell/process execution in module. SQLite C bundled via portable FFI is a new build prerequisite, NOT a claim of pure Rust.
- Explicit non-URI OpenFlags; no load_extension or arbitrary SQL API. Trusted local database path only, no filesystem mutation authority conferred by deserialized evidence. File permissions/encryption/path canonicalization belong to hosting application/adapter; no credential or proxy changes.
- All new errors are LedgerErrorKind + locale key/typed parameters; raw SQLite/serde messages not exposed. Full key/placeholder parity test added, not only new keys. Arbitrarily tampered SQLite is not authenticated; malformed JSON returns InvalidData, no silent empty-history fallback. Consumers MUST revalidate filesystem; persisted JSON is not an approval token.

## Concurrency / performance
- Actual independent connections/threads: held-reader snapshot with writer commit proves WAL; held writer delays second action writer while independent reader completes, then release succeeds; writer retained past 1500ms gives Busy with history intact. Four threads race initial migration and append/read 80 events with no missing IDs.
- Busy handler set on EVERY connection to 1500ms, journal conversion alone has bounded 10ms retry because SQLite can bypass busy handler there. Open has several bounded phases, not a hard 1500ms whole-call SLA. No mutex serializing test writers to fake concurrency.
- Indexed rule/run/time and suppression/review ordering; substring search scans candidate filenames. Offset pages can shift with concurrent inserts; not a snapshot/cursor API. No retention/deletion/checkpoint tuning/background workers. JSON manifest may be large; no RSS/throughput guarantee, no unbounded list API.

## Unmeasured / residual boundaries
- Windows MSVC rustc1.100.1 only; not Rust1.93 runtime, Linux/macOS, network FS, cross-process/kill/power loss, disk full/permission/hardware faults, throughput or long-run checkpoint behavior. Uncommitted SQLite transaction recovery tested with real connections, not process termination.
- serde SystemTime/PathBuf may reject pre-epoch times or non-Unicode paths; record_action returns structured InvalidInput before event insertion rather than lossy conversion. Current planner uses String paths. Valid future changes to these wire types require a ledger schema migration.
- S2-06 must persist Started before OS work and handle record failures/unknown crash outcomes; SQLite cannot atomically commit OS moves. S2-07 must refuse missing/incomplete verification and implement platform-bound conditions, never merely trust size/mtime or mark undo success in this step.
- Existing workspace Windows tests create their own unique system fixtures (HKCU/credential/trash); final user-required workspace command executes them unchanged, not user values. No settings/data operations added by S2-05.

- Fixture cleanup note: first implementation/diagnostic aborted while unwinding before all workers joined; those two abnormal runs may leave their exclusively generated temp roots. Do NOT glob-delete temp directories to hide this. Fixed tests join all workers before assertions; successful runs clean their own roots with open handles dropped. No user-directory sweep or system cleanup performed.
