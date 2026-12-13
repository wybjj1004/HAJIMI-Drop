//! Policy boundary between ready watcher inputs, frozen plans, execution, and review.
use crate::executor::Executor;
use crate::fs_ops::FsPlatform;
use crate::ledger::{ActionStatus, Ledger, LedgerError, ReviewDraft, RunStatus};
use crate::matcher::{Candidate, FileObservations, LazyFileContext};
use crate::planner::{ExecutionPlan, PlanInput, PlanSource, Planner, SourceSnapshot, StepStatus};
use crate::watcher::{ReadyFile, WatchEngine, WatchRouter};
use crate::{
    ActionSpec, Condition, FileAttribute, LocalizedMessage, MonitorMode, Profile, TargetKind,
};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

const TEXT_OBSERVATION_LIMIT: u64 = 1_048_576;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchedulerErrorKind {
    InvalidReadyFile,
    MissingProfile,
    Planning,
    Execution,
    Ledger,
    Watch,
}

/// Shared inputs for one scheduling pass. Keeping the authority and mutable ledger together
/// makes the poll/schedule call site explicit without a long positional argument list.
pub struct ScheduleContext<'a> {
    pub profiles: &'a HashMap<String, Profile>,
    pub platform: &'a dyn FsPlatform,
    pub ledger: &'a mut Ledger,
    pub control: &'a mut dyn crate::fs_ops::OperationControl,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScheduleFailure {
    pub path: PathBuf,
    pub kind: SchedulerErrorKind,
    pub message: LocalizedMessage,
}

/// `kind` and `message` describe the first failure, or the poll error if polling failed.
/// Consume `events` even on partial failure. Never replay the whole batch.
#[derive(Debug, Clone, PartialEq)]
pub struct SchedulerError {
    pub kind: SchedulerErrorKind,
    pub message: LocalizedMessage,
    pub events: Vec<SchedulerEvent>,
    pub failures: Vec<ScheduleFailure>,
}

impl std::fmt::Display for SchedulerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message.key)
    }
}

impl std::error::Error for SchedulerError {}

fn error(kind: SchedulerErrorKind, message: LocalizedMessage) -> SchedulerError {
    SchedulerError {
        kind,
        message,
        events: Vec::new(),
        failures: Vec::new(),
    }
}

/// Observable result for a single ready file. Review events are emitted only after the
/// corresponding queue row has committed successfully.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SchedulerEvent {
    ReviewQueued {
        folder_id: String,
        profile_id: String,
        path: String,
        review_id: i64,
        run_id: i64,
        reason: LocalizedMessage,
    },
    AutoExecuted {
        folder_id: String,
        profile_id: String,
        path: String,
        run_id: i64,
        result_count: usize,
        failed_count: usize,
        /// Committed outputs for forwarding to `WatchEngine::record_self_move`.
        self_move_targets: Vec<PathBuf>,
    },
}

impl SchedulerEvent {
    pub fn review_id(&self) -> Option<i64> {
        match self {
            Self::ReviewQueued { review_id, .. } => Some(*review_id),
            Self::AutoExecuted { .. } => None,
        }
    }

    pub fn run_id(&self) -> Option<i64> {
        match self {
            Self::ReviewQueued { run_id, .. } | Self::AutoExecuted { run_id, .. } => Some(*run_id),
        }
    }
}

/// Schedules only inputs routed to the same configured folder/profile binding.
/// Each Auto input is planned independently, frozen by `Planner::build_verified`,
/// and handed to `Executor`. Risks and refusals go to review. Unmatched files are left alone.
pub struct WatchScheduler {
    router: WatchRouter,
}

impl WatchScheduler {
    pub fn new(router: WatchRouter) -> Self {
        Self { router }
    }

    /// Drive the normal watcher-to-scheduler path while sharing the SQLite anti-retrigger
    /// check. `now_ms` is the caller's wall-clock time for new durable run/review entries.
    pub fn poll_and_schedule(
        &mut self,
        engine: &mut WatchEngine,
        now: Instant,
        now_ms: i64,
        context: ScheduleContext<'_>,
    ) -> Result<Vec<SchedulerEvent>, SchedulerError> {
        let ready = engine
            .poll(now, Some(&*context.ledger))
            .map_err(|e| error(SchedulerErrorKind::Watch, e.message))?;
        self.schedule_inner(now_ms, &ready, context, Some((engine, now)))
    }

