# Stage 5 (M2) Full-Repo Audit Remediation Plan

> **Branch**: `stage/s5-local-actions` (continuing from `ca86704`)
> **Constraint**: Zero `Cargo.lock` changes (`--offline --locked` throughout), zero production `.unwrap()`/`.expect()`/slice panics, strict Ponytail minimalism (minimal complete fix + targeted regression tests for every confirmed defect).
> **Exit Gate**: All **4 P0** and **11 P1** confirmed findings from the 4-slice Stage 5 full-repo audit (plus adjacent zero-dependency P2 hardenings in the same touched files) resolved, verified by offline `windows-ci.ps1` + `s404-probe.ps1` + `s403-probe.ps1` (exit `0`, 60-point tree memory `0` mismatch, M0 budgets green), with traceability appended to `docs/handoffs/stage-05-summary.md`.

---

## Traceability Overview

| Step | Findings Cleared | Primary Scope |
|---|---|---|
| `S5-R1` | **P0-2**, **P1-2**, **P1-6** (+ P2-A) | `crates/hajimi-core/src/{matcher/extractors.rs, split_join.rs, crypto.rs}` + tests |
| `S5-R2` | **P0-1** (core seal), **P1-1**, **P1-3** (core/http), **P1-4** (platform), **P1-5** (platform), **P1-10** (url) (+ P2-C) | `crates/hajimi-core/src/updater.rs`, `crates/hajimi-platform/src/{windows_http.rs, windows_actions.rs, windows.rs, lib.rs, mock.rs}` + tests |
| `S5-R3` | **P0-3**, **P1-4** (executor/ledger), **P1-5** (core alignment), **P1-7**, **P1-8**, **P1-9** (+ P2-B) | `crates/hajimi-core/src/{planner.rs, executor.rs, ledger/review.rs, watcher/scheduler.rs, summary_out.rs, legacy_import.rs}`, `crates/hajimi-cli/src/run.rs` + tests |
| `S5-R4` | **P0-1** (desktop IPC seal), **P0-4**, **P1-3** (desktop launch lock), **P1-10** (IPC removal), **P1-11** (+ P2-D) | `apps/desktop/src-tauri/src/{updater_cmd.rs, commands.rs, paths.rs, backup.rs}`, `apps/desktop/src/{main.ts, api/dialogs.ts, views/WatchesView.ts, views/RulesView.ts, views/ruleForm.ts, views/preferencesHelpers.ts}` + Rust & TS tests |
| `S5-R5` | Full Verification & Closure | `windows-ci.ps1`, `s404-probe.ps1`, `s403-probe.ps1`, 60-point tree memory recomputation, `docs/handoffs/evidence/S5-R5/`, update `docs/handoffs/stage-05-summary.md` |

---

## Step `S5-R1`: Crypto, Split/Join & Extended Extractors Hardening

### Must Fix
1. **P0-2 (`crates/hajimi-core/src/matcher/extractors.rs`)**:
   - Cap every CMap target hex string length (e.g., `const PDF_MAX_CMAP_TARGET_BYTES: usize = 32;`) in `decode_cmap_target` and `beginbfrange` (`lines 1355, 1393, 1405`) so malformed/adversarial CMap entries fail closed immediately.
   - Enforce a PDF-wide cumulative CMap budget across all `cmaps` in `extract_pdf_bytes` (e.g., max `65_536` total entries and `1 MiB` total mapped UTF-8 bytes across all CMap streams).
   - Pass remaining text byte budget (`max_text_bytes.saturating_sub(out.len())`) into `decode_pdf_string`, returning `None` as soon as `mapped.len() > remaining_budget` instead of building multi-GiB strings in RAM first.
2. **P1-2 (`crates/hajimi-core/src/split_join.rs:226-240`)**:
   - Guard `parse_part_filename` with `if !ext.is_ascii() { return None; }` before `ext.split_at(4)` so non-ASCII filenames with `>= 8`-byte extensions (e.g., `2026.年度总结报告`) never panic, neither directly nor as unrelated sibling files during manifestless join scan.
