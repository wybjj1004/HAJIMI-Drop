# S1-01 execution ledger

- Baseline: 74d9a52e1a434f368c2c7601f5c2f58e2a35ae28; branch stage/s1-core-engine; initially clean.
- Scope read: session protocol, stage-01 global constraints/S1-01 and consumers S1-02..07, architecture, approved design, stage-02 action consumers, workspace, locales, tracked files. No existing core/callers/fixtures/exports.
- Toolchain verified: official stable-x86_64-pc-windows-msvc, rustc/cargo 1.100.1.
- Checklist: [x] RED model tests; [x] minimal model + error/i18n; [x] GREEN; [x] review; [x] test/clippy/fmt; [x] final handoff.
- Ruling: approved plan is binding; no new design interview, worktree, commits, subagents, or shared .planning edits. This step-specific evidence ledger replaces skill-generated shared planning state.
- Ruling: schema version is private in Profile and checked by Deserialize and JSON entry points; constructor creates v1 only. JSON entry points wrap serde failures without leaking raw English diagnostics or input values.
- Ruling: snake_case tagged JSON, ordered rules/actions, typed conditions for future matchers, no evaluator/planner/executor. Unknown actions preserve their JSON object and fail explicit supported-action validation; no executable fallback.
- Ruling: only serde and serde_json dependencies; no UUID/date/OS/UI helpers. Additional condition types are data contracts only.
- Documentation lookup: Context7 resolve-library-id returned tool not enabled; no workaround attempted.
- Model selection: caller states conversation was created explicitly with pro; no model-switch operation performed; current tool surface cannot independently verify host model selection.

## Results and self-review
- Initial RED: red-model.txt exit 101 (missing model exports; tests existed before production implementation). red-initial-mixed-encoding.txt is the first raw PowerShell redirection attempt, superseded by clean UTF-8 red-model.txt.
- Initial GREEN: green-model.txt exit 0, 14/14 integration tests.
- Review finding (required): deserializing Profile through Value hid duplicate schema_version fields. Root cause: Value object last-key-wins. Added duplicate_profile_versions_are_rejected_at_both_boundaries; red-duplicate-schema.txt exit 101 (0/1); replaced Value-first profile loading with strict typed ProfileWire at both boundaries.
- Review finding (required): Value action map hid duplicate type/permanent fields. Root cause: collecting Map without checking duplicate insertion. Added duplicate_action_fields_cannot_override_safety_options; red-duplicate-action.txt exit 101 (15 pass/1 fail, schema regression already green); added narrow map visitor rejecting duplicate top-level action fields.
- GREEN after fixes: green-duplicates.txt exit 0, 16/16 integration tests; clippy-first.txt exit 0; cargo fmt apply exit 0.
- Mutation: inverted schema compatibility guard, suite detected 6 failures/10 passes with exit 101; source restored in finally before final checks (mutation-schema.txt).
- Five-axis self-review: correctness (version invariants/defaults/unknown fail-closed/roundtrip/duplicate regression), readability (typed enums, narrow serde helpers; remote derive avoids manual conversion matches), architecture (only model/i18n/errors; no disk/UI/OS/runtime/template/matcher/planner), security (no raw serde user error strings, known-field typos rejected; unknown raw private), performance (configuration-only allocations, no filesystem I/O). No remaining required finding identified. Author self-review is weaker than the stage master's independent acceptance.
- Limits: no cross-platform CI or Rust 1.80/MSRV build, no live vulnerability audit; only requested official stable Windows MSVC verified. Match semantics, template/path safety, hash/regex validation, archive execution, risky-action approval remain later-step responsibilities. ensure_supported checks only variant recognition, never permission/approval or plan validity. Unknown JSON preservation is semantic (not formatting/key order); nested opaque duplicate keys follow serde_json Value semantics. Source JSON already converted to Value cannot recover duplicate-field evidence; external callers should use Profile::from_json on original text.
