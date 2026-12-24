//! Frozen chain execution. SQLite intents precede OS work; uncertain intents are never replayed.
use crate::{
    archive,
    crypto::{self, DecryptOptions, EncryptOptions, PublishMode},
    fs_ops::*,
    ledger::*,
    planner::{ExecutionPlan, PlanStep, SourceSnapshot, StepStatus},
    split_join::{self, JoinOptions, SplitOptions},
    summary_out::{self, SummaryItem},
    ActionSpec, AudioTagField, ClipboardMode, ConflictPolicy, ContinueWith, ListFormat,
    LocalizedMessage, OnError, PlaylistFormat,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// 修改点(S6-01): 远程加密上传请求参数（仅经由 `FsPlatform` 绑定文件句柄读取，凭据使用 `Zeroizing` 托管）
pub struct UploadFileRequest<'a> {
    pub protocol: crate::UploadProtocol,
    pub host: &'a str,
    pub port: u16,
    pub username: &'a str,
    pub remote_path: &'a str,
    pub host_key_sha256: Option<[u8; 32]>,
    // 修改点(Phase B1): FTPS 可选叶证书 SHA-256 指纹固定（支持局域网 NAS 自签证书）
    pub tls_cert_sha256: Option<[u8; 32]>,
    pub overwrite: bool,
    pub secret: &'a zeroize::Zeroizing<Vec<u8>>,
    pub content_len: u64,
}

/// 修改点(S6-01): 加密邮件发送请求参数（附件经由 `FsPlatform` 绑定只读句柄提供，凭据使用 `Zeroizing` 托管）
pub struct MailSendRequest<'a> {
    pub security: crate::SmtpSecurity,
    pub host: &'a str,
    pub port: u16,
    pub username: &'a str,
    pub from: &'a str,
    pub to: &'a [String],
    pub subject: &'a str,
    pub body: &'a str,
    pub attachment_name: Option<&'a str>,
    pub attachment_len: u64,
    pub secret: &'a zeroize::Zeroizing<Vec<u8>>,
}

/// Injectable platform services for M2/M3 actions (credential store, OS system actions, and encrypted network actions).
/// Implementations must never leak secret references or credential bytes in errors or diagnostics.
pub trait M2Services: Send + Sync {
    fn get_secret(
        &self,
        secret_ref: &str,
    ) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, LocalizedMessage>;

    fn create_shortcut(
        &self,
        target: &Path,
        link_path: &Path,
        arguments: &str,
        description: &str,
        working_dir: Option<&Path>,
        overwrite: bool,
    ) -> Result<(), LocalizedMessage>;

    fn render_shortcut_bytes(
        &self,
        target: &Path,
        arguments: &str,
        description: &str,
        working_dir: Option<&Path>,
    ) -> Result<Vec<u8>, LocalizedMessage>;

    fn write_clipboard_text(&self, text: &str) -> Result<(), LocalizedMessage>;

    fn write_clipboard_files(&self, paths: &[PathBuf]) -> Result<(), LocalizedMessage>;

    fn change_properties(
        &self,
        path: &Path,
        read_only: Option<bool>,
        hidden: Option<bool>,
        modified_unix_seconds: Option<i64>,
    ) -> Result<(), LocalizedMessage>;

    fn print_file(&self, path: &Path) -> Result<(), LocalizedMessage>;

    fn open_with(
        &self,
        executable: &Path,
        arguments: &[String],
        target: &Path,
    ) -> Result<(), LocalizedMessage>;

    // 修改点(S6-01): 强制加密上传钩子，默认 fail-closed 返回服务不可用，避免破坏已有测试桩
    fn upload_file(
        &self,
        _request: &UploadFileRequest<'_>,
        _reader: &mut dyn std::io::Read,
        _control: &mut dyn OperationControl,
    ) -> Result<(), LocalizedMessage> {
        Err(LocalizedMessage::new("executor.service_unavailable"))
    }

    // 修改点(S6-01): 强制加密邮件发送钩子，默认 fail-closed 返回服务不可用，避免破坏已有测试桩
    fn send_mail(
        &self,
        _request: &MailSendRequest<'_>,
        _attachment: Option<&mut dyn std::io::Read>,
        _control: &mut dyn OperationControl,
    ) -> Result<(), LocalizedMessage> {
        Err(LocalizedMessage::new("executor.service_unavailable"))
    }
}

