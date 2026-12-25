//! Settings commands share the pipe, watcher and drag/drop host lock.
use super::*;
use hajimi_core::{
    ledger::{
        DisplayHistoryQuery, DisplayHistoryRecord, HistoryQuery, LedgerError, RecordPhase,
        ReviewAuthority, ReviewDecision, RunStatus,
    },
    undo::{Undo, UndoResult},
    watcher::DROPITIGNORE_FILENAME,
    CoreError,
};
use serde::{Deserialize, Serialize};
use std::io::Read;

type Result<T> = std::result::Result<T, CoreError>;
fn error(key: &str) -> CoreError {
    LocalizedMessage::new(key).into()
}
fn storage(e: LedgerError) -> CoreError {
    e.message.into()
}
fn config_error(_: io::Error) -> CoreError {
    error("monitor.invalid")
}
pub(super) fn read_text(path: &Path) -> io::Result<Option<String>> {
    let platform = WindowsFs::new();
    let node = match platform.inspect(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    if node.kind != NodeKind::File || node.size > 1_048_576 {
        return Err(invalid());
    }
    let mut text = String::new();
    platform.open_read(path, &node)?.read_to_string(&mut text)?;
    Ok(Some(text))
}
#[derive(Serialize)]
pub struct WatchState {
    folders: Vec<WatchFolder>,
    profiles: Vec<(String, String)>,
    paused: bool,
    // 修改点(Step 2 目录监控根因修复): 透传降级/异常目录 ID 列表给前端展示状态徽章。
    degraded_ids: Vec<String>,
}
#[derive(Serialize)]
pub struct QueueRow {
    id: i64,
    run_id: i64,
    profile_id: String,
    path: String,
    time: i64,
    reason: LocalizedMessage,
    inspectable: bool,
}
#[derive(Serialize)]
pub struct Decision {
    decision: Option<ReviewDecision>,
    pub(super) run_id: Option<i64>,
    pub(super) uncertain: bool,
}
pub(super) struct Inspected {
    id: i64,
    token: String,
    proof: ReviewAuthority,
    pending: PendingDrop,
}
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    pub filename: Option<String>,
    pub rule: Option<String>,
    pub from: Option<i64>,
    pub to: Option<i64>,
    pub run: Option<i64>,
    pub offset: u64,
    // 修改点(Step 5): 支持历史页按状态分组过滤（all / executed / unmatched_ignored / failed）。
    #[serde(default)]
    pub status_group: hajimi_core::ledger::HistoryStatusGroup,
    // 修改点(历史页移植): 新增统一字面量搜索词（文件名/规则/路径）与已配对 Started 折叠开关，
    // 默认关闭以保持非 UI 及现有调用方行为不变。
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub collapse_started: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UndoState {
    Available,
    RecoveryRequired,
    UndoEntry,
    NotApplied,
    AlreadyUndone,
    TrashRecovery,
    NotSupported,
}

impl UndoState {
    pub fn classify(
        action: &ActionSpec,
        phase: RecordPhase,
        status: ActionStatus,
        committed: bool,
        uncertain: bool,
        claimed: bool,
    ) -> Self {
        if uncertain {
            return Self::RecoveryRequired;
        }
        if phase == RecordPhase::Undo {
            return Self::UndoEntry;
        }
        if phase != RecordPhase::Execution || status != ActionStatus::Succeeded || !committed {
            return Self::NotApplied;
        }
        if claimed {
            return Self::AlreadyUndone;
        }
        match action {
            ActionSpec::Delete {
                permanent: false, ..
            } => Self::TrashRecovery,
            ActionSpec::Move { .. } | ActionSpec::Copy { .. } | ActionSpec::Rename { .. } => {
                Self::Available
            }
            _ => Self::NotSupported,
        }
    }
}

#[derive(Serialize)]
pub struct Row {
    pub id: i64,
    run_id: i64,
    profile_id: String,
    rule: String,
    source: String,
    target: Option<String>,
    time: i64,
    action: &'static str,
    phase: RecordPhase,
    status: ActionStatus,
    committed: bool,
    message: LocalizedMessage,
    uncertain: bool,
    claimed: bool,
    pub undo_state: UndoState,
    // 修改点(历史页移植): 可靠配对了同 run Started 意图时透传意图开始时间与关联记录 ID，便于详情核验。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub related_record_id: Option<i64>,
}
#[derive(Serialize)]
pub struct UndoOutcome {
    pub results: Vec<UndoResult>,
    uncertain: bool,
    cleanup_failures: usize,
}
impl Host {
    pub fn watches(&self) -> Result<WatchState> {
        let mut profiles = self
            .config
            .catalog
            .profiles
            .values()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect::<Vec<_>>();
        profiles.sort();
        // 修改点(Step 2): 合并启动阶段缺失降级与运行期 WatchEngine 降级的目录 ID。
        let mut degraded_set = self.config.degraded_ids.clone();
        degraded_set.extend(self.config.engine.degraded_folders().iter().cloned());
        let mut degraded_ids: Vec<String> = degraded_set.into_iter().collect();
        degraded_ids.sort();
        Ok(WatchState {
            folders: self.config.folders.clone(),
            profiles,
            paused: self.paused,
            degraded_ids,
        })
    }
    // 修改点(Step 2): 统一重武装指定监控目录（清理 seen_emitted 与已结待审回执并按需立即扫描）。
    pub(super) fn rearm_watch_folders(&mut self, folder_ids: &HashSet<String>, paths: &[PathBuf]) {
        if folder_ids.is_empty() {
            return;
        }
        self.config.engine.clear_seen_for_folders(folder_ids);
        for path in paths {
            let _ = self.ledger.clear_resolved_review_receipts(path);
        }
        if !self.paused && self.config.watching {
            self.config.engine.rescan(Instant::now());
        }
    }
    fn replace_watches(
        &mut self,
        text: String,
        edit: Option<(&WatchFolder, &str, Option<&str>)>,
    ) -> Result<WatchState> {
        let catalog = Catalog::load(&self.paths).map_err(config_error)?;
        let path = self.paths.root.join("watches.json");
        if catalog != self.config.catalog
            || read_text(&path).map_err(config_error)? != self.config.watch_text
        {
            return Err(error("monitor.changed"));
        }
        let mut next = Config::prepare(
            &self.paths,
            self.paused,
            catalog,
            Some(text.clone()),
            edit.map(|(w, t, _)| (w, t)),
            edit.is_none(),
        )
        .map_err(config_error)?;
        if let Some((folder, content, before)) = edit {
            WindowsFs::publish_text(&folder.path.join(DROPITIGNORE_FILENAME), before, content)
        } else {
            WindowsFs::publish_text(&path, self.config.watch_text.as_deref(), &text)
        }
        .map_err(|_| error("monitor.changed"))?;
        // 修改点(Step 2 目录监控根因修复): 仅对新增、属性变化或 .dropitignore 变更的目录
        // 清理 seen_emitted 与已结待审回执，使模式切换（如 Review -> Auto）后已有文件立即重新评估。
        let old_by_id: HashMap<&str, &WatchFolder> = self
            .config
            .folders
            .iter()
            .map(|f| (f.id.as_str(), f))
            .collect();
        let mut changed_ids = HashSet::new();
        let mut changed_paths = Vec::new();
        for folder in &next.folders {
            let ignore_edited = edit.is_some_and(|(w, _, _)| w.id == folder.id);
            let changed = ignore_edited
                || match old_by_id.get(folder.id.as_str()) {
                    Some(prev) => *prev != folder,
                    None => true,
                };
            if changed && folder.mode != hajimi_core::MonitorMode::Paused {
                changed_ids.insert(folder.id.clone());
                changed_paths.push(folder.path.clone());
            }
        }
        next.engine.inherit_suppressions(&mut self.config.engine);
        self.config = next;
        if !changed_ids.is_empty() {
            self.rearm_watch_folders(&changed_ids, &changed_paths);
        } else if !self.paused && self.config.watching {
            self.config.engine.rescan(Instant::now());
        }
        self.watches()
    }
    // 修改点(Step 2): 手动「立即扫描」——重新探测已上线目录、清理非暂停目录的待审/缓存屏蔽并立即扫描。
    pub fn rescan_watches(&mut self) -> Result<WatchState> {
        let catalog = Catalog::load(&self.paths).map_err(config_error)?;
        let watch_text = read_text(&self.paths.root.join("watches.json")).map_err(config_error)?;
        let mut next = Config::prepare(&self.paths, self.paused, catalog, watch_text, None, false)
            .map_err(config_error)?;
        next.engine.inherit_suppressions(&mut self.config.engine);
        self.config = next;
        let mut active_ids = HashSet::new();
        let mut active_paths = Vec::new();
        for folder in &self.config.folders {
            if folder.mode != hajimi_core::MonitorMode::Paused
                && !self.config.degraded_ids.contains(&folder.id)
            {
                active_ids.insert(folder.id.clone());
                active_paths.push(folder.path.clone());
            }
        }
        self.rearm_watch_folders(&active_ids, &active_paths);
        self.watches()
    }
    // 修改点(Step 2 + P1 Notices 保真): 仅原子切换全局暂停/恢复态（具体调度与通知交由 watch 线程正常广播，绝不吞掉 Notices）。
    pub fn set_paused(&mut self, paused: bool) -> Result<WatchState> {
        if self.apply_pause_state(paused).is_err() {
            return Err(error("monitor.changed"));
        }
        self.watches()
    }
    pub fn save_watches(
        &mut self,
        expected: Vec<WatchFolder>,
        folders: Vec<WatchFolder>,
    ) -> Result<WatchState> {
        if expected != self.config.folders {
            return Err(error("monitor.changed"));
        }
        let text = serde_json::to_string_pretty(&Watches {
            schema_version: 1,
            folders,
        })?;
        if text.len() > 1_048_576 {
            return Err(error("monitor.invalid"));
        }
        self.replace_watches(text, None)
    }

    /// Add dropped local directories as safe Review-only, non-recursive watched folders bound
    /// to the active profile. Never enables Auto watch mode or accepts reparse/protected paths.
    pub fn add_ctrl_drop_watches(
        &mut self,
        paths: &[PathBuf],
    ) -> std::result::Result<usize, &'static str> {
        let Some(profile_id) = self.config.catalog.selected().map(str::to_owned) else {
            return Err("drop.profile_unavailable");
        };
        let mut existing_roots: HashSet<Vec<String>> = self
            .config
            .folders
            .iter()
            .map(|folder| normalize_components(&folder.path))
            .collect();
        let mut existing_ids: HashSet<String> = self
            .config
            .folders
            .iter()
            .map(|folder| folder.id.clone())
            .collect();

        let fs = WindowsFs::new();
        let mut added = Vec::new();
        for path in paths {
            if !path.is_absolute()
                || path.to_str().is_none()
                || self.config.scheduler.is_protected(path)
            {
                continue;
            }
            let Ok(node) = fs.inspect(path) else {
                continue;
            };
            if node.kind != NodeKind::Directory {
                continue;
            }
            let norm = normalize_components(path);
            if !existing_roots.insert(norm) {
                continue;
            }
            let id = unique_watch_id(path, &mut existing_ids);
            added.push(WatchFolder {
                id,
                path: path.clone(),
                profile_id: profile_id.clone(),
                mode: hajimi_core::MonitorMode::Review,
                recursive: false,
            });
        }
        if added.is_empty() {
            return Ok(0);
        }
        let count = added.len();
        let expected = self.config.folders.clone();
        let mut next = expected.clone();
        next.extend(added);
        self.save_watches(expected, next)
            .map_err(|_| "watch.ctrl_drop_failed")?;
        Ok(count)
    }
    pub fn read_ignore(&self, folder: &WatchFolder) -> Result<Option<String>> {
        if !self.config.folders.contains(folder) {
            return Err(error("monitor.changed"));
        }
        read_text(&folder.path.join(DROPITIGNORE_FILENAME)).map_err(config_error)
    }
    pub fn save_ignore(
        &mut self,
        folder: &WatchFolder,
        before: Option<&str>,
        text: &str,
    ) -> Result<WatchState> {
        if text.len() > 1_048_576 || hajimi_core::watcher::IgnoreFilter::checked(text).is_err() {
            return Err(error("monitor.pattern"));
        }
        if self.read_ignore(folder)?.as_deref() != before {
            return Err(error("monitor.changed"));
        }
        self.replace_watches(
            self.config
                .watch_text
                .clone()
                .ok_or_else(|| error("monitor.changed"))?,
            Some((folder, text, before)),
        )
    }
    pub fn reviews(&self, offset: u64) -> Result<Vec<QueueRow>> {
        self.ledger
            .pending_reviews(31, offset)
            .map_err(storage)?
            .into_iter()
            .map(|item| {
                let draft = item.data;
                let run = self
                    .ledger
                    .run(draft.run_id)
                    .map_err(storage)?
                    .ok_or_else(|| error("queue.blocked"))?;
                Ok(QueueRow {
                    id: item.id,
                    run_id: run.id,
                    profile_id: run.profile_id,
                    path: draft.source.path,
                    time: draft.created_at_ms,
                    reason: draft.reason,
                    inspectable: self.ledger.review_authority(item.id).is_ok(),
                })
            })
            .collect()
    }
    fn verify_review(&self, proof: &ReviewAuthority) -> Result<()> {
        let p = proof.profile();
        if self.config.catalog.profiles.get(&p.id) != Some(p)
            || !self.config.catalog.current(&self.paths)
        {
            return Err(error("drop.profile_changed"));
        }
        Ok(())
    }
    pub fn inspect_review(&mut self, id: i64) -> Result<DropPreview> {
        self.review = None;
        let proof = self
            .ledger
            .review_authority(id)
            .map_err(|_| error("queue.blocked"))?;
        self.verify_review(&proof)?;
        let draft = proof.draft();
        let inputs = vec![PathBuf::from(&draft.source.path)];
        let plan = self
            .plan_at(
                &proof.profile().id,
                &inputs,
                draft.created_at_ms,
                proof.counter(),
            )
            .map_err(|_| error("queue.changed"))?;
        if !proof.matches(&plan)
            || plan
                .chains
                .iter()
                .flat_map(|c| &c.steps)
                .flat_map(|s| s.target_paths())
                .any(|t| self.config.scheduler.is_protected(Path::new(t)))
        {
            return Err(error("queue.changed"));
        }
        let pending = PendingDrop {
            profile: proof.profile().clone(),
            inputs,
            invalidated: false,
            plan,
        };
        let token = format!(
            "review-{}-{}",
            std::process::id(),
            NEXT_PREVIEW.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let preview = preview_summary(&token, &pending);
        self.review = Some(Inspected {
            id,
            token,
            proof,
            pending,
        });
        Ok(preview)
    }
    pub fn approve_review(
        &mut self,
        id: i64,
        token: &str,
        high_risk: bool,
    ) -> Result<DropExecutionResult> {
        let current = self
            .review
            .as_ref()
            .filter(|r| r.id == id && r.token == token)
            .ok_or_else(|| error("queue.blocked"))?;
        let chain = &current.pending.plan.chains[0];
        if chain.steps.is_empty() {
            return Err(error("drop.selection_required"));
        }
        if requires_approval(chain) && !high_risk {
            return Err(error("drop.approval_required"));
        }
        let Inspected { proof, pending, .. } =
            self.review.take().ok_or_else(|| error("queue.blocked"))?;
        self.verify_review(&proof)?;
        let selection = Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: if high_risk { vec![0] } else { vec![] },
        };
        let execution = Executor::execute_with_services(
            &WindowsFs::for_organizing(),
            Some(self.services.as_ref()),
            &mut self.ledger.review_writer(id, &proof),
            &pending.plan,
            &selection,
            &mut NoCancellation,
        );
        if let Ok(report) = &execution {
            self.config.scheduler.suppress_outputs(
                &mut self.config.engine,
                &report.results,
                Instant::now(),
            );
        }
        Ok(execution_result(
            token,
            &pending,
            HashSet::from([0]),
            execution,
            &mut Notices::default(),
        ))
    }
    pub fn reject_review(&mut self, id: i64) -> Result<()> {
        self.ledger
            .resolve_review(id, ReviewDecision::Rejected)
            .map_err(storage)?;
        if self.review.as_ref().is_some_and(|r| r.id == id) {
            self.review = None;
        }
        Ok(())
    }
    pub fn decision(&self, id: i64) -> Result<Decision> {
        let (decision, run_id) = self.ledger.review_result(id).map_err(storage)?;
        let uncertain = match run_id {
            Some(run) => self.uncertain(run)?,
            None => decision == Some(ReviewDecision::Approved),
        };
        Ok(Decision {
            decision,
            run_id,
            uncertain,
        })
    }
    fn uncertain(&self, run: i64) -> Result<bool> {
        Ok(self
            .ledger
            .run(run)
            .map_err(storage)?
            .is_none_or(|r| r.status == RunStatus::Running)
            || !Undo::recovery(&self.ledger, run)
                .map_err(storage)?
                .is_empty())
    }
    pub fn history(&self, filter: Filter) -> Result<Vec<Row>> {
        let base = HistoryQuery {
            filename_contains: filter.filename,
            rule_id: filter.rule,
            from_ms: filter.from,
            to_ms: filter.to,
            run_id: filter.run,
            offset: filter.offset,
            limit: 51,
        };
        let query_text = filter
            .query
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        // 修改点(历史页移植): 仅当 UI 明确请求 collapse_started 或统一 query 时启用配对折叠视图，
        // 保持原有 history_filtered 行为与返回条数对非 UI 调用完全兼容。
        let records = if filter.collapse_started || query_text.is_some() {
            self.ledger
                .history_display(&DisplayHistoryQuery {
                    base,
                    status_group: filter.status_group,
                    text_contains: query_text,
                    collapse_started: filter.collapse_started,
                })
                .map_err(storage)?
        } else {
            self.ledger
                .history_filtered(&base, filter.status_group)
                .map_err(storage)?
                .into_iter()
                .map(|record| DisplayHistoryRecord {
                    record,
                    started_at_ms: None,
                })
                .collect()
        };
        let mut runs = HashMap::new();
        records
            .into_iter()
            .map(|entry| {
                let record = entry.record;
                let d = record.data;
                if let std::collections::hash_map::Entry::Vacant(entry) = runs.entry(d.run_id) {
                    let run = self
                        .ledger
                        .run(d.run_id)
                        .map_err(storage)?
                        .ok_or_else(|| error("undo.record_missing"))?;
                    entry.insert((run.profile_id, self.uncertain(d.run_id)?));
                }
                let (profile_id, uncertain) = &runs[&d.run_id];
                let claimed = self.ledger.undo_requested(record.id).map_err(storage)?;
                let undo_state = UndoState::classify(
                    &d.action,
                    d.phase,
                    d.status,
                    d.committed,
                    *uncertain,
                    claimed,
                );
                Ok(Row {
                    id: record.id,
                    run_id: d.run_id,
                    profile_id: profile_id.clone(),
                    rule: d.rule_id,
                    source: d.source.path,
                    target: d.target,
                    action: action_key(&d.action),
                    time: d.recorded_at_ms,
                    phase: d.phase,
                    status: d.status,
                    committed: d.committed,
                    message: d.message,
                    uncertain: *uncertain,
                    claimed,
                    undo_state,
                    started_at_ms: entry.started_at_ms,
                    related_record_id: d.related_record_id,
                })
            })
            .collect()
    }
    pub fn undo_history(&mut self, run: i64, id: Option<i64>) -> Result<UndoOutcome> {
        if self.uncertain(run)? {
            return Err(error("undo.recovery_required"));
        }
        let now = now_ms();
        let expires = now + 60_000;
        let fs = WindowsFs::for_organizing();
        let report = if let Some(id) = id {
            let record = self
                .ledger
                .action(id)
                .map_err(storage)?
                .ok_or_else(|| error("undo.record_missing"))?;
            if record.data.run_id != run {
                return Err(error("undo.invalid_request"));
            }
            Undo::record(&fs, &mut self.ledger, id, now, expires, &mut NoCancellation)
        } else {
            Undo::run(
                &fs,
                &mut self.ledger,
                run,
                now,
                expires,
                &mut NoCancellation,
            )
        }
        .map_err(storage)?;
        Ok(UndoOutcome {
            results: report.results,
            uncertain: report.uncertain,
            cleanup_failures: report.cleanup_failures.len(),
        })
    }
}

