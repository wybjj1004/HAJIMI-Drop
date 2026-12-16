use hajimi_core::fs_ops::{
    BoundFile, Entry, FsPlatform, Manifest, NoCancellation, NodeKind, NodeMetadata,
};
use hajimi_core::ledger::{ActionStatus, HistoryQuery, Ledger};
use hajimi_core::model::{
    ActionSpec, Condition, ConflictPolicy, ContinueWith, FileAttribute, FilterMode, MonitorMode,
    OnError, Profile, Rule, TargetKind,
};
use hajimi_core::watcher::{
    ReadyFile, ScheduleContext, WatchConfig, WatchEngine, WatchFolder, WatchRouter, WatchScheduler,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "hajimi_s3_03_{name}_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_nanos()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct TestFs {
    receipts: RefCell<HashMap<PathBuf, Manifest>>,
    inject_conflict_after_first_rename: Option<PathBuf>,
    stale_first_binding: Cell<bool>,
    rename_count: Cell<usize>,
    open_read_count: Cell<usize>,
    hidden_override: Option<bool>,
}

impl FsPlatform for TestFs {
    fn same_volume(&self, _: &Path, _: &Path) -> io::Result<bool> {
        Ok(true)
    }

    fn bind_ancestors(&self, _: &[(PathBuf, Vec<u8>)]) -> io::Result<Box<dyn std::any::Any>> {
        if self.stale_first_binding.replace(false) {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(Box::new(()))
    }

    fn take_publish_receipt(&self, target: &Path) -> Option<Manifest> {
        self.receipts.borrow_mut().remove(target)
    }

    fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
        let meta = fs::symlink_metadata(path)?;
        Ok(NodeMetadata {
            identity: path.to_string_lossy().as_bytes().to_vec(),
            kind: if meta.is_file() {
                NodeKind::File
            } else if meta.is_dir() {
                NodeKind::Directory
            } else {
                NodeKind::Unsupported
            },
            size: meta.len(),
            modified: meta.modified()?,
            hidden: self.hidden_override,
        })
    }

    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect()
    }

    fn open_read(&self, path: &Path, _: &NodeMetadata) -> io::Result<BoundFile> {
        self.open_read_count.set(self.open_read_count.get() + 1);
        File::open(path).map(Into::into)
    }

    fn create_file(&self, path: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        Ok((File::create_new(path)?.into(), self.inspect(path)?))
    }

    fn create_dir(&self, _: &Path) -> io::Result<NodeMetadata> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn rename_noreplace(&self, from: &Path, to: &Path, expected: &Manifest) -> io::Result<()> {
        if fs::symlink_metadata(to).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(from, to)?;
        let mut receipt = expected.clone();
        if let Some(root) = receipt.entries.get_mut(Path::new("")) {
            root.metadata = self.inspect(to)?;
        }
        self.receipts.borrow_mut().insert(to.to_path_buf(), receipt);
        let rename_count = self.rename_count.get() + 1;
        self.rename_count.set(rename_count);
        if rename_count == 1 {
            if let Some(conflict) = &self.inject_conflict_after_first_rename {
                fs::write(conflict, b"created after preview")?;
            }
        }
        Ok(())
    }

    fn remove_file_checked(&self, _: &Path, _: &Entry) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn remove_source_file_checked(
        &self,
        _: &Path,
        _: &Entry,
        _: &Path,
        _: &Entry,
    ) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn set_directory_modified(&self, _: &Path, _: &NodeMetadata, _: SystemTime) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn remove_empty_dir_checked(&self, _: &Path, _: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

fn ready(path: &Path, mode: MonitorMode) -> io::Result<ReadyFile> {
    let metadata = fs::metadata(path)?;
    Ok(ReadyFile {
        path: path.to_path_buf(),
        folder_id: "inbox".into(),
        profile_id: "profile-inbox".into(),
        mode,
        size: metadata.len(),
        mtime_nanos: metadata
            .modified()?
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos() as i128,
    })
}

fn rule(actions: Vec<ActionSpec>) -> Rule {
    Rule {
        id: "rule-inbox".into(),
        name: "Inbox".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![],
        actions,
        continue_matching: false,
    }
}

fn profile(actions: Vec<ActionSpec>) -> HashMap<String, Profile> {
    let mut profile = Profile::new("profile-inbox", "Inbox");
    profile.rules.push(rule(actions));
    HashMap::from([(profile.id.clone(), profile)])
}

fn open_ledger(dir: &TempDir) -> Result<Ledger, Box<dyn std::error::Error>> {
    Ok(Ledger::open(dir.path().join("history.sqlite"))?)
}

fn run_and_action_counts(dir: &TempDir) -> rusqlite::Result<(i64, i64)> {
    let connection = rusqlite::Connection::open(dir.path().join("history.sqlite"))?;
    Ok((
        connection.query_row("SELECT count(*) FROM runs", [], |row| row.get(0))?,
        connection.query_row("SELECT count(*) FROM action_records", [], |row| row.get(0))?,
    ))
}

fn scheduler(dir: &TempDir, mode: MonitorMode) -> WatchScheduler {
    WatchScheduler::new(WatchRouter::new(vec![WatchFolder {
        id: "inbox".into(),
        path: dir.path().to_path_buf(),
        profile_id: "profile-inbox".into(),
        mode,
        recursive: false,
    }]))
}

#[test]
fn poll_output_is_scheduled_and_self_moves_are_suppressed() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = TempDir::new("poll-integration")?;
    let source = dir.path().join("ordinary.txt");
    let processed = dir.path().join("processed");
    fs::create_dir_all(&processed)?;
    let target = processed.join("ordinary.txt");
    fs::write(&source, b"content")?;
    let router = WatchRouter::new(vec![WatchFolder {
        id: "inbox".into(),
        path: dir.path().to_path_buf(),
        profile_id: "profile-inbox".into(),
        mode: MonitorMode::Auto,
        recursive: true,
    }]);
    let mut engine = WatchEngine::new(
        router.clone(),
        WatchConfig {
            debounce_window: std::time::Duration::ZERO,
            stability_window: std::time::Duration::ZERO,
            rescan_interval: std::time::Duration::from_secs(3600),
            self_move_ttl: std::time::Duration::from_secs(5),
        },
        |_: &Path| true,
    )?;
    let now = std::time::Instant::now();
    engine.push_event(source, now);
    let mut scheduler = WatchScheduler::new(router);
    let mut ledger = open_ledger(&dir)?;
    let profiles = profile(vec![ActionSpec::Move {
        destination: target.to_string_lossy().replace('\\', "/"),
        conflict_policy: ConflictPolicy::Skip,
        on_error: OnError::Stop,
    }]);
    let platform = TestFs::default();
    let mut control = NoCancellation;
    let events = scheduler.poll_and_schedule(
        &mut engine,
        now + std::time::Duration::from_millis(1),
        100,
        ScheduleContext {
            profiles: &profiles,
            platform: &platform,
            ledger: &mut ledger,
            control: &mut control,
        },
    )?;
    assert!(events.iter().any(|event| matches!(
        event,
        hajimi_core::watcher::SchedulerEvent::AutoExecuted { .. }
    )));
    assert!(target.exists());
    assert!(events.iter().any(|event| matches!(
        event,
        hajimi_core::watcher::SchedulerEvent::AutoExecuted {
            self_move_targets,
            ..
        } if self_move_targets.as_slice() == std::slice::from_ref(&target)
    )));
    engine.push_event(target, now + std::time::Duration::from_millis(2));
    let ready = engine.poll(now + std::time::Duration::from_millis(3), Some(&ledger))?;
    assert!(
        ready.is_empty(),
        "the executor's output must not re-enter Auto"
    );
    Ok(())
}

