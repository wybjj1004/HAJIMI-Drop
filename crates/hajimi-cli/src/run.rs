use super::{Catalog, Failure, Result};
use hajimi_core::{
    discover_targets_fixed_point,
    executor::{Executor, M2Services},
    fs_ops::{CleanupFailure, FsPlatform, NoCancellation, NodeKind},
    ledger::{ActionStatus, Ledger},
    planner::{ExecutionPlan, PlanInput, Planner, SourceSnapshot, StepStatus},
    split_join::discover_join_parts,
    undo::Undo,
    watcher::{normalize_components, scheduler::observe_source_with_platform},
    ActionSpec, LocalizedMessage, Profile,
};
use hajimi_ipc::{windows_pipe::Pipe, Error, Outcome, Request, Response, WirePath};
use hajimi_platform::{vault_paths, windows_fs::WindowsFs, WindowsM2Services};
use serde_json::json;
use std::{
    fs,
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

fn now_ms() -> Result<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|t| t.as_millis() as i64)
        .map_err(|_| Failure::failed("cli.clock"))
}

fn history(config: &Path) -> Result<PathBuf> {
    if hajimi_platform::is_unsafe_external_path(config) {
        return Err(Failure::invalid("cli.read_failed").at(config));
    }
    config
        .to_str()
        .ok_or_else(|| Failure::invalid("cli.path_encoding"))?;
    let abs =
        std::path::absolute(config).map_err(|_| Failure::invalid("cli.read_failed").at(config))?;
    Ok(abs.with_file_name("history.sqlite"))
}

// 修改点(P1 CLI 安全边界): 打开 SQLite 前校验父目录及 history.sqlite{-wal,-shm,-journal} 均非 UNC/设备/重解析点。
fn validate_local_ledger_paths(platform: &WindowsFs, db: &Path) -> Result<()> {
    if hajimi_platform::is_unsafe_external_path(db) {
        return Err(Failure::invalid("cli.read_failed").at(db));
    }
    if let Some(parent) = db.parent() {
        let meta = platform
            .inspect(parent)
            .map_err(|_| Failure::invalid("cli.read_failed").at(parent))?;
        if meta.kind != NodeKind::Directory {
            return Err(Failure::invalid("cli.read_failed").at(parent));
        }
    }
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut sidecar = db.as_os_str().to_owned();
        sidecar.push(suffix);
        let p = PathBuf::from(sidecar);
        match platform.inspect(&p) {
            Ok(meta) if meta.kind == NodeKind::File => {}
            Ok(_) => return Err(Failure::invalid("cli.read_failed").at(&p)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(Failure::invalid("cli.read_failed").at(&p)),
        }
    }
    Ok(())
}

// The CLI can be run from a portable distribution with a completely unrelated
// --config. Neither location may silently opt the other back into Windows.
struct VaultRoots {
    roots: [PathBuf; 2],
    required: bool,
}

impl VaultRoots {
    fn new(config: &Path) -> Result<Self> {
        let exe = std::env::current_exe().map_err(|_| Failure::failed("cli.read_failed"))?;
        let parent = config
            .parent()
            .ok_or_else(|| Failure::invalid("cli.read_failed"))?;
        let roots = [parent.to_owned(), exe.with_file_name("data")];
        let required = roots
            .iter()
            .any(|root| vault_paths::has_evidence(root).unwrap_or(true));
        Ok(Self { roots, required })
    }

    fn require_system(&self) -> std::result::Result<(), LocalizedMessage> {
        if self.required
            || self
                .roots
                .iter()
                .any(|root| vault_paths::has_evidence(root).unwrap_or(true))
        {
            return Err(LocalizedMessage::new("cli.vault_requires_desktop"));
        }
        Ok(())
    }

    fn overlaps(&self, path: &Path) -> bool {
        if vault_paths::is_reserved_name(path) {
            return true;
        }
        let parts = normalize_components(path);
        self.roots.iter().any(|root| {
            vault_paths::RESERVED.iter().any(|name| {
                let reserved = normalize_components(&root.join(name));
                reserved.starts_with(&parts) || parts.starts_with(&reserved)
            })
        })
    }
}

