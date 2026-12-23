//! Policy boundary between ready watcher inputs, frozen plans, execution, and review.
use crate::executor::Executor;
use crate::fs_ops::{FsPlatform, NodeKind};
use crate::ledger::{ActionStatus, Ledger, LedgerError, ReviewDraft, RunStatus};
use crate::matcher::{
    BasicCondition, Candidate, FileObservations, LazyFileContext, MetadataMatcher,
};
use crate::planner::{ExecutionPlan, PlanInput, PlanSource, Planner, SourceSnapshot, StepStatus};
use crate::template::Template;
use crate::watcher::{normalize_components, ReadyFile, WatchEngine, WatchRouter};
use crate::{
    ActionSpec, Condition, ContinueWith, FileAttribute, FilterMode, LocalizedMessage, MonitorMode,
    Profile, Rule, TargetKind,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

const TEXT_OBSERVATION_LIMIT: u64 = 1_048_576;
const EXIF_TEMPLATE_TAGS: &[&str] = &[
    "Make",
    "Model",
    "DateTimeOriginal",
    "DateTimeDigitized",
    "DateTime",
];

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
    pub services: Option<&'a dyn crate::executor::M2Services>,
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
    protected: Vec<Vec<String>>,
}

struct Submission<'a> {
    folder_id: &'a str,
    profile_id: &'a str,
    snapshot: SourceSnapshot,
    counter: Option<u64>,
    prefilled_sha256: Option<String>,
}

impl WatchScheduler {
    /// A locally observed explicit input, independent of folder routing or pause.
    /// Shares unattended policy, execution, review, and suppression with Auto.
    pub fn schedule_explicit(
        &self,
        now_ms: i64,
        profile_id: &str,
        source: PlanSource,
        mut context: ScheduleContext<'_>,
        engine: &mut WatchEngine,
    ) -> Result<Vec<SchedulerEvent>, SchedulerError> {
        let item = Submission {
            folder_id: "",
            profile_id,
            snapshot: source.snapshot.clone(),
            counter: source.counter,
            prefilled_sha256: source.content.sha256.clone(),
        };
        let mut events = Vec::new();
        let result = self.process(
            now_ms,
            &item,
            Some(source),
            &mut context,
            &mut events,
            &mut Some((engine, Instant::now())),
        );
        if !item.snapshot.is_dir
            && (!events.is_empty()
                || result
                    .as_ref()
                    .is_err_and(|e| e.message.key == "watch.execution_uncertain"))
        {
            engine.record_submission(
                Path::new(&item.snapshot.path),
                item.snapshot.size,
                item.snapshot.mtime_nanos,
            );
        }
        match result {
            Ok(()) => Ok(events),
            Err(mut e) => {
                e.events = events;
                Err(e)
            }
        }
    }

    /// Queue only: a batch conflict must never be replanned as a fresh single-file execution.
    /// A runtime conflict remains bound to the original run and cannot grant replay authority.
    pub fn review_explicit(
        &self,
        now_ms: i64,
        profile_id: &str,
        source: &PlanSource,
        reason: LocalizedMessage,
        existing_run: Option<(i64, u32, SourceSnapshot)>,
        mut context: ScheduleContext<'_>,
    ) -> Result<Vec<SchedulerEvent>, SchedulerError> {
        if self.is_protected(Path::new(&source.snapshot.path)) {
            return Err(reserved());
        }
        let item = Submission {
            folder_id: "",
            profile_id,
            snapshot: source.snapshot.clone(),
            counter: source.counter,
            prefilled_sha256: None,
        };
        let mut events = Vec::new();
        match queue_review(
            &mut context,
            &mut events,
            &item,
            now_ms,
            existing_run,
            reason,
        ) {
            Ok(()) => Ok(events),
            Err(mut e) => {
                e.events = events;
                Err(e)
            }
        }
    }

    pub fn suppress_submission(&self, engine: &mut WatchEngine, source: &SourceSnapshot) {
        if !source.is_dir {
            engine.record_submission(Path::new(&source.path), source.size, source.mtime_nanos);
        }
    }