3. **P1-6 (`crates/hajimi-core/src/split_join.rs:930-1007` & `crates/hajimi-core/src/crypto.rs:320-334`)**:
   - In `split_file_with_existing`, when `owned.publish_replace(...)` returns `Err(e)` with `e.committed == true`, set `committed = true` (and in `result.map_err`, never roll back `published` when `committed || matches!(&failure, Failure::Direct(e) if e.committed)`).
   - In `crypto.rs` `OwnedTemps::publish_replace`, call `self.disarm(temp)` when `replace_verified` returns `Err(e)` with `e.committed == true`.
4. **Adjacent P2-A (same files, zero new deps)**:
   - `crypto.rs`: Add combined Argon2id work cap (`u64::from(m_cost_kib) * u64::from(t_cost) <= 1_048_576`) in `KdfParams::is_valid()` and invoke `control.checkpoint(...)` before `derive_key`.
   - `split_join.rs:610-615`: In `discover_join_parts_inner`, only `continue` on `Err(e) if e.kind() == io::ErrorKind::NotFound`; fail closed on symlink/reparse (`NodeKind::Unsupported`), directory, or non-`NotFound` I/O errors when probing sibling manifests.
   - `split_join.rs:1193-1208`: For `join_files(delete_parts = true)`, unlink each part and manifest via `platform.remove_source_file_checked(part_path, part_entry, target, &staged_entry)` instead of racy `remove_file_checked`.
   - `crypto.rs` & `split_join.rs`: Call `platform.propagate_motw` on staged temp output in `decrypt_file` and `join_files` before `sync_all` / readback hash (matching `fs_ops.rs`).
   - `extractors.rs`: Strip ASCII control (`\x00..\x1F`, `\x7F`) and Unicode BiDi controls in `Mp3Id3Extractor` (`decode_id3_text_frame` & `parse_id3v1`) to prevent downstream playlist injection.

### Required Regression Tests
- `< 50 KiB` crafted PDF with (a) `beginbfrange` oversized `dst` hex and (b) `beginbfchar` repeated in `Tj` returns `None` cleanly without OOM.
- Unrelated sibling `2026.年度总结报告` next to `movie.part0001..0002` joins cleanly; direct `discover_join_parts` on `2026.年度总结报告` returns `Err` without panicking.
- Fault-injected `replace_verified` returning `Err(FsError { committed: true, .. })` during `split_file_with_existing` preserves already-published parts and reports `committed == true`.
- Hostile `KdfParams(262_144, 16, 1, 65_536)` rejected; symlink/dir sibling manifest fails closed; `join_files(delete_parts=true)` preserves parts if target is tampered at `BeforeEntryRemove`; MotW propagation verified on mock `FsPlatform`; ID3 `\r\n#EXTINF` sanitized.

---

## Step `S5-R2`: Signed Updater Seal, WinHTTP Hardening & Windows M2 Actions

### Must Fix
1. **P0-1 (Core Seal — `crates/hajimi-core/src/updater.rs`)**:
   - Introduce a sealed, non-`Deserialize` `VerifiedUpdateManifest` type (private inner `manifest: UpdateManifest` + `verified_for_current_version: String`) constructed **only** inside `check_for_updates` when Ed25519 signature verification succeeds AND `remote_version > current_version`.
   - Attach `verified: Option<VerifiedUpdateManifest>` (with `#[serde(skip)]`) to `UpdateCheckResult` (or provide a companion `check_for_updates_verified` / accessor returning `VerifiedUpdateManifest` while keeping JSON-serializable `UpdateCheckResult` clean for UI display).
   - Change `download_verified_installer` and `download_verified_installer_with_limit` to accept `&VerifiedUpdateManifest` instead of raw `&UpdateManifest`, making it structurally impossible for any caller to download an unsigned or downgraded manifest.
2. **P1-1 (`crates/hajimi-platform/src/windows_http.rs:344-371`)**:
   - Reject non-ASCII upfront (`!trimmed.is_ascii()`) in `resolve_redirect_url` and check `trimmed.as_bytes().get(..8).is_some_and(|p| p.eq_ignore_ascii_case(b"https://"))` before slicing.