fn protect_app_files(
    plan: &ExecutionPlan,
    platform: &WindowsFs,
    config: &Path,
    db: &Path,
    vaults: &VaultRoots,
) -> Result<()> {
    let abs_config = std::path::absolute(config).unwrap_or_else(|_| config.to_path_buf());
    let mut reserved = vec![normalize_components(&abs_config), normalize_components(db)];
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = db.as_os_str().to_owned();
        sidecar.push(suffix);
        reserved.push(normalize_components(Path::new(&sidecar)));
    }
    // 修改点(P1 CLI 离线文件保护): 同步保护与 --config 同级的全部桌面应用配置及 profile-*.json 槽位文件。
    if let Some(dir) = abs_config.parent() {
        for sibling in [
            "profile.json",
            "profiles.json",
            "watches.json",
            "floating.json",
            "startup.json",
            "language.txt",
            "portable.flag",
        ] {
            reserved.push(normalize_components(&dir.join(sibling)));
        }
        if let Ok(entries) = platform.children(dir) {
            for entry in entries {
                let is_profile_slot = entry
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.to_ascii_lowercase())
                    .is_some_and(|n| n.starts_with("profile-") && n.ends_with(".json"));
                if is_profile_slot {
                    reserved.push(normalize_components(&entry));
                }
            }
        }
    }
    let check_path = |path: &Path| -> Result<()> {
        let parts = normalize_components(path);
        if vaults.overlaps(path)
            || reserved
                .iter()
                .any(|p| p.starts_with(&parts) || parts.starts_with(p))
        {
            return Err(Failure::failed("cli.reserved_path"));
        }
        Ok(())
    };
    for path in plan.consumed_paths() {
        check_path(Path::new(path))?;
    }
    let has_verified_join_inputs = !plan.extra_consumed_paths().is_empty();
    for c in &plan.chains {
        for step in &c.steps {
            for target in step.target_paths() {
                check_path(Path::new(target))?;
            }
            // Blocked previews (e.g. Join { delete_parts: true }) bypass build_verified;
            // still inspect discovered Join parts & manifest so reserved app files are blocked.
            if !has_verified_join_inputs
                && matches!(step.action, ActionSpec::Join { .. })
                && matches!(step.status, StepStatus::Planned)
            {
                if let Ok(discovered) = discover_join_parts(platform, Path::new(&step.from)) {
                    for part_path in discovered
                        .part_paths
                        .iter()
                        .chain(discovered.manifest_path.iter())
                    {
                        check_path(part_path)?;
                    }
                }
            }
        }
    }
    Ok(())
}

fn resolve_pipe() -> Result<Pipe> {
    #[cfg(any(debug_assertions, feature = "probe-pipe"))]
    if let Some(name) = std::env::var_os("HAJIMI_DROP_PIPE") {
        let leaf = name
            .to_str()
            .ok_or_else(|| Failure::invalid("ipc.malformed"))?;
        return Pipe::named(leaf).map_err(|e| Failure::invalid(e.key()));
    }
    Ok(Pipe::default())
}

/// None is exclusively the initial ERROR_FILE_NOT_FOUND from S3-04.
fn delegate(
    config: &Path,
    profile: &Profile,
    paths: &[PathBuf],
    require_vault: bool,
) -> Result<Option<Vec<Outcome>>> {
    let pipe = resolve_pipe()?;
    let config = WirePath::from_path(config);
    let profile_id = profile.id.clone();
    let paths = paths.iter().map(|p| WirePath::from_path(p)).collect();
    let request = if require_vault {
        Request::RunVaultPaths {
            config,
            profile_id,
            paths,
        }
    } else {
        Request::RunPaths {
            config,
            profile_id,
            paths,
        }
    };
    match pipe.call_with_timeouts(
        &request,
        Pipe::DEFAULT_CONNECT_TIMEOUT,
        Pipe::DEFAULT_EXECUTION_TIMEOUT,
    ) {
        Err(Error::ServerUnavailable) => Ok(None),
        Err(Error::OutcomeUnknown)
        | Ok(
            Response::Pong {}
            | Response::Status { .. }
            | Response::Reloaded {}
            | Response::DropAccepted { .. },
        ) => Err(Failure(
            3,
            LocalizedMessage::new(Error::OutcomeUnknown.key()),
        )),
        Err(error) => Err(Failure::failed(error.key())),
        Ok(Response::Rejected { reason }) => Err(Failure::failed(reason.key())),
        Ok(Response::RunPaths { outcomes }) => Ok(Some(outcomes)),
    }
}

