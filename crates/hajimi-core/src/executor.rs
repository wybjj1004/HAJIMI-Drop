//! Frozen chain execution. SQLite intents precede OS work; uncertain intents are never replayed.
use crate::{
    archive,
    fs_ops::*,
    ledger::*,
    planner::{ExecutionPlan, PlanStep, SourceSnapshot, StepStatus},
    ActionSpec, ContinueWith, LocalizedMessage, OnError,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
#[derive(Debug, Default)]
pub struct Selection {
    pub selected_ids: Vec<usize>,
    pub approved_high_risk_ids: Vec<usize>,
}
#[derive(Debug)]
pub struct ExecutionReport {
    pub run_id: i64,
    pub results: Vec<ActionRecordDraft>,
    pub uncertain: bool,
    pub cleanup_failures: Vec<CleanupFailure>,
}
#[derive(Debug)]
pub struct ExecutionError {
    pub message: LocalizedMessage,
}
impl std::fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message.key)
    }
}
impl std::error::Error for ExecutionError {}
fn msg(reason: &str) -> LocalizedMessage {
    let mut m = LocalizedMessage::new("executor.result");
    m.params.insert("reason".into(), serde_json::json!(reason));
    m
}
fn fail(reason: &str) -> ExecutionError {
    ExecutionError {
        message: msg(reason),
    }
}
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|x| x.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}
/// Opaque engine observation; only Executor constructs it, adapters may forward but not forge it.
pub struct ExecutionEvent {
    record: ActionRecordDraft,
    source: Option<Manifest>,
}
impl ExecutionEvent {
    pub fn record(&self) -> &ActionRecordDraft {
        &self.record
    }
}
/// Injectable durability boundary, not an authorization source.
pub trait ExecutionLedger {
    fn start(&mut self, profile: &str, time: i64) -> Result<i64, LedgerError>;
    fn append(&mut self, event: &ExecutionEvent) -> Result<i64, LedgerError>;
    fn finish(
        &mut self,
        run: i64,
        time: i64,
        status: RunStatus,
        message: LocalizedMessage,
    ) -> Result<(), LedgerError>;
}
impl ExecutionLedger for Ledger {
    fn start(&mut self, p: &str, t: i64) -> Result<i64, LedgerError> {
        self.start_run(p, t)
    }
    fn append(&mut self, e: &ExecutionEvent) -> Result<i64, LedgerError> {
        self.append_engine(&e.record, e.source.as_ref(), None, None)
    }
    fn finish(
        &mut self,
        r: i64,
        t: i64,
        s: RunStatus,
        m: LocalizedMessage,
    ) -> Result<(), LedgerError> {
        self.finish_run(r, t, s, m)
    }
}
enum ExecutionMode {
    Manual,
    Auto,
}

pub struct Executor;
impl Executor {
    pub fn execute(
        platform: &dyn FsPlatform,
        ledger: &mut dyn ExecutionLedger,
        plan: &ExecutionPlan,
        selection: &Selection,
        control: &mut dyn OperationControl,
    ) -> Result<ExecutionReport, ExecutionError> {
        Self::run(
            platform,
            ledger,
            plan,
            selection,
            control,
            ExecutionMode::Manual,
        )
    }

    /// Unattended selection never supplies approval and stops a changed chain even on Skip.
    pub fn execute_auto(
        platform: &dyn FsPlatform,
        ledger: &mut dyn ExecutionLedger,
        plan: &ExecutionPlan,
        selected_ids: Vec<usize>,
        control: &mut dyn OperationControl,
    ) -> Result<ExecutionReport, ExecutionError> {
        let selection = Selection {
            selected_ids,
            ..Selection::default()
        };
        Self::run(
            platform,
            ledger,
            plan,
            &selection,
            control,
            ExecutionMode::Auto,
        )
    }