3. **P1-3 (`crates/hajimi-core/src/updater.rs:773-801, 931-996` & `crates/hajimi-platform/src/windows_http.rs:653-659`)**:
   - Add 64-bit CSPRNG entropy (`getrandom`) to `base_name` in `download_verified_installer_with_limit`.
   - Set `.share_mode(0)` on `PartialFileGuard::create_new` in `windows_http.rs`.
   - Publish `.part` → `.exe` on Windows via `MoveFileExW(..., MOVEFILE_WRITE_THROUGH)` (WITHOUT `MOVEFILE_REPLACE_EXISTING`, refusing to clobber any raced file).
   - Refactor `verify_staged_installer_file` (or add `lock_and_verify_staged_installer_file`) to open `staged_path` with `FILE_FLAG_OPEN_REPARSE_POINT` and `.share_mode(FILE_SHARE_READ)` (no `WRITE`/`DELETE`), verify `GetFinalPathNameByHandleW` matches the canonical non-reparse `staging_dir` child, hash via that handle, and return a RAII `VerifiedStagedLock` holding the read-only handle alive across `Command::new(path).spawn()`.
4. **P1-4 (Platform Half — `crates/hajimi-platform/src/windows_actions.rs`, `lib.rs`, `mock.rs`)**:
   - Eliminate `IPersistFile::Save` disk I/O in `WindowsActions::create_shortcut` (and/or expose a `serialize_shortcut_bytes` helper on `ShortcutProvider` / `M2Services` so `Executor` can stage & publish `.lnk` through `FsPlatform::rename_noreplace` / `replace_verified`!):
     - Serialize `IShellLinkW` via `CreateStreamOnHGlobal` + `IPersistStream::Save` to in-memory `Vec<u8>`.
     - If `create_shortcut` itself writes directly (for standalone platform callers), write via randomized `create_new(true)` + `FILE_FLAG_OPEN_REPARSE_POINT` + `share_mode(0)` and publish with `MoveFileExW` (no `IPersistFile::Save` on disk).
     - Expose `render_shortcut_bytes(&self, target, arguments, description, working_dir) -> Result<Vec<u8>, LocalizedMessage>` on `ShortcutProvider` / `M2Services` (with deterministic mock bytes in `MockPlatform`) so `S5-R3` `Executor` stages `.lnk` and publishes via `FsPlatform`, unifying atomic replacement, `TrashExisting`, and publish receipts!
5. **P1-5 (`crates/hajimi-platform/src/windows_actions.rs:79-92, 970-995`)**:
   - Export shared `BLOCKED_OPEN_WITH_EXECUTABLES` expanded with Windows LOLBins/interpreters (`forfiles.exe`, `pcalua.exe`, `msiexec.exe`, `explorer.exe`, `wt.exe`, `hh.exe`, `control.exe`, `mmc.exe`, `wmic.exe`, `schtasks.exe`, `certutil.exe`, `ssh.exe`, `tar.exe`, `curl.exe`, `python.exe`, `pythonw.exe`, `py.exe`, `node.exe`, `msbuild.exe`, `cmstp.exe`, `installutil.exe`, `odbcconf.exe`, `wslhost.exe`, `git-bash.exe`, in addition to the existing 12).
   - In `validate_open_with_executable`, open `executable` with `FILE_FLAG_OPEN_REPARSE_POINT`, verify `!reparse && !dir`, resolve canonical long path via `GetFinalPathNameByHandleW`, reject any canonical mismatch (blocking 8.3 short names like `POWERS~1.EXE` and ancestor reparse swaps), and check the canonical filename against `BLOCKED_OPEN_WITH_EXECUTABLES`.
6. **Adjacent P2-C (same files)**:
   - `updater.rs`: Reject `.localdomain` (and `.home`/`.lan`/`.corp`/`.localnet`) in `is_valid_public_dns_host`; restrict allowed ports to `443` only; validate raw `manifest.published_at` (no leading/trailing whitespace, control, or BiDi chars).
   - `windows_http.rs`: Set `WINHTTP_OPTION_AUTOLOGON_POLICY = WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH` in `open_session`; enforce total transfer wall-clock deadline (`Instant`) in `execute_get` / `stream_body` and break outer `'read` loop on `read_now == 0`; strip `#fragment` before `split_once('?')` in `resolve_redirect_url`.
   - `windows_actions.rs` & `windows.rs`: Check `GetDriveTypeW` (`DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK`) in `ensure_no_reparse_in_chain`; reject `'%'` in `create_shortcut` target/working_dir; set `open_with` CWD to `exe_norm.parent()` and `print_file` `lpDirectory` to `PCWSTR::null()`; add lightweight `WindowsM2Services` struct implementing `M2Services` without requiring `current_exe()` / 260-char Run-key validation.