#[test]
fn auto_queues_deceptive_executable_and_review_survives_restart(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("high-risk")?;
    let source = dir.path().join("invoice.pdf.exe");
    fs::write(&source, b"not really an executable")?;
    let platform = TestFs::default();
    let mut ledger = open_ledger(&dir)?;
    let mut scheduler = scheduler(&dir, MonitorMode::Auto);
    let profiles = profile(vec![ActionSpec::Ignore {
        on_error: OnError::Stop,
    }]);
    let mut control = NoCancellation;

    let events = scheduler.schedule(
        100,
        &[ready(&source, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profiles,
            platform: &platform,
            ledger: &mut ledger,
            control: &mut control,
        },
    )?;

    let review_id = events
        .iter()
        .find_map(|event| event.review_id())
        .ok_or("expected review notification")?;
    let pending = ledger.pending_reviews(10, 0)?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, review_id);
    assert_eq!(pending[0].data.reason.key, "risk.deceptive_executable");
    let notification = events
        .iter()
        .find(|event| event.review_id() == Some(review_id))
        .ok_or("review event missing")?;
    let notification = serde_json::to_value(notification)?;
    assert_eq!(notification["type"], "review_queued");
    assert_eq!(notification["folder_id"], "inbox");
    assert_eq!(notification["reason"]["key"], "risk.deceptive_executable");

    drop(ledger);
    let reopened = open_ledger(&dir)?;
    assert_eq!(reopened.pending_reviews(10, 0)?.len(), 1);
    let proof = reopened.review_authority(review_id)?;
    assert_eq!(proof.profile(), &profiles["profile-inbox"]);
    Ok(())
}

#[test]
fn review_mode_always_queues_and_paused_has_zero_ledger_side_effects(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("modes")?;
    let source = dir.path().join("ordinary.txt");
    fs::write(&source, b"content")?;
    let platform = TestFs::default();
    let mut ledger = open_ledger(&dir)?;
    let profiles = profile(vec![ActionSpec::Ignore {
        on_error: OnError::Stop,
    }]);
    let review_profiles = HashMap::new();
    let mut control = NoCancellation;
    let mut scheduler = scheduler(&dir, MonitorMode::Review);

    let review = scheduler.schedule(
        100,
        &[ready(&source, MonitorMode::Review)?],
        ScheduleContext {
            profiles: &review_profiles,
            platform: &platform,
            ledger: &mut ledger,
            control: &mut control,
        },
    )?;
    assert_eq!(ledger.pending_reviews(10, 0)?.len(), 1);
    assert!(review.iter().any(|event| event.review_id().is_some()));

    let pending_before = ledger.pending_reviews(10, 0)?;
    let counts_before = run_and_action_counts(&dir)?;
    let paused = ReadyFile {
        mode: MonitorMode::Paused,
        profile_id: "missing-profile-must-not-be-looked-up".into(),
        ..ready(&source, MonitorMode::Paused)?
    };
    let events = scheduler.schedule(
        200,
        &[paused],
        ScheduleContext {
            profiles: &profiles,
            platform: &platform,
            ledger: &mut ledger,
            control: &mut control,
        },
    )?;
    assert!(events.is_empty());
    assert_eq!(ledger.pending_reviews(10, 0)?, pending_before);
    assert_eq!(run_and_action_counts(&dir)?, counts_before);
    Ok(())
}