pub fn organize(
    ui: &Catalog,
    config: &Path,
    profile: Profile,
    paths: &[PathBuf],
    apply: bool,
) -> Result<()> {
    let vaults = VaultRoots::new(config)?;
    if paths.iter().any(|p| vaults.overlaps(p)) {
        return Err(Failure::failed("cli.reserved_path"));
    }
    if apply {
        if let Some(outcomes) = delegate(config, &profile, paths, vaults.required)? {
            if outcomes.len() != paths.len() {
                return Err(Failure(
                    3,
                    LocalizedMessage::new(Error::OutcomeUnknown.key()),
                ));
            }
            let mut complete = true;
            for (index, (path, outcome)) in paths.iter().zip(&outcomes).enumerate() {
                let key = match outcome {
                    Outcome::Applied { .. } => "status.success",
                    Outcome::NeedsReview => "cli.needs_review",
                    Outcome::Skipped => "status.skipped",
                    Outcome::Failed => "status.failed",
                    Outcome::Uncertain => Error::OutcomeUnknown.key(),
                };
                complete &= matches!(outcome, Outcome::Applied { .. });
                println!(
                    "{}",
                    json!({"index":index,"path":path.to_str(),"outcome":outcome,"message":ui.label(key)})
                );
            }
            if outcomes.contains(&Outcome::Uncertain) {
                return Err(Failure(
                    3,
                    LocalizedMessage::new(Error::OutcomeUnknown.key()),
                ));
            }
            return finish(complete);
        }
    }

    let db = history(config)?;
    let platform = WindowsFs::new();
    let time = now_ms()?;
    let mut sources = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let text = path
            .to_str()
            .ok_or_else(|| Failure::invalid("cli.path_encoding"))?;
        let unavailable = || Failure::failed("cli.source_unavailable").at(path);
        let info = platform.inspect(path).map_err(|_| unavailable())?;
        let snapshot = SourceSnapshot {
            path: text.replace('\\', "/"),
            size: info.size,
            mtime_nanos: info
                .modified
                .duration_since(UNIX_EPOCH)
                .map_err(|_| unavailable())?
                .as_nanos() as i128,
            is_dir: info.kind == NodeKind::Directory,
        };
        let metadata = fs::symlink_metadata(path).map_err(|_| unavailable())?;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        let hidden = metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0;
        let mut source = observe_source_with_platform(
            snapshot,
            &metadata,
            &profile,
            time,
            Some(hidden),
            &platform,
            None,
        )
        .map_err(|m| Failure(1, m))?;
        source.counter = Some(index as u64 + 1);
        sources.push(source);
    }
    let mut input = PlanInput {
        profile,
        sources,
        existing: Vec::new(),
    };
    let preview = discover(&mut input, &platform)?;
    // Reject a reserved target before verification opens it. The verified
    // plan is checked again below for dynamically discovered Join inputs.
    if preview
        .chains
        .iter()
        .flat_map(|c| &c.steps)
        .flat_map(|s| s.target_paths())
        .any(|p| vaults.overlaps(Path::new(p)))
    {
        return Err(Failure::failed("cli.reserved_path"));
    }
    let platform = WindowsFs::for_organizing();
    let plan = if blocked(&preview) {
        // Rejections can name the source itself. Report them without authorizing them.
        preview
    } else {
        Planner::build_verified(&input, &platform).map_err(|e| {
            ui.preview(&input.profile, &preview, "cli.unverified");
            Failure(1, e.message)
        })?
    };
    ui.preview(
        &input.profile,
        &plan,
        if apply { "cli.offline" } else { "cli.preview" },
    );
    protect_app_files(&plan, &platform, config, &db, &vaults)?;
    if !apply {
        return Ok(());
    }
    execute(ui, &platform, &plan, &db, &vaults)
}