### Required Regression Tests
- `updater_tests.rs`: Unsigned/downgraded manifests cannot produce `VerifiedUpdateManifest`; `verify_staged_installer_file` / `lock_and_verify_staged_installer_file` denies concurrent write while lock is held and fails if file is open for write; `download_verified_installer` never clobbers pre-existing `final_path`; `localhost.localdomain`, non-443 ports, and dirty `published_at` rejected; stub writing > limit while reporting `Ok(limit)` caught by on-disk size cap.
- `windows_http_tests.rs`: Non-ASCII `Location` (`"foo:bar\u{00e9}"`, `"a:\u{4e2d}\u{6587}\u{5b57}"`) returns `Err(RedirectBlocked)` without panicking; `#frag?query` resolves per RFC 3986; session init sets `AUTOLOGON_POLICY`; deadline helper fires on expiry.
- `windows_actions_tests.rs`: `create_shortcut` never overwrites pre-created temp file and rejects `%TEMP%`; `render_shortcut_bytes` produces valid `SHLLINK_HEADER` bytes; `open_with` rejects `forfiles.exe`, `pcalua.exe`, `msiexec.exe`, `wt.exe`, `python.exe`, `node.exe`, and 8.3 short-name alias; CWD selector returns `exe.parent()`; `WindowsM2Services::new()` succeeds without exe-path limit.

---

## Step `S5-R3`: Planner, Executor, Ledger & Summary Outputs Integrity

### Must Fix
1. **P0-3 (`crates/hajimi-core/src/planner.rs`, `executor.rs`, `crates/hajimi-cli/src/run.rs`, `apps/desktop/src-tauri/src/commands.rs`)**:
   - In `Planner::build_verified` (`planner.rs:337-342`), do NOT discard `discover_join_parts`! Store the discovered part paths and optional manifest path + their frozen `Manifest`s in `VerifiedPlan` (e.g., `pub join_inputs: BTreeMap<(usize, usize), BTreeMap<String, Manifest>>` or helper `VerifiedPlan::consumed_paths()` / `PlanStep` metadata).
   - Reject `Join` inside `Planner::build_verified` if ANY discovered part or manifest path collides with:
     - `protected` paths / `protect_app_files` / host `is_protected` (expose `VerifiedPlan::extra_consumed_paths()` or check in `discover_targets_fixed_point` + `protect_app_files` + `Host::plan_drop`), or
     - another chain's source path when `delete_parts == true` (or any target path).
   - Reject `Join` when `virtualized == true` in `plan_action` with a clear reason (since sibling parts are not moved by prior steps).
   - In `Executor`, before running `split_join::join_files`, revalidate EVERY frozen part & manifest `Manifest` from `VerifiedPlan`; if any `.part0002..N` was modified/removed/added since preview, fail closed with `ActionStatus::Stale`.
2. **P1-4 (Executor/Ledger Half — `crates/hajimi-core/src/executor.rs:604, 637, 1253-1286`)**:
   - Execute `ActionSpec::CreateShortcut` by calling `svc.render_shortcut_bytes(...)`, writing bytes to a staged temp file via `FsPlatform`, and publishing via `FsPlatform::rename_noreplace` (for `NoReplace`) or `FsPlatform::replace_verified` (for `Overwrite` / `TrashExisting`).
   - Capture the `FsPlatform::take_publish_receipt(target)` into `event.verification` and `state.known` (removing `CreateShortcut` from the receipt-less arm at `executor.rs:604, 637`). This eliminates the pre-commit `TrashExisting` destruction window, eliminates `Overwrite` TOCTOU, and registers created `.lnk` files in `watch_receipts` automatically.
3. **P1-7 (`crates/hajimi-core/src/executor.rs:390-463` & `planner.rs:1081-1193`)**:
   - In `planner.rs`, detect and reject/mark within-plan conflict when the *same* chain targets an identical `BatchAggregate` output twice via `continue_matching`.
   - In `executor.rs` Phase 2, before flushing a `BatchKey::Aggregate` group, check if any other active non-stopped chain still has an unreached planned step (`cursor + 1 .. chain.steps.len()`) with that same `BatchKey::Aggregate`. If so, defer that aggregate group and flush non-blocked groups first (breaking tie/cycle deterministically only if all paused groups are deferred).