#[test]
fn permanent_delete_and_unknown_script_actions_fail_closed_to_review(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("high-risk-actions")?;
    let source = dir.path().join("important.txt");
    fs::write(&source, b"keep")?;
    let mut scheduler = scheduler(&dir, MonitorMode::Auto);
    let mut ledger = open_ledger(&dir)?;
    let delete_profile = profile(vec![ActionSpec::Delete {
        permanent: true,
        on_error: OnError::Stop,
    }]);
    let mut control = NoCancellation;
    let delete_events = scheduler.schedule(
        100,
        &[ready(&source, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &delete_profile,
            platform: &TestFs::default(),
            ledger: &mut ledger,
            control: &mut control,
        },
    )?;
    assert!(source.exists(), "permanent delete must not run in Auto");
    assert!(delete_events
        .iter()
        .any(|event| event.review_id().is_some()));

    let unknown_script: ActionSpec = serde_json::from_value(serde_json::json!({
        "type": "run_script",
        "path": "future-script-action"
    }))?;
    let script_profile = profile(vec![unknown_script]);
    let script_events = scheduler.schedule(
        200,
        &[ready(&source, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &script_profile,
            platform: &TestFs::default(),
            ledger: &mut ledger,
            control: &mut control,
        },
    )?;
    assert!(script_events
        .iter()
        .any(|event| event.review_id().is_some()));
    drop(ledger);
    let ledger = open_ledger(&dir)?;
    let pending = ledger.pending_reviews(10, 0)?;
    assert_eq!(pending.len(), 2);
    assert_eq!(delete_events[0].review_id(), Some(pending[0].id));
    assert_eq!(pending[0].data.reason.key, "risk.permanent_delete");
    assert_eq!(script_events[0].review_id(), Some(pending[1].id));
    assert_eq!(pending[1].data.reason.key, "action.unsupported");
    assert_eq!(pending[1].data.reason.params["action_type"], "run_script");
    Ok(())
}

#[test]
fn missing_hidden_observation_cannot_fall_through_to_a_move(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("hidden")?;
    let source = dir.path().join("ordinary.txt");
    let target = dir.path().join("fallback.txt");
    fs::write(&source, b"keep")?;
    let mut profiles = profile(vec![ActionSpec::Move {
        destination: target.to_string_lossy().replace('\\', "/"),
        conflict_policy: ConflictPolicy::Skip,
        on_error: OnError::Stop,
    }]);
    let mut hidden = rule(vec![ActionSpec::Ignore {
        on_error: OnError::Stop,
    }]);
    hidden.id = "hidden".into();
    hidden.conditions.push(Condition::Attribute {
        attribute: FileAttribute::Hidden,
        value: true,
    });
    profiles
        .get_mut("profile-inbox")
        .ok_or("missing fixture")?
        .rules
        .insert(0, hidden);
    let mut ledger = open_ledger(&dir)?;
    let events = scheduler(&dir, MonitorMode::Auto).schedule(
        100,
        &[ready(&source, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profiles,
            platform: &TestFs::default(),
            ledger: &mut ledger,
            control: &mut NoCancellation,
        },
    )?;
    assert!(source.exists() && !target.exists());
    assert_eq!(run_and_action_counts(&dir)?, (1, 0));
    let pending = ledger.pending_reviews(10, 0)?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].data.reason.key, "watch.hidden_unavailable");
    assert_eq!(events[0].review_id(), Some(pending[0].id));
    Ok(())
}

#[test]
fn mixed_batch_reports_each_error_and_keeps_events_on_both_sides(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("mixed")?;
    let mut batch = Vec::new();
    for name in ["first.txt", "bad.txt", "missing.txt", "last.pdf.exe"] {
        let path = dir.path().join(name);
        fs::write(&path, b"content")?;
        batch.push(ready(&path, MonitorMode::Auto)?);
    }
    batch[1].folder_id = "wrong".into();
    batch[2].profile_id = "wrong".into();
    let target = dir.path().join("moved.txt");
    let profiles = profile(vec![ActionSpec::Move {
        destination: target.to_string_lossy().replace('\\', "/"),
        conflict_policy: ConflictPolicy::Skip,
        on_error: OnError::Stop,
    }]);
    let mut ledger = open_ledger(&dir)?;
    let error = scheduler(&dir, MonitorMode::Auto)
        .schedule(
            100,
            &batch,
            ScheduleContext {
                profiles: &profiles,
                platform: &TestFs::default(),
                ledger: &mut ledger,
                control: &mut NoCancellation,
            },
        )
        .err()
        .ok_or("invalid bindings must be visible")?;
    assert_eq!(error.message.key, "watch.folder_mismatch");
    assert!(target.exists() && !batch[0].path.exists());
    let pending = ledger.pending_reviews(10, 0)?;
    assert_eq!(pending.len(), 1, "later independent file must be scheduled");
    assert_eq!(pending[0].data.reason.key, "risk.deceptive_executable");
    assert_eq!(run_and_action_counts(&dir)?, (2, 2));
    assert_eq!(error.failures.len(), 2);
    for (failure, file) in error.failures.iter().zip(&batch[1..3]) {
        assert_eq!(failure.path, file.path);
        assert_eq!(failure.message.key, "watch.folder_mismatch");
        assert_eq!(failure.message.params["folder_id"], file.folder_id);
    }
    assert_eq!(error.events.len(), 2);
    assert!(
        matches!(&error.events[0], hajimi_core::watcher::SchedulerEvent::AutoExecuted {
        self_move_targets, ..
    } if self_move_targets == &[target])
    );
    assert_eq!(error.events[1].review_id(), Some(pending[0].id));
    Ok(())
}

fn fail_run_summary(dir: &TempDir) -> rusqlite::Result<()> {
    rusqlite::Connection::open(dir.path().join("history.sqlite"))?.execute_batch(
        "CREATE TRIGGER fail_finish BEFORE UPDATE ON runs
         BEGIN SELECT RAISE(ABORT, 'finish failed'); END;",
    )
}

#[test]
fn review_commit_still_emits_an_event_if_run_finalization_fails(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("review-finish")?;
    let source = dir.path().join("review.txt");
    fs::write(&source, b"keep")?;
    let mut ledger = open_ledger(&dir)?;
    fail_run_summary(&dir)?;
    let error = scheduler(&dir, MonitorMode::Review)
        .schedule(
            100,
            &[ready(&source, MonitorMode::Review)?],
            ScheduleContext {
                profiles: &HashMap::new(),
                platform: &TestFs::default(),
                ledger: &mut ledger,
                control: &mut NoCancellation,
            },
        )
        .err()
        .ok_or("ledger failure must be visible")?;
    assert_eq!(error.kind, hajimi_core::watcher::SchedulerErrorKind::Ledger);
    assert_eq!(error.failures[0].path, source);
    let pending = ledger.pending_reviews(10, 0)?;
    assert_eq!(pending.len(), 1);
    assert_eq!(error.events.len(), 1);
    assert_eq!(error.events[0].review_id(), Some(pending[0].id));
    Ok(())
}

#[test]
fn uncertain_run_summary_does_not_hide_a_stale_review_or_retry_the_chain(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("auto-finish")?;
    let source = dir.path().join("auto.txt");
    fs::write(&source, b"keep")?;
    let mut ledger = open_ledger(&dir)?;
    fail_run_summary(&dir)?;
    let error = scheduler(&dir, MonitorMode::Auto)
        .schedule(
            100,
            &[ready(&source, MonitorMode::Auto)?],
            ScheduleContext {
                profiles: &profile(vec![ActionSpec::Ignore {
                    on_error: OnError::Skip,
                }]),
                platform: &TestFs {
                    stale_first_binding: Cell::new(true),
                    ..Default::default()
                },
                ledger: &mut ledger,
                control: &mut NoCancellation,
            },
        )
        .err()
        .ok_or("uncertain run must be visible")?;
    assert_eq!(error.message.key, "watch.execution_uncertain");
    assert_eq!(run_and_action_counts(&dir)?, (1, 2));
    let pending = ledger.pending_reviews(10, 0)?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].data.reason.key, "watch.execution_stale");
    assert!(error
        .events
        .iter()
        .any(|e| e.review_id() == Some(pending[0].id)));
    Ok(())
}