    /// Schedule ready files in stable input order. Paused files are discarded before
    /// routing, profile lookup, clocks, ledger access, or any filesystem observation.
    /// On error, `SchedulerError.events` contains all emitted events in input order.
    /// When using pre-polled inputs, forward committed `AutoExecuted.self_move_targets`
    /// to `WatchEngine::record_self_move` before its next poll; prefer `poll_and_schedule`.
    pub fn schedule(
        &mut self,
        now_ms: i64,
        ready_files: &[ReadyFile],
        context: ScheduleContext<'_>,
    ) -> Result<Vec<SchedulerEvent>, SchedulerError> {
        self.schedule_inner(now_ms, ready_files, context, None)
    }

    fn schedule_inner(
        &mut self,
        now_ms: i64,
        ready_files: &[ReadyFile],
        mut context: ScheduleContext<'_>,
        mut self_move_sink: Option<(&mut WatchEngine, Instant)>,
    ) -> Result<Vec<SchedulerEvent>, SchedulerError> {
        let mut events = Vec::new();
        let mut failures = Vec::new();
        for ready in ready_files {
            if ready.mode == MonitorMode::Paused {
                continue;
            }
            if let Err(err) = self.schedule_one(
                now_ms,
                ready,
                &mut context,
                &mut events,
                &mut self_move_sink,
            ) {
                failures.push(ScheduleFailure {
                    path: ready.path.clone(),
                    kind: err.kind,
                    message: err.message,
                });
            }
        }
        if let Some(first) = failures.first() {
            return Err(SchedulerError {
                kind: first.kind,
                message: first.message.clone(),
                events,
                failures,
            });
        }
        Ok(events)
    }