#[derive(Debug, Default)]
pub struct Selection {
    pub selected_ids: Vec<usize>,
    pub approved_high_risk_ids: Vec<usize>,
}
#[derive(Debug)]
pub struct ExecutionReport {
    pub run_id: i64,
    pub results: Vec<ActionRecordDraft>,
    /// Includes failed intent writes, which have no terminal record. Aborted waves may
    /// leave selected chains untouched; callers must not mark those as executed.
    pub attempted_chains: BTreeSet<usize>,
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
fn fs_from_localized(message: LocalizedMessage, committed: bool) -> FsError {
    FsError {
        kind: FsErrorKind::Io,
        committed,
        message,
        cleanup_failures: Vec::new(),
    }
}
fn service_unavailable() -> FsError {
    fs_from_localized(LocalizedMessage::new("executor.service_unavailable"), false)
}
fn secret_missing() -> FsError {
    fs_from_localized(LocalizedMessage::new("crypto.secret_missing"), false)
}
fn map_fs_error_status(kind: FsErrorKind) -> ActionStatus {
    match kind {
        FsErrorKind::SourceChanged | FsErrorKind::Verification => ActionStatus::Stale,
        FsErrorKind::Conflict => ActionStatus::Conflict,
        FsErrorKind::Cancelled => ActionStatus::Cancelled,
        _ => ActionStatus::Failed,
    }
}
fn map_fs_error_message(err: &FsError) -> LocalizedMessage {
    if err.message.key == "fs.operation_failed" {
        msg("operation_failed")
    } else {
        err.message.clone()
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
    /// Post-mutation source manifest for in-place metadata edits (e.g. `ChangeProperties`)
    /// so `watch_receipts` suppresses the updated mtime while `engine_events` keeps pre-mutation `source`.
    pub(crate) post_source_receipt: Option<Manifest>,
    /// Additional target paths (and their post-publish receipts on completion) for multi-output
    /// actions such as `Split` (`PlanOutput::LocalMulti`), excluding `record.target`.
    pub(crate) extra_targets: Vec<(String, Option<Manifest>)>,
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
        self.append_engine_event(
            &e.record,
            e.source.as_ref(),
            e.post_source_receipt.as_ref(),
            &e.extra_targets,
        )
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
#[derive(Clone, Copy)]
enum ExecutionMode {
    Manual,
    Auto,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum BatchKey {
    Clipboard(u8),
    Aggregate(String, u8, String),
}

fn batch_key(step: &PlanStep) -> Option<BatchKey> {
    match &step.action {
        ActionSpec::CopyToClipboard { mode, .. } => Some(BatchKey::Clipboard(match mode {
            ClipboardMode::Paths => 0,
            ClipboardMode::Names => 1,
            ClipboardMode::Files => 2,
        })),
        ActionSpec::CreateList { format, .. } => Some(BatchKey::Aggregate(
            step.to.as_deref()?.replace('\\', "/").to_lowercase(),
            0,
            match format {
                ListFormat::Txt => "txt",
                ListFormat::Csv => "csv",
                ListFormat::Json => "json",
                ListFormat::Markdown => "markdown",
                ListFormat::Html => "html",
            }
            .to_owned(),
        )),
        ActionSpec::CreatePlaylist { format, .. } => Some(BatchKey::Aggregate(
            step.to.as_deref()?.replace('\\', "/").to_lowercase(),
            1,
            match format {
                PlaylistFormat::M3u8 => "m3u8",
                PlaylistFormat::Pls => "pls",
            }
            .to_owned(),
        )),
        ActionSpec::CreateGallery { title, .. } => Some(BatchKey::Aggregate(
            step.to.as_deref()?.replace('\\', "/").to_lowercase(),
            2,
            title.clone(),
        )),
        _ => None,
    }
}

// 修改点(S6-01): 公开为高危审批单一真源（桌面后端与核心执行器共用），纳入 Upload 与 SendMail
pub fn is_high_risk_step(step: &PlanStep) -> bool {
    matches!(
        step.action,
        ActionSpec::Delete {
            permanent: true,
            ..
        } | ActionSpec::OpenWith { .. }
            | ActionSpec::Print { .. }
            | ActionSpec::Upload { .. }
            | ActionSpec::SendMail { .. }
            | ActionSpec::Encrypt {
                delete_source: true,
                ..
            }
            | ActionSpec::Decrypt {
                delete_source: true,
                ..
            }
            | ActionSpec::Split {
                delete_source: true,
                ..
            }
            | ActionSpec::Join {
                delete_parts: true,
                ..
            }
    ) || step.conflict.as_ref().is_some_and(|c| {
        matches!(
            c.policy,
            ConflictPolicy::Overwrite | ConflictPolicy::TrashExisting
        )
    })
}

struct ChainState {
    id: usize,
    cursor: usize,
    known: BTreeMap<String, Manifest>,
    stopped: bool,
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
            None,
            ledger,
            plan,
            selection,
            control,
            ExecutionMode::Manual,
        )
    }

    pub fn execute_with_services(
        platform: &dyn FsPlatform,
        services: Option<&dyn M2Services>,
        ledger: &mut dyn ExecutionLedger,
        plan: &ExecutionPlan,
        selection: &Selection,
        control: &mut dyn OperationControl,
    ) -> Result<ExecutionReport, ExecutionError> {
        Self::run(
            platform,
            services,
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
        Self::execute_auto_with_services(platform, None, ledger, plan, selected_ids, control)
    }

    /// Unattended selection with optional injected M2 platform services.
    pub fn execute_auto_with_services(
        platform: &dyn FsPlatform,
        services: Option<&dyn M2Services>,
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
            services,
            ledger,
            plan,
            &selection,
            control,
            ExecutionMode::Auto,
        )
    }

    fn run(
        platform: &dyn FsPlatform,
        services: Option<&dyn M2Services>,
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
            if (!chain.risks.is_empty() || chain.steps.iter().any(is_high_risk_step))
                && !approved.contains(id)
            {
                return Err(fail("approval_required"));
            }
            for step in &chain.steps {
                if frozen.rule_ids.get(step.rule_index).is_none() {
                    return Err(fail("rule_binding"));
                }
            }
        }
        let started_at = now();
        let run_id = ledger
            .start(&frozen.profile_id, started_at)
            .map_err(|_| fail("ledger_start"))?;
        let mut report = ExecutionReport {
            run_id,
            results: Vec::new(),
            attempted_chains: BTreeSet::new(),
            uncertain: false,
            cleanup_failures: Vec::new(),
        };
        let mut failed = false;

        let mut states: Vec<ChainState> = selected
            .into_iter()
            .map(|id| ChainState {
                id,
                cursor: 0,
                known: BTreeMap::from([(
                    frozen.chains[id].source.path.clone(),
                    frozen.sources[id].clone(),
                )]),
                stopped: false,
            })
            .collect();

        'waves: loop {
            // Phase 1: advance every active chain through non-batch steps until it finishes
            // or pauses at a Planned batch barrier (`CopyToClipboard` / `BatchAggregate`).
            for state in &mut states {
                let id = state.id;
                let chain = &frozen.chains[id];
                while state.cursor < chain.steps.len() {
                    let index = state.cursor;
                    let step = &chain.steps[index];
                    if !state.stopped
                        && matches!(step.status, StepStatus::Planned)
                        && batch_key(step).is_some()
                    {
                        break;
                    }
                    let step_failed = execute_single_step(
                        platform,
                        services,
                        ledger,
                        frozen,
                        state,
                        index,
                        run_id,
                        started_at,
                        mode,
                        control,
                        &mut report,
                    );
                    failed |= step_failed;
                    state.cursor += 1;
                    if report.uncertain {
                        break 'waves;
                    }
                }
            }

            // Phase 2: flush ready batch groups paused at the barrier (preserving chain order).
            // Defer any `BatchKey::Aggregate` group while another active chain still has an
            // unreached planned step for that same aggregate target so unequal-depth chains
            // coalesce into one output file instead of splitting or colliding.
            let mut groups: Vec<(BatchKey, Vec<usize>)> = Vec::new();
            for (pos, state) in states.iter().enumerate() {
                let chain = &frozen.chains[state.id];
                if state.cursor < chain.steps.len() {
                    let step = &chain.steps[state.cursor];
                    if let Some(key) = batch_key(step) {
                        if let Some((_, members)) = groups.iter_mut().find(|(k, _)| *k == key) {
                            members.push(pos);
                        } else {
                            groups.push((key, vec![pos]));
                        }
                    }
                }
            }
            if groups.is_empty() {
                break 'waves;
            }
            let mut ready = Vec::new();
            let mut deferred = Vec::new();
            for group in groups {
                if aggregate_has_future_waiter(&group.0, &states, frozen) {
                    deferred.push(group);
                } else {
                    ready.push(group);
                }
            }
            let to_flush = if ready.is_empty() {
                // Deterministic cycle break: advance only the first deferred group.
                deferred.into_iter().take(1).collect()
            } else {
                ready
            };
            for (_, members) in to_flush {
                let group_failed = execute_batch_group(
                    platform,
                    services,
                    ledger,
                    frozen,
                    &mut states,
                    &members,
                    run_id,
                    started_at,
                    mode,
                    control,
                    &mut report,
                );
                failed |= group_failed;
                if report.uncertain {
                    break 'waves;
                }
            }
        }

        let terminal_failed = failed || report.uncertain;
        if ledger
            .finish(
                run_id,
                now().max(started_at),
                if terminal_failed {
                    RunStatus::Failed
                } else {
                    RunStatus::Completed
                },
                msg(if terminal_failed {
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

#[allow(clippy::too_many_arguments)]
fn execute_single_step(
    platform: &dyn FsPlatform,
    services: Option<&dyn M2Services>,
    ledger: &mut dyn ExecutionLedger,
    frozen: &crate::planner::VerifiedPlan,
    state: &mut ChainState,
    index: usize,
    run_id: i64,
    started_at: i64,
    mode: ExecutionMode,
    control: &mut dyn OperationControl,
    report: &mut ExecutionReport,
) -> bool {
    let id = state.id;
    let step = &frozen.chains[id].steps[index];
    let rule_id = frozen.rule_ids[step.rule_index].clone();
    let expected_source = state.known.get(&step.from).cloned();
    let expected = expected_source.as_ref();
    let source = expected
        .and_then(|m| m.entries.get(Path::new("")))
        .map(|e| snapshot(&step.from, &e.metadata))
        .unwrap_or_else(|| SourceSnapshot {
            path: step.from.clone(),
            ..Default::default()
        });
    // 修改点(S6-03): 远程网络动作将脱敏 RemoteTarget 写入账本 target 以便历史审计展示（零明文凭据）
    let ledger_target = step.to.clone().or_else(|| match &step.output {
        crate::PlanOutput::RemoteTarget(uri) => Some(uri.clone()),
        _ => None,
    });
    let mut event = ActionRecordDraft {
        run_id,
        chain_index: id as u32,
        step_index: index as u32,
        rule_id,
        action: step.action.clone(),
        source,
        target: ledger_target,
        verification: None,
        status: ActionStatus::Started,
        phase: RecordPhase::Execution,
        committed: false,
        message: msg("started"),
        recorded_at_ms: now().max(started_at),
        related_record_id: None,
    };
    let extra_target_paths: Vec<String> = step
        .output
        .paths()
        .into_iter()
        .filter(|path| step.to.as_deref() != Some(*path))
        .map(str::to_owned)
        .collect();
    let extra_started: Vec<(String, Option<Manifest>)> = extra_target_paths
        .iter()
        .map(|path| (path.clone(), None))
        .collect();
    let binding = platform.bind_ancestors(&frozen.ancestors[id]);
    report.attempted_chains.insert(id);
    let intent = match ledger.append(&ExecutionEvent {
        record: event.clone(),
        source: expected.cloned(),
        post_source_receipt: None,
        extra_targets: extra_started,
    }) {
        Ok(record_id) => record_id,
        Err(_) => {
            report.uncertain = true;
            return true;
        }
    };

    let mut message = msg("succeeded");
    let step_targets = &frozen.targets[id][index];
    let result = if state.stopped
        || matches!(step.status, StepStatus::Skipped | StepStatus::NotReached(_))
    {
        event.status = ActionStatus::Skipped;
        message = msg("skipped");
        Ok(())
    } else if !matches!(step.status, StepStatus::Planned) {
        event.status = ActionStatus::Failed;
        message = msg("preview_rejected");
        Ok(())
    } else if binding.is_err() {
        event.status = ActionStatus::Stale;
        message = msg("ancestor_changed");
        Ok(())
    } else if let Some(expected) = expected {
        match manifest_with_control(platform, Path::new(&step.from), control) {
            Err(FsErrorKind::Cancelled) => {
                event.status = ActionStatus::Cancelled;
                message = msg("operation_failed");
                Ok(())
            }
            Ok(actual) if actual == *expected => {
                match verify_join_inputs(platform, frozen, id, index, step, &actual, control) {
                    Err(FsErrorKind::Cancelled) => {
                        event.status = ActionStatus::Cancelled;
                        message = msg("operation_failed");
                        Ok(())
                    }
                    Ok(false) | Err(_) => {
                        event.status = ActionStatus::Stale;
                        message = msg("source_changed");
                        Ok(())
                    }
                    Ok(true) => match target_matches(platform, step_targets, control) {
                        Err(FsErrorKind::Cancelled) => {
                            event.status = ActionStatus::Cancelled;
                            message = msg("operation_failed");
                            Ok(())
                        }
                        Ok(false) | Err(_) => {
                            event.status = ActionStatus::Conflict;
                            message = msg("target_changed");
                            Ok(())
                        }
                        Ok(true) => {
                            event.status = ActionStatus::Succeeded;
                            execute_action(
                                platform,
                                services,
                                step,
                                expected,
                                step_targets,
                                control,
                            )
                        }
                    },
                }
            }
            _ => {
                event.status = ActionStatus::Stale;
                message = msg("source_changed");
                Ok(())
            }
        }
    } else {
        event.status = ActionStatus::Stale;
        message = msg("unavailable_step_input");
        Ok(())
    };

    let mut extra_receipts: Vec<(String, Option<Manifest>)> = Vec::new();
    if let Err(e) = result {
        event.status = map_fs_error_status(e.kind);
        event.committed = e.committed;
        message = map_fs_error_message(&e);
        report.cleanup_failures.extend(e.cleanup_failures);
    } else if event.status == ActionStatus::Succeeded {
        match &step.action {
            ActionSpec::Delete { .. }
            | ActionSpec::ChangeProperties { .. }
            | ActionSpec::Print { .. }
            | ActionSpec::OpenWith { .. }
            | ActionSpec::Upload { .. }
            | ActionSpec::SendMail { .. } => {
                event.committed = true;
            }
            ActionSpec::Ignore { .. } => {}
            _ => {
                if let Some(to) = &step.to {
                    let mut missing_extra_receipt = false;
                    for extra in &extra_target_paths {
                        match platform.take_publish_receipt(Path::new(extra)) {
                            Some(m) => {
                                state.known.insert(extra.clone(), m.clone());
                                extra_receipts.push((extra.clone(), Some(m)));
                            }
                            None => {
                                missing_extra_receipt = true;
                                extra_receipts.push((extra.clone(), None));
                            }
                        }
                    }
                    match platform.take_publish_receipt(Path::new(to)) {
                        Some(m) => {
                            state.known.insert(to.clone(), m.clone());
                            event.verification = Some(m);
                            event.committed = true;
                            if missing_extra_receipt {
                                report.uncertain = true;
                                message = msg("committed_evidence_unavailable");
                            }
                        }
                        None => {
                            event.committed = true;
                            report.uncertain = true;
                            message = msg("committed_evidence_unavailable");
                        }
                    }
                }
            }
        }
    }
    if event.committed && event.verification.is_none() {
        if let Some(to) = &step.to {
            event.verification = platform.take_publish_receipt(Path::new(to));
        }
    }
    if extra_receipts.is_empty() && !extra_target_paths.is_empty() {
        for extra in &extra_target_paths {
            let receipt = platform.take_publish_receipt(Path::new(extra));
            extra_receipts.push((extra.clone(), receipt));
        }
    }

    let mut failed = false;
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
            state.stopped = true;
        }
    }
    let mut post_source_receipt: Option<Manifest> = None;
    if matches!(event.status, ActionStatus::Succeeded) {
        if removes_step_source(&step.action) {
            state.known.remove(&step.from);
        } else if matches!(step.action, ActionSpec::ChangeProperties { .. }) {
            // Refresh known metadata if identity, content hash, and any child entries remained identical.
            if let Some(expected) = expected {
                if let Ok(updated) = manifest_with_control(platform, Path::new(&step.from), control)
                {
                    let same_root = expected
                        .entries
                        .get(Path::new(""))
                        .zip(updated.entries.get(Path::new("")))
                        .is_some_and(|(old_e, new_e)| {
                            old_e.metadata.identity == new_e.metadata.identity
                                && old_e.sha256 == new_e.sha256
                        });
                    let same_children = expected.entries.len() == updated.entries.len()
                        && expected
                            .entries
                            .iter()
                            .filter(|(k, _)| !k.as_os_str().is_empty())
                            .all(|(k, v)| updated.entries.get(k) == Some(v));
                    if same_root && same_children {
                        state.known.insert(step.from.clone(), updated.clone());
                        post_source_receipt = Some(updated);
                    }
                }
            }
        }
    }

    event.message = message;
    event.related_record_id = Some(intent);
    event.recorded_at_ms = now().max(started_at);
    report.results.push(event.clone());
    if ledger
        .append(&ExecutionEvent {
            record: event,
            source: expected.cloned(),
            post_source_receipt,
            extra_targets: extra_receipts,
        })
        .is_err()
    {
        report.uncertain = true;
        failed = true;
    }
    failed
}

struct PendingBatchMember {
    pos: usize,
    chain_id: usize,
    step_index: usize,
    intent_id: i64,
    expected_source: Option<Manifest>,
    event: ActionRecordDraft,
    message: LocalizedMessage,
    ready: bool,
    _binding: Option<Box<dyn std::any::Any>>,
}

#[allow(clippy::too_many_arguments)]
fn execute_batch_group(
    platform: &dyn FsPlatform,
    services: Option<&dyn M2Services>,
    ledger: &mut dyn ExecutionLedger,
    frozen: &crate::planner::VerifiedPlan,
    states: &mut [ChainState],
    members: &[usize],
    run_id: i64,
    started_at: i64,
    mode: ExecutionMode,
    control: &mut dyn OperationControl,
    report: &mut ExecutionReport,
) -> bool {
    let mut pending = Vec::with_capacity(members.len());
    for &pos in members {
        let chain_id = states[pos].id;
        let step_index = states[pos].cursor;
        let step = &frozen.chains[chain_id].steps[step_index];
        let rule_id = frozen.rule_ids[step.rule_index].clone();
        let expected_source = states[pos].known.get(&step.from).cloned();
        let source = expected_source
            .as_ref()
            .and_then(|m| m.entries.get(Path::new("")))
            .map(|e| snapshot(&step.from, &e.metadata))
            .unwrap_or_else(|| SourceSnapshot {
                path: step.from.clone(),
                ..Default::default()
            });
        let event = ActionRecordDraft {
            run_id,
            chain_index: chain_id as u32,
            step_index: step_index as u32,
            rule_id,
            action: step.action.clone(),
            source,
            target: step.to.clone(),
            verification: None,
            status: ActionStatus::Started,
            phase: RecordPhase::Execution,
            committed: false,
            message: msg("started"),
            recorded_at_ms: now().max(started_at),
            related_record_id: None,
        };
        let binding = platform.bind_ancestors(&frozen.ancestors[chain_id]).ok();
        report.attempted_chains.insert(chain_id);
        let intent_id = match ledger.append(&ExecutionEvent {
            record: event.clone(),
            source: expected_source.clone(),
            post_source_receipt: None,
            extra_targets: Vec::new(),
        }) {
            Ok(record_id) => record_id,
            Err(_) => {
                report.uncertain = true;
                return true;
            }
        };
        pending.push(PendingBatchMember {
            pos,
            chain_id,
            step_index,
            intent_id,
            expected_source,
            event,
            message: msg("succeeded"),
            ready: false,
            _binding: binding,
        });
    }

    // Validate every member before performing the single batch OS write.
    for item in &mut pending {
        let step = &frozen.chains[item.chain_id].steps[item.step_index];
        let step_targets = &frozen.targets[item.chain_id][item.step_index];
        if item._binding.is_none() {
            item.event.status = ActionStatus::Stale;
            item.message = msg("ancestor_changed");
            continue;
        }
        let Some(expected) = item.expected_source.as_ref() else {
            item.event.status = ActionStatus::Stale;
            item.message = msg("unavailable_step_input");
            continue;
        };
        match manifest_with_control(platform, Path::new(&step.from), control) {
            Err(FsErrorKind::Cancelled) => {
                item.event.status = ActionStatus::Cancelled;
                item.message = msg("operation_failed");
            }
            Ok(actual) if actual == *expected => {
                match target_matches(platform, step_targets, control) {
                    Err(FsErrorKind::Cancelled) => {
                        item.event.status = ActionStatus::Cancelled;
                        item.message = msg("operation_failed");
                    }
                    Ok(false) | Err(_) => {
                        item.event.status = ActionStatus::Conflict;
                        item.message = msg("target_changed");
                    }
                    Ok(true) => {
                        item.event.status = ActionStatus::Succeeded;
                        item.ready = true;
                    }
                }
            }
            _ => {
                item.event.status = ActionStatus::Stale;
                item.message = msg("source_changed");
            }
        }
    }

    let first_ready = pending.iter().find(|m| m.ready);
    if let Some(leader) = first_ready {
        let leader_step = &frozen.chains[leader.chain_id].steps[leader.step_index];
        let leader_targets = &frozen.targets[leader.chain_id][leader.step_index];
        match &leader_step.action {
            ActionSpec::CopyToClipboard {
                mode: clip_mode, ..
            } => {
                let op_result = match services {
                    None => Err(service_unavailable()),
                    Some(svc) => match clip_mode {
                        ClipboardMode::Paths => {
                            let joined = pending
                                .iter()
                                .filter(|m| m.ready)
                                .map(|m| {
                                    frozen.chains[m.chain_id].steps[m.step_index].from.as_str()
                                })
                                .collect::<Vec<_>>()
                                .join("\n");
                            svc.write_clipboard_text(&joined)
                                .map_err(|e| fs_from_localized(e, false))
                        }
                        ClipboardMode::Names => {
                            let joined = pending
                                .iter()
                                .filter(|m| m.ready)
                                .map(|m| {
                                    let p = &frozen.chains[m.chain_id].steps[m.step_index].from;
                                    p.rsplit(['/', '\\']).next().unwrap_or(p.as_str())
                                })
                                .collect::<Vec<_>>()
                                .join("\n");
                            svc.write_clipboard_text(&joined)
                                .map_err(|e| fs_from_localized(e, false))
                        }
                        ClipboardMode::Files => {
                            let paths: Vec<PathBuf> = pending
                                .iter()
                                .filter(|m| m.ready)
                                .map(|m| {
                                    PathBuf::from(
                                        &frozen.chains[m.chain_id].steps[m.step_index].from,
                                    )
                                })
                                .collect();
                            svc.write_clipboard_files(&paths)
                                .map_err(|e| fs_from_localized(e, false))
                        }
                    },
                };
                match op_result {
                    Ok(()) => {
                        for m in pending.iter_mut().filter(|m| m.ready) {
                            m.event.committed = true;
                        }
                    }
                    Err(e) => {
                        let status = map_fs_error_status(e.kind);
                        let err_msg = map_fs_error_message(&e);
                        for m in pending.iter_mut().filter(|m| m.ready) {
                            m.event.status = status;
                            m.event.committed = e.committed;
                            m.message = err_msg.clone();
                        }
                    }
                }
            }
            ActionSpec::CreateList { .. }
            | ActionSpec::CreatePlaylist { .. }
            | ActionSpec::CreateGallery { .. } => {
                let target_str = leader_step.to.as_deref();
                let publish_mode = single_target_publish_mode(leader_step, leader_targets);
                let items: Vec<SummaryItem> = pending
                    .iter()
                    .filter(|m| m.ready)
                    .map(|m| {
                        let step = &frozen.chains[m.chain_id].steps[m.step_index];
                        let root_meta = m
                            .expected_source
                            .as_ref()
                            .and_then(|mf| mf.entries.get(Path::new("")))
                            .map(|e| &e.metadata);
                        let tags = &frozen.source_audio_tags[m.chain_id];
                        let name = step
                            .from
                            .rsplit(['/', '\\'])
                            .next()
                            .unwrap_or(&step.from)
                            .to_owned();
                        let modified_unix_seconds = root_meta.and_then(|meta| {
                            meta.modified
                                .duration_since(UNIX_EPOCH)
                                .ok()
                                .and_then(|d| i64::try_from(d.as_secs()).ok())
                        });
                        SummaryItem {
                            path: step.from.clone(),
                            name,
                            size: root_meta.map_or(0, |meta| meta.size),
                            modified_unix_seconds,
                            is_dir: root_meta.is_some_and(|meta| meta.kind == NodeKind::Directory),
                            title: tags.get(&AudioTagField::Title).cloned(),
                            artist: tags.get(&AudioTagField::Artist).cloned(),
                            album: tags.get(&AudioTagField::Album).cloned(),
                        }
                    })
                    .collect();

                let write_res = match target_str {
                    None => Err(error(FsErrorKind::InvalidPath, false)),
                    Some(target) => match &leader_step.action {
                        ActionSpec::CreateList { format, .. } => summary_out::write_list(
                            platform,
                            Path::new(target),
                            &items,
                            *format,
                            &publish_mode,
                            control,
                        )
                        .map(|_| ()),
                        ActionSpec::CreatePlaylist { format, .. } => summary_out::write_playlist(
                            platform,
                            Path::new(target),
                            &items,
                            *format,
                            &publish_mode,
                            control,
                        )
                        .map(|_| ()),
                        ActionSpec::CreateGallery { title, .. } => summary_out::write_gallery(
                            platform,
                            Path::new(target),
                            title,
                            &items,
                            &publish_mode,
                            control,
                        )
                        .map(|_| ()),
                        _ => Err(error(FsErrorKind::Unsupported, false)),
                    },
                };
                match write_res {
                    Ok(()) => {
                        let receipt =
                            target_str.and_then(|t| platform.take_publish_receipt(Path::new(t)));
                        for m in pending.iter_mut().filter(|m| m.ready) {
                            m.event.committed = true;
                            if let (Some(to), Some(mf)) = (target_str, &receipt) {
                                states[m.pos].known.insert(to.to_owned(), mf.clone());
                                m.event.verification = Some(mf.clone());
                            } else {
                                report.uncertain = true;
                                m.message = msg("committed_evidence_unavailable");
                            }
                        }
                    }
                    Err(e) => {
                        let status = map_fs_error_status(e.kind);
                        let err_msg = map_fs_error_message(&e);
                        let receipt = if e.committed {
                            target_str.and_then(|t| platform.take_publish_receipt(Path::new(t)))
                        } else {
                            None
                        };
                        report.cleanup_failures.extend(e.cleanup_failures);
                        for m in pending.iter_mut().filter(|m| m.ready) {
                            m.event.status = status;
                            m.event.committed = e.committed;
                            m.event.verification = receipt.clone();
                            m.message = err_msg.clone();
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let mut any_failed = false;
    for mut item in pending {
        let step = &frozen.chains[item.chain_id].steps[item.step_index];
        if !matches!(
            item.event.status,
            ActionStatus::Succeeded | ActionStatus::Skipped
        ) {
            any_failed = true;
            if on_error(&step.action) == OnError::Stop
                || (matches!(mode, ExecutionMode::Auto)
                    && matches!(
                        item.event.status,
                        ActionStatus::Stale | ActionStatus::Conflict
                    ))
            {
                states[item.pos].stopped = true;
            }
        }
        states[item.pos].cursor += 1;
        item.event.message = item.message;
        item.event.related_record_id = Some(item.intent_id);
        item.event.recorded_at_ms = now().max(started_at);
        report.results.push(item.event.clone());
        if ledger
            .append(&ExecutionEvent {
                record: item.event,
                source: item.expected_source,
                post_source_receipt: None,
                extra_targets: Vec::new(),
            })
            .is_err()
        {
            report.uncertain = true;
            any_failed = true;
            break;
        }
    }
    any_failed
}

const MAX_SHORTCUT_BYTES: usize = 1024 * 1024;

fn aggregate_has_future_waiter(
    key: &BatchKey,
    states: &[ChainState],
    frozen: &crate::planner::VerifiedPlan,
) -> bool {
    if !matches!(key, BatchKey::Aggregate(..)) {
        return false;
    }
    states.iter().any(|state| {
        if state.stopped {
            return false;
        }
        let chain = &frozen.chains[state.id];
        chain
            .steps
            .iter()
            .skip(state.cursor.saturating_add(1))
            .any(|step| {
                matches!(step.status, StepStatus::Planned) && batch_key(step).as_ref() == Some(key)
            })
    })
}

fn verify_join_inputs(
    platform: &dyn FsPlatform,
    frozen: &crate::planner::VerifiedPlan,
    chain_id: usize,
    step_index: usize,
    step: &PlanStep,
    actual_from: &Manifest,
    control: &mut dyn OperationControl,
) -> Result<bool, FsErrorKind> {
    if !matches!(step.action, ActionSpec::Join { .. }) {
        return Ok(true);
    }
    let Some(expected_inputs) = frozen.join_inputs.get(&(chain_id, step_index)) else {
        return Ok(false);
    };
    let from_path = Path::new(&step.from);
    control.checkpoint(Checkpoint::BeforeVerify, from_path, from_path)?;
    let Ok(discovered) = split_join::discover_join_parts(platform, from_path) else {
        return Ok(false);
    };
    let mut current_paths = BTreeSet::new();
    for path in discovered
        .part_paths
        .iter()
        .chain(discovered.manifest_path.iter())
    {
        let Some(raw) = path.to_str() else {
            return Ok(false);
        };
        current_paths.insert(raw.replace('\\', "/"));
    }
    if current_paths.len() != expected_inputs.len()
        || !current_paths
            .iter()
            .all(|path| expected_inputs.contains_key(path))
    {
        return Ok(false);
    }
    for (path, expected_manifest) in expected_inputs {
        if path == &step.from {
            if actual_from != expected_manifest {
                return Ok(false);
            }
            continue;
        }
        match manifest_with_control(platform, Path::new(path), control) {
            Ok(actual) if actual == *expected_manifest => {}
            Err(FsErrorKind::Cancelled) => return Err(FsErrorKind::Cancelled),
            _ => return Ok(false),
        }
    }
    Ok(true)
}

fn write_staged_shortcut(
    platform: &dyn FsPlatform,
    target: &Path,
    bytes: &[u8],
    publish_mode: &PublishMode,
    source_id: Option<&[u8]>,
    control: &mut dyn OperationControl,
) -> Result<(), FsError> {
    use crate::crypto::{
        hash_file_entry, single_file_manifest, validate_absolute_file_path,
        validate_target_availability, OwnedTemps,
    };
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_LNK_TEMP: AtomicU64 = AtomicU64::new(0);
    if bytes.is_empty() || bytes.len() > MAX_SHORTCUT_BYTES {
        return Err(error(FsErrorKind::Verification, false));
    }

    let mut owned = OwnedTemps::new(platform);
    let mut committed = false;
    let forbidden: Vec<&[u8]> = source_id.into_iter().collect();

    let result: Result<(), FsError> = (|| {
        validate_absolute_file_path(platform, target).map_err(|k| error(k, false))?;
        validate_target_availability(platform, target, publish_mode, &forbidden, control)
            .map_err(|k| error(k, false))?;

        let parent = target
            .parent()
            .ok_or_else(|| error(FsErrorKind::InvalidPath, false))?;
        let temp = parent.join(format!(
            ".hajimi-lnk-{}-{}",
            std::process::id(),
            NEXT_LNK_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let (mut out_file, owned_meta) = owned
            .create_file(&temp)
            .map_err(|e| error(io_kind(e), false))?;
        control
            .checkpoint(Checkpoint::CopyChunk, target, &temp)
            .map_err(|k| error(k, false))?;
        out_file
            .write_all(bytes)
            .map_err(|e| error(io_kind(e), false))?;
        out_file.flush().map_err(|e| error(io_kind(e), false))?;
        out_file.sync_all().map_err(|e| error(io_kind(e), false))?;
        drop(out_file);

        let expected_sha: [u8; 32] = Sha256::digest(bytes).into();
        control
            .checkpoint(Checkpoint::BeforeVerify, target, &temp)
            .map_err(|k| error(k, false))?;
        let staged_entry =
            hash_file_entry(platform, &temp, control).map_err(|k| error(k, false))?;
        if staged_entry.metadata.identity != owned_meta.identity
            || staged_entry.metadata.size != bytes.len() as u64
            || staged_entry.sha256 != Some(expected_sha)
        {
            return Err(error(FsErrorKind::Verification, false));
        }

        control
            .checkpoint(Checkpoint::BeforePublish, target, &temp)
            .map_err(|k| error(k, false))?;
        let staged_manifest = single_file_manifest(staged_entry);
        match publish_mode {
            PublishMode::NoReplace => {
                owned
                    .publish_noreplace(&temp, target, &staged_manifest)
                    .map_err(|e| error(io_kind(e), false))?;
            }
            PublishMode::ReplaceVerified {
                existing,
                trash_existing,
            } => {
                owned.publish_replace(
                    &temp,
                    target,
                    &staged_manifest,
                    existing,
                    *trash_existing,
                )?;
            }
        }
        committed = true;
        Ok(())
    })();

    result.map_err(|mut err| {
        err.committed |= committed;
        err.cleanup_failures.extend(owned.cleanup());
        err
    })
}

fn removes_step_source(action: &ActionSpec) -> bool {
    matches!(
        action,
        ActionSpec::Move { .. }
            | ActionSpec::Rename { .. }
            | ActionSpec::Delete { .. }
            | ActionSpec::Encrypt {
                delete_source: true,
                ..
            }
            | ActionSpec::Decrypt {
                delete_source: true,
                ..
            }
            | ActionSpec::Split {
                delete_source: true,
                ..
            }
            | ActionSpec::Join {
                delete_parts: true,
                ..
            }
    )
}

fn single_target_publish_mode(
    step: &PlanStep,
    step_targets: &BTreeMap<String, Option<Manifest>>,
) -> PublishMode {
    let policy = step.conflict.as_ref().map(|c| c.policy);
    if !matches!(
        policy,
        Some(ConflictPolicy::Overwrite | ConflictPolicy::TrashExisting)
    ) {
        return PublishMode::NoReplace;
    }
    let Some(to) = step.to.as_deref() else {
        return PublishMode::NoReplace;
    };
    let Some(Some(existing)) = step_targets.get(to) else {
        return PublishMode::NoReplace;
    };
    PublishMode::ReplaceVerified {
        existing: existing.clone(),
        trash_existing: policy == Some(ConflictPolicy::TrashExisting),
    }
}

fn target_matches(
    platform: &dyn FsPlatform,
    expected_targets: &BTreeMap<String, Option<Manifest>>,
    control: &mut dyn OperationControl,
) -> Result<bool, FsErrorKind> {
    for (target_path, expected) in expected_targets {
        let path = Path::new(target_path);
        match (platform.inspect(path), expected) {
            (Err(e), None) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    return Ok(false);
                }
            }
            (Ok(_), Some(m)) => match manifest_with_control(platform, path, control) {
                Ok(actual) => {
                    if actual != *m {
                        return Ok(false);
                    }
                }
                Err(FsErrorKind::Cancelled) => return Err(FsErrorKind::Cancelled),
                Err(_) => return Ok(false),
            },
            _ => return Ok(false),
        }
    }
    Ok(true)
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
        | ActionSpec::Extract { on_error, .. }
        | ActionSpec::Encrypt { on_error, .. }
        | ActionSpec::Decrypt { on_error, .. }
        | ActionSpec::Split { on_error, .. }
        | ActionSpec::Join { on_error, .. }
        | ActionSpec::CreateShortcut { on_error, .. }
        | ActionSpec::CopyToClipboard { on_error, .. }
        | ActionSpec::ChangeProperties { on_error, .. }
        | ActionSpec::Print { on_error }
        | ActionSpec::OpenWith { on_error, .. }
        | ActionSpec::CreateList { on_error, .. }
        | ActionSpec::CreatePlaylist { on_error, .. }
        | ActionSpec::CreateGallery { on_error, .. }
        | ActionSpec::Upload { on_error, .. }
        | ActionSpec::SendMail { on_error, .. } => *on_error,
        ActionSpec::Unknown(_) => OnError::Stop,
    }
}

fn execute_action(
    platform: &dyn FsPlatform,
    services: Option<&dyn M2Services>,
    step: &PlanStep,
    expected: &Manifest,
    step_targets: &BTreeMap<String, Option<Manifest>>,
    control: &mut dyn OperationControl,
) -> Result<(), FsError> {
    let from = Path::new(&step.from);
    let to = step.to.as_deref().map(Path::new);
    match &step.action {
        ActionSpec::Encrypt {
            secret_ref,
            delete_source,
            ..
        } => {
            let target = to.ok_or_else(|| error(FsErrorKind::InvalidPath, false))?;
            let svc = services.ok_or_else(service_unavailable)?;
            let secret = svc
                .get_secret(secret_ref)
                .map_err(|e| fs_from_localized(e, false))?
                .ok_or_else(secret_missing)?;
            let opts = EncryptOptions {
                delete_source: *delete_source,
                publish_mode: single_target_publish_mode(step, step_targets),
                ..EncryptOptions::default()
            };
            crypto::encrypt_file(platform, from, target, secret.as_slice(), &opts, control)
                .map(|_| ())
        }
        ActionSpec::Decrypt {
            secret_ref,
            delete_source,
            ..
        } => {
            let target = to.ok_or_else(|| error(FsErrorKind::InvalidPath, false))?;
            let svc = services.ok_or_else(service_unavailable)?;
            let secret = svc
                .get_secret(secret_ref)
                .map_err(|e| fs_from_localized(e, false))?
                .ok_or_else(secret_missing)?;
            let opts = DecryptOptions {
                delete_source: *delete_source,
                publish_mode: single_target_publish_mode(step, step_targets),
            };
            crypto::decrypt_file(platform, from, target, secret.as_slice(), &opts, control)
                .map(|_| ())
        }
        ActionSpec::Split {
            chunk_bytes,
            delete_source,
            ..
        } => {
            let manifest_target = to.ok_or_else(|| error(FsErrorKind::InvalidPath, false))?;
            let dest_dir = manifest_target
                .parent()
                .ok_or_else(|| error(FsErrorKind::InvalidPath, false))?;
            let policy = step.conflict.as_ref().map(|c| c.policy);
            let replacing = matches!(
                policy,
                Some(ConflictPolicy::Overwrite | ConflictPolicy::TrashExisting)
            );
            let mut existing_targets = BTreeMap::new();
            if replacing {
                for (path, opt_manifest) in step_targets {
                    if let Some(m) = opt_manifest {
                        existing_targets.insert(PathBuf::from(path), m.clone());
                    }
                }
            }
            let trash_existing = policy == Some(ConflictPolicy::TrashExisting);
            let opts = SplitOptions {
                chunk_bytes: *chunk_bytes,
                delete_source: *delete_source,
            };
            split_join::split_file_with_existing(
                platform,
                from,
                dest_dir,
                &opts,
                &existing_targets,
                trash_existing,
                control,
            )
            .map(|_| ())
        }
        ActionSpec::Join { delete_parts, .. } => {
            let target = to.ok_or_else(|| error(FsErrorKind::InvalidPath, false))?;
            let opts = JoinOptions {
                delete_parts: *delete_parts,
                publish_mode: single_target_publish_mode(step, step_targets),
            };
            split_join::join_files(platform, from, target, &opts, control).map(|_| ())
        }
        ActionSpec::CreateShortcut {
            arguments,
            description,
            ..
        } => {
            let target = to.ok_or_else(|| error(FsErrorKind::InvalidPath, false))?;
            let svc = services.ok_or_else(service_unavailable)?;
            let source_is_dir = expected
                .entries
                .get(Path::new(""))
                .is_some_and(|e| e.metadata.kind == NodeKind::Directory);
            let working_dir = (!source_is_dir).then(|| from.parent()).flatten();
            let publish = single_target_publish_mode(step, step_targets);
            let bytes = svc
                .render_shortcut_bytes(from, arguments, description, working_dir)
                .map_err(|e| fs_from_localized(e, false))?;
            let source_id = expected
                .entries
                .get(Path::new(""))
                .map(|e| e.metadata.identity.as_slice());
            write_staged_shortcut(platform, target, &bytes, &publish, source_id, control)
        }
        ActionSpec::ChangeProperties {
            read_only,
            hidden,
            modified_unix_seconds,
            ..
        } => {
            let svc = services.ok_or_else(service_unavailable)?;
            svc.change_properties(from, *read_only, *hidden, *modified_unix_seconds)
                .map_err(|e| fs_from_localized(e, false))
        }
        ActionSpec::Print { .. } => {
            let svc = services.ok_or_else(service_unavailable)?;
            svc.print_file(from)
                .map_err(|e| fs_from_localized(e, false))
        }
        ActionSpec::OpenWith {
            executable,
            arguments,
            ..
        } => {
            let svc = services.ok_or_else(service_unavailable)?;
            svc.open_with(Path::new(executable), arguments, from)
                .map_err(|e| fs_from_localized(e, false))
        }
        // 修改点(S6-03 + Phase B1): 执行加密远程上传（强制经 FsPlatform::open_read 绑定源快照与体积上限，透传可选 FTPS 证书指纹，零明文凭据日志）
        ActionSpec::Upload {
            protocol,
            host,
            port,
            username,
            remote_path,
            secret_ref,
            host_key_sha256,
            tls_cert_sha256,
            overwrite,
            ..
        } => {
            let svc = services.ok_or_else(service_unavailable)?;
            let secret = svc
                .get_secret(secret_ref)
                .map_err(|e| fs_from_localized(e, false))?
                .ok_or_else(secret_missing)?;
            let parsed_pin = match host_key_sha256.as_deref() {
                Some(raw) => Some(
                    crate::parse_host_key_sha256(raw)
                        .map_err(|e| fs_from_localized(e.message, false))?,
                ),
                None => None,
            };
            let parsed_tls_pin = match tls_cert_sha256
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
            {
                Some(raw) => Some(
                    // 修改点(A-P1-4): 非法 FTPS 证书指纹统一映射为 network.tls_cert_invalid
                    crate::parse_host_key_sha256(raw).map_err(|_| {
                        fs_from_localized(LocalizedMessage::new("network.tls_cert_invalid"), false)
                    })?,
                ),
                None => None,
            };
            let expected_entry = expected
                .entries
                .get(Path::new(""))
                .ok_or_else(|| error(FsErrorKind::InvalidPath, false))?;
            if expected_entry.metadata.kind != NodeKind::File {
                return Err(error(FsErrorKind::InvalidPath, false));
            }
            if expected_entry.metadata.size > crate::MAX_UPLOAD_BYTES {
                return Err(fs_from_localized(
                    LocalizedMessage::new("network.upload_size_limit"),
                    false,
                ));
            }
            let mut file = platform
                .open_read(from, &expected_entry.metadata)
                .map_err(|_| error(FsErrorKind::SourceChanged, false))?;
            let req = UploadFileRequest {
                protocol: *protocol,
                host,
                port: *port,
                username,
                remote_path,
                host_key_sha256: parsed_pin,
                tls_cert_sha256: parsed_tls_pin,
                overwrite: *overwrite,
                secret: &secret,
                content_len: expected_entry.metadata.size,
            };
            let mut bounded = std::io::Read::take(&mut file, crate::MAX_UPLOAD_BYTES);
            svc.upload_file(&req, &mut bounded, control)
                .map_err(|e| fs_from_localized(e, false))
        }
        // 修改点(S6-03): 执行加密邮件发送（附件经 FsPlatform::open_read 绑定源快照并严格限制 25 MiB 上限）
        ActionSpec::SendMail {
            security,
            host,
            port,
            username,
            from: mail_from,
            to: mail_to,
            subject,
            body,
            attach_source,
            secret_ref,
            ..
        } => {
            let svc = services.ok_or_else(service_unavailable)?;
            let secret = svc
                .get_secret(secret_ref)
                .map_err(|e| fs_from_localized(e, false))?
                .ok_or_else(secret_missing)?;
            if *attach_source {
                let expected_entry = expected
                    .entries
                    .get(Path::new(""))
                    .ok_or_else(|| error(FsErrorKind::InvalidPath, false))?;
                if expected_entry.metadata.kind != NodeKind::File {
                    return Err(error(FsErrorKind::InvalidPath, false));
                }
                if expected_entry.metadata.size > crate::MAX_MAIL_ATTACHMENT_BYTES {
                    return Err(fs_from_localized(
                        LocalizedMessage::new("network.mail_attachment_limit"),
                        false,
                    ));
                }
                let mut file = platform
                    .open_read(from, &expected_entry.metadata)
                    .map_err(|_| error(FsErrorKind::SourceChanged, false))?;
                let attachment_name = from
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|s| !s.is_empty());
                let req = MailSendRequest {
                    security: *security,
                    host,
                    port: *port,
                    username,
                    from: mail_from,
                    to: mail_to,
                    subject,
                    body,
                    attachment_name,
                    attachment_len: expected_entry.metadata.size,
                    secret: &secret,
                };
                let mut bounded = std::io::Read::take(&mut file, crate::MAX_MAIL_ATTACHMENT_BYTES);
                svc.send_mail(&req, Some(&mut bounded), control)
                    .map_err(|e| fs_from_localized(e, false))
            } else {
                let req = MailSendRequest {
                    security: *security,
                    host,
                    port: *port,
                    username,
                    from: mail_from,
                    to: mail_to,
                    subject,
                    body,
                    attachment_name: None,
                    attachment_len: 0,
                    secret: &secret,
                };
                svc.send_mail(&req, None, control)
                    .map_err(|e| fs_from_localized(e, false))
            }
        }
        _ => {
            if let Some(old) = step
                .to
                .as_deref()
                .and_then(|t| step_targets.get(t))
                .and_then(Option::as_ref)
                .filter(|_| {
                    step.conflict.as_ref().is_some_and(|c| {
                        matches!(
                            c.policy,
                            ConflictPolicy::Overwrite | ConflictPolicy::TrashExisting
                        )
                    })
                })
            {
                replace(platform, step, expected, old, control)
            } else {
                perform(platform, step, expected, control)
            }
        }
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
            conflict_policy: ConflictPolicy::RenameNew,
            continue_with: ContinueWith::Original,
            on_error: OnError::Stop,
        };
    }
    perform(platform, &staged, source, control)?;
    let new = platform.take_publish_receipt(&stage);
    let result = (|| {
        let new = new
            .as_ref()
            .ok_or_else(|| error(FsErrorKind::Verification, false))?;
        control
            .checkpoint(Checkpoint::BeforePublish, from, target)
            .map_err(|k| error(k, false))?;
        match manifest_with_control(platform, from, control) {
            Ok(actual) if actual == *source => {}
            Err(FsErrorKind::Cancelled) => return Err(error(FsErrorKind::Cancelled, false)),
            _ => return Err(error(FsErrorKind::SourceChanged, false)),
        }
        platform.replace_verified(
            &stage,
            target,
            new,
            old,
            step.conflict
                .as_ref()
                .is_some_and(|c| c.policy == ConflictPolicy::TrashExisting),
        )?;
        if moving {
            control
                .checkpoint(Checkpoint::BeforeSourceRemove, from, target)
                .map_err(|k| error(k, true))?;
            remove_source(platform, from, target, source, new, control)
                .map_err(|k| error(k, true))?;
        }
        Ok(())
    })();
    result.map_err(|mut e: FsError| {
        // Unified staging cleanup: never leave owned temp behind even when publish receipt is missing.
        match platform.inspect(&stage) {
            Err(x) if x.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => {
                let verified_stage = new
                    .clone()
                    .or_else(|| manifest_with_control(platform, &stage, &mut NoCancellation).ok());
                match verified_stage {
                    Some(manifest) => {
                        if let Err(x) = platform.delete_verified(&stage, &manifest) {
                            e.cleanup_failures.push(CleanupFailure {
                                path: stage,
                                kind: io_kind(x),
                            });
                        }
                    }
                    None => e.cleanup_failures.push(CleanupFailure {
                        path: stage,
                        kind: FsErrorKind::Verification,
                    }),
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