#[test]
fn mismatched_ready_file_is_rejected_before_any_ledger_write(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("misrouted-ready")?;
    let source = dir.path().join("ordinary.txt");
    fs::write(&source, b"content")?;
    let mut mismatched = ready(&source, MonitorMode::Auto)?;
    mismatched.folder_id = "other-folder".into();
    let mut ledger = open_ledger(&dir)?;
    let profile = profile(vec![ActionSpec::Ignore {
        on_error: OnError::Stop,
    }]);
    let platform = TestFs::default();
    let mut scheduler = scheduler(&dir, MonitorMode::Auto);
    let mut control = NoCancellation;
    let error = scheduler
        .schedule(
            100,
            &[mismatched],
            ScheduleContext {
                profiles: &profile,
                platform: &platform,
                ledger: &mut ledger,
                control: &mut control,
            },
        )
        .err()
        .ok_or("misrouted ready file must be rejected")?;
    assert_eq!(
        error.kind,
        hajimi_core::watcher::SchedulerErrorKind::InvalidReadyFile
    );
    assert!(ledger.pending_reviews(10, 0)?.is_empty());
    assert_eq!(run_and_action_counts(&dir)?, (0, 0));
    Ok(())
}

#[test]
fn auto_executes_a_low_risk_plan_through_the_verified_executor(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("low-risk")?;
    let source = dir.path().join("ordinary.txt");
    fs::write(&source, b"content")?;
    let mut ledger = open_ledger(&dir)?;
    let mut scheduler = scheduler(&dir, MonitorMode::Auto);
    let profile = profile(vec![ActionSpec::Ignore {
        on_error: OnError::Stop,
    }]);
    let platform = TestFs::default();
    let mut control = NoCancellation;
    let events = scheduler.schedule(
        100,
        &[ready(&source, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profile,
            platform: &platform,
            ledger: &mut ledger,
            control: &mut control,
        },
    )?;
    assert!(events.iter().any(|event| event.run_id().is_some()));
    assert_eq!(ledger.history(&HistoryQuery::default())?.len(), 2);
    assert!(ledger.pending_reviews(10, 0)?.is_empty());
    Ok(())
}

#[test]
fn auto_date_template_uses_the_scheduler_clock() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("date-template")?;
    let source = dir.path().join("ordinary.txt");
    let date_dir = dir.path().join("1970-01-01");
    let target = date_dir.join("ordinary.txt");
    fs::create_dir_all(&date_dir)?;
    fs::write(&source, b"content")?;
    let destination = format!("{}/{{date:YYYY-MM-DD}}/ordinary.txt", dir.path().display());
    let profiles = profile(vec![ActionSpec::Move {
        destination,
        conflict_policy: ConflictPolicy::Skip,
        on_error: OnError::Stop,
    }]);
    let platform = TestFs::default();
    let mut ledger = open_ledger(&dir)?;
    let mut scheduler = scheduler(&dir, MonitorMode::Auto);
    let mut control = NoCancellation;

    let events = scheduler.schedule(
        100,
        &[ready(&source, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profiles,
            platform: &platform,
            ledger: &mut ledger,
            control: &mut control,
        },
    )?;

    assert!(target.exists());
    assert!(events.iter().any(|event| matches!(
        event,
        hajimi_core::watcher::SchedulerEvent::AutoExecuted { .. }
    )));
    Ok(())
}

#[test]
fn explicit_submission_uses_own_profile_and_suppresses_output_in_watched_folder(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("explicit")?;
    let source = dir.path().join("input.txt");
    let inbox = dir.path().join("inbox");
    fs::create_dir(&inbox)?;
    let target = inbox.join("target.txt");
    fs::write(&source, b"sample")?;
    let router = WatchRouter::new(vec![WatchFolder {
        id: "watch".into(),
        path: inbox,
        profile_id: "other".into(),
        mode: MonitorMode::Review,
        recursive: false,
    }]);
    let mut engine = WatchEngine::with_default_probe(router.clone(), WatchConfig::default())?;
    let mut ledger = open_ledger(&dir)?;
    let profiles = profile(vec![ActionSpec::Move {
        destination: target.to_string_lossy().replace('\\', "/"),
        conflict_policy: ConflictPolicy::RenameNew,
        on_error: OnError::Stop,
    }]);
    let input = hajimi_core::planner::PlanSource {
        snapshot: hajimi_core::planner::SourceSnapshot {
            path: source.to_string_lossy().replace('\\', "/"),
            size: 6,
            mtime_nanos: ready(&source, MonitorMode::Auto)?.mtime_nanos,
            is_dir: false,
        },
        ..Default::default()
    };
    let events = WatchScheduler::new(router).schedule_explicit(
        10,
        "profile-inbox",
        input,
        ScheduleContext {
            profiles: &profiles,
            platform: &TestFs::default(),
            ledger: &mut ledger,
            control: &mut NoCancellation,
        },
        &mut engine,
    )?;
    assert_eq!(events.len(), 1);
    assert_eq!(fs::read(&target)?, b"sample");
    engine.push_event(&target, std::time::Instant::now());
    assert_eq!(engine.pending_count(), 0);
    let mut next = WatchEngine::with_default_probe(
        WatchRouter::new(vec![WatchFolder {
            id: "new".into(),
            profile_id: "other".into(),
            path: dir.path().to_owned(),
            mode: MonitorMode::Auto,
            recursive: true,
        }]),
        WatchConfig::default(),
    )?;
    next.inherit_suppressions(&mut engine);
    next.push_event(&target, std::time::Instant::now());
    assert_eq!(next.pending_count(), 0);
    Ok(())
}

#[test]
fn auto_cannot_publish_into_application_data() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("protected")?;
    let data = dir.path().join("data");
    fs::create_dir(&data)?;
    let source = dir.path().join("source.txt");
    let target = data.join("profile.json");
    fs::write(&source, b"sample")?;
    let mut ledger = open_ledger(&dir)?;
    let mut scheduler = scheduler(&dir, MonitorMode::Auto);
    scheduler.protect_paths(&[data]);
    let result = scheduler.schedule(
        100,
        &[ready(&source, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profile(vec![ActionSpec::Move {
                destination: target.to_string_lossy().replace('\\', "/"),
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            }]),
            platform: &TestFs::default(),
            ledger: &mut ledger,
            control: &mut NoCancellation,
        },
    );
    assert!(result.is_err());
    assert!(source.is_file() && !target.exists());
    assert_eq!(run_and_action_counts(&dir)?, (0, 0));
    Ok(())
}

#[test]
fn auto_queues_an_observed_plan_conflict() -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("planned-conflict")?;
    let source = dir.path().join("source.txt");
    let target = dir.path().join("target.txt");
    fs::write(&source, b"source")?;
    fs::write(&target, b"existing")?;
    let mut ledger = open_ledger(&dir)?;
    let actions = vec![ActionSpec::Move {
        destination: target.to_string_lossy().replace('\\', "/"),
        conflict_policy: ConflictPolicy::Skip,
        on_error: OnError::Stop,
    }];
    let profile = profile(actions);
    let platform = TestFs::default();
    let mut control = NoCancellation;
    let events = scheduler(&dir, MonitorMode::Auto).schedule(
        100,
        &[ready(&source, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profile,
            platform: &platform,
            ledger: &mut ledger,
            control: &mut control,
        },
    )?;
    assert!(events.iter().any(|event| event.review_id().is_some()));
    assert_eq!(ledger.pending_reviews(10, 0)?.len(), 1);
    Ok(())
}

#[test]
fn auto_queues_verified_snapshot_rejection_without_executing(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("snapshot")?;
    let source = dir.path().join("source.txt");
    fs::write(&source, b"old")?;
    let input = ready(&source, MonitorMode::Auto)?;
    fs::write(&source, b"changed")?;
    let profiles = profile(vec![ActionSpec::Rename {
        template: "renamed.txt".into(),
        conflict_policy: ConflictPolicy::RenameNew,
        on_error: OnError::Skip,
    }]);
    let mut ledger = open_ledger(&dir)?;
    let events = scheduler(&dir, MonitorMode::Auto).schedule(
        100,
        &[input],
        ScheduleContext {
            profiles: &profiles,
            platform: &TestFs::default(),
            ledger: &mut ledger,
            control: &mut NoCancellation,
        },
    )?;
    assert_eq!(fs::read(&source)?, b"changed");
    assert_eq!(run_and_action_counts(&dir)?, (1, 0));
    drop(ledger);
    let pending = open_ledger(&dir)?.pending_reviews(10, 0)?;
    assert_eq!(pending.len(), 1);
    assert_eq!(events[0].review_id(), Some(pending[0].id));
    assert_eq!(pending[0].data.reason.key, "planner.rejected");
    assert_eq!(
        pending[0].data.reason.params["reason"],
        "source_snapshot_changed"
    );
    Ok(())
}

#[test]
fn stale_with_skip_stops_auto_but_manual_execution_can_continue(
) -> Result<(), Box<dyn std::error::Error>> {
    use hajimi_core::executor::{Executor, Selection};
    use hajimi_core::planner::{PlanInput, PlanSource, Planner, SourceSnapshot};
    let dir = TempDir::new("stale-skip")?;
    let source = dir.path().join("source.txt");
    let target = dir.path().join("later.txt");
    fs::write(&source, b"source")?;
    let input = ready(&source, MonitorMode::Auto)?;
    let profiles = profile(vec![
        ActionSpec::Ignore {
            on_error: OnError::Skip,
        },
        ActionSpec::Rename {
            template: "later.txt".into(),
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        },
    ]);
    let platform = TestFs {
        stale_first_binding: Cell::new(true),
        ..Default::default()
    };
    let mut ledger = open_ledger(&dir)?;
    let events = scheduler(&dir, MonitorMode::Auto).schedule(
        100,
        std::slice::from_ref(&input),
        ScheduleContext {
            profiles: &profiles,
            platform: &platform,
            ledger: &mut ledger,
            control: &mut NoCancellation,
        },
    )?;
    assert!(source.exists() && !target.exists());
    let pending = ledger.pending_reviews(10, 0)?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].data.reason.key, "watch.execution_stale");
    assert_eq!(events[0].run_id(), Some(pending[0].data.run_id));
    assert_eq!(events[1].review_id(), Some(pending[0].id));
    let history = ledger.history(&HistoryQuery::default())?;
    assert!(history
        .iter()
        .any(|r| r.data.status == ActionStatus::Skipped));

    let plan = Planner::build_verified(
        &PlanInput {
            profile: profiles[&input.profile_id].clone(),
            sources: vec![PlanSource {
                snapshot: SourceSnapshot {
                    path: source.to_string_lossy().replace('\\', "/"),
                    size: input.size,
                    mtime_nanos: input.mtime_nanos,
                    is_dir: false,
                },
                ..Default::default()
            }],
            existing: vec![],
        },
        &platform,
    )?;
    platform.stale_first_binding.set(true);
    let manual = Executor::execute(
        &platform,
        &mut ledger,
        &plan,
        &Selection {
            selected_ids: vec![0],
            ..Default::default()
        },
        &mut NoCancellation,
    )?;
    assert_eq!(manual.results[0].status, ActionStatus::Stale);
    assert_eq!(manual.results[1].status, ActionStatus::Succeeded);
    assert_eq!(fs::read(&target)?, b"source");
    Ok(())
}