    fn schedule_one(
        &self,
        now_ms: i64,
        ready: &ReadyFile,
        context: &mut ScheduleContext<'_>,
        events: &mut Vec<SchedulerEvent>,
        self_move_sink: &mut Option<(&mut WatchEngine, Instant)>,
    ) -> Result<(), SchedulerError> {
        let path = path_text(&ready.path)
            .map_err(|message| error(SchedulerErrorKind::Planning, message))?;
        if !self.router.route(&ready.path).is_some_and(|folder| {
            folder.id == ready.folder_id
                && folder.profile_id == ready.profile_id
                && folder.mode == ready.mode
        }) {
            let mut message = LocalizedMessage::new("watch.folder_mismatch");
            message
                .params
                .insert("folder_id".into(), ready.folder_id.clone().into());
            return Err(error(SchedulerErrorKind::InvalidReadyFile, message));
        }

        if ready.mode == MonitorMode::Review {
            return queue_review(
                context.ledger,
                events,
                ready,
                now_ms,
                None,
                LocalizedMessage::new("watch.review_mode"),
            );
        }

        let Some(profile) = context
            .profiles
            .get(&ready.profile_id)
            .filter(|profile| profile.id == ready.profile_id)
        else {
            let mut message = LocalizedMessage::new("watch.profile_missing");
            message
                .params
                .insert("profile_id".into(), ready.profile_id.clone().into());
            return Err(error(SchedulerErrorKind::MissingProfile, message));
        };

        let plan = match plan_input(ready, profile, now_ms)
            .and_then(|input| discover_and_freeze(&input, context.platform))
        {
            Ok(Some(plan)) => plan,
            Ok(None) => return Ok(()),
            Err(reason) => {
                return queue_review(context.ledger, events, ready, now_ms, None, reason);
            }
        };

        let selected_ids: Vec<usize> = plan
            .chains
            .iter()
            .enumerate()
            .filter_map(|(index, chain)| (!chain.steps.is_empty()).then_some(index))
            .collect();
        if selected_ids.is_empty() {
            return Ok(());
        }

        // `discover_and_freeze` rejects all risks and non-Planned steps before this
        // selection is built. Auto mode never approves a risk on behalf of the user.
        let report = Executor::execute_auto(
            context.platform,
            &mut *context.ledger,
            &plan,
            selected_ids,
            &mut *context.control,
        )
        .map_err(|e| error(SchedulerErrorKind::Execution, e.message))?;
        let self_move_targets = report
            .results
            .iter()
            .filter(|record| {
                record.committed && !matches!(record.action, ActionSpec::Delete { .. })
            })
            .filter_map(|record| record.target.as_deref().map(PathBuf::from))
            .collect::<Vec<_>>();
        if let Some((engine, at)) = self_move_sink.as_mut() {
            for target in &self_move_targets {
                engine.record_self_move(target, *at);
            }
        }
        if !report.uncertain {
            let failed_count = report
                .results
                .iter()
                .filter(|result| {
                    !matches!(
                        result.status,
                        ActionStatus::Succeeded | ActionStatus::Skipped | ActionStatus::Started
                    )
                })
                .count();
            events.push(SchedulerEvent::AutoExecuted {
                folder_id: ready.folder_id.clone(),
                profile_id: ready.profile_id.clone(),
                path,
                run_id: report.run_id,
                result_count: report.results.len(),
                failed_count,
                self_move_targets,
            });
        }

        // A failed ledger summary must not hide an observed conflict. Queue it
        // against the original run without retrying any filesystem operation.
        if let Some((record, reason_key)) =
            report
                .results
                .iter()
                .find_map(|record| match record.status {
                    ActionStatus::Conflict => Some((record, "watch.execution_conflict")),
                    ActionStatus::Stale => Some((record, "watch.execution_stale")),
                    _ => None,
                })
        {
            let reason = LocalizedMessage::new(reason_key);
            queue_review(
                context.ledger,
                events,
                ready,
                now_ms,
                Some((report.run_id, record.chain_index, record.source.clone())),
                reason,
            )?;
        }
        if report.uncertain {
            return Err(error(
                SchedulerErrorKind::Execution,
                LocalizedMessage::new("watch.execution_uncertain"),
            ));
        }
        Ok(())
    }
}

fn queue_review(
    ledger: &mut Ledger,
    events: &mut Vec<SchedulerEvent>,
    ready: &ReadyFile,
    now_ms: i64,
    existing_run: Option<(i64, u32, SourceSnapshot)>,
    reason: LocalizedMessage,
) -> Result<(), SchedulerError> {
    let owns_run = existing_run.is_none();
    let (run_id, chain_index, source) = if let Some(run) = existing_run {
        run
    } else {
        let source = ready_snapshot(ready)
            .map_err(|message| error(SchedulerErrorKind::Planning, message))?;
        let run_id = ledger
            .start_run(&ready.profile_id, now_ms)
            .map_err(ledger_error)?;
        (run_id, 0, source)
    };
    let review = ReviewDraft {
        run_id,
        chain_index,
        source,
        reason,
        created_at_ms: now_ms,
    };
    let review_id = match ledger.enqueue_review(&review) {
        Ok(id) => id,
        Err(queue_error) => {
            if owns_run {
                ledger
                    .finish_run(
                        run_id,
                        now_ms,
                        RunStatus::Failed,
                        LocalizedMessage::new("watch.review_queue_failed"),
                    )
                    .map_err(ledger_error)?;
            }
            return Err(ledger_error(queue_error));
        }
    };
    // The row is already durable even if the separate run summary update fails.
    events.push(SchedulerEvent::ReviewQueued {
        folder_id: ready.folder_id.clone(),
        profile_id: ready.profile_id.clone(),
        path: review.source.path,
        review_id,
        run_id,
        reason: review.reason,
    });
    if owns_run {
        ledger
            .finish_run(
                run_id,
                now_ms,
                RunStatus::Completed,
                LocalizedMessage::new("watch.review_queued"),
            )
            .map_err(ledger_error)?;
    }
    Ok(())
}

