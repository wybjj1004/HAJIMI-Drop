# S1-05 execution ledger

Baseline: stage/s1-core-engine @ af98e78513575c2e7b1dbaeef945727a90495e21, clean. Baseline cargo test -p hajimi-core exit 0 (60 existing tests).

Scope: metadata.rs, metadata integration tests, matcher module/private basic-condition reuse, two essential dependencies + generated lockfile, bilingual locale keys, handoff/evidence. Existing BasicMatcher public behavior remains unchanged. No evaluator/planner/template behavior changes. No agents, branch changes or commits. Shared .planning is read-only; this ledger owns this step's progress.

Design rulings (existing approved stage plan is authority):
- New MetadataMatcher compiles all Condition variants in source order and composes them with the same three-valued All/Any/None semantics as BasicMatcher. Expose LazyFileContext independently so its cached hash can also feed existing TemplateContext.hash without coupling templates to IO.
- Context construction does no IO. Separate once-only caches include failures. Path is caller-bound; a context must be recreated for fresh file state. Regular files only; portable std IO; no directory traversal.
- Text reads entire UTF-8 file only, never prefix matches: caller-provided u64 byte policy, metadata precheck plus streaming limit+1 guard, no replacement decoding; reject control characters except tab/CR/LF. Empty UTF-8 text is valid. Case-insensitive substring uses Unicode lowercase like existing glob/extension.
- EXIF bounded whole-container read (16 MiB), JPEG/TIFF magic only, known canonical EXIF tag names, primary IFD only, exact value match. Canonical textual value uses parser display_value without units, ASCII decoded directly without display quotes. Unsupported tags are configuration errors; missing/bad metadata stays unknown (never inverted into a None match).
- SHA streams fixed-size chunks, bounded by length observed at open. Before/after same-handle length + modified-time checks reject detectable mutation. No atomic snapshot, locking or identity guarantee across caches/path replacement; caller/planner must revalidate later.

Plan: tests + compilable empty API -> actual assertion RED; implement/cache SHA + bounded text + EXIF + condition composition -> GREEN; self-review + mutation; final full tests/clippy/fmt/locales; handoff then stable hash manifest and synchronous exit evidence.

Dependency docs: Context7 resolve-library-id call failed because tool is not enabled; no bypass. Use Cargo-distributed package source/docs to verify APIs and dependency/license surface.

## Execution and review

- Actual RED: compilable no-op API, metadata integration tests: 10 failed / 2 passed, exit 101. The growth-refusal and damaged-image negative tests passed against no-op code and are NOT claimed as standalone RED coverage.
- Initial implementation run: 11 passed / 1 failed (zh-CN key not yet added); after adding the matching keys full suite 72 passed, exit 0.
- Additional bounded-reader unit test + two EXIF/IO characterization tests: total 75 passed (60 existing + 14 metadata integration + 1 unit). Characterizations were initially green, not misrepresented as new RED cycles.
- Mutation proof: removing take(limit+1) made bounded-reader unit fail (remaining stream 0 vs 996), exit 101; restored via finally. Removing shared unknown guard made 6 metadata integration tests fail, exit 101; restored via finally. Final tests rerun after both restores.
- Evidence script first run exposed PowerShell 5.1 mixed UTF-8/UTF-16 append encoding. Changed ONLY evidence capture to explicit UTF-8 Out-String; reran final verification. Earlier completed raw task output remains in conversation; final logs are consistently UTF-8. NativeCommandError wrappers in logs are PowerShell's formatting of normal Cargo stderr, NOT Rust failures; native exit codes recorded separately.
- Context7 unavailable (tool not enabled); used sanctioned Cargo package docs/source, no alternate service probing. Selected kamadak-exif 0.6.1 (BSD-2-Clause, Rust >=1.60) and sha2 0.10.9 (MIT/Apache-2.0, std + force-soft, no asm feature). Generated lockfile adds 11 packages, no existing package upgrades. cpufeatures stays a transitive crate despite force-soft; non-Windows libc entry is target-specific and not compiled here. No UI/Windows API dependency added; not claiming dependencies contain no internal unsafe.

### Five-axis author self-review (no independent reviewer; user prohibits proxy agents)
- Correctness: all Condition variants compile in source order, basic matcher unsupported behavior preserved, unknown logic shared verbatim. Empty/target semantics and short circuit are exercised. Known SHA vectors include multi-chunk stream and uppercase config. Text byte equality/+1 boundaries, candidate staleness, binary/strict UTF-8, cached failure/success, ASCII and numeric EXIF, endian, primary-only and bad containers covered.
- Simplicity: 279 production lines in metadata.rs before unit tests; reuse BasicCondition, config_error and shared three-valued reducer instead of a second pattern engine. No backend/evaluator/planner/UI changes. No IO abstraction, counters, new test dependency or public instrumentation.
- Architecture: LazyFileContext caches three observations independently and binds Candidate immutably; public accessors allow future templates/evaluator callers without altering existing pure TemplateContext. One actual template integration test consumes cached hash. No orphan implementation.
- Security: fixed-buffer SHA; bounded text/EXIF reads including growth, no prefix matching, errors do not disclose paths/raw config/parser diagnostics. EXIF only accepts JPEG/TIFF magic. No writes by matcher, no external invocation. File authorization/symlink/identity protections explicitly not provided by this step.
- Performance: once-only parse/hash/read including failure; deterministic short circuits; no duplicate IO per same accessor. EXIF whole-container buffering can use multiple bounded copies; case-insensitive text allocates lowercase per condition, not cached to avoid unnecessary extra memory. No benchmark/fuzz/DoS or vulnerability-database audit claimed.

Final verification: cargo test 75 passed (zero failures), clippy all-targets -D warnings exit 0, fmt --check exit 0, recursive locale audit 62 leaf keys + placeholder parity + all 5 emitted matcher keys exit 0; git diff --check production paths exit 0 (autocrlf notices only). No deferred required fixes identified. Limits remain documented in API/handoff. Await final synchronous exit/hash checks; no further feature work.