#[test]
fn new_execution_conflict_with_on_error_skip_blocks_later_side_effects(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("late-conflict")?;
    let source = dir.path().join("source.txt");
    let intermediate = dir.path().join("intermediate.txt");
    let conflict = dir.path().join("later.txt");
    let final_target = dir.path().join("final.txt");
    fs::write(&source, b"source")?;
    let fs_platform = TestFs {
        inject_conflict_after_first_rename: Some(conflict.clone()),
        ..Default::default()
    };
    let actions = vec![
        ActionSpec::Move {
            destination: intermediate.to_string_lossy().replace('\\', "/"),
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        },
        ActionSpec::Copy {
            destination: conflict.to_string_lossy().replace('\\', "/"),
            conflict_policy: ConflictPolicy::Skip,
            continue_with: ContinueWith::Original,
            on_error: OnError::Skip,
        },
        ActionSpec::Move {
            destination: final_target.to_string_lossy().replace('\\', "/"),
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        },
    ];
    let mut ledger = open_ledger(&dir)?;
    let profile = profile(actions);
    let mut scheduler = scheduler(&dir, MonitorMode::Auto);
    let mut control = NoCancellation;
    let events = scheduler.schedule(
        100,
        &[ready(&source, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profile,
            platform: &fs_platform,
            ledger: &mut ledger,
            control: &mut control,
        },
    )?;

    assert!(conflict.exists());
    assert!(!final_target.exists(), "later action must not run");
    assert!(events.iter().any(|event| event.review_id().is_some()));
    let pending = ledger.pending_reviews(10, 0)?;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].data.reason.key, "watch.execution_conflict");
    assert_eq!(
        pending[0].data.source.path,
        intermediate.to_string_lossy().replace('\\', "/")
    );
    assert_eq!(
        events.iter().find_map(|event| match event {
            hajimi_core::watcher::SchedulerEvent::AutoExecuted { run_id, .. } => Some(*run_id),
            hajimi_core::watcher::SchedulerEvent::ReviewQueued { .. } => None,
        }),
        Some(pending[0].data.run_id)
    );
    let results = ledger.history(&HistoryQuery::default())?;
    assert_eq!(results.len(), 6);
    let outcomes: Vec<_> = results
        .iter()
        .filter(|record| record.data.status != ActionStatus::Started)
        .map(|record| record.data.status)
        .collect();
    assert!(outcomes.contains(&ActionStatus::Conflict));
    assert!(outcomes.contains(&ActionStatus::Skipped));
    Ok(())
}
#[test]
fn uncertain_execution_survives_queue_and_summary_failure() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = TempDir::new("double-fault")?;
    let source = dir.path().join("file.txt");
    fs::write(&source, b"keep")?;
    let mut ledger = open_ledger(&dir)?;
    fail_run_summary(&dir)?;
    rusqlite::Connection::open(dir.path().join("history.sqlite"))?.execute_batch("CREATE TRIGGER fail_review BEFORE INSERT ON review_queue BEGIN SELECT RAISE(ABORT,'failed'); END;")?;
    let result = scheduler(&dir, MonitorMode::Auto).schedule(
        100,
        &[ready(&source, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profile(vec![ActionSpec::Ignore {
                on_error: OnError::Stop,
            }]),
            platform: &TestFs {
                stale_first_binding: Cell::new(true),
                ..Default::default()
            },
            ledger: &mut ledger,
            control: &mut NoCancellation,
        },
    );
    assert_eq!(
        result.err().ok_or("uncertain")?.message.key,
        "watch.execution_uncertain"
    );
    assert_eq!(run_and_action_counts(&dir)?, (1, 2));
    Ok(())
}