fn ledger_error(e: LedgerError) -> SchedulerError {
    error(SchedulerErrorKind::Ledger, e.message)
}

fn ready_snapshot(ready: &ReadyFile) -> Result<SourceSnapshot, LocalizedMessage> {
    Ok(SourceSnapshot {
        path: path_text(&ready.path)?,
        size: ready.size,
        mtime_nanos: ready.mtime_nanos,
        is_dir: false,
    })
}

fn plan_input(
    ready: &ReadyFile,
    profile: &Profile,
    now_ms: i64,
) -> Result<PlanInput, LocalizedMessage> {
    let metadata = std::fs::symlink_metadata(&ready.path)
        .map_err(|_| LocalizedMessage::new("watch.planning_unavailable"))?;
    let source = observe_source(ready_snapshot(ready)?, &metadata, profile, now_ms, None)?;
    Ok(PlanInput {
        profile: profile.clone(),
        sources: vec![source],
        existing: Vec::new(),
    })
}

/// Collect only the metadata needed by enabled rules. The caller supplies the native
/// snapshot and, when available, the hidden bit. Freeze the result before execution.
pub fn observe_source(
    snapshot: SourceSnapshot,
    metadata: &std::fs::Metadata,
    profile: &Profile,
    now_ms: i64,
    hidden: Option<bool>,
) -> Result<PlanSource, LocalizedMessage> {
    if metadata.file_type().is_symlink()
        || metadata.is_dir() != snapshot.is_dir
        || (!metadata.is_file() && !metadata.is_dir())
    {
        return Err(LocalizedMessage::new("watch.planning_unavailable"));
    }
    let modified_seconds = metadata.modified().ok().and_then(unix_seconds);
    let accessed_seconds = metadata.accessed().ok().and_then(unix_seconds);
    let created_seconds = metadata.created().ok().and_then(unix_seconds);
    let candidate = Candidate {
        path: &snapshot.path,
        is_dir: snapshot.is_dir,
        size_bytes: snapshot.size,
        created: created_seconds,
        modified: modified_seconds,
        accessed: accessed_seconds,
        read_only: Some(metadata.permissions().readonly()),
        hidden,
    };
    let context = LazyFileContext::new(candidate, TEXT_OBSERVATION_LIMIT);
    let mut content = FileObservations::default();
    let (wants_hash, wants_text, exif_tags) = observation_needs(profile, snapshot.is_dir, hidden)?;
    if wants_hash {
        content.sha256 = context.sha256().map(str::to_owned);
    }
    if wants_text {
        content.text = context.text().map(str::to_owned);
    }
    for tag in exif_tags {
        if let Some(value) = context.exif_value(&tag) {
            content.exif.insert(tag, value);
        }
    }
    Ok(PlanSource {
        snapshot,
        created: created_seconds,
        accessed: accessed_seconds,
        read_only: Some(metadata.permissions().readonly()),
        hidden,
        content,
        date: utc_datetime(now_ms),
        counter: None,
    })
}

fn observation_needs(
    profile: &Profile,
    is_dir: bool,
    hidden: Option<bool>,
) -> Result<(bool, bool, BTreeSet<String>), LocalizedMessage> {
    let mut wants_hash = false;
    let mut wants_text = false;
    let mut exif = BTreeSet::new();
    let excluded = if is_dir {
        TargetKind::File
    } else {
        TargetKind::Directory
    };
    for rule in profile
        .rules
        .iter()
        .filter(|rule| rule.enabled && rule.target_kind != excluded)
    {
        for condition in &rule.conditions {
            match condition {
                // ReadyFile has no portable hidden observation. An unknown value must
                // not turn a guarding rule into a miss and select a later action.
                Condition::Attribute {
                    attribute: FileAttribute::Hidden,
                    ..
                } if hidden.is_none() => {
                    return Err(LocalizedMessage::new("watch.hidden_unavailable"));
                }
                Condition::HashSha256 { .. } => wants_hash = true,
                Condition::TextContains { .. } => wants_text = true,
                Condition::Exif { tag, .. } => {
                    exif.insert(tag.clone());
                }
                _ => {}
            }
        }
        for action in &rule.actions {
            let template = match action {
                ActionSpec::Move { destination, .. }
                | ActionSpec::Copy { destination, .. }
                | ActionSpec::Compress { destination, .. }
                | ActionSpec::Extract { destination, .. } => destination,
                ActionSpec::Rename { template, .. } => template,
                ActionSpec::Delete { .. } | ActionSpec::Ignore { .. } | ActionSpec::Unknown(_) => {
                    continue;
                }
            };
            wants_hash |= template.contains("{hash}");
        }
    }
    Ok((wants_hash, wants_text, exif))
}