4. **P1-8 (`crates/hajimi-core/src/executor.rs:612-631`, `ledger/review.rs:190-204`, `watcher/scheduler.rs:1048-1071`)**:
   - Do NOT discard part-file publish receipts on `Split` (`PlanOutput::LocalMulti`)! Pass all extra target paths (and on completion, their `(path, Manifest)` receipts) through `ExecutionEvent` (e.g., `extra_targets: Vec<(String, Option<Manifest>)>` with `#[serde(default)]` or runtime field on `ExecutionEvent`) so `ledger/review.rs` writes `watch_intents` on `Started` and `guard_tree` into `watch_receipts` on completion for EVERY `.part0001..N` as well as `.hajimi.parts.json`, and `WatchScheduler::suppress_outputs` suppresses every path in `step.output.paths()`.
5. **P1-9 (`crates/hajimi-core/src/executor.rs:661-696`, `ledger/review.rs:182-189`, `planner.rs:879-888`)**:
   - When `ChangeProperties` succeeds and refreshes `updated: Manifest`, pass `updated` as a post-mutation watch-receipt guard (e.g. `post_source_receipt: Option<Manifest>` on `ExecutionEvent`) so `ledger/review.rs` records the *new* `mtime` in `watch_receipts` while preserving pre-mutation `source` for audit records.
   - In `planner.rs:879-888`, mark `virtualized = true` (or invalidate mutated attribute/timestamp observations) after `ChangeProperties` so follow-up `continue_matching` rules do not evaluate stale pre-mutation attributes.