    /// Reserve application files, their subtrees and ancestors against whole-tree actions.
    pub fn protect_paths(&mut self, paths: &[PathBuf]) {
        self.protected = paths.iter().map(|p| normalize_components(p)).collect();
    }

    pub fn is_protected(&self, path: &Path) -> bool {
        let parts = normalize_components(path);
        self.protected
            .iter()
            .any(|p| parts.starts_with(p) || p.starts_with(&parts))
    }

    pub fn new(router: WatchRouter) -> Self {
        Self {
            router,
            protected: Vec::new(),
        }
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
            .poll_with_platform(now, Some(&*context.ledger), context.platform)
            .map_err(|e| error(SchedulerErrorKind::Watch, e.message))?;
        // 修改点(Step 5 历史记录补全): 将本轮命中 .dropitignore 的去重文件按配置集批量写入观测历史。
        let ignored = engine.take_ignored();
        if !ignored.is_empty() {
            let mut batch_seen = std::collections::HashSet::new();
            let mut by_profile: BTreeMap<String, Vec<(SourceSnapshot, &str, LocalizedMessage)>> =
                BTreeMap::new();
            for item in ignored {
                if let Some(path_str) = item.path.to_str() {
                    if !batch_seen.insert((path_str.to_owned(), item.size, item.mtime_nanos)) {
                        continue;
                    }
                    let snapshot = SourceSnapshot {
                        path: path_str.to_owned(),
                        size: item.size,
                        mtime_nanos: item.mtime_nanos,
                        is_dir: false,
                    };
                    if context
                        .ledger
                        .has_observation("_ignored", &snapshot)
                        .unwrap_or(false)
                    {
                        continue;
                    }
                    by_profile.entry(item.profile_id).or_default().push((
                        snapshot,
                        "_ignored",
                        LocalizedMessage::new("history.ignored_by_rule"),
                    ));
                }
            }
            for (profile_id, entries) in by_profile {
                let _ = context
                    .ledger
                    .record_observations(&profile_id, now_ms, &entries);
            }
        }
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

        let prefilled_sha256 = self_move_sink.as_mut().and_then(|(engine, _)| {
            engine.take_polled_sha256(&ready.path, ready.size, ready.mtime_nanos)
        });
        let item = Submission {
            folder_id: &ready.folder_id,
            profile_id: &ready.profile_id,
            counter: None,
            snapshot: ready_snapshot(ready).map_err(|m| error(SchedulerErrorKind::Planning, m))?,
            prefilled_sha256,
        };
        if ready.mode == MonitorMode::Review {
            if self.is_protected(&ready.path) {
                return Err(reserved());
            }
            return queue_review(
                context,
                events,
                &item,
                now_ms,
                None,
                LocalizedMessage::new("watch.review_mode"),
            );
        }
        self.process(now_ms, &item, None, context, events, self_move_sink)
    }