#[test]
fn copy_then_late_conflict_cannot_reenter_after_restart() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = TempDir::new("copy-conflict")?;
    let source = dir.path().join("source.txt");
    let copied = dir.path().join("first.txt");
    let conflict = dir.path().join("second.txt");
    fs::write(&source, b"original")?;
    let platform = TestFs {
        inject_conflict_after_first_rename: Some(conflict.clone()),
        ..Default::default()
    };
    let profiles = profile(
        [&copied, &conflict]
            .map(|p| ActionSpec::Copy {
                destination: p.to_string_lossy().replace('\\', "/"),
                conflict_policy: ConflictPolicy::RenameNew,
                continue_with: ContinueWith::Original,
                on_error: OnError::Stop,
            })
            .to_vec(),
    );
    let mut ledger = open_ledger(&dir)?;
    scheduler(&dir, MonitorMode::Auto).schedule(
        100,
        &[ready(&source, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profiles,
            platform: &platform,
            ledger: &mut ledger,
            control: &mut NoCancellation,
        },
    )?;
    drop(ledger);
    let ledger = open_ledger(&dir)?;
    let item = &ledger.pending_reviews(10, 0)?[0];
    assert_eq!(item.data.reason.key, "watch.execution_conflict");
    assert!(ledger.review_authority(item.id).is_err());
    assert_eq!(fs::read(&copied)?, b"original");
    assert_eq!(fs::read(&conflict)?, b"created after preview");
    assert_eq!(fs::read(&source)?, b"original");
    assert_eq!(run_and_action_counts(&dir)?, (1, 4));
    let router = WatchRouter::new(vec![WatchFolder {
        id: "inbox".into(),
        path: dir.path().into(),
        profile_id: "profile-inbox".into(),
        mode: MonitorMode::Auto,
        recursive: false,
    }]);
    let mut engine = WatchEngine::with_default_probe(
        router,
        WatchConfig {
            debounce_window: std::time::Duration::ZERO,
            stability_window: std::time::Duration::ZERO,
            ..Default::default()
        },
    )?;
    let now = std::time::Instant::now();
    engine.push_event(&source, now);
    engine.push_event(&copied, now);
    assert!(engine.poll(now, Some(&ledger))?.is_empty());
    fs::write(&source, b"changed input")?;
    engine.push_event(&source, now);
    assert_eq!(engine.poll(now, Some(&ledger))?.len(), 1);
    Ok(())
}