    fn run(
        platform: &dyn FsPlatform,
        ledger: &mut dyn ExecutionLedger,
        plan: &ExecutionPlan,
        selection: &Selection,
        control: &mut dyn OperationControl,
        mode: ExecutionMode,
    ) -> Result<ExecutionReport, ExecutionError> {
        let frozen = plan
            .frozen
            .as_ref()
            .ok_or_else(|| fail("unverified_plan"))?;
        if plan.chains != frozen.chains || !plan.requires_revalidation {
            return Err(fail("modified_plan"));
        }
        let selected: BTreeSet<_> = selection.selected_ids.iter().copied().collect();
        let approved: BTreeSet<_> = selection.approved_high_risk_ids.iter().copied().collect();
        if selected.len() != selection.selected_ids.len()
            || approved.len() != selection.approved_high_risk_ids.len()
            || selected.iter().any(|i| *i >= frozen.chains.len())
            || !approved.is_subset(&selected)
        {
            return Err(fail("invalid_selection"));
        }
        for id in &selected {
            let chain = &frozen.chains[*id];
            if (!chain.risks.is_empty()
                || chain.steps.iter().any(|s| {
                    matches!(
                        s.action,
                        ActionSpec::Delete {
                            permanent: true,
                            ..
                        }
                    )
                }))
                && !approved.contains(id)
            {
                return Err(fail("approval_required"));
            }
        }
        let run_id = ledger
            .start(&frozen.profile_id, now())
            .map_err(|_| fail("ledger_start"))?;
        let mut report = ExecutionReport {
            run_id,
            results: Vec::new(),
            uncertain: false,
            cleanup_failures: Vec::new(),
        };
        let mut failed = false;
        for id in selected {
            let chain = &frozen.chains[id];
            let mut known =
                BTreeMap::from([(chain.source.path.clone(), frozen.sources[id].clone())]);
            let mut stopped = false;
            for (index, step) in chain.steps.iter().enumerate() {
                let rule_id = frozen
                    .rule_ids
                    .get(step.rule_index)
                    .ok_or_else(|| fail("rule_binding"))?
                    .clone();
                let expected_source = known.get(&step.from).cloned();
                let expected = expected_source.as_ref();
                let source = expected
                    .and_then(|m| m.entries.get(Path::new("")))
                    .map(|e| snapshot(&step.from, &e.metadata))
                    .unwrap_or_else(|| SourceSnapshot {
                        path: step.from.clone(),
                        ..Default::default()
                    });
                let mut event = ActionRecordDraft {
                    run_id,
                    chain_index: id as u32,
                    step_index: index as u32,
                    rule_id,
                    action: step.action.clone(),
                    source,
                    target: step.to.clone(),
                    verification: None,
                    status: ActionStatus::Started,
                    phase: RecordPhase::Execution,
                    committed: false,
                    message: msg("started"),
                    recorded_at_ms: now(),
                    related_record_id: None,
                };
                let binding = platform.bind_ancestors(&frozen.ancestors[id]);
                let intent = match ledger.append(&ExecutionEvent {
                    record: event.clone(),
                    source: expected.cloned(),
                }) {
                    Ok(id) => id,
                    Err(_) => {
                        report.uncertain = true;
                        return Ok(report);
                    }
                };
                let mut reason = "succeeded";
                let result = if stopped
                    || matches!(step.status, StepStatus::Skipped | StepStatus::NotReached(_))
                {
                    event.status = ActionStatus::Skipped;
                    reason = "skipped";
                    Ok(())
                } else if !matches!(step.status, StepStatus::Planned) {
                    event.status = ActionStatus::Failed;
                    reason = "preview_rejected";
                    Ok(())
                } else if binding.is_err() {
                    event.status = ActionStatus::Stale;
                    reason = "ancestor_changed";
                    Ok(())
                } else if let Some(expected) = expected {
                    if manifest(platform, Path::new(&step.from)).as_ref() != Ok(expected) {
                        event.status = ActionStatus::Stale;
                        reason = "source_changed";
                        Ok(())
                    } else if !target_matches(platform, step, &frozen.targets[id][index]) {
                        event.status = ActionStatus::Conflict;
                        reason = "target_changed";
                        Ok(())
                    } else {
                        event.status = ActionStatus::Succeeded;
                        if let Some(old) = frozen.targets[id][index].as_ref().filter(|_| {
                            step.conflict.as_ref().is_some_and(|c| {
                                matches!(
                                    c.policy,
                                    crate::ConflictPolicy::Overwrite
                                        | crate::ConflictPolicy::TrashExisting
                                )
                            })
                        }) {
                            replace(platform, step, expected, old, control)
                        } else {
                            perform(platform, step, expected, control)
                        }
                    }
                } else {
                    event.status = ActionStatus::Stale;
                    reason = "unavailable_step_input";
                    Ok(())
                };
                if let Err(e) = result {
                    event.status = match e.kind {
                        FsErrorKind::SourceChanged | FsErrorKind::Verification => {
                            ActionStatus::Stale
                        }
                        FsErrorKind::Conflict => ActionStatus::Conflict,
                        FsErrorKind::Cancelled => ActionStatus::Cancelled,
                        _ => ActionStatus::Failed,
                    };
                    event.committed = e.committed;
                    report.cleanup_failures.extend(e.cleanup_failures);
                    reason = "operation_failed";
                } else if event.status == ActionStatus::Succeeded {
                    if matches!(step.action, ActionSpec::Delete { .. }) {
                        event.committed = true;
                    } else if let Some(to) = &step.to {
                        match platform.take_publish_receipt(Path::new(to)) {
                            Some(m) => {
                                known.insert(to.clone(), m.clone());
                                event.verification = Some(m);
                                event.committed = true;
                            }
                            None => {
                                event.committed = true;
                                report.uncertain = true;
                                reason = "committed_evidence_unavailable";
                            }
                        }
                    }
                }
                if event.committed && event.verification.is_none() {
                    if let Some(to) = &step.to {
                        event.verification = platform.take_publish_receipt(Path::new(to));
                    }
                }
                if !matches!(
                    event.status,
                    ActionStatus::Succeeded | ActionStatus::Skipped
                ) {
                    failed = true;
                    // Auto must return a changed chain to review even on Skip.
                    if on_error(&step.action) == OnError::Stop
                        || (matches!(mode, ExecutionMode::Auto)
                            && matches!(event.status, ActionStatus::Stale | ActionStatus::Conflict))
                    {
                        stopped = true;
                    }
                }
                // A failed Copy-continue-with never silently substitutes the original for the planned copy.
                if matches!(event.status, ActionStatus::Succeeded)
                    && matches!(
                        step.action,
                        ActionSpec::Move { .. }
                            | ActionSpec::Rename { .. }
                            | ActionSpec::Delete { .. }
                    )
                {
                    known.remove(&step.from);
                }
                event.message = msg(reason);
                event.related_record_id = Some(intent);
                event.recorded_at_ms = now();
                report.results.push(event.clone());
                if ledger
                    .append(&ExecutionEvent {
                        record: event.clone(),
                        source: expected.cloned(),
                    })
                    .is_err()
                {
                    report.uncertain = true;
                    return Ok(report);
                }
                if report.uncertain {
                    return Ok(report);
                }
            }
        }
        if ledger
            .finish(
                run_id,
                now(),
                if failed {
                    RunStatus::Failed
                } else {
                    RunStatus::Completed
                },
                msg(if failed {
                    "partial_failure"
                } else {
                    "completed"
                }),
            )
            .is_err()
        {
            report.uncertain = true;
        }
        Ok(report)
    }
}
fn target_matches(platform: &dyn FsPlatform, step: &PlanStep, expected: &Option<Manifest>) -> bool {
    let Some(to) = &step.to else {
        return true;
    };
    match (platform.inspect(Path::new(to)), expected) {
        (Err(e), None) => e.kind() == std::io::ErrorKind::NotFound,
        (Ok(_), Some(m)) => manifest(platform, Path::new(to)).as_ref() == Ok(m),
        _ => false,
    }
}
fn snapshot(path: &str, m: &NodeMetadata) -> SourceSnapshot {
    SourceSnapshot {
        path: path.into(),
        size: m.size,
        mtime_nanos: m
            .modified
            .duration_since(UNIX_EPOCH)
            .map(|x| x.as_nanos() as i128)
            .unwrap_or(-1),
        is_dir: m.kind == NodeKind::Directory,
    }
}
fn on_error(action: &ActionSpec) -> OnError {
    match action {
        ActionSpec::Move { on_error, .. }
        | ActionSpec::Copy { on_error, .. }
        | ActionSpec::Rename { on_error, .. }
        | ActionSpec::Delete { on_error, .. }
        | ActionSpec::Ignore { on_error }
        | ActionSpec::Compress { on_error, .. }
        | ActionSpec::Extract { on_error, .. } => *on_error,
        _ => OnError::Stop,
    }
}
fn perform(
    platform: &dyn FsPlatform,
    step: &PlanStep,
    expected: &Manifest,
    control: &mut dyn OperationControl,
) -> Result<(), FsError> {
    let from = Path::new(&step.from);
    let to = step.to.as_deref().map(Path::new);
    match &step.action {
        ActionSpec::Move { .. } | ActionSpec::Rename { .. } => {
            let to = to.ok_or_else(|| error(FsErrorKind::InvalidPath, false))?;
            let parent = to
                .parent()
                .ok_or_else(|| error(FsErrorKind::InvalidPath, false))?;
            let same = platform
                .same_volume(from, parent)
                .map_err(|e| error(io_kind(e), false))?;
            move_verified(
                platform,
                from,
                to,
                if same {
                    MoveMode::AtomicRename
                } else {
                    MoveMode::CopyVerified
                },
                expected,
                control,
            )
            .map(|_| ())
        }
        ActionSpec::Copy {
            continue_with: ContinueWith::Original | ContinueWith::Copy,
            ..
        } => copy_verified(
            platform,
            from,
            to.ok_or_else(|| error(FsErrorKind::InvalidPath, false))?,
            expected,
            control,
        ),
        ActionSpec::Ignore { .. } => Ok(()),
        ActionSpec::Compress { format, .. } => archive::compress_verified(
            platform,
            from,
            to.ok_or_else(|| error(FsErrorKind::InvalidPath, false))?,
            *format,
            expected,
            control,
        ),
        ActionSpec::Extract { .. } => archive::extract_verified(
            platform,
            from,
            to.ok_or_else(|| error(FsErrorKind::InvalidPath, false))?,
            expected,
            control,
        ),
        ActionSpec::Delete {
            permanent: false, ..
        } => {
            control
                .checkpoint(Checkpoint::BeforeSourceRemove, from, from)
                .map_err(|k| error(k, false))?;
            platform.trash_verified(
                from,
                to.ok_or_else(|| error(FsErrorKind::InvalidPath, false))?,
                expected,
            )
        }
        ActionSpec::Delete {
            permanent: true, ..
        } => {
            control
                .checkpoint(Checkpoint::BeforeSourceRemove, from, from)
                .map_err(|k| error(k, false))?;
            platform
                .delete_verified(from, expected)
                .map_err(|e| error(io_kind(e), false))
        }
        _ => Err(error(FsErrorKind::Unsupported, false)),
    }
}