    fn process(
        &self,
        now_ms: i64,
        item: &Submission<'_>,
        observed: Option<PlanSource>,
        context: &mut ScheduleContext<'_>,
        events: &mut Vec<SchedulerEvent>,
        self_move_sink: &mut Option<(&mut WatchEngine, Instant)>,
    ) -> Result<(), SchedulerError> {
        if self.is_protected(Path::new(&item.snapshot.path)) {
            return Err(reserved());
        }
        let Some(profile) = context
            .profiles
            .get(item.profile_id)
            .filter(|p| p.id == item.profile_id)
        else {
            let mut message = LocalizedMessage::new("watch.profile_missing");
            message
                .params
                .insert("profile_id".into(), item.profile_id.into());
            return Err(error(SchedulerErrorKind::MissingProfile, message));
        };
        let source = match observed {
            Some(source) => Ok(source),
            None => context
                .platform
                .inspect(Path::new(&item.snapshot.path))
                .map_err(|_| LocalizedMessage::new("watch.planning_unavailable"))
                .and_then(|node| {
                    let node_is_dir = node.kind == NodeKind::Directory;
                    if !matches!(node.kind, NodeKind::File | NodeKind::Directory)
                        || node_is_dir != item.snapshot.is_dir
                    {
                        return Err(LocalizedMessage::new("watch.planning_unavailable"));
                    }
                    let meta = std::fs::symlink_metadata(&item.snapshot.path)
                        .map_err(|_| LocalizedMessage::new("watch.planning_unavailable"))?;
                    observe_source_with_platform(
                        item.snapshot.clone(),
                        &meta,
                        profile,
                        now_ms,
                        node.hidden,
                        context.platform,
                        item.prefilled_sha256.clone(),
                    )
                }),
        };
        let planned = source.and_then(|source| {
            let input = PlanInput {
                profile: profile.clone(),
                sources: vec![source],
                existing: Vec::new(),
            };
            self.discover_and_freeze(&input, context.platform)
        });
        let plan = match planned {
            Ok(Some(plan)) => plan,
            Ok(None) => {
                // 修改点(Step 5 历史记录补全): 目录监控自动模式无匹配规则时写入观测历史（跨重启去重，不新增 SchedulerEvent）。
                if !context
                    .ledger
                    .has_observation("_unmatched", &item.snapshot)
                    .unwrap_or(false)
                {
                    let _ = context.ledger.record_observations(
                        item.profile_id,
                        now_ms,
                        &[(
                            item.snapshot.clone(),
                            "_unmatched",
                            LocalizedMessage::new("history.unmatched"),
                        )],
                    );
                }
                return Ok(());
            }
            Err(reason) if reason.key == "watch.reserved_path" => return Err(reserved()),
            Err(reason) => return queue_review(context, events, item, now_ms, None, reason),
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
        let report = Executor::execute_auto_with_services(
            context.platform,
            context.services,
            &mut *context.ledger,
            &plan,
            selected_ids,
            &mut *context.control,
        )
        .map_err(|e| error(SchedulerErrorKind::Execution, e.message))?;
        let self_move_targets = Self::outputs(&report.results);
        if let Some((engine, at)) = self_move_sink.as_mut() {
            self.suppress(engine, &self_move_targets, *at);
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
                .count()
                + report.cleanup_failures.len();
            events.push(SchedulerEvent::AutoExecuted {
                folder_id: item.folder_id.into(),
                profile_id: item.profile_id.into(),
                path: item.snapshot.path.clone(),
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
            let queued = queue_review(
                context,
                events,
                item,
                now_ms,
                Some((report.run_id, record.chain_index, record.source.clone())),
                reason,
            );
            // A queue write error must not downgrade an uncertain execution to
            // a regular failure that a client could mistake for a safe retry.
            if !report.uncertain {
                queued?;
            }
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
    context: &mut ScheduleContext<'_>,
    events: &mut Vec<SchedulerEvent>,
    item: &Submission<'_>,
    now_ms: i64,
    existing_run: Option<(i64, u32, SourceSnapshot)>,
    reason: LocalizedMessage,
) -> Result<(), SchedulerError> {
    let ledger = &mut *context.ledger;
    let owns_run = existing_run.is_none();
    let (run_id, chain_index, source) = if let Some(run) = existing_run {
        run
    } else {
        let source = item.snapshot.clone();
        let run_id = ledger
            .start_run(item.profile_id, now_ms)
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
    // Only a never-executed submission can acquire approval evidence. Preserve
    // a diagnostic queue row even if collecting a trusted manifest failed.
    let profile = context
        .profiles
        .get(item.profile_id)
        .filter(|p| owns_run && p.id == item.profile_id);
    let tree = profile.and_then(|_| {
        crate::fs_ops::manifest(context.platform, Path::new(&review.source.path)).ok()
    });
    let review_id = match ledger.queue_observed(&review, profile, tree, item.counter) {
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
        folder_id: item.folder_id.into(),
        profile_id: item.profile_id.into(),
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

/// Collect only the metadata needed by enabled rules, short-circuiting on cheap
/// basic conditions before performing any content/EXIF/hash I/O. The caller supplies
/// the native snapshot and, when available, the hidden bit. Freeze before execution.
pub fn observe_source(
    snapshot: SourceSnapshot,
    metadata: &std::fs::Metadata,
    profile: &Profile,
    now_ms: i64,
    hidden: Option<bool>,
) -> Result<PlanSource, LocalizedMessage> {
    observe_source_internal(snapshot, metadata, profile, now_ms, hidden, None, None)
}

/// Same as `observe_source`, routing content/EXIF/hash reads through `FsPlatform` and
/// optionally reusing an already-verified single-file SHA-256 hex digest.
pub fn observe_source_with_platform(
    snapshot: SourceSnapshot,
    metadata: &std::fs::Metadata,
    profile: &Profile,
    now_ms: i64,
    hidden: Option<bool>,
    platform: &dyn FsPlatform,
    prefilled_sha256: Option<String>,
) -> Result<PlanSource, LocalizedMessage> {
    observe_source_internal(
        snapshot,
        metadata,
        profile,
        now_ms,
        hidden,
        Some(platform),
        prefilled_sha256,
    )
}

fn observe_source_internal(
    snapshot: SourceSnapshot,
    metadata: &std::fs::Metadata,
    profile: &Profile,
    now_ms: i64,
    hidden: Option<bool>,
    platform: Option<&dyn FsPlatform>,
    prefilled_sha256: Option<String>,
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
    let context = match platform {
        Some(platform) => {
            LazyFileContext::with_platform(candidate, TEXT_OBSERVATION_LIMIT, platform)
        }
        None => LazyFileContext::new(candidate, TEXT_OBSERVATION_LIMIT),
    }
    .with_prefilled_sha256(prefilled_sha256);

    let mut content = FileObservations::default();
    let mut touched_exif = BTreeSet::new();
    let excluded = if snapshot.is_dir {
        TargetKind::File
    } else {
        TargetKind::Directory
    };
    let mut path_mutated = false;

    for rule in profile
        .rules
        .iter()
        .filter(|rule| rule.enabled && rule.target_kind != excluded)
    {
        if path_mutated {
            let needs = rule_observation_needs(rule, hidden)?;
            if needs.wants_hash {
                let _ = context.sha256();
            }
            if needs.wants_text {
                let _ = context.text();
            }
            if needs.wants_audio_tags {
                let _ = context.audio_tags();
            }
            for tag in needs.exif_tags {
                let _ = context.exif_value(&tag);
                touched_exif.insert(tag);
            }
            continue;
        }

        let matched = match evaluate_cheap_conditions(rule, &candidate)? {
            Some(result) => result,
            None => {
                for condition in &rule.conditions {
                    if let Condition::Exif { tag, .. } = condition {
                        touched_exif.insert(tag.clone());
                    }
                }
                match MetadataMatcher::compile(rule) {
                    Ok(matcher) => matcher.matches(&context),
                    Err(_) => false,
                }
            }
        };

        if matched {
            let template_needs = rule_action_template_needs(rule);
            if template_needs.uses_hash {
                let _ = context.sha256();
            }
            if template_needs.uses_id3 {
                let _ = context.audio_tags();
            }
            if template_needs.uses_exif {
                for tag in EXIF_TEMPLATE_TAGS {
                    let _ = context.exif_value(tag);
                    touched_exif.insert((*tag).to_owned());
                }
            }
            if !rule.continue_matching {
                break;
            }
            if rule_mutates_path(rule) {
                path_mutated = true;
            }
        }
    }

    if let Some(hash) = context.cached_sha256() {
        content.sha256 = Some(hash.to_owned());
    }
    if let Some(text) = context.cached_text() {
        content.text = Some(text.to_owned());
    }
    if context.has_cached_exif() {
        for tag in touched_exif {
            if let Some(value) = context.exif_value(&tag) {
                if value.len() <= 8192 {
                    content.exif.insert(tag, value);
                }
            }
        }
    }
    if let Some(audio_tags) = context.cached_audio_tags() {
        content.audio_tags = audio_tags.clone();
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

/// Evaluates cheap (non-content) conditions first to avoid unnecessary file reads,
/// preserving exact three-valued `FilterMode` semantics and `watch.hidden_unavailable`.
/// Returns `Ok(Some(bool))` when cheap conditions alone decide the rule, or `Ok(None)`
/// when content conditions (`HashSha256`/`TextContains`/`Exif`) must be evaluated lazily.
fn evaluate_cheap_conditions(
    rule: &Rule,
    candidate: &Candidate<'_>,
) -> Result<Option<bool>, LocalizedMessage> {
    if rule.conditions.is_empty() {
        return Ok(Some(rule.filter_mode != FilterMode::Any));
    }
    let path = candidate.path.replace('\\', "/");
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    let mut has_content = false;
    let mut saw_hidden_none = false;
    let mut any_false = false;
    let mut any_true = false;
    let mut any_none = false;

    for (index, condition) in rule.conditions.iter().enumerate() {
        match condition {
            Condition::HashSha256 { .. }
            | Condition::TextContains { .. }
            | Condition::Exif { .. }
            | Condition::AudioTag { .. } => {
                has_content = true;
            }
            Condition::Unknown(_) => {
                // Defer invalid rule configuration reporting to Planner.
                return Ok(Some(false));
            }
            Condition::Attribute {
                attribute: FileAttribute::Hidden,
                ..
            } if candidate.hidden.is_none() => {
                saw_hidden_none = true;
                any_none = true;
            }
            _ => {
                let Ok(compiled) = BasicCondition::compile(condition, index) else {
                    // Defer invalid rule configuration reporting to Planner.
                    return Ok(Some(false));
                };
                match compiled.matches(candidate, &path, name) {
                    Some(true) => any_true = true,
                    Some(false) => any_false = true,
                    None => any_none = true,
                }
            }
        }
    }

    match rule.filter_mode {
        FilterMode::All => {
            if any_false {
                return Ok(Some(false));
            }
            if saw_hidden_none {
                return Err(LocalizedMessage::new("watch.hidden_unavailable"));
            }
            if !has_content {
                return Ok(Some(!any_none));
            }
            Ok(None)
        }
        FilterMode::Any => {
            if any_true {
                return Ok(Some(true));
            }
            if saw_hidden_none {
                return Err(LocalizedMessage::new("watch.hidden_unavailable"));
            }
            if !has_content {
                return Ok(Some(false));
            }
            Ok(None)
        }
        FilterMode::None => {
            if any_true {
                return Ok(Some(false));
            }
            if saw_hidden_none {
                return Err(LocalizedMessage::new("watch.hidden_unavailable"));
            }
            if !has_content {
                return Ok(Some(!any_none));
            }
            Ok(None)
        }
    }
}

#[derive(Default)]
struct RuleObservationNeeds {
    wants_hash: bool,
    wants_text: bool,
    wants_audio_tags: bool,
    exif_tags: BTreeSet<String>,
}

#[derive(Default)]
struct ActionTemplateNeeds {
    uses_hash: bool,
    uses_id3: bool,
    uses_exif: bool,
}

fn rule_observation_needs(
    rule: &Rule,
    hidden: Option<bool>,
) -> Result<RuleObservationNeeds, LocalizedMessage> {
    let template_needs = rule_action_template_needs(rule);
    let mut needs = RuleObservationNeeds {
        wants_hash: template_needs.uses_hash,
        wants_text: false,
        wants_audio_tags: template_needs.uses_id3,
        exif_tags: BTreeSet::new(),
    };
    if template_needs.uses_exif {
        for tag in EXIF_TEMPLATE_TAGS {
            needs.exif_tags.insert((*tag).to_owned());
        }
    }
    for condition in &rule.conditions {
        match condition {
            Condition::Attribute {
                attribute: FileAttribute::Hidden,
                ..
            } if hidden.is_none() => {
                return Err(LocalizedMessage::new("watch.hidden_unavailable"));
            }
            Condition::HashSha256 { .. } => needs.wants_hash = true,
            Condition::TextContains { .. } => needs.wants_text = true,
            Condition::AudioTag { .. } => needs.wants_audio_tags = true,
            Condition::Exif { tag, .. } => {
                needs.exif_tags.insert(tag.clone());
            }
            _ => {}
        }
    }
    Ok(needs)
}

fn rule_action_template_needs(rule: &Rule) -> ActionTemplateNeeds {
    let mut needs = ActionTemplateNeeds::default();
    for action in &rule.actions {
        if matches!(action, ActionSpec::CreatePlaylist { .. }) {
            needs.uses_id3 = true;
        }
        let template = match action {
            ActionSpec::Move { destination, .. }
            | ActionSpec::Copy { destination, .. }
            | ActionSpec::Compress { destination, .. }
            | ActionSpec::Extract { destination, .. }
            | ActionSpec::Encrypt { destination, .. }
            | ActionSpec::Decrypt { destination, .. }
            | ActionSpec::Join { destination, .. }
            | ActionSpec::CreateShortcut { destination, .. }
            | ActionSpec::CreateList { destination, .. }
            | ActionSpec::CreatePlaylist { destination, .. }
            | ActionSpec::CreateGallery { destination, .. } => destination,
            ActionSpec::Split {
                destination_dir, ..
            } => destination_dir,
            ActionSpec::Rename { template, .. } => template,
            // 修改点(S6-01): 识别 Upload 远程路径与 SendMail 主题/正文模板中的惰性元数据需求
            ActionSpec::Upload { remote_path, .. } => remote_path,
            ActionSpec::SendMail { subject, body, .. } => {
                for tpl in [subject, body] {
                    if let Ok(parsed) = Template::parse(tpl) {
                        needs.uses_hash |= parsed.uses_hash();
                        needs.uses_id3 |= parsed.uses_id3();
                        needs.uses_exif |= parsed.uses_exif();
                    }
                }
                continue;
            }
            ActionSpec::Delete { .. }
            | ActionSpec::Ignore { .. }
            | ActionSpec::CopyToClipboard { .. }
            | ActionSpec::ChangeProperties { .. }
            | ActionSpec::Print { .. }
            | ActionSpec::OpenWith { .. }
            | ActionSpec::Unknown(_) => {
                continue;
            }
        };
        if let Ok(parsed) = Template::parse(template) {
            needs.uses_hash |= parsed.uses_hash();
            needs.uses_id3 |= parsed.uses_id3();
            needs.uses_exif |= parsed.uses_exif();
        }
    }
    needs
}

fn rule_mutates_path(rule: &Rule) -> bool {
    rule.actions.iter().any(|action| {
        matches!(
            action,
            ActionSpec::Move { .. }
                | ActionSpec::Rename { .. }
                | ActionSpec::Copy {
                    continue_with: ContinueWith::Copy,
                    ..
                }
                | ActionSpec::ChangeProperties { .. }
        )
    })
}

fn reserved() -> SchedulerError {
    error(
        SchedulerErrorKind::Planning,
        LocalizedMessage::new("watch.reserved_path"),
    )
}

impl WatchScheduler {
    fn discover_and_freeze(
        &self,
        input: &PlanInput,
        platform: &dyn FsPlatform,
    ) -> Result<Option<ExecutionPlan>, LocalizedMessage> {
        let preview = Planner::discover_targets(input).map_err(|e| e.message)?;
        if preview
            .chains
            .iter()
            .flat_map(|c| &c.steps)
            .flat_map(|s| s.target_paths())
            .any(|t| self.is_protected(Path::new(t)))
        {
            return Err(LocalizedMessage::new("watch.reserved_path"));
        }
        // Check Join discovered sibling parts & manifest even before review gating so a crafted
        // `.hajimi.parts.json` targeting app files is rejected immediately as reserved.
        for step in preview.chains.iter().flat_map(|c| &c.steps).filter(|s| {
            matches!(s.action, ActionSpec::Join { .. }) && matches!(s.status, StepStatus::Planned)
        }) {
            if let Ok(discovered) =
                crate::split_join::discover_join_parts(platform, Path::new(&step.from))
            {
                if discovered
                    .part_paths
                    .iter()
                    .chain(discovered.manifest_path.iter())
                    .any(|p| self.is_protected(p))
                {
                    return Err(LocalizedMessage::new("watch.reserved_path"));
                }
            }
        }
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
            .flat_map(|step| step.target_paths())
        {
            match platform.inspect(Path::new(target)) {
                Ok(_) => return Err(LocalizedMessage::new("planner.review_required")),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(LocalizedMessage::new("watch.namespace_unavailable")),
            }
        }
        let frozen = Planner::build_verified(input, platform).map_err(|e| e.message)?;
        if frozen
            .extra_consumed_paths()
            .into_iter()
            .any(|path| self.is_protected(Path::new(path)))
        {
            return Err(LocalizedMessage::new("watch.reserved_path"));
        }
        if has_risk_or_nonplanned(&frozen) {
            return Err(review_reason(&frozen));
        }
        Ok(Some(frozen))
    }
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
pub fn auto_action_allowed(action: &ActionSpec) -> bool {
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
            | ActionSpec::CopyToClipboard { .. }
            | ActionSpec::ChangeProperties { .. }
            | ActionSpec::CreateShortcut { .. }
            | ActionSpec::Encrypt {
                delete_source: false,
                ..
            }
            | ActionSpec::Decrypt {
                delete_source: false,
                ..
            }
            | ActionSpec::Split {
                delete_source: false,
                ..
            }
            | ActionSpec::Join {
                delete_parts: false,
                ..
            }
            | ActionSpec::CreateList { .. }
            | ActionSpec::CreatePlaylist { .. }
            | ActionSpec::CreateGallery { .. }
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

impl WatchScheduler {
    fn outputs(records: &[crate::ledger::ActionRecordDraft]) -> Vec<PathBuf> {
        let mut self_move_targets = Vec::new();
        for record in records {
            if !record.committed || matches!(record.action, ActionSpec::Delete { .. }) {
                continue;
            }
            if matches!(record.action, ActionSpec::ChangeProperties { .. }) {
                self_move_targets.push(PathBuf::from(&record.source.path));
                continue;
            }
            let Some(target) = record.target.as_deref().map(Path::new) else {
                continue;
            };
            // Multi-output Split commits `.part0001..N` alongside the `.hajimi.parts.json` target.
            if let ActionSpec::Split { chunk_bytes, .. } = record.action {
                if let Some(dest_dir) = target.parent() {
                    if let Ok(split_plan) = crate::split_join::discover_split_targets(
                        Path::new(&record.source.path),
                        record.source.size,
                        dest_dir,
                        chunk_bytes,
                    ) {
                        self_move_targets.extend(split_plan.part_paths);
                    }
                }
            }
            // Use only the executor's publish receipt. A post-commit directory walk
            // could accidentally suppress unrelated new arrivals.
            if let Some(tree) = &record.verification {
                for (relative, entry) in &tree.entries {
                    if !relative.as_os_str().is_empty()
                        && entry.metadata.kind == crate::fs_ops::NodeKind::File
                    {
                        self_move_targets.push(target.join(relative));
                    }
                }
            }
            self_move_targets.push(target.to_owned());
        }
        self_move_targets
    }
    fn suppress(&self, engine: &mut WatchEngine, targets: &[PathBuf], now: Instant) {
        for target in targets {
            if self.router.route(target).is_some() {
                engine.record_self_move(target, now);
            }
        }
    }
    pub fn suppress_outputs(
        &self,
        engine: &mut WatchEngine,
        records: &[crate::ledger::ActionRecordDraft],
        now: Instant,
    ) {
        self.suppress(engine, &Self::outputs(records), now);
    }
}