// ---------------------------------------------------------------------------
// S4.5-R2 P1-07 / P1-08 / P1-09d regression tests
// ---------------------------------------------------------------------------

#[test]
fn non_matching_bin_file_does_zero_content_or_exif_or_hash_reads(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("lazy-eval")?;
    let bin_file = dir.path().join("huge.bin");
    fs::write(&bin_file, b"binary payload that should never be opened")?;

    let mut p = Profile::new("profile-inbox", "Lazy Profile");
    p.rules.push(Rule {
        id: "exif-jpg".into(),
        name: "EXIF JPEG rule".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![
            Condition::Exif {
                tag: "Make".into(),
                value: "Canon".into(),
            },
            Condition::Extension {
                values: vec!["jpg".into()],
                case_sensitive: false,
            },
        ],
        actions: vec![ActionSpec::Rename {
            template: "{hash}_{filename}".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });
    let mut profiles = HashMap::new();
    profiles.insert(p.id.clone(), p);

    let platform = TestFs::default();
    let mut ledger = open_ledger(&dir)?;
    let events = scheduler(&dir, MonitorMode::Auto).schedule(
        100,
        &[ready(&bin_file, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profiles,
            platform: &platform,
            ledger: &mut ledger,
            control: &mut NoCancellation,
        },
    )?;
    assert!(events.is_empty());
    assert_eq!(
        platform.open_read_count.get(),
        0,
        "non-matching .bin file must trigger zero content/EXIF/hash reads"
    );
    Ok(())
}

#[test]
fn escaped_hash_literal_template_does_not_trigger_hashing() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = TempDir::new("escaped-hash")?;
    let file = dir.path().join("doc.txt");
    fs::write(&file, b"hello")?;
    let meta = fs::symlink_metadata(&file)?;
    let snap = hajimi_core::planner::SourceSnapshot {
        path: file.to_string_lossy().replace('\\', "/"),
        size: meta.len(),
        mtime_nanos: meta
            .modified()?
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos() as i128,
        is_dir: false,
    };
    let mut p = Profile::new("profile-inbox", "Escaped Hash");
    p.rules.push(Rule {
        id: "r-literal".into(),
        name: "Escaped hash".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![Condition::Extension {
            values: vec!["txt".into()],
            case_sensitive: false,
        }],
        actions: vec![ActionSpec::Rename {
            template: "{{hash}}_{filename}".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });

    let platform = TestFs::default();
    let observed = hajimi_core::watcher::scheduler::observe_source_with_platform(
        snap,
        &meta,
        &p,
        100,
        Some(false),
        &platform,
        None,
    )
    .map_err(|m| m.key)?;
    assert!(
        observed.content.sha256.is_none(),
        "escaped {{{{hash}}}} literal must not trigger SHA-256 computation"
    );
    assert_eq!(platform.open_read_count.get(), 0);
    Ok(())
}

#[test]
fn hidden_attribute_rule_executes_in_auto_mode_via_node_metadata_hidden(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("hidden-auto")?;
    let source = dir.path().join("secret.txt");
    let dest = dir.path().join("moved.txt");
    fs::write(&source, b"hidden content")?;

    let mut p = Profile::new("profile-inbox", "Hidden Auto");
    p.rules.push(Rule {
        id: "r-hidden".into(),
        name: "Move hidden".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![Condition::Attribute {
            attribute: FileAttribute::Hidden,
            value: true,
        }],
        actions: vec![ActionSpec::Move {
            destination: dest.to_string_lossy().replace('\\', "/"),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });
    let mut profiles = HashMap::new();
    profiles.insert(p.id.clone(), p);

    let platform = TestFs {
        hidden_override: Some(true),
        ..Default::default()
    };
    let mut ledger = open_ledger(&dir)?;
    let events = scheduler(&dir, MonitorMode::Auto).schedule(
        100,
        &[ready(&source, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profiles,
            platform: &platform,
            ledger: &mut ledger,
            control: &mut NoCancellation,
        },
    )?;
    assert_eq!(events.len(), 1);
    assert!(matches!(
        events[0],
        hajimi_core::watcher::SchedulerEvent::AutoExecuted {
            failed_count: 0,
            ..
        }
    ));
    assert!(!source.exists());
    assert_eq!(fs::read(&dest)?, b"hidden content");
    assert_eq!(ledger.pending_review_count()?, 0);
    Ok(())
}

#[test]
fn pre_commit_cancelled_execution_does_not_write_watch_receipt_and_allows_reprocessing(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("precommit-cancel")?;
    let source = dir.path().join("pending.txt");
    let dest = dir.path().join("done.txt");
    fs::write(&source, b"must not be swallowed")?;

    let profiles = profile(vec![ActionSpec::Move {
        destination: dest.to_string_lossy().replace('\\', "/"),
        conflict_policy: ConflictPolicy::RenameNew,
        on_error: OnError::Stop,
    }]);
    let platform = TestFs::default();
    let mut ledger = open_ledger(&dir)?;

    // First attempt cancels strictly before publish (committed == false).
    let mut cancel_before_publish = |point: hajimi_core::fs_ops::Checkpoint, _: &Path, _: &Path| {
        if point == hajimi_core::fs_ops::Checkpoint::BeforePublish {
            return Err(hajimi_core::fs_ops::FsErrorKind::Cancelled);
        }
        Ok(())
    };
    let _ = scheduler(&dir, MonitorMode::Auto).schedule(
        100,
        &[ready(&source, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profiles,
            platform: &platform,
            ledger: &mut ledger,
            control: &mut cancel_before_publish,
        },
    )?;
    assert!(
        source.exists(),
        "source must remain untouched after pre-commit cancel"
    );
    assert!(!dest.exists());

    // After restart, WatchEngine::poll MUST still emit the file (not swallowed by watch_receipts).
    drop(ledger);
    let ledger = open_ledger(&dir)?;
    let router = WatchRouter::new(vec![WatchFolder {
        id: "inbox".into(),
        path: dir.path().into(),
        profile_id: "profile-inbox".into(),
        mode: MonitorMode::Auto,
        recursive: false,
    }]);
    let mut engine = WatchEngine::with_default_probe(
        router,
        WatchConfig {
            debounce_window: std::time::Duration::ZERO,
            stability_window: std::time::Duration::ZERO,
            ..Default::default()
        },
    )?;
    let now = std::time::Instant::now();
    engine.push_event(&source, now);
    let emitted = engine.poll_with_platform(now, Some(&ledger), &platform)?;
    assert_eq!(
        emitted.len(),
        1,
        "pre-commit cancelled file must NOT be permanently suppressed by watch_receipts"
    );
    assert_eq!(emitted[0].path, source);
    Ok(())
}

#[test]
fn ignore_filter_from_dir_with_platform_routes_reads_through_fs_platform(
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = TempDir::new("ignore-platform")?;
    fs::write(dir.path().join(".dropitignore"), "*.skip\n")?;
    let platform = TestFs::default();
    let filter = hajimi_core::watcher::IgnoreFilter::from_dir_with_platform(dir.path(), &platform)?;
    assert!(filter.is_ignored(Path::new("item.skip")));
    assert!(!filter.is_ignored(Path::new("item.txt")));
    assert_eq!(
        platform.open_read_count.get(),
        1,
        "from_dir_with_platform must open .dropitignore through FsPlatform"
    );
    Ok(())
}