6. **Adjacent P2-B (same files)**:
   - `summary_out.rs`: In `escape_csv_cell`, skip all `c.is_whitespace() || c.is_control() || c == '\u{FEFF}'` when checking formula prefixes (and guard leading control/BOM chars); in `escape_markdown_cell`, escape `[`, `]`, `(`, `)`, `` ` ``; enforce `out.len() <= MAX_SUMMARY_BYTES` incrementally during rendering; fix `write_gallery` `item_count` to actual rendered figure count.
   - `legacy_import.rs` & `planner.rs`: Align `OpenWith` executable blocklist across `legacy_import.rs` (including `"sh.exe"` and new LOLBins) and `planner.rs`; validate Windows FILETIME range in `validate_change_properties`; reject ASCII control chars and oversized UTF-16 lengths in `validate_open_with` / `validate_shortcut_params`.
   - `crates/hajimi-cli/src/run.rs`: Switch to `WindowsM2Services::new()` (no 260-char exe limit); assert `outcomes.len() == paths.len()` on IPC reply.

### Required Regression Tests
- Crafted `.hajimi.parts.json` listing `history.sqlite` / `profile.json` + `Join { delete_parts: true }` is blocked by `protect_app_files` / `Planner` and never deletes app files.
- Mutating `.part0002` between `build_verified` and `Executor::execute` on manifestless `.part0001` fails with `ActionStatus::Stale`.
- Failing `CreateShortcut` under `TrashExisting` leaves existing `.lnk` untouched (`committed == false`); successful `CreateShortcut` populates `record.verification` and `watch_receipts`.
- Unequal-depth chains `[CopyToClipboard, CreateList("out.csv")]` + `[CreateList("out.csv")]` produce 1 CSV containing both files; duplicate same-chain `CreateList` handled deterministically.
- `Split` into a watched dir registers every `.part0001..N` in `watch_receipts` and `WatchScheduler` suppression.
- `ChangeProperties { modified_unix_seconds }` suppresses the new `mtime` in `ledger.is_watch_suppressed` and virtualizes follow-up rules.
- CSV `\u{FEFF}=1+1` / `\u{000B}=1+1` guarded; Markdown `[a](https://evil.example)` escaped; `write_gallery` skips `https://` and reports accurate `item_count`; legacy import rejects `sh.exe`; out-of-range `modified_unix_seconds` rejected by `Planner::validate_profile`.

---

## Step `S5-R4`: Desktop Host Batch/M2 Routing, Updater IPC Seal & Frontend UX/Tests

### Must Fix
1. **P0-1 + P1-10 + P1-3 (Desktop Updater IPC Seal — `apps/desktop/src-tauri/src/updater_cmd.rs` & `apps/desktop/src/api/dialogs.ts` & `apps/desktop/src/main.ts`)**:
   - Store `verified_manifest: Option<VerifiedUpdateManifest>` inside `UpdaterState` when `check_for_updates` succeeds with an available signature-verified update (clearing any previous verified manifest & mismatched staged installer when no update is available or a newer digest arrives).
   - **Remove `manifest_url: Option<String>`** from the `check_for_updates` Tauri IPC command (always use `DEFAULT_UPDATE_MANIFEST_URL` at the IPC boundary; keep URL parameterization strictly in internal Rust helper/tests).
   - **Remove `manifest: UpdateManifest`** from the `download_verified_installer` Tauri IPC command (download solely from the host-held `VerifiedUpdateManifest` inside `UpdaterState`; return an explicit localized error if none is cached).
   - In `launch_verified_installer`, use `lock_and_verify_staged_installer_file` from `S5-R2` and hold the `VerifiedStagedLock` alive across `spawn_verified_installer_direct(&staged.path)` (closing the local TOCTOU swap window). Also return/preserve consistent state on failure (see P1-11).
   - Update `apps/desktop/src/api/dialogs.ts` (`updaterApi.check()` takes no URL; `updaterApi.download()` takes no manifest arg) and `main.ts` call sites.
2. **P0-4 (`apps/desktop/src-tauri/src/commands.rs` & `crates/hajimi-core/src/watcher/scheduler.rs`)**:
   - Use `WindowsM2Services::new()` in `commands.rs` (eliminating the 260-char exe-path silent failure) and wire `services: Option<&'a dyn M2Services>` into `ScheduleContext` so `WatchScheduler` can execute auto-allowed M2 actions via `Executor::execute_auto_with_services` if configured.
   - In `Host::drop_paths` when `!needs_preview`: DO NOT drop `plan`! Execute the already-built, protected, verified multi-file `plan` directly via `Executor::execute_auto_with_services` with `WindowsM2Services` (and force `needs_preview = true` for any action that requires approval or is not safe for silent immediate execution, while allowing safe M2 actions like `CreateList`/`CreatePlaylist`/`CreateGallery`/`CreateShortcut`/`CopyToClipboard`/`ChangeProperties`/`Encrypt{delete_source:false}`/`Decrypt{delete_source:false}`/`Split{delete_source:false}`/`Join{delete_parts:false}` to execute cleanly as one batch without dumping to Review!). Ensure `drop_paths` also records ledger entries, emits notices, and suppresses watch outputs identically to approved drops.
   - In `Host::apply` (serving IPC `Request::RunPaths` from online `hajimi-drop run --apply`): plan and execute all non-blocked inputs as ONE multi-file `PlanInput` with `discover_targets_fixed_point`, `is_protected` (including `Join` discovered parts from P0-3!), `Planner::build_verified`, and `Executor::execute_auto_with_services` with `WindowsM2Services`, mapping each chain's outcome back to its input index in `Vec<Outcome>` (preserving per-input conflict/review handling and `uncertain` short-circuiting).
3. **P1-11 (`apps/desktop/src/main.ts` & `apps/desktop/src/views/preferencesHelpers.ts`)**:
   - Make `info.staged_installer` authoritative in `loadUpdaterInfo` (`staged: info.staged_installer`, never sticky `updaterState.staged ?? ...`).
   - Clear `updaterState.staged = null` in the launch `catch` block (and reload `loadUpdaterInfo()` or sync with backend's consumed state) so failed launches recover cleanly to Download.
   - In `check_for_updates` success handler, clear `updaterState.staged` if `!result.update_available` or if `result.manifest?.installer_sha256 !== updaterState.staged?.sha256`.
4. **Adjacent P2-D (same files)**:
   - `paths.rs:86`: In `is_unsafe_local_path`, fail closed (`return true`) on any `symlink_metadata` error where `e.kind() != ErrorKind::NotFound`.
   - `backup.rs:539-548`: Open backup file with `FILE_FLAG_OPEN_REPARSE_POINT`, verify handle is a regular non-reparse file, and read bounded (`<= MAX_BACKUP_BYTES`, rejecting oversized files).
   - `WatchesView.ts` + `main.ts`: Export `isWatchesDirty()` (true when `draft !== undefined` or any open `.dropitignore` drawer has unsaved changes) and skip destructive `loadWatches("watches")` clobber on `host-state-changed` when dirty; avoid redundant full reload on local backup import.
   - `RulesView.ts` + `ruleForm.ts`:
     - Update `hasAdvancedConfig` to return `true` when destructive flags (`delete_source`, `delete_parts`, `overwrite`, `trash_existing`) are active or when an M2 action requires Advanced fields (`encrypt`/`decrypt`/`split`/`copy_to_clipboard`/`change_properties`/`open_with`).
     - In `setQuickActionType` and `applyPickedFolder`, avoid carrying incompatible destination leaves or silent `overwrite` across incompatible action categories.
     - Trim `item.secret_ref` on input/blur, add a monotonic sequence token to `refreshStatus`, distinguish `action.secret_ref_invalid` from `crypto.store_unavailable`, and clear passphrase modal inputs on the dialog `close` event as well as error/cancel.
     - Keep `zh-CN.json` and `en-US.json` 100% key & placeholder parity if any new localized message key is added (prefer reusing existing keys!).

### Required Regression Tests
- `updater_cmd.rs` tests: IPC `download_verified_installer` fails closed with no prior verified `check_for_updates`; `launch_verified_installer` holds read-only lock blocking concurrent overwrite during launcher callback; `check_for_updates` takes no custom URL override.
- `commands/tests.rs` tests: `Host::drop_paths(always_preview = false)` and IPC `Request::RunPaths` (`Host::apply`) with 3 files matching `CreateList` produce 1 aggregate file containing all 3 paths and 0 reviews; safe `CopyToClipboard`/`CreateShortcut`/`Encrypt{delete_source:false}` execute cleanly without dumping to Review; `Join{delete_parts:true}` referencing a protected app file is rejected by `Host::plan_drop` / `Host::apply`.
- `backup.rs` / `paths.rs` tests: Oversized backup rejected.
- Frontend Vitest (`preferences.test.ts`, `ruleForm.test.ts`, `watches.test.ts` or existing suite):
  - Updater state recovers from launch failure and clears stale `staged` when newer manifest arrives; `updaterApi.download()` sends no untrusted manifest.
  - `hasAdvancedConfig` returns `true` for destructive flags & M2 actions; `setQuickActionType` / `applyPickedFolder` across all 12 M2 actions produce valid compatible targets.
  - `WatchesView` dirty-state guard preserves unsaved draft / `.dropitignore` edits.

---

## Step `S5-R5`: Full Offline CI, Dual Release Probes & Stage 5 Audit Traceability Closure

### Verification Protocol
1. Confirm `git diff 7637507..HEAD -- Cargo.lock` matches `397dcfa` (zero `Cargo.lock` drift during `S5-R1..S5-R4`).
2. Under `$env:CARGO_TARGET_DIR='E:\hajimi-s4-stage04-target'`, run serially:
   - `pwsh -NoProfile -File scripts/windows-ci.ps1` -> exit `0`
   - `pwsh -NoProfile -File scripts/s404-probe.ps1` -> exit `0`
   - `pwsh -NoProfile -File scripts/s403-probe.ps1` -> exit `0`
3. Recompute all 60 whole-tree memory samples from `s404` & `s403` CSVs (`0` mismatches; tray/hidden `< 20 MB`, visible `<= 60 MB`, GDI/USER 0 leak, stderr 0 bytes, 0 residual after 5s).
4. Run static hygiene checks: `cargo fmt --all -- --check`, 0 prod `.unwrap()`/`.expect()`, 0 frontend CSP/XSS violations, 100% `zh-CN`/`en-US` key & placeholder parity.
5. Archive full logs/evidence in `docs/handoffs/evidence/S5-R5/`, write `docs/handoffs/S5-R5.md`, and append the **Stage 5 全仓审计 P0/P1 清零追踪表** & updated `S5-R5` probe metrics to `docs/handoffs/stage-05-summary.md`.
