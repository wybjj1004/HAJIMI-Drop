//! The pipe only selects an already trusted profile. All authority stays on the host.
use crate::{
    credentials::Credentials,
    paths::{entry, DataPaths},
};
use hajimi_core::{
    basket::{BasketSnapshot, StagingBasket},
    dedup::{build_dedup_trash_plan, scan_duplicates, DedupReport, DedupScanOptions},
    executor::{Executor, M2Services, Selection},
    fs_ops::{Checkpoint, FsErrorKind, FsPlatform, NoCancellation, NodeKind},
    ledger::ActionStatus,
    ledger::Ledger,
    planner::{
        discover_targets_fixed_point_in_order, ExecutionPlan, PlanInput, PlanOutput, PlanSource,
        Planner, SourceOrder, SourceSnapshot, StepStatus,
    },
    watcher::{
        normalize_components, scheduler::observe_source_with_platform, ScheduleContext,
        SchedulerError, SchedulerEvent, WatchConfig, WatchEngine, WatchFolder, WatchRouter,
        WatchScheduler,
    },
    ActionSpec, ConflictPolicy, LocalizedMessage, Profile,
};
use hajimi_ipc::{Outcome, Rejection, Request, Response};
use hajimi_platform::{
    is_unsafe_external_path, windows_fs::WindowsFs, FileLockProbe, WindowsM2Services,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    env, fs, io,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;

static NEXT_PREVIEW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[derive(Clone, serde::Serialize)]
pub struct DedupPreview {
    pub scan_id: String,
    #[serde(flatten)]
    report: DedupReport,
}

// 修改点(S7-01): 精确去重移入回收站执行汇总
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct DedupTrashSummary {
    pub run_id: i64,
    pub trashed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub reclaimed_bytes: u64,
}

fn path_overlaps_protected(path: &Path, protected_root: &Path) -> bool {
    let a = normalize_components(path);
    let b = normalize_components(protected_root);
    a.starts_with(&b) || b.starts_with(&a)
}

/// 修改点(S7-01): 离线精确去重扫描（拒绝 UNC/设备路径与程序数据根目录，调用方在 spawn_blocking 中执行，不阻塞 Host 锁）。
pub fn scan_duplicates_in_roots(
    protected_root: &Path,
    roots: Vec<PathBuf>,
    recursive: bool,
    min_bytes: u64,
    cancelled: &AtomicBool,
) -> Result<DedupReport, LocalizedMessage> {
    if roots.is_empty() {
        return Err(LocalizedMessage::new("dedup.roots_required"));
    }
    for root in &roots {
        if is_unsafe_external_path(root) || path_overlaps_protected(root, protected_root) {
            return Err(LocalizedMessage::new("dedup.invalid_root"));
        }
    }
    let options = DedupScanOptions {
        recursive,
        min_bytes,
        ..DedupScanOptions::default()
    };
    let mut check = |_: Checkpoint, _: &Path, _: &Path| {
        if cancelled.load(Ordering::Relaxed) {
            Err(FsErrorKind::Cancelled)
        } else {
            Ok(())
        }
    };
    scan_duplicates(&WindowsFs::for_organizing(), &roots, &options, &mut check)
        .map_err(|e| e.message)
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Watches {
    schema_version: u32,
    folders: Vec<WatchFolder>,
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn local_file(path: &Path) -> io::Result<bool> {
    if entry(path)?.is_none() {
        return Ok(false);
    }
    if WindowsFs::new().inspect(path)?.kind != NodeKind::File {
        return Err(invalid());
    }
    Ok(true)
}
fn read_config(path: &Path) -> io::Result<Option<String>> {
    if !local_file(path)? {
        return Ok(None);
    }
    let text = fs::read_to_string(path)?;
    Ok(Some(text.trim_start_matches('\u{feff}').to_owned()))
}

pub mod operations;
pub mod profiles;
use profiles::Catalog;

struct Config {
    catalog: Catalog,
    engine: WatchEngine,
    scheduler: WatchScheduler,
    watching: bool,
    folders: Vec<WatchFolder>,
    // 修改点(Step 2 目录监控根因修复): 保留启动时降级的异常目录 ID，供设置页展示运行状态徽章。
    degraded_ids: HashSet<String>,
    watch_text: Option<String>,
}
impl Config {
    fn load(paths: &DataPaths, paused: bool) -> io::Result<Self> {
        let catalog = Catalog::load(paths)?;
        let watch_text = operations::read_text(&paths.root.join("watches.json"))?;
        Self::prepare(paths, paused, catalog, watch_text, None, false)
    }
    fn prepare(
        paths: &DataPaths,
        paused: bool,
        catalog: Catalog,
        watch_text: Option<String>,
        edit: Option<(&WatchFolder, &str)>,
        strict_folders: bool,
    ) -> io::Result<Self> {
        let exe = env::current_exe()?;
        let folders = match watch_text.as_deref() {
            Some(text) => {
                let watches: Watches = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
                if watches.schema_version != 1 {
                    return Err(invalid());
                }
                watches.folders
            }
            None => Vec::new(),
        };
        let mut ids = HashSet::new();
        let mut roots = HashSet::new();
        let protected = [
            paths.root.clone(),
            exe.clone(),
            exe.with_file_name("portable.flag"),
            exe.with_file_name("data"),
        ];
        let mut scheduler = WatchScheduler::new(WatchRouter::new(folders.clone()));
        scheduler.protect_paths(&protected);
        let platform = WindowsFs::new();
        let mut degraded_ids = HashSet::new();
        for folder in &folders {
            if folder.id.trim().is_empty()
                || !ids.insert(&folder.id)
                || !roots.insert(normalize_components(&folder.path))
                || !catalog.profiles.contains_key(&folder.profile_id)
                || hajimi_platform::is_unsafe_external_path(&folder.path)
                || scheduler.is_protected(&folder.path)
            {
                return Err(invalid());
            }
            match platform.inspect(&folder.path) {
                Ok(node) if node.kind == NodeKind::Directory => {}
                Ok(_) => return Err(invalid()),
                Err(_) if !strict_folders => {
                    // Missing/offline watch directory at startup: keep record visible so the
                    // user can edit or remove it in Settings, while pausing it in WatchEngine.
                    degraded_ids.insert(folder.id.clone());
                }
                Err(err) => return Err(err),
            }
        }
        let runtime_folders: Vec<WatchFolder> = folders
            .iter()
            .cloned()
            .map(|mut folder| {
                if degraded_ids.contains(&folder.id) {
                    folder.mode = hajimi_core::MonitorMode::Paused;
                }
                folder
            })
            .collect();
        let mut scheduler = WatchScheduler::new(WatchRouter::new(runtime_folders.clone()));
        scheduler.protect_paths(&protected);
        let watching = runtime_folders
            .iter()
            .any(|folder| !degraded_ids.contains(&folder.id));
        let probe = WindowsM2Services::new();
        let mut engine = WatchEngine::with_filters(
            WatchRouter::new(runtime_folders),
            WatchConfig::default(),
            move |p: &Path| probe.is_available(p).unwrap_or(false),
            |folder| {
                use hajimi_core::watcher::IgnoreFilter;
                if let Some((_, text)) = edit.filter(|(w, _)| *w == folder) {
                    return IgnoreFilter::checked(text);
                }
                if degraded_ids.contains(&folder.id) {
                    return Ok(IgnoreFilter::builtin_only());
                }
                IgnoreFilter::from_dir_with_platform(&folder.path, &platform)
            },
        )?;
        if watching && !paused {
            engine.start().map_err(io::Error::other)?;
        }
        // 修改点(P1 rescan 时机修正): 不在 Config::prepare 中无条件 rescan，
        // 避免在 inherit_suppressions 之前扫描或破坏备份恢复不变量；由 Host::open 与调用方按需触发。
        Ok(Self {
            catalog,
            engine,
            scheduler,
            watching,
            folders,
            degraded_ids,
            watch_text,
        })
    }
}

#[derive(Default)]
pub struct Notices {
    // 修改点(Step 2): 统计目录监控自动整理成功次数，触发托盘反馈与历史页实时刷新。
    pub applied: usize,
    // 修改点(Step 5): 标记有新历史/观测记录写入（无托盘弹窗，仅触发历史页实时刷新）。
    pub history_changed: bool,
    pub reviews: usize,
    pub failures: usize,
    pub detail: Option<&'static str>,
    pub detail_count: Option<usize>,
}
impl Notices {
    fn consume(&mut self, result: Result<Vec<SchedulerEvent>, SchedulerError>) -> Outcome {
        let (events, error) = match result {
            Ok(events) => (events, None),
            Err(err) => {
                self.failures += err.failures.len().max(1);
                if err.failures.is_empty() {
                    eprintln!("{}", err.message.key);
                }
                for failure in &err.failures {
                    eprintln!("{:?}: {}", failure.kind, failure.message.key);
                }
                (err.events, Some(err.message.key))
            }
        };
        let mut outcome = Outcome::Skipped;
        for event in events {
            match event {
                SchedulerEvent::ReviewQueued { .. } => {
                    self.reviews += 1;
                    outcome = Outcome::NeedsReview;
                }
                SchedulerEvent::AutoExecuted {
                    run_id,
                    failed_count: 0,
                    ..
                } => {
                    self.applied += 1;
                    outcome = Outcome::Applied { run_id };
                }
                SchedulerEvent::AutoExecuted { .. } => {
                    self.failures += 1;
                    outcome = Outcome::Failed;
                }
            }
        }
        match error.as_deref() {
            Some("watch.execution_uncertain") => Outcome::Uncertain,
            Some(_) if outcome != Outcome::NeedsReview => Outcome::Failed,
            _ => outcome,
        }
    }
}

pub struct Host {
    pub(crate) credentials: Credentials,
    services: std::sync::Arc<dyn M2Services>,
    paths: DataPaths,
    config: Config,
    ledger: Ledger,
    paused: bool,
    review: Option<operations::Inspected>,
    pending_drop: HashMap<String, PendingDrop>,
    pending_order: VecDeque<String>,
    completed_drop: HashMap<String, DropExecutionResult>,
    completed_order: VecDeque<String>,
    dedup_cancelled: Arc<AtomicBool>,
    dedup_preview: Option<DedupPreview>,
    // 修改点(S7-02): 轻量内存暂存篮，跨目录攒批后统一生成单一 ExecutionPlan 预览
    basket: StagingBasket,
}
struct PendingDrop {
    invalidated: bool,
    profile: Profile,
    // Planner sorts chains, but template counters depend on native drop order.
    inputs: Vec<PathBuf>,
    plan: ExecutionPlan,
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct DropPreview {
    pub id: String,
    pub chains: Vec<DropPreviewChain>,
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct DropPreviewChain {
    pub chain_index: u32,
    pub source: String,
    pub source_size: Option<u64>,
    pub source_modified_ms: Option<i64>,
    pub selected_by_default: bool,
    pub requires_high_risk_approval: bool,
    pub risks: Vec<LocalizedMessage>,
    pub matches: Vec<DropRuleMatch>,
    pub steps: Vec<DropPreviewStep>,
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct DropRuleMatch {
    pub rule_id: String,
    pub name: String,
    pub reason: LocalizedMessage,
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct DropPreviewStep {
    pub rule_id: String,
    pub action: &'static str,
    pub from: String,
    pub to: Option<String>,
    pub output: PlanOutput,
    pub status: String,
    pub conflict: bool,
    pub conflict_policy: Option<ConflictPolicy>,
    pub within_plan: bool,
    pub reason: Option<LocalizedMessage>,
    pub warning_details: Vec<LocalizedMessage>,
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct DropExecutionResult {
    pub id: String,
    pub run_id: Option<i64>,
    pub uncertain: bool,
    pub cleanup_failures: usize,
    pub chains: Vec<DropExecutionChain>,
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct DropExecutionChain {
    pub chain_index: u32,
    pub source: String,
    pub selected: bool,
    pub status: String,
    pub steps: Vec<DropExecutionStep>,
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct DropExecutionStep {
    pub from: String,
    pub to: Option<String>,
    pub status: String,
    pub message: LocalizedMessage,
    pub committed: bool,
}
impl Host {
    #[cfg(test)]
    pub(crate) fn with_test_m2_services(&mut self, services: std::sync::Arc<dyn M2Services>) {
        self.services = services;
    }
    pub fn open(paths: DataPaths) -> io::Result<Self> {
        Self::open_with_store(paths, WindowsM2Services::new())
    }
    pub(crate) fn open_with_store(
        paths: DataPaths,
        system: impl hajimi_platform::SecretStore + 'static,
    ) -> io::Result<Self> {
        WindowsFs::new().inspect(&paths.root)?;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            local_file(&paths.root.join(format!("history.sqlite{suffix}")))?;
        }
        let ledger = Ledger::open(&paths.history).map_err(io::Error::other)?;
        let mut config = Config::load(&paths, false)?;
        // 修改点(Step 2 + P1 rescan 时机修正): 仅在宿主首次启动后立即扫描一次已有文件，消除 30s 静默等待。
        if config.watching {
            config.engine.rescan(Instant::now());
        }
        let credentials = Credentials::new(&paths, system);
        let reader = credentials.clone();
        Ok(Self {
            paths,
            config,
            ledger,
            credentials,
            services: Arc::new(WindowsM2Services::with_secret_reader(move |id| {
                reader.read(id)
            })),
            paused: false,
            review: None,
            pending_drop: HashMap::new(),
            pending_order: VecDeque::new(),
            completed_drop: HashMap::new(),
            completed_order: VecDeque::new(),
            dedup_cancelled: Arc::default(),
            dedup_preview: None,
            basket: StagingBasket::default(),
        })
    }
    pub fn request(&mut self, request: Request, notes: &mut Notices) -> Response {
        let require_vault = matches!(request, Request::RunVaultPaths { .. });
        let denied = Response::Rejected {
            reason: Rejection::Denied,
        };
        match request {
            Request::Ping {} => Response::Pong {},
            Request::GetStatus {} => self
                .ledger
                .pending_review_count()
                .map(|pending_review| Response::Status { pending_review })
                .unwrap_or(denied),
            Request::ReloadConfig {} => {
                let Ok(mut config) = Config::load(&self.paths, self.paused) else {
                    return denied;
                };
                config.engine.inherit_suppressions(&mut self.config.engine);
                if !self.paused && config.watching {
                    config.engine.rescan(Instant::now());
                }
                if config.catalog != self.config.catalog {
                    self.invalidate_previews();
                }
                self.config = config;
                Response::Reloaded {}
            }
            Request::RunPaths {
                config,
                profile_id,
                paths,
            }
            | Request::RunVaultPaths {
                config,
                profile_id,
                paths,
            } => {
                if !config
                    .to_path()
                    .is_ok_and(|path| self.config.catalog.trusted(&self.paths, &profile_id, &path))
                {
                    return Response::Rejected {
                        reason: Rejection::ProfileMismatch,
                    };
                }
                let Ok(inputs) = paths
                    .iter()
                    .map(|p| p.to_path())
                    .collect::<Result<Vec<_>, _>>()
                else {
                    return denied;
                };
                Response::RunPaths {
                    outcomes: self.apply(&profile_id, &inputs, notes, require_vault),
                }
            }
            // Intercepted by DesktopHost::dispatch so native preview windows open on the main thread.
            Request::DropPaths { .. } => denied,
        }
    }

    pub fn watches_snapshot(&self) -> Vec<WatchFolder> {
        self.config.folders.clone()
    }
    pub fn drop_paths(
        &mut self,
        inputs: Vec<PathBuf>,
        always_preview: bool,
        notes: &mut Notices,
    ) -> Option<DropPreview> {
        if inputs.iter().any(|path| path.to_str().is_none()) {
            notes.failures += inputs.len().max(1);
            notes.detail = Some("drop.path_unrepresentable");
            return None;
        }
        let Some(profile_id) = self.config.catalog.selected().map(str::to_owned) else {
            notes.failures += inputs.len().max(1);
            notes.detail = Some("drop.profile_unavailable");
            return None;
        };
        if !self.config.catalog.current(&self.paths) {
            notes.failures += inputs.len().max(1);
            notes.detail = Some("drop.profile_changed");
            return None;
        }
        let plan = match self.plan_drop(&profile_id, &inputs) {
            Ok(plan) => plan,
            Err(_) => {
                notes.failures += inputs.len().max(1);
                notes.detail = Some("drop.planning_failed");
                return None;
            }
        };
        let needs_preview = always_preview || plan.chains.iter().any(needs_review);
        if needs_preview {
            notes.reviews += 1;
            return Some(self.queue_preview(PendingDrop {
                invalidated: false,
                profile: self.config.catalog.profiles[&profile_id].clone(),
                inputs,
                plan,
            }));
        }
        let original_indices = inputs
            .iter()
            .enumerate()
            .filter_map(|(index, path)| path.to_str().map(|p| (p.replace('\\', "/"), index)))
            .collect();
        self.run_batch(&profile_id, &plan, &inputs, &original_indices, notes);
        None
    }

    fn invalidate_previews(&mut self) {
        for plan in self.pending_drop.values_mut() {
            plan.invalidated = true;
        }
    }

    fn queue_preview(&mut self, pending: PendingDrop) -> DropPreview {
        let id = format!(
            "drop-{}-{}",
            std::process::id(),
            NEXT_PREVIEW.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let preview = preview_summary(&id, &pending);
        if self.pending_drop.len() >= 32 {
            if let Some(oldest) = self.pending_order.pop_front() {
                self.pending_drop.remove(&oldest);
            }
        }
        self.pending_drop.insert(id.clone(), pending);
        self.pending_order.push_back(id);
        preview
    }

    fn take_pending(&mut self, id: &str) -> Result<PendingDrop, &'static str> {
        let pending = self
            .pending_drop
            .remove(id)
            .ok_or("drop.preview_unavailable")?;
        self.pending_order.retain(|key| key != id);
        Ok(pending)
    }

    fn verify_pending_profile(&self, pending: &PendingDrop) -> Result<(), &'static str> {
        let profile = &pending.profile;
        if pending.invalidated
            || self.config.catalog.profiles.get(&profile.id) != Some(profile)
            || self.config.catalog.selected() != Some(&profile.id)
            || !self.config.catalog.current(&self.paths)
        {
            return Err("drop.profile_changed");
        }
        Ok(())
    }

    pub fn refresh_pending_drop(&mut self, id: &str) -> Result<DropPreview, &'static str> {
        // Retire first, even if verification or planning fails. Never enter the auto route.
        let pending = self.take_pending(id)?;
        self.verify_pending_profile(&pending)?;
        let PendingDrop {
            profile, inputs, ..
        } = pending;

        let plan = self
            .plan_drop(&profile.id, &inputs)
            .map_err(|_| "drop.planning_failed")?;
        Ok(self.queue_preview(PendingDrop {
            invalidated: false,
            profile,
            inputs,
            plan,
        }))
    }

    pub fn pending_previews(&self) -> Vec<DropPreview> {
        self.pending_order
            .iter()
            .filter_map(|id| {
                self.pending_drop
                    .get(id)
                    .map(|pending| preview_summary(id, pending))
            })
            .collect()
    }

    /// Consume one frozen plan after validating the caller's chain selection and explicit
    /// high-risk approvals. An invalid selection leaves the preview available for correction;
    /// execution consumes it once, including on a stale result, so it can never be replayed.
    pub fn approve_pending_drop(
        &mut self,
        id: &str,
        selected_ids: Vec<usize>,
        approved_high_risk_ids: Vec<usize>,
        notes: &mut Notices,
    ) -> Result<DropExecutionResult, &'static str> {
        let Some(pending) = self.pending_drop.get(id) else {
            return Err("drop.preview_unavailable");
        };
        let plan = &pending.plan;
        let selected: HashSet<_> = selected_ids.iter().copied().collect();
        let approved: HashSet<_> = approved_high_risk_ids.iter().copied().collect();
        if selected.is_empty()
            || selected.len() != selected_ids.len()
            || approved.len() != approved_high_risk_ids.len()
            || approved.iter().any(|index| !selected.contains(index))
            || selected.iter().any(|index| {
                plan.chains
                    .get(*index)
                    .is_none_or(|chain| chain.steps.is_empty())
            })
        {
            return Err("drop.selection_required");
        }
        if selected
            .iter()
            .any(|index| requires_approval(&plan.chains[*index]) && !approved.contains(index))
        {
            return Err("drop.approval_required");
        }
        if self.verify_pending_profile(pending).is_err() {
            self.take_pending(id)?;
            return Err("drop.profile_changed");
        }
        let pending = self.take_pending(id)?;
        let selection = Selection {
            selected_ids,
            approved_high_risk_ids,
        };
        let execution = Executor::execute_with_services(
            &WindowsFs::for_organizing(),
            Some(self.services.as_ref()),
            &mut self.ledger,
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
        let result = execution_result(id, &pending, selected.clone(), execution, notes);
        // 修改点(Step 5 历史记录补全): 记录预览中未匹配规则及被用户取消勾选的文件到观测历史（独立 run，不影响撤销）。
        let skipped_obs: Vec<_> = pending
            .plan
            .chains
            .iter()
            .enumerate()
            .filter(|(idx, _)| !selected.contains(idx))
            .map(|(_, chain)| {
                if chain.steps.is_empty() {
                    (
                        chain.source.clone(),
                        "_unmatched",
                        LocalizedMessage::new("history.unmatched"),
                    )
                } else {
                    (
                        chain.source.clone(),
                        "_rejected",
                        LocalizedMessage::new("history.preview_unselected"),
                    )
                }
            })
            .collect();
        if !skipped_obs.is_empty() {
            let _ = self
                .ledger
                .record_observations(&pending.profile.id, now_ms(), &skipped_obs);
        }
        notes.history_changed = true;
        self.cache_drop_result(result.clone());
        Ok(result)
    }
    pub fn reject_pending_drop(&mut self, id: &str) -> Result<(), &'static str> {
        let pending = self.take_pending(id)?;
        // 修改点(Step 5 历史记录补全): 取消整批预览时，将未匹配与已取消的条目写入观测历史。
        let rejected_obs: Vec<_> = pending
            .plan
            .chains
            .iter()
            .map(|chain| {
                if chain.steps.is_empty() {
                    (
                        chain.source.clone(),
                        "_unmatched",
                        LocalizedMessage::new("history.unmatched"),
                    )
                } else {
                    (
                        chain.source.clone(),
                        "_rejected",
                        LocalizedMessage::new("history.preview_rejected"),
                    )
                }
            })
            .collect();
        if !rejected_obs.is_empty() {
            let _ = self
                .ledger
                .record_observations(&pending.profile.id, now_ms(), &rejected_obs);
        }
        Ok(())
    }

    pub fn drop_execution_result(&self, id: &str) -> Option<DropExecutionResult> {
        self.completed_drop.get(id).cloned()
    }

    pub fn recent_drop_results(&self) -> Vec<DropExecutionResult> {
        self.completed_order
            .iter()
            .filter_map(|id| self.completed_drop.get(id).cloned())
            .collect()
    }

    pub fn dismiss_execution_result(&mut self, id: &str) {
        self.completed_drop.remove(id);
        self.completed_order.retain(|item| item != id);
    }

    pub fn cancel_dedup_scan(&mut self) {
        self.dedup_cancelled.store(true, Ordering::Relaxed);
        self.dedup_preview = None;
    }

    pub fn begin_dedup_scan(&mut self) -> Arc<AtomicBool> {
        self.cancel_dedup_scan();
        self.dedup_cancelled = Arc::default();
        self.dedup_cancelled.clone()
    }

    pub fn finish_dedup_scan(
        &mut self,
        cancelled: Arc<AtomicBool>,
        report: DedupReport,
    ) -> Result<DedupPreview, hajimi_core::CoreError> {
        if cancelled.load(Ordering::Relaxed) || !Arc::ptr_eq(&cancelled, &self.dedup_cancelled) {
            return Err(LocalizedMessage::new("dedup.cancelled").into());
        }
        let preview = DedupPreview {
            scan_id: format!(
                "dedup-{}-{}",
                std::process::id(),
                NEXT_PREVIEW.fetch_add(1, Ordering::Relaxed)
            ),
            report,
        };
        self.dedup_preview = Some(preview.clone());
        Ok(preview)
    }

    /// Consume a host-owned preview once, including on partial failure.
    pub fn trash_duplicates(
        &mut self,
        fs: &WindowsFs,
        scan_id: &str,
        paths: Vec<PathBuf>,
    ) -> Result<DedupTrashSummary, LocalizedMessage> {
        let preview = self
            .dedup_preview
            .take_if(|p| p.scan_id == scan_id)
            .ok_or_else(|| LocalizedMessage::new("dedup.scan_stale"))?;
        if paths.is_empty() {
            return Err(LocalizedMessage::new("dedup.selection_empty"));
        }
        for path in &paths {
            if is_unsafe_external_path(path)
                || hajimi_platform::vault_paths::is_reserved_name(path)
                || path_overlaps_protected(path, &self.paths.root)
            {
                return Err(LocalizedMessage::new("dedup.invalid_target"));
            }
        }
        let guarded = build_dedup_trash_plan(fs, &preview.report, &paths).map_err(|e| e.message)?;
        let plan = guarded.plan();
        let selection = Selection {
            selected_ids: (0..plan.chains.len()).collect(),
            approved_high_risk_ids: Vec::new(),
        };
        let report = Executor::execute_with_services(
            fs,
            Some(self.services.as_ref()),
            &mut self.ledger,
            plan,
            &selection,
            &mut NoCancellation,
        )
        .map_err(|e| e.message)?;
        self.config.scheduler.suppress_outputs(
            &mut self.config.engine,
            &report.results,
            Instant::now(),
        );
        let mut trashed = 0usize;
        let mut failed = 0usize;
        let mut skipped = 0usize;
        let mut reclaimed_bytes = 0u64;
        for record in &report.results {
            match record.status {
                ActionStatus::Succeeded => {
                    trashed += 1;
                    reclaimed_bytes = reclaimed_bytes.saturating_add(record.source.size);
                }
                ActionStatus::Skipped => skipped += 1,
                _ => failed += 1,
            }
        }
        Ok(DedupTrashSummary {
            run_id: report.run_id,
            trashed,
            failed,
            skipped,
            reclaimed_bytes,
        })
    }

    // 修改点(S7-02): 轻量暂存篮 CRUD 与统一提交预览（仅预览成功才清空篮内清单，失败零丢失）
    pub fn is_basket_collecting(&self) -> bool {
        self.basket.is_collecting()
    }

    pub fn basket_snapshot(&self) -> BasketSnapshot {
        self.basket.snapshot()
    }

    pub fn set_basket_collecting(&mut self, collecting: bool) -> BasketSnapshot {
        self.basket.set_collecting(collecting);
        self.basket.snapshot()
    }

    pub fn add_basket_paths(&mut self, paths: Vec<PathBuf>) -> BasketSnapshot {
        self.basket
            .add_allowed_paths(&WindowsFs::for_organizing(), &paths, |p| {
                !is_unsafe_external_path(p) && !path_overlaps_protected(p, &self.paths.root)
            });
        self.basket.snapshot()
    }

    pub fn remove_basket_path(&mut self, path: &str) -> BasketSnapshot {
        self.basket.remove_path(path);
        self.basket.snapshot()
    }

    pub fn clear_basket(&mut self) -> BasketSnapshot {
        self.basket.clear();
        self.basket.snapshot()
    }

    pub fn flush_basket_to_preview(
        &mut self,
        notes: &mut Notices,
    ) -> Result<DropPreview, LocalizedMessage> {
        let paths = self.basket.paths();
        if paths.is_empty() {
            return Err(LocalizedMessage::new("basket.empty"));
        }
        match self.drop_paths(paths, true, notes) {
            Some(preview) => {
                self.basket.clear();
                Ok(preview)
            }
            None => Err(LocalizedMessage::new(
                notes.detail.unwrap_or("drop.planning_failed"),
            )),
        }
    }

    fn cache_drop_result(&mut self, result: DropExecutionResult) {
        if self.completed_drop.len() >= 32 {
            if let Some(oldest) = self.completed_order.pop_front() {
                self.completed_drop.remove(&oldest);
            }
        }
        self.completed_order.push_back(result.id.clone());
        self.completed_drop.insert(result.id.clone(), result);
    }

    fn plan_drop(&self, id: &str, inputs: &[PathBuf]) -> io::Result<ExecutionPlan> {
        self.plan_at(id, inputs, now_ms(), None)
    }
    fn plan_at(
        &self,
        id: &str,
        inputs: &[PathBuf],
        time: i64,
        counter: Option<u64>,
    ) -> io::Result<ExecutionPlan> {
        if inputs.is_empty()
            || inputs.len() > 4096
            || inputs
                .iter()
                .any(|p| self.config.scheduler.is_protected(p) || p.to_str().is_none())
        {
            return Err(invalid());
        }
        let profile = self
            .config
            .catalog
            .profiles
            .get(id)
            .ok_or_else(invalid)?
            .clone();
        let mut sources = Vec::with_capacity(inputs.len());
        for (index, input) in inputs.iter().enumerate() {
            let node = WindowsFs::for_organizing().inspect(input)?;
            let snapshot = SourceSnapshot {
                path: input.to_str().ok_or_else(invalid)?.replace('\\', "/"),
                size: node.size,
                mtime_nanos: node
                    .modified
                    .duration_since(UNIX_EPOCH)
                    .map_err(|_| invalid())?
                    .as_nanos() as i128,
                is_dir: node.kind == NodeKind::Directory,
            };
            let mut source = observe(snapshot, &profile, time, index).ok_or_else(invalid)?;
            if counter.is_some() {
                source.counter = counter;
            }
            sources.push(source);
        }
        self.freeze_batch(
            PlanInput {
                profile,
                sources,
                existing: vec![],
            },
            SourceOrder::Lexical,
        )
    }

    fn freeze_batch(&self, mut input: PlanInput, order: SourceOrder) -> io::Result<ExecutionPlan> {
        let fs = WindowsFs::for_organizing();
        let discovered = discover_targets_fixed_point_in_order(&mut input, &fs, order)
            .map_err(io::Error::other)?;
        if discovered
            .chains
            .iter()
            .flat_map(|chain| chain.steps.iter().flat_map(|step| step.target_paths()))
            .chain(input.existing.iter().map(|entry| entry.path.as_str()))
            .any(|path| self.config.scheduler.is_protected(Path::new(path)))
        {
            return Err(invalid());
        }
        for step in discovered
            .chains
            .iter()
            .flat_map(|chain| &chain.steps)
            .filter(|step| {
                matches!(step.action, ActionSpec::Join { .. })
                    && matches!(step.status, StepStatus::Planned)
            })
        {
            if let Ok(join_parts) =
                hajimi_core::split_join::discover_join_parts(&fs, Path::new(&step.from))
            {
                if join_parts
                    .part_paths
                    .iter()
                    .chain(join_parts.manifest_path.iter())
                    .any(|path| self.config.scheduler.is_protected(path))
                {
                    return Err(invalid());
                }
            }
        }
        let verified =
            Planner::build_verified_in_order(&input, &fs, order).map_err(io::Error::other)?;
        if verified
            .extra_consumed_paths()
            .into_iter()
            .any(|path| self.config.scheduler.is_protected(Path::new(path)))
        {
            return Err(invalid());
        }
        Ok(verified)
    }
    // One result per input, even when paths cannot enter the core String model.
    fn apply(
        &mut self,
        id: &str,
        inputs: &[PathBuf],
        notes: &mut Notices,
        require_vault: bool,
    ) -> Vec<Outcome> {
        let now = now_ms();
        let fs = WindowsFs::for_organizing();
        let mut roots = HashMap::new();
        let mut blocked = HashSet::new();
        for (index, input) in inputs.iter().enumerate() {
            if self.config.scheduler.is_protected(input) || input.to_str().is_none() {
                blocked.insert(index);
                continue;
            }
            let key = normalize_components(input);
            if let Some(other) = roots.insert(key, index) {
                blocked.extend([other, index]);
            }
        }
        for (path, &index) in &roots {
            for depth in 1..path.len() {
                if let Some(&parent) = roots.get(&path[..depth]) {
                    blocked.extend([parent, index]);
                }
            }
        }
        // Capture all observations before any mutation, retaining original counter values even
        // across missing or blocked inputs. The planner sorts chains independently of IPC order.
        let mut original_indices = HashMap::new();
        let mut input = PlanInput {
            profile: self.config.catalog.profiles[id].clone(),
            sources: vec![],
            existing: vec![],
        };
        let outcomes = vec![Outcome::Failed; inputs.len()];
        for (index, path) in inputs.iter().enumerate() {
            if blocked.contains(&index) {
                continue;
            }
            let Ok(node) = fs.inspect(path) else { continue };
            let Ok(modified) = node.modified.duration_since(UNIX_EPOCH) else {
                continue;
            };
            let Some(text) = path.to_str() else { continue };
            let snapshot = SourceSnapshot {
                path: text.replace('\\', "/"),
                size: node.size,
                mtime_nanos: modified.as_nanos() as i128,
                is_dir: node.kind == NodeKind::Directory,
            };
            if let Some(source) = observe(snapshot, &input.profile, now, index) {
                original_indices.insert(source.snapshot.path.clone(), index);
                input.sources.push(source);
            }
        }
        if input.sources.is_empty() {
            return outcomes;
        }
        let Ok(plan) = self.freeze_batch(input, SourceOrder::Submitted) else {
            notes.failures += inputs.len();
            return outcomes;
        };

        if require_vault
            && hajimi_platform::vault_paths::needs_credentials(&plan)
            && self.credentials.uses_system()
        {
            notes.failures += inputs.len();
            notes.detail = Some("cli.vault_requires_desktop");
            return outcomes;
        }
        self.run_batch(id, &plan, inputs, &original_indices, notes)
    }

    /// Execute the frozen safe selection once. Never resubmit individual chains for execution.
    fn run_batch(
        &mut self,
        id: &str,
        plan: &ExecutionPlan,
        inputs: &[PathBuf],
        indices: &HashMap<String, usize>,
        notes: &mut Notices,
    ) -> Vec<Outcome> {
        let fs = WindowsFs::for_organizing();
        let mut outcomes = vec![Outcome::Failed; inputs.len()];
        let mut selected = Vec::new();
        let mut reviews = Vec::new();
        // 修改点(Step 5 历史记录补全): 收集拖放/发送/IPC 批次中未命中任何规则的文件。
        let mut unmatched = Vec::new();
        for (ci, chain) in plan.chains.iter().enumerate() {
            let Some(&index) = indices.get(&chain.source.path) else {
                notes.failures += 1;
                return outcomes;
            };
            outcomes[index] = Outcome::Skipped;
            if needs_review(chain) {
                let reason = chain
                    .risks
                    .first()
                    .cloned()
                    .unwrap_or_else(|| LocalizedMessage::new("planner.review_required"));
                reviews.push((index, chain.source.clone(), reason, None));
            } else if !chain.steps.is_empty() {
                selected.push(ci);
            } else {
                unmatched.push((
                    chain.source.clone(),
                    "_unmatched",
                    LocalizedMessage::new("history.unmatched"),
                ));
            }
        }
        let c = &mut self.config;
        if !selected.is_empty() {
            notes.history_changed = true;
            let execution = Executor::execute_auto_with_services(
                &fs,
                Some(self.services.as_ref()),
                &mut self.ledger,
                plan,
                selected.clone(),
                &mut NoCancellation,
            );
            let Ok(report) = execution else {
                notes.failures += 1;
                for ci in selected {
                    outcomes[indices[&plan.chains[ci].source.path]] = Outcome::Failed;
                }
                return outcomes;
            };
            c.scheduler
                .suppress_outputs(&mut c.engine, &report.results, Instant::now());
            notes.failures += report.cleanup_failures.len() + usize::from(report.uncertain);
            for ci in selected {
                if !report.attempted_chains.contains(&ci) {
                    continue;
                }
                let source = &plan.chains[ci].source;
                let index = indices[&source.path];
                c.scheduler.suppress_submission(&mut c.engine, source);
                let mut outcome = Outcome::Applied {
                    run_id: report.run_id,
                };
                for record in report
                    .results
                    .iter()
                    .filter(|r| r.chain_index as usize == ci)
                {
                    let key = match record.status {
                        ActionStatus::Conflict => "watch.execution_conflict",
                        ActionStatus::Stale => "watch.execution_stale",
                        ActionStatus::Succeeded | ActionStatus::Skipped => continue,
                        _ => {
                            outcome = Outcome::Failed;
                            continue;
                        }
                    };
                    reviews.push((
                        index,
                        source.clone(),
                        LocalizedMessage::new(key),
                        Some((report.run_id, record.chain_index, record.source.clone())),
                    ));
                    break;
                }
                notes.failures += usize::from(outcome == Outcome::Failed);
                outcomes[index] = if report.uncertain {
                    Outcome::Uncertain
                } else {
                    outcome
                };
            }
            if report.uncertain {
                reviews.retain(|(_, _, _, run)| run.is_some());
            }
        }
        reviews.sort_by_key(|(index, ..)| *index);
        for (index, snapshot, reason, run) in reviews {
            c.scheduler.suppress_submission(&mut c.engine, &snapshot);
            let source = PlanSource {
                snapshot,
                counter: Some(index as u64 + 1),
                ..Default::default()
            };
            let result = c.scheduler.review_explicit(
                now_ms(),
                id,
                &source,
                reason,
                run,
                ScheduleContext {
                    profiles: &c.catalog.profiles,
                    platform: &fs,
                    ledger: &mut self.ledger,
                    control: &mut NoCancellation,
                    services: Some(self.services.as_ref()),
                },
            );
            let outcome = notes.consume(result);
            if outcomes[index] != Outcome::Uncertain {
                outcomes[index] = outcome;
            }
        }
        // 修改点(Step 5 历史记录补全): 在独立观测 run 中记录未匹配规则的文件，确保不影响已执行 run 的撤销语义。
        if !unmatched.is_empty()
            && self
                .ledger
                .record_observations(id, now_ms(), &unmatched)
                .is_ok_and(|run| run.is_some())
        {
            notes.history_changed = true;
        }
        outcomes
    }
    pub fn paused(&self) -> bool {
        self.paused
    }
    // 修改点(P1 暂停态切换与 Notices 保真): 抽离仅切换引擎启停状态的共享方法，
    // 供 tick 与 set_paused 复用，避免 set_paused 同步运行 poll_and_schedule 吞掉 Notices。
    pub(crate) fn apply_pause_state(&mut self, paused: bool) -> Result<(), ()> {
        let c = &mut self.config;
        if paused != self.paused {
            if paused {
                c.engine.stop();
            } else if c.watching {
                if c.engine.start().is_err() {
                    return Err(());
                }
                c.engine.rescan(Instant::now());
            }
            self.paused = paused;
        }
        Ok(())
    }

    pub fn tick(&mut self, paused: bool, notes: &mut Notices) {
        if self.apply_pause_state(paused).is_err() {
            notes.failures += 1;
            return;
        }
        let c = &mut self.config;
        if paused || !c.watching {
            return;
        }
        let before_id = self.ledger.latest_record_id().unwrap_or(0);
        notes.consume(c.scheduler.poll_and_schedule(
            &mut c.engine,
            Instant::now(),
            now_ms(),
            ScheduleContext {
                profiles: &c.catalog.profiles,
                platform: &WindowsFs::for_organizing(),
                ledger: &mut self.ledger,
                control: &mut NoCancellation,
                services: Some(self.services.as_ref()),
            },
        ));
        let after_id = self.ledger.latest_record_id().unwrap_or(before_id);
        if after_id > before_id {
            notes.history_changed = true;
        }
    }
}

fn needs_review(chain: &hajimi_core::planner::PlanChain) -> bool {
    requires_approval(chain)
        || chain.steps.iter().any(|step| {
            step.conflict.is_some()
                || !matches!(step.status, StepStatus::Planned)
                || !hajimi_core::watcher::scheduler::auto_action_allowed(&step.action)
        })
}

fn requires_approval(chain: &hajimi_core::planner::PlanChain) -> bool {
    // 修改点(S6-04): 复用 hajimi_core::is_high_risk_step 单真源，自动覆盖 Upload / SendMail 等高危动作
    !chain.risks.is_empty() || chain.steps.iter().any(hajimi_core::is_high_risk_step)
}

fn preview_summary(id: &str, pending: &PendingDrop) -> DropPreview {
    use hajimi_core::planner::StepStatus::*;
    let rules = &pending.profile.rules;
    DropPreview {
        id: id.to_owned(),
        chains: pending
            .plan
            .chains
            .iter()
            .enumerate()
            .map(|(index, chain)| {
                let requires_high_risk_approval = requires_approval(chain);
                DropPreviewChain {
                    chain_index: index as u32,
                    source: chain.source.path.clone(),
                    source_size: Some(chain.source.size),
                    source_modified_ms: i64::try_from(chain.source.mtime_nanos / 1_000_000).ok(),
                    selected_by_default: !chain.steps.is_empty()
                        && chain.default_selected
                        && !requires_high_risk_approval,
                    requires_high_risk_approval,
                    risks: chain.risks.clone(),
                    matches: chain
                        .matches
                        .iter()
                        .map(|hit| {
                            let rule = &rules[hit.rule_index];
                            DropRuleMatch {
                                rule_id: rule.id.clone(),
                                name: rule.name.clone(),
                                reason: hit.reason.clone(),
                            }
                        })
                        .collect(),
                    steps: chain
                        .steps
                        .iter()
                        .map(|step| DropPreviewStep {
                            rule_id: rules[step.rule_index].id.clone(),
                            action: action_key(&step.action),
                            from: step.from.clone(),
                            to: step.to.clone(),
                            output: step.output.clone(),
                            status: match &step.status {
                                Planned => "planned",
                                Skipped => "skipped",
                                NotReached(_) => "not_reached",
                                Rejected(_) => "rejected",
                            }
                            .to_owned(),
                            conflict: step.conflict.is_some(),
                            conflict_policy: step.conflict.as_ref().map(|c| c.policy),
                            within_plan: step.conflict.as_ref().is_some_and(|c| c.within_plan),
                            reason: match &step.status {
                                Rejected(m) | NotReached(m) => Some(m.clone()),
                                _ => None,
                            },
                            warning_details: step.warnings.clone(),
                        })
                        .collect(),
                }
            })
            .collect(),
    }
}

fn action_status_key(status: ActionStatus) -> &'static str {
    match status {
        ActionStatus::Started => "started",
        ActionStatus::Succeeded => "succeeded",
        ActionStatus::Skipped => "skipped",
        ActionStatus::Stale => "stale",
        ActionStatus::Conflict => "conflict",
        ActionStatus::Failed => "failed",
        ActionStatus::Cancelled => "cancelled",
    }
}

fn observe(
    snapshot: SourceSnapshot,
    profile: &Profile,
    now: i64,
    index: usize,
) -> Option<PlanSource> {
    let meta = fs::symlink_metadata(&snapshot.path).ok()?;
    let hidden = meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0;
    let mut source = observe_source_with_platform(
        snapshot,
        &meta,
        profile,
        now,
        Some(hidden),
        &WindowsFs::for_organizing(),
        None,
    )
    .ok()?;
    source.counter = Some(index as u64 + 1);
    Some(source)
}

fn execution_result(
    id: &str,
    pending: &PendingDrop,
    selected: HashSet<usize>,
    execution: Result<
        hajimi_core::executor::ExecutionReport,
        hajimi_core::executor::ExecutionError,
    >,
    notes: &mut Notices,
) -> DropExecutionResult {
    let sources = pending
        .plan
        .chains
        .iter()
        .map(|chain| chain.source.path.clone())
        .collect::<Vec<_>>();
    let step_paths = pending
        .plan
        .chains
        .iter()
        .map(|chain| {
            chain
                .steps
                .iter()
                .map(|step| (step.from.clone(), step.to.clone()))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    match execution {
        Ok(report) => {
            notes.failures += report
                .results
                .iter()
                .filter(|event| {
                    !matches!(
                        event.status,
                        ActionStatus::Succeeded | ActionStatus::Skipped
                    )
                })
                .count()
                + report.cleanup_failures.len()
                + usize::from(report.uncertain);
            let chains = sources
                .iter()
                .enumerate()
                .map(|(chain_index, source)| {
                    let selected = selected.contains(&chain_index);
                    let records = report
                        .results
                        .iter()
                        .filter(|record| record.chain_index as usize == chain_index)
                        .collect::<Vec<_>>();
                    let steps = step_paths[chain_index]
                        .iter()
                        .enumerate()
                        .map(|(step_index, (from, to))| {
                            let record = records
                                .iter()
                                .find(|record| record.step_index as usize == step_index);
                            let (status, message) = match record {
                                Some(record) => (
                                    action_status_key(record.status).to_owned(),
                                    record.message.clone(),
                                ),
                                None if selected && report.uncertain => (
                                    "uncertain".to_owned(),
                                    LocalizedMessage::new("drop.outcome_uncertain"),
                                ),
                                None if selected => {
                                    ("not_run".to_owned(), LocalizedMessage::new("drop.not_run"))
                                }
                                None => (
                                    "skipped".to_owned(),
                                    LocalizedMessage::new("status.skipped"),
                                ),
                            };
                            DropExecutionStep {
                                from: from.clone(),
                                to: to.clone(),
                                status,
                                message,
                                committed: record.is_some_and(|r| r.committed),
                            }
                        })
                        .collect::<Vec<_>>();
                    let status = if !selected || steps.iter().all(|s| s.status == "skipped") {
                        "skipped".to_owned()
                    } else if report.uncertain && records.len() < step_paths[chain_index].len() {
                        "uncertain".to_owned()
                    } else {
                        steps
                            .iter()
                            .find(|step| !matches!(step.status.as_str(), "succeeded" | "skipped"))
                            .map_or_else(|| "succeeded".to_owned(), |step| step.status.clone())
                    };
                    DropExecutionChain {
                        chain_index: chain_index as u32,
                        source: source.clone(),
                        selected,
                        status,
                        steps,
                    }
                })
                .collect();
            DropExecutionResult {
                id: id.to_owned(),
                run_id: Some(report.run_id),
                uncertain: report.uncertain,
                cleanup_failures: report.cleanup_failures.len(),
                chains,
            }
        }
        Err(error) => {
            notes.failures += 1;
            DropExecutionResult {
                id: id.to_owned(),
                run_id: None,
                uncertain: true,
                cleanup_failures: 0,
                chains: sources
                    .iter()
                    .enumerate()
                    .map(|(chain_index, source)| {
                        let is_selected = selected.contains(&chain_index);
                        DropExecutionChain {
                            chain_index: chain_index as u32,
                            source: source.clone(),
                            selected: is_selected,
                            status: if is_selected { "uncertain" } else { "skipped" }.to_owned(),
                            steps: step_paths[chain_index]
                                .iter()
                                .map(|(from, to)| DropExecutionStep {
                                    from: from.clone(),
                                    to: to.clone(),
                                    status: if is_selected { "uncertain" } else { "skipped" }
                                        .to_owned(),
                                    message: if is_selected {
                                        error.message.clone()
                                    } else {
                                        LocalizedMessage::new("status.skipped")
                                    },
                                    committed: false,
                                })
                                .collect(),
                        }
                    })
                    .collect(),
            }
        }
    }
}

fn action_key(action: &ActionSpec) -> &'static str {
    match action {
        ActionSpec::Move { .. } => "action.move",
        ActionSpec::Copy { .. } => "action.copy",
        ActionSpec::Rename { .. } => "action.rename",
        ActionSpec::Delete {
            permanent: true, ..
        } => "action.delete_permanent",
        ActionSpec::Delete { .. } => "action.delete_trash",
        ActionSpec::Ignore { .. } => "action.ignore",
        ActionSpec::Compress { .. } => "action.compress",
        ActionSpec::Extract { .. } => "action.extract",
        ActionSpec::Encrypt { .. } => "action.encrypt",
        ActionSpec::Decrypt { .. } => "action.decrypt",
        ActionSpec::Split { .. } => "action.split",
        ActionSpec::Join { .. } => "action.join",
        ActionSpec::CreateShortcut { .. } => "action.create_shortcut",
        ActionSpec::CopyToClipboard { .. } => "action.copy_to_clipboard",
        ActionSpec::ChangeProperties { .. } => "action.change_properties",
        ActionSpec::Print { .. } => "action.print",
        ActionSpec::OpenWith { .. } => "action.open_with",
        ActionSpec::CreateList { .. } => "action.create_list",
        ActionSpec::CreatePlaylist { .. } => "action.create_playlist",
        ActionSpec::CreateGallery { .. } => "action.create_gallery",
        // 修改点(S6-04): 补齐桌面端动作本地化键映射（加密上传与加密邮件）
        ActionSpec::Upload { .. } => "action.upload",
        ActionSpec::SendMail { .. } => "action.send_mail",
        ActionSpec::Unknown(_) => "action.unsupported",
    }
}

#[cfg(test)]
mod tests;