fn execute(
    ui: &Catalog,
    platform: &WindowsFs,
    plan: &ExecutionPlan,
    db: &Path,
    vaults: &VaultRoots,
) -> Result<()> {
    if blocked(plan) {
        return Err(Failure::failed("planner.review_required"));
    }
    let selected: Vec<_> = plan
        .chains
        .iter()
        .enumerate()
        .filter_map(|(i, c)| (!c.steps.is_empty()).then_some(i))
        .collect();
    if selected.is_empty() {
        return Err(Failure::failed("cli.no_match"));
    }
    let all_matched = selected.len() == plan.chains.len();
    // Preflight the actual executable batch, not the entire profile. Do this
    // before opening SQLite or running any prefix of a credential chain.
    if vault_paths::needs_credentials(plan) {
        vaults.require_system().map_err(|e| Failure(1, e))?;
    }
    validate_local_ledger_paths(platform, db)?;
    let mut ledger = Ledger::open(db)?;
    let services = WindowsM2Services::with_secret_reader(|id| {
        vaults.require_system()?;
        M2Services::get_secret(&WindowsM2Services::new(), id)
    });
    let report = Executor::execute_auto_with_services(
        platform,
        Some(&services as &dyn M2Services),
        &mut ledger,
        plan,
        selected,
        &mut NoCancellation,
    )
    .map_err(|e| Failure(1, e.message))?;
    for r in &report.results {
        let label = match r.status {
            ActionStatus::Succeeded if report.uncertain => ui.message(&uncertain(report.run_id).1),
            ActionStatus::Succeeded => ui.label("status.success"),
            ActionStatus::Skipped => ui.label("status.skipped"),
            ActionStatus::Stale => ui.label("status.stale"),
            ActionStatus::Conflict => ui.label("status.conflict"),
            ActionStatus::Cancelled => ui.label("status.cancelled"),
            ActionStatus::Failed => ui.label("status.failed"),
            ActionStatus::Started => ui.label("cli.started"),
        };
        println!(
            "{}",
            json!({
                "run_id":report.run_id, "chain":r.chain_index, "step":r.step_index,
                "rule_id":r.rule_id, "from":r.source.path, "to":r.target,
                "status":r.status, "committed":r.committed, "label":label, "uncertain":report.uncertain,
                "message":ui.message(&r.message)
            })
        );
    }
    report_cleanup(ui, &report.cleanup_failures);
    if report.uncertain {
        return Err(uncertain(report.run_id));
    }
    finish(
        all_matched
            && report.cleanup_failures.is_empty()
            && report
                .results
                .iter()
                .all(|r| r.status == ActionStatus::Succeeded),
    )
}

fn report_cleanup(ui: &Catalog, failures: &[CleanupFailure]) {
    for failure in failures {
        eprintln!(
            "{}",
            json!({"message":ui.label("cli.cleanup_failed"),"path":failure.path.to_str(),"kind":format!("{:?}",failure.kind)})
        );
    }
}

fn blocked(plan: &ExecutionPlan) -> bool {
    plan.chains.iter().any(|c| {
        !c.default_selected
            || !c.risks.is_empty()
            || c.steps
                .iter()
                .any(|s| s.conflict.is_some() || s.status != StepStatus::Planned)
    })
}

// A RenameNew suffix or a later rule can expose a new leaf. Discover occupied
// leaves before freezing via the shared bounded fixed-point helper, never retrying a failed freeze.
fn discover(input: &mut PlanInput, platform: &WindowsFs) -> Result<ExecutionPlan> {
    discover_targets_fixed_point(input, platform).map_err(|e| {
        if e.message.key == "watch.namespace_unavailable" {
            Failure(1, e.message)
        } else {
            e.into()
        }
    })
}

fn uncertain(id: i64) -> Failure {
    let mut message = LocalizedMessage::new("cli.uncertain");
    message.params.insert("run_id".into(), id.into());
    Failure(3, message)
}
fn finish(complete: bool) -> Result<()> {
    if complete {
        Ok(())
    } else {
        Err(Failure::failed("cli.incomplete"))
    }
}

pub fn undo(ui: &Catalog, config: &Path, id: i64) -> Result<()> {
    // Rules may have changed since execution. Bind only the profile identity.
    let profile = Profile::from_json(super::read(config)?.trim_start_matches('\u{feff}'))?;
    let path = history(config)?;
    let platform = WindowsFs::for_organizing();
    validate_local_ledger_paths(&platform, &path)?;
    match platform.inspect(&path) {
        Ok(meta) if meta.kind == NodeKind::File => {}
        Ok(_) | Err(_) => return Err(Failure::failed("undo.record_missing")),
    }
    let mut ledger = Ledger::open(path)?;
    let run = ledger
        .run(id)?
        .ok_or_else(|| Failure::failed("undo.record_missing"))?;
    if run.profile_id != profile.id {
        return Err(Failure::failed("cli.run_mismatch"));
    }
    let time = now_ms()?;
    let report = Undo::run(
        &platform,
        &mut ledger,
        id,
        time,
        time + 86_400_000,
        &mut NoCancellation,
    )?;
    for r in &report.results {
        println!(
            "{}",
            json!({"run_id":id,"record_id":r.execution_record_id,"status":r.status,"uncertain":report.uncertain,"message":ui.message(&r.message)})
        );
    }
    report_cleanup(ui, &report.cleanup_failures);
    if report.uncertain {
        return Err(uncertain(id));
    }
    finish(
        !report.results.is_empty()
            && report.cleanup_failures.is_empty()
            && report
                .results
                .iter()
                .all(|r| r.status == ActionStatus::Succeeded),
    )
}
