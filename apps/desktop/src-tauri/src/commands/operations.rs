//! Settings commands share the pipe, watcher and drag/drop host lock.
use super::*;
use hajimi_core::{
    ledger::{HistoryQuery, LedgerError, RecordPhase, ReviewAuthority, ReviewDecision, RunStatus},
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
        Ok(WatchState {
            folders: self.config.folders.clone(),
            profiles,
            paused: self.paused,
        })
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
        next.engine.inherit_suppressions(&mut self.config.engine);
        self.config = next;
        if !self.paused {
            self.config.engine.rescan(Instant::now());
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
                .filter_map(|s| s.to.as_deref())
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
        let execution = Executor::execute(
            &WindowsFs::new(),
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
        let records = self
            .ledger
            .history(&HistoryQuery {
                filename_contains: filter.filename,
                rule_id: filter.rule,
                from_ms: filter.from,
                to_ms: filter.to,
                run_id: filter.run,
                offset: filter.offset,
                limit: 51,
            })
            .map_err(storage)?;
        let mut runs = HashMap::new();
        records
            .into_iter()
            .map(|record| {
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
                    claimed: self.ledger.undo_requested(record.id).map_err(storage)?,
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
        let fs = WindowsFs::new();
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