fn unique_watch_id(path: &Path, existing: &mut HashSet<String>) -> String {
    let raw = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("folder");
    let mut base: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    base = base.trim_matches('-').to_owned();
    if base.is_empty() {
        base = "folder".to_owned();
    }
    if existing.insert(base.clone()) {
        return base;
    }
    for suffix in 2u32.. {
        let candidate = format!("{base}-{suffix}");
        if existing.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!("unbounded suffix space")
}

#[cfg(test)]
mod undo_state_tests {
    use super::UndoState;
    use hajimi_core::{
        ledger::{ActionStatus, RecordPhase},
        ActionSpec, ClipboardMode, ConflictPolicy, ContinueWith, ListFormat, OnError,
        PlaylistFormat,
    };

    #[test]
    fn undo_state_covers_all_statuses_and_marks_all_m2_actions_not_supported() {
        let move_action = ActionSpec::Move {
            destination: "C:\\Out\\a.txt".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        };
        let copy_action = ActionSpec::Copy {
            destination: "C:\\Out\\a.txt".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            continue_with: ContinueWith::Original,
            on_error: OnError::Stop,
        };
        let rename_action = ActionSpec::Rename {
            template: "b.txt".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        };
        let trash_action = ActionSpec::Delete {
            permanent: false,
            on_error: OnError::Stop,
        };
        let perm_delete = ActionSpec::Delete {
            permanent: true,
            on_error: OnError::Stop,
        };

        assert_eq!(
            UndoState::classify(
                &move_action,
                RecordPhase::Execution,
                ActionStatus::Succeeded,
                true,
                true,
                false
            ),
            UndoState::RecoveryRequired
        );
        assert_eq!(
            UndoState::classify(
                &move_action,
                RecordPhase::Undo,
                ActionStatus::Succeeded,
                true,
                false,
                false
            ),
            UndoState::UndoEntry
        );
        assert_eq!(
            UndoState::classify(
                &move_action,
                RecordPhase::Execution,
                ActionStatus::Failed,
                false,
                false,
                false
            ),
            UndoState::NotApplied
        );
        assert_eq!(
            UndoState::classify(
                &move_action,
                RecordPhase::Execution,
                ActionStatus::Succeeded,
                false,
                false,
                false
            ),
            UndoState::NotApplied
        );
        assert_eq!(
            UndoState::classify(
                &move_action,
                RecordPhase::Execution,
                ActionStatus::Succeeded,
                true,
                false,
                true
            ),
            UndoState::AlreadyUndone
        );
        assert_eq!(
            UndoState::classify(
                &trash_action,
                RecordPhase::Execution,
                ActionStatus::Succeeded,
                true,
                false,
                false
            ),
            UndoState::TrashRecovery
        );
        for reversible in [&move_action, &copy_action, &rename_action] {
            assert_eq!(
                UndoState::classify(
                    reversible,
                    RecordPhase::Execution,
                    ActionStatus::Succeeded,
                    true,
                    false,
                    false
                ),
                UndoState::Available
            );
        }

        let non_reversible = [
            perm_delete,
            ActionSpec::Ignore {
                on_error: OnError::Stop,
            },
            ActionSpec::Encrypt {
                destination: "C:\\a.hjenc".into(),
                secret_ref: "k1".into(),
                delete_source: false,
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
            ActionSpec::Decrypt {
                destination: "C:\\a.txt".into(),
                secret_ref: "k1".into(),
                delete_source: false,
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
            ActionSpec::Split {
                destination_dir: "C:\\Parts".into(),
                chunk_bytes: 4096,
                delete_source: false,
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
            ActionSpec::Join {
                destination: "C:\\Out\\a.bin".into(),
                delete_parts: false,
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
            ActionSpec::CreateShortcut {
                destination: "C:\\Links\\a.lnk".into(),
                arguments: String::new(),
                description: String::new(),
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
            ActionSpec::CopyToClipboard {
                mode: ClipboardMode::Paths,
                on_error: OnError::Stop,
            },
            ActionSpec::ChangeProperties {
                read_only: Some(true),
                hidden: None,
                modified_unix_seconds: None,
                on_error: OnError::Stop,
            },
            ActionSpec::Print {
                on_error: OnError::Stop,
            },
            ActionSpec::OpenWith {
                executable: "C:\\App\\view.exe".into(),
                arguments: vec![],
                on_error: OnError::Stop,
            },
            ActionSpec::CreateList {
                destination: "C:\\Out\\list.txt".into(),
                format: ListFormat::Txt,
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
            ActionSpec::CreatePlaylist {
                destination: "C:\\Out\\mix.m3u8".into(),
                format: PlaylistFormat::M3u8,
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
            ActionSpec::CreateGallery {
                destination: "C:\\Out\\gallery.html".into(),
                title: String::new(),
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
        ];
        for action in &non_reversible {
            assert_eq!(
                UndoState::classify(
                    action,
                    RecordPhase::Execution,
                    ActionStatus::Succeeded,
                    true,
                    false,
                    false
                ),
                UndoState::NotSupported
            );
        }

        // Verify snake_case JSON serialization for every UndoState variant.
        assert_eq!(
            serde_json::to_string(&UndoState::Available).ok().as_deref(),
            Some("\"available\"")
        );
        assert_eq!(
            serde_json::to_string(&UndoState::RecoveryRequired)
                .ok()
                .as_deref(),
            Some("\"recovery_required\"")
        );
        assert_eq!(
            serde_json::to_string(&UndoState::UndoEntry).ok().as_deref(),
            Some("\"undo_entry\"")
        );
        assert_eq!(
            serde_json::to_string(&UndoState::NotApplied)
                .ok()
                .as_deref(),
            Some("\"not_applied\"")
        );
        assert_eq!(
            serde_json::to_string(&UndoState::AlreadyUndone)
                .ok()
                .as_deref(),
            Some("\"already_undone\"")
        );
        assert_eq!(
            serde_json::to_string(&UndoState::TrashRecovery)
                .ok()
                .as_deref(),
            Some("\"trash_recovery\"")
        );
        assert_eq!(
            serde_json::to_string(&UndoState::NotSupported)
                .ok()
                .as_deref(),
            Some("\"not_supported\"")
        );
    }

    // 修改点(历史页移植): 验证 Filter 向后兼容反序列化，以及 Started 意图永不被判定为可撤销。
    #[test]
    fn filter_defaults_preserve_legacy_calls_and_started_is_never_available_for_undo() {
        let legacy: super::Filter = serde_json::from_str(
            r#"{"filename":null,"rule":null,"from":null,"to":null,"run":null,"offset":0}"#,
        )
        .ok()
        .unwrap_or_default();
        assert!(!legacy.collapse_started);
        assert!(legacy.query.is_none());

        let modern: super::Filter = serde_json::from_str(
            r#"{"filename":null,"rule":null,"from":null,"to":null,"run":null,"offset":0,"query":"report","collapse_started":true}"#,
        )
        .ok()
        .unwrap_or_default();
        assert!(modern.collapse_started);
        assert_eq!(modern.query.as_deref(), Some("report"));

        let move_action = ActionSpec::Move {
            destination: "C:\\Out\\a.txt".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        };
        assert_eq!(
            UndoState::classify(
                &move_action,
                RecordPhase::Execution,
                ActionStatus::Started,
                false,
                true,
                false
            ),
            UndoState::RecoveryRequired
        );
        assert_eq!(
            UndoState::classify(
                &move_action,
                RecordPhase::Execution,
                ActionStatus::Started,
                false,
                false,
                false
            ),
            UndoState::NotApplied
        );
        assert_eq!(
            UndoState::classify(
                &move_action,
                RecordPhase::Undo,
                ActionStatus::Started,
                false,
                true,
                false
            ),
            UndoState::RecoveryRequired
        );
    }
}