fn replace(
    platform: &dyn FsPlatform,
    step: &PlanStep,
    source: &Manifest,
    old: &Manifest,
    control: &mut dyn OperationControl,
) -> Result<(), FsError> {
    let from = Path::new(&step.from);
    let target = Path::new(
        step.to
            .as_deref()
            .ok_or_else(|| error(FsErrorKind::InvalidPath, false))?,
    );
    let stage = temp_path(target).map_err(|k| error(k, false))?;
    let moving = matches!(
        step.action,
        ActionSpec::Move { .. } | ActionSpec::Rename { .. }
    );
    let mut staged = step.clone();
    staged.to = Some(stage.to_string_lossy().into_owned());
    if moving {
        staged.action = ActionSpec::Copy {
            destination: stage.to_string_lossy().into_owned(),
            conflict_policy: crate::ConflictPolicy::RenameNew,
            continue_with: ContinueWith::Original,
            on_error: OnError::Stop,
        };
    }
    perform(platform, &staged, source, control)?;
    let new = platform.take_publish_receipt(&stage).ok_or_else(|| {
        let mut e = error(FsErrorKind::Verification, false);
        e.cleanup_failures.push(CleanupFailure {
            path: stage.clone(),
            kind: FsErrorKind::Verification,
        });
        e
    })?;
    let result = (|| {
        control
            .checkpoint(Checkpoint::BeforePublish, from, target)
            .map_err(|k| error(k, false))?;
        if manifest(platform, from).as_ref() != Ok(source) {
            return Err(error(FsErrorKind::SourceChanged, false));
        }
        platform.replace_verified(
            &stage,
            target,
            &new,
            old,
            step.conflict
                .as_ref()
                .is_some_and(|c| c.policy == crate::ConflictPolicy::TrashExisting),
        )?;
        if moving {
            control
                .checkpoint(Checkpoint::BeforeSourceRemove, from, target)
                .map_err(|k| error(k, true))?;
            remove_source(platform, from, target, source, &new, control)
                .map_err(|k| error(k, true))?;
        }
        Ok(())
    })();
    result.map_err(|mut e: FsError| {
        // Never remove an unverified replacement or a foreign object left at the staging path.
        match platform.inspect(&stage) {
            Err(x) if x.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => {
                if let Err(x) = platform.delete_verified(&stage, &new) {
                    e.cleanup_failures.push(CleanupFailure {
                        path: stage,
                        kind: io_kind(x),
                    });
                }
            }
            Err(x) => e.cleanup_failures.push(CleanupFailure {
                path: stage,
                kind: io_kind(x),
            }),
        }
        e
    })
}