fn discover_and_freeze(
    input: &PlanInput,
    platform: &dyn FsPlatform,
) -> Result<Option<ExecutionPlan>, LocalizedMessage> {
    let preview = Planner::build_plan(input).map_err(|e| e.message)?;
    if has_risk_or_nonplanned(&preview) {
        return Err(review_reason(&preview));
    }
    if preview.chains.iter().all(|chain| chain.steps.is_empty()) {
        return Ok(None);
    }

    // Any occupied target requires review, even for RenameNew or Overwrite.
    // Never replan around it. build_verified checks the observed absence again.
    for target in preview
        .chains
        .iter()
        .flat_map(|chain| &chain.steps)
        .filter_map(|step| step.to.as_deref())
    {
        match platform.inspect(Path::new(target)) {
            Ok(_) => return Err(LocalizedMessage::new("planner.review_required")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(LocalizedMessage::new("watch.namespace_unavailable")),
        }
    }
    let frozen = Planner::build_verified(input, platform).map_err(|e| e.message)?;
    if has_risk_or_nonplanned(&frozen) {
        return Err(review_reason(&frozen));
    }
    Ok(Some(frozen))
}

fn has_risk_or_nonplanned(plan: &ExecutionPlan) -> bool {
    plan.chains.iter().any(|chain| {
        !chain.risks.is_empty()
            || chain.steps.iter().any(|step| {
                step.conflict.is_some()
                    || !matches!(step.status, StepStatus::Planned)
                    || !auto_action_allowed(&step.action)
            })
    })
}

/// Explicit current Auto allowlist: a future action (especially an external script) must
/// be reviewed until its risk and verification contract are deliberately assessed here.
/// Extraction remains Review-only because it can publish a tree that the current one-file
/// self-move suppression table cannot completely identify.
fn auto_action_allowed(action: &ActionSpec) -> bool {
    matches!(
        action,
        ActionSpec::Move { .. }
            | ActionSpec::Copy { .. }
            | ActionSpec::Rename { .. }
            | ActionSpec::Delete {
                permanent: false,
                ..
            }
            | ActionSpec::Ignore { .. }
            | ActionSpec::Compress { .. }
    )
}

fn review_reason(plan: &ExecutionPlan) -> LocalizedMessage {
    plan.chains
        .iter()
        .find_map(|chain| chain.risks.first().cloned())
        .or_else(|| {
            plan.chains
                .iter()
                .flat_map(|chain| &chain.steps)
                .find_map(|step| match &step.status {
                    StepStatus::Rejected(message) | StepStatus::NotReached(message) => {
                        Some(message.clone())
                    }
                    _ => None,
                })
        })
        .unwrap_or_else(|| LocalizedMessage::new("planner.review_required"))
}

fn path_text(path: &Path) -> Result<String, LocalizedMessage> {
    path.to_str()
        .map(|path| path.replace('\\', "/"))
        .ok_or_else(|| LocalizedMessage::new("watch.planning_unavailable"))
}

fn unix_seconds(time: std::time::SystemTime) -> Option<i64> {
    time.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_secs()).ok())
}

fn utc_datetime(unix_millis: i64) -> Option<chrono::NaiveDateTime> {
    let seconds = unix_millis.div_euclid(1_000);
    let nanos = unix_millis.rem_euclid(1_000) as u32 * 1_000_000;
    chrono::DateTime::<chrono::Utc>::from_timestamp(seconds, nanos)
        .map(|datetime| datetime.naive_utc())
}
