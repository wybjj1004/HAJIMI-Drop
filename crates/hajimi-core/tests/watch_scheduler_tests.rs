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
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

// 修改点(S6-05): 加入原子递增序号避免并发测试同纳秒目录碰撞
static WATCH_DIR_SEQ: AtomicU64 = AtomicU64::new(0);
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> io::Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "hajimi_s3_03_{name}_{}_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_nanos(),
            WATCH_DIR_SEQ.fetch_add(1, Ordering::Relaxed)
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
    receipts: RefCell<HashMap<String, Manifest>>,
    inject_conflict_after_first_rename: Option<PathBuf>,
    stale_first_binding: Cell<bool>,
    rename_count: Cell<usize>,
    open_read_count: Cell<usize>,
    hidden_override: Option<bool>,
}

fn testfs_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/").to_lowercase()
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
        self.receipts.borrow_mut().remove(&testfs_key(target))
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
        self.receipts.borrow_mut().insert(testfs_key(to), receipt);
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
                services: None,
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
                services: None,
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
                services: None,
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
                services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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
            services: None,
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

// ---------------------------------------------------------------------------
// S5-02: Lazy extended metadata (Office / PDF / ID3 / EXIF templates) tests
// ---------------------------------------------------------------------------

fn s502_snapshot(
    path: &Path,
) -> Result<(hajimi_core::planner::SourceSnapshot, fs::Metadata), Box<dyn std::error::Error>> {
    let meta = fs::symlink_metadata(path)?;
    let snap = hajimi_core::planner::SourceSnapshot {
        path: path.to_string_lossy().replace('\\', "/"),
        size: meta.len(),
        mtime_nanos: meta.modified()?.duration_since(UNIX_EPOCH)?.as_nanos() as i128,
        is_dir: false,
    };
    Ok((snap, meta))
}

fn s502_sample_mp3() -> Vec<u8> {
    let synchsafe = |v: u32| -> [u8; 4] {
        [
            ((v >> 21) & 0x7F) as u8,
            ((v >> 14) & 0x7F) as u8,
            ((v >> 7) & 0x7F) as u8,
            (v & 0x7F) as u8,
        ]
    };
    let frame = |id: &[u8; 4], text: &str| -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(id);
        out.extend_from_slice(&synchsafe((1 + text.len()) as u32));
        out.extend_from_slice(&[0, 0]);
        out.push(3); // UTF-8
        out.extend_from_slice(text.as_bytes());
        out
    };
    let mut body = Vec::new();
    body.extend(frame(b"TIT2", "One More Time"));
    body.extend(frame(b"TPE1", "Daft Punk"));
    body.extend(frame(b"TALB", "Discovery"));
    body.extend(frame(b"TDRC", "2001-03-12"));
    body.extend(frame(b"TCON", "(52)"));
    body.extend(frame(b"TRCK", "01/14"));
    let mut mp3 = vec![b'I', b'D', b'3', 4, 0, 0];
    mp3.extend_from_slice(&synchsafe(body.len() as u32));
    mp3.extend_from_slice(&body);
    mp3
}

fn s502_sample_jpeg_with_exif() -> Vec<u8> {
    // Hand-built little-endian TIFF with Make="Canon", Model="EOS R5", DateTime="2026:05:01 10:20:30"
    let mut tiff = b"II\x2a\0\x08\0\0\0".to_vec();
    let entry_count = 3u16;
    tiff.extend_from_slice(&entry_count.to_le_bytes());
    let data_start = 8u32 + 2 + u32::from(entry_count) * 12 + 4;
    let make = b"Canon\0";
    let model = b"EOS R5\0";
    let dt = b"2026:05:01 10:20:30\0";
    let make_off = data_start;
    let model_off = make_off + make.len() as u32;
    let dt_off = model_off + model.len() as u32;
    for (tag, len, off) in [
        (0x010Fu16, make.len() as u32, make_off),   // Make
        (0x0110u16, model.len() as u32, model_off), // Model
        (0x0132u16, dt.len() as u32, dt_off),       // DateTime
    ] {
        tiff.extend_from_slice(&tag.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes()); // ASCII
        tiff.extend_from_slice(&len.to_le_bytes());
        tiff.extend_from_slice(&off.to_le_bytes());
    }
    tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD
    tiff.extend_from_slice(make);
    tiff.extend_from_slice(model);
    tiff.extend_from_slice(dt);

    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
    jpeg.extend_from_slice(&((tiff.len() + 8) as u16).to_be_bytes());
    jpeg.extend_from_slice(b"Exif\0\0");
    jpeg.extend_from_slice(&tiff);
    jpeg.extend_from_slice(&[0xFF, 0xD9]);
    jpeg
}

#[test]
fn non_matching_docx_pdf_mp3_and_escaped_templates_perform_zero_reads(
) -> Result<(), Box<dyn std::error::Error>> {
    use hajimi_core::AudioTagField;
    let dir = TempDir::new("s502-zero-reads")?;
    let mp3 = dir.path().join("song.mp3");
    let pdf = dir.path().join("report.pdf");
    let docx = dir.path().join("notes.docx");
    let jpg = dir.path().join("photo.jpg");
    fs::write(&mp3, s502_sample_mp3())?;
    fs::write(
        &pdf,
        b"%PDF-1.4\n1 0 obj\n<< /Length 14 >>\nstream\nBT (Hi) Tj ET\nendstream\nendobj\n%%EOF\n",
    )?;
    fs::write(&docx, b"PK\x03\x04dummy")?;
    fs::write(&jpg, s502_sample_jpeg_with_exif())?;

    // 1) Non-matching rules (cheap extension check short-circuits) cause ZERO open_read calls.
    let mut non_matching = Profile::new("profile-inbox", "NonMatching");
    non_matching.rules.push(Rule {
        id: "r-xlsx".into(),
        name: "Only XLSX".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![
            Condition::TextContains {
                value: "budget".into(),
                case_sensitive: false,
            },
            Condition::Extension {
                values: vec!["xlsx".into()],
                case_sensitive: false,
            },
        ],
        actions: vec![ActionSpec::Rename {
            template: "{id3:artist}_{exif:make}_{filename}".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });
    non_matching.rules.push(Rule {
        id: "r-flac".into(),
        name: "Only FLAC".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![
            Condition::AudioTag {
                tag: AudioTagField::Artist,
                value: "Daft".into(),
                case_sensitive: false,
            },
            Condition::Extension {
                values: vec!["flac".into()],
                case_sensitive: false,
            },
        ],
        actions: vec![ActionSpec::Ignore {
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });
    let profiles = HashMap::from([(non_matching.id.clone(), non_matching)]);
    let platform = TestFs::default();
    let mut ledger = open_ledger(&dir)?;
    let events = scheduler(&dir, MonitorMode::Auto).schedule(
        100,
        &[
            ready(&mp3, MonitorMode::Auto)?,
            ready(&pdf, MonitorMode::Auto)?,
            ready(&docx, MonitorMode::Auto)?,
            ready(&jpg, MonitorMode::Auto)?,
        ],
        ScheduleContext {
            profiles: &profiles,
            platform: &platform,
            ledger: &mut ledger,
            services: None,
            control: &mut NoCancellation,
        },
    )?;
    assert!(events.is_empty());
    assert_eq!(
        platform.open_read_count.get(),
        0,
        "non-matching .pdf/.docx/.mp3/.jpg files must trigger zero open_read calls"
    );

    // 2) Matching rules with escaped {{id3:artist}} / {{exif:make}} perform ZERO reads.
    let mut escaped_profile = Profile::new("profile-inbox", "Escaped");
    escaped_profile.rules.push(Rule {
        id: "r-esc-id3".into(),
        name: "Escaped ID3".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![Condition::Extension {
            values: vec!["mp3".into()],
            case_sensitive: false,
        }],
        actions: vec![ActionSpec::Rename {
            template: "{{id3:artist}}_{filename}".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });
    escaped_profile.rules.push(Rule {
        id: "r-esc-exif".into(),
        name: "Escaped EXIF".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![Condition::Extension {
            values: vec!["jpg".into()],
            case_sensitive: false,
        }],
        actions: vec![ActionSpec::Rename {
            template: "{{exif:make}}_{filename}".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });

    let platform_esc = TestFs::default();
    let (mp3_snap, mp3_meta) = s502_snapshot(&mp3)?;
    let obs_mp3 = hajimi_core::watcher::scheduler::observe_source_with_platform(
        mp3_snap,
        &mp3_meta,
        &escaped_profile,
        100,
        Some(false),
        &platform_esc,
        None,
    )
    .map_err(|m| m.key)?;
    assert!(obs_mp3.content.audio_tags.is_empty());

    let (jpg_snap, jpg_meta) = s502_snapshot(&jpg)?;
    let obs_jpg = hajimi_core::watcher::scheduler::observe_source_with_platform(
        jpg_snap,
        &jpg_meta,
        &escaped_profile,
        100,
        Some(false),
        &platform_esc,
        None,
    )
    .map_err(|m| m.key)?;
    assert!(obs_jpg.content.exif.is_empty());
    assert_eq!(
        platform_esc.open_read_count.get(),
        0,
        "escaped {{{{id3:*}}}} / {{{{exif:*}}}} literals must perform zero file reads"
    );
    Ok(())
}

#[test]
fn id3_and_exif_template_placeholders_lazily_populate_and_expand_in_planner(
) -> Result<(), Box<dyn std::error::Error>> {
    use hajimi_core::planner::{PlanInput, Planner};
    use hajimi_core::AudioTagField;

    let dir = TempDir::new("s502-templates")?;
    let mp3 = dir.path().join("track.mp3");
    let jpg = dir.path().join("shot.jpg");
    fs::write(&mp3, s502_sample_mp3())?;
    fs::write(&jpg, s502_sample_jpeg_with_exif())?;

    // 1) Template-only {id3:artist}-{id3:title} (no AudioTag condition) populates tags in 1 open and expands in Planner.
    let mut id3_profile = Profile::new("p-id3", "ID3 Rename");
    id3_profile.rules.push(Rule {
        id: "r-id3".into(),
        name: "Rename MP3".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![Condition::Extension {
            values: vec!["mp3".into()],
            case_sensitive: false,
        }],
        actions: vec![ActionSpec::Rename {
            template: "{id3:artist}-{id3:title}-{id3:year}.mp3".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });
    let platform = TestFs::default();
    let (mp3_snap, mp3_meta) = s502_snapshot(&mp3)?;
    let obs_mp3 = hajimi_core::watcher::scheduler::observe_source_with_platform(
        mp3_snap,
        &mp3_meta,
        &id3_profile,
        100,
        Some(false),
        &platform,
        None,
    )
    .map_err(|m| m.key)?;
    assert_eq!(platform.open_read_count.get(), 1);
    assert_eq!(
        obs_mp3
            .content
            .audio_tags
            .get(&AudioTagField::Artist)
            .map(String::as_str),
        Some("Daft Punk")
    );
    assert_eq!(
        obs_mp3
            .content
            .audio_tags
            .get(&AudioTagField::Genre)
            .map(String::as_str),
        Some("Electronic")
    );
    let plan = Planner::discover_targets(&PlanInput {
        profile: id3_profile,
        sources: vec![obs_mp3],
        existing: vec![],
    })?;
    let expected_mp3_target = dir
        .path()
        .join("Daft Punk-One More Time-2001.mp3")
        .to_string_lossy()
        .replace('\\', "/");
    assert_eq!(
        plan.chains[0].steps[0].to.as_deref(),
        Some(expected_mp3_target.as_str())
    );

    // 2) AudioTag condition + {id3:album} template still opens the MP3 only ONCE.
    let mut cond_id3_profile = Profile::new("p-id3-cond", "ID3 Cond + Template");
    cond_id3_profile.rules.push(Rule {
        id: "r-id3-cond".into(),
        name: "Filter+Rename MP3".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![Condition::AudioTag {
            tag: AudioTagField::Artist,
            value: "daft punk".into(),
            case_sensitive: false,
        }],
        actions: vec![ActionSpec::Rename {
            template: "{id3:album}_{filename}".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });
    let platform2 = TestFs::default();
    let (mp3_snap2, mp3_meta2) = s502_snapshot(&mp3)?;
    let obs_mp3_2 = hajimi_core::watcher::scheduler::observe_source_with_platform(
        mp3_snap2,
        &mp3_meta2,
        &cond_id3_profile,
        100,
        Some(false),
        &platform2,
        None,
    )
    .map_err(|m| m.key)?;
    assert_eq!(platform2.open_read_count.get(), 1);
    let plan2 = Planner::discover_targets(&PlanInput {
        profile: cond_id3_profile,
        sources: vec![obs_mp3_2],
        existing: vec![],
    })?;
    let expected_album_target = dir
        .path()
        .join("Discovery_track.mp3")
        .to_string_lossy()
        .replace('\\', "/");
    assert_eq!(
        plan2.chains[0].steps[0].to.as_deref(),
        Some(expected_album_target.as_str())
    );

    // 3) Template-only {exif:make}_{exif:model}_{exif:date} populates EXIF in 1 open and expands in Planner.
    let mut exif_profile = Profile::new("p-exif", "EXIF Rename");
    exif_profile.rules.push(Rule {
        id: "r-exif".into(),
        name: "Rename JPG".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![Condition::Extension {
            values: vec!["jpg".into()],
            case_sensitive: false,
        }],
        actions: vec![ActionSpec::Rename {
            template: "{exif:make}_{exif:model}_{exif:date}.jpg".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });
    let platform3 = TestFs::default();
    let (jpg_snap, jpg_meta) = s502_snapshot(&jpg)?;
    let obs_jpg = hajimi_core::watcher::scheduler::observe_source_with_platform(
        jpg_snap,
        &jpg_meta,
        &exif_profile,
        100,
        Some(false),
        &platform3,
        None,
    )
    .map_err(|m| m.key)?;
    assert_eq!(platform3.open_read_count.get(), 1);
    assert_eq!(
        obs_jpg.content.exif.get("Make").map(String::as_str),
        Some("Canon")
    );
    assert_eq!(
        obs_jpg.content.exif.get("Model").map(String::as_str),
        Some("EOS R5")
    );
    let plan3 = Planner::discover_targets(&PlanInput {
        profile: exif_profile,
        sources: vec![obs_jpg],
        existing: vec![],
    })?;
    // Colons in EXIF date ("2026:05:01 10:20:30") are sanitized to '_' by Template.
    let expected_jpg_target = dir
        .path()
        .join("Canon_EOS R5_2026_05_01 10_20_30.jpg")
        .to_string_lossy()
        .replace('\\', "/");
    assert_eq!(
        plan3.chains[0].steps[0].to.as_deref(),
        Some(expected_jpg_target.as_str())
    );
    Ok(())
}

#[test]
fn watch_scheduler_auto_executes_docx_and_pdf_text_contains_rules(
) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{Cursor, Write};
    let dir = TempDir::new("s502-auto-doc")?;
    let out_dir = dir.path().join("invoices");
    fs::create_dir_all(&out_dir)?;

    let mut cursor = Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut cursor);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        w.start_file("word/document.xml", opts)?;
        w.write_all(
            b"<w:document><w:body><w:p><w:r><w:t>Official Invoice #9001</w:t></w:r></w:p></w:body></w:document>",
        )?;
        w.finish()?;
    }
    let docx_src = dir.path().join("bill.docx");
    fs::write(&docx_src, cursor.into_inner())?;

    let pdf_src = dir.path().join("receipt.pdf");
    fs::write(
        &pdf_src,
        b"%PDF-1.4\n1 0 obj\n<< /Length 31 >>\nstream\nBT (Official Invoice #9002) Tj ET\nendstream\nendobj\n%%EOF\n",
    )?;

    let mut p = Profile::new("profile-inbox", "Invoice Sorter");
    p.rules.push(Rule {
        id: "r-inv".into(),
        name: "Sort Invoices".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![Condition::TextContains {
            value: "official invoice".into(),
            case_sensitive: false,
        }],
        actions: vec![ActionSpec::Move {
            destination: format!(
                "{}/{{filename}}",
                out_dir.to_string_lossy().replace('\\', "/")
            ),
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });
    let profiles = HashMap::from([(p.id.clone(), p)]);
    let platform = TestFs::default();
    let mut ledger = open_ledger(&dir)?;
    let events = scheduler(&dir, MonitorMode::Auto).schedule(
        100,
        &[
            ready(&docx_src, MonitorMode::Auto)?,
            ready(&pdf_src, MonitorMode::Auto)?,
        ],
        ScheduleContext {
            profiles: &profiles,
            platform: &platform,
            ledger: &mut ledger,
            services: None,
            control: &mut NoCancellation,
        },
    )?;
    assert_eq!(events.len(), 2);
    assert!(out_dir.join("bill.docx").exists());
    assert!(out_dir.join("receipt.pdf").exists());
    Ok(())
}

#[test]
fn auto_watch_forces_review_for_high_risk_m2_actions() -> Result<(), Box<dyn std::error::Error>> {
    use hajimi_core::model::ListFormat;
    use hajimi_core::watcher::SchedulerEvent;

    let dir = TempDir::new("s505-auto-risk")?;
    let src = dir.path().join("doc.txt");
    fs::write(&src, b"sample-content")?;
    let existing_list = dir.path().join("existing.csv");
    fs::write(&existing_list, b"old-list")?;

    let high_risk_actions: Vec<(&str, ActionSpec, &str)> = vec![
        (
            "open_with",
            ActionSpec::OpenWith {
                executable: r"C:\Program Files\Viewer\view.exe".into(),
                arguments: vec![],
                on_error: OnError::Stop,
            },
            "risk.external_script",
        ),
        (
            "print",
            ActionSpec::Print {
                on_error: OnError::Stop,
            },
            "risk.print_action",
        ),
        (
            "encrypt_delete_source",
            ActionSpec::Encrypt {
                destination: format!(
                    "{}/doc.hjenc",
                    dir.path().to_string_lossy().replace('\\', "/")
                ),
                secret_ref: "vault.key".into(),
                delete_source: true,
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            },
            "risk.delete_source",
        ),
        (
            "split_delete_source",
            ActionSpec::Split {
                destination_dir: dir.path().to_string_lossy().replace('\\', "/"),
                chunk_bytes: 4096,
                delete_source: true,
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            },
            "risk.delete_source",
        ),
        (
            "join_delete_parts",
            ActionSpec::Join {
                destination: format!(
                    "{}/out.bin",
                    dir.path().to_string_lossy().replace('\\', "/")
                ),
                delete_parts: true,
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            },
            "risk.delete_source",
        ),
        (
            "create_list_occupied_overwrite",
            ActionSpec::CreateList {
                destination: existing_list.to_string_lossy().replace('\\', "/"),
                format: ListFormat::Csv,
                conflict_policy: ConflictPolicy::Overwrite,
                on_error: OnError::Stop,
            },
            "planner.review_required",
        ),
    ];

    for (label, action, expected_key) in high_risk_actions {
        let mut p = Profile::new("profile-inbox", label);
        p.rules.push(Rule {
            id: format!("r-{label}"),
            name: label.into(),
            enabled: true,
            target_kind: TargetKind::File,
            filter_mode: FilterMode::All,
            conditions: vec![],
            actions: vec![action],
            continue_matching: false,
        });
        let profiles = HashMap::from([(p.id.clone(), p)]);
        let platform = TestFs::default();
        let mut ledger = open_ledger(&dir)?;
        let events = scheduler(&dir, MonitorMode::Auto).schedule(
            200,
            &[ready(&src, MonitorMode::Auto)?],
            ScheduleContext {
                profiles: &profiles,
                platform: &platform,
                ledger: &mut ledger,
                services: None,
                control: &mut NoCancellation,
            },
        )?;
        assert_eq!(events.len(), 1, "case {label}");
        match &events[0] {
            SchedulerEvent::ReviewQueued { reason, .. } => {
                assert_eq!(reason.key, expected_key, "case {label}");
            }
            other => panic!("expected ReviewQueued for {label}, got {other:?}"),
        }
    }
    assert_eq!(fs::read(&src)?, b"sample-content");
    assert_eq!(fs::read(&existing_list)?, b"old-list");
    Ok(())
}

#[test]
fn auto_watch_executes_safe_create_list_and_extracts_id3_for_playlist(
) -> Result<(), Box<dyn std::error::Error>> {
    use hajimi_core::model::{ListFormat, PlaylistFormat};
    use hajimi_core::watcher::SchedulerEvent;

    let dir = TempDir::new("s505-auto-summary")?;
    let out_dir = dir.path().join("out");
    fs::create_dir_all(&out_dir)?;

    let mut mp3_bytes = vec![0xFF, 0xFB, 0x90, 0x00];
    mp3_bytes.extend_from_slice(&[0u8; 64]);
    let mut id3 = [0u8; 128];
    id3[0..3].copy_from_slice(b"TAG");
    id3[3..11].copy_from_slice(b"Aruarian");
    id3[33..40].copy_from_slice(b"Nujabes");
    mp3_bytes.extend_from_slice(&id3);
    let song = dir.path().join("track.mp3");
    fs::write(&song, &mp3_bytes)?;

    let list_dest = out_dir.join("list.txt");
    let playlist_dest = out_dir.join("mix.m3u8");
    let mut p = Profile::new("profile-inbox", "Summary Auto");
    p.rules.push(Rule {
        id: "r-sum".into(),
        name: "Summary".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![],
        actions: vec![
            ActionSpec::CreateList {
                destination: list_dest.to_string_lossy().replace('\\', "/"),
                format: ListFormat::Txt,
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            },
            ActionSpec::CreatePlaylist {
                destination: playlist_dest.to_string_lossy().replace('\\', "/"),
                format: PlaylistFormat::M3u8,
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            },
        ],
        continue_matching: false,
    });

    let profiles = HashMap::from([(p.id.clone(), p)]);
    let platform = TestFs::default();
    let mut ledger = open_ledger(&dir)?;
    let events = scheduler(&dir, MonitorMode::Auto).schedule(
        300,
        &[ready(&song, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profiles,
            platform: &platform,
            ledger: &mut ledger,
            services: None,
            control: &mut NoCancellation,
        },
    )?;
    assert_eq!(events.len(), 1);
    assert!(matches!(
        events[0],
        SchedulerEvent::AutoExecuted {
            failed_count: 0,
            ..
        }
    ));
    assert!(fs::read_to_string(&list_dest)?.contains("track.mp3"));
    let m3u = fs::read_to_string(&playlist_dest)?;
    assert!(m3u.contains("#EXTINF:-1,Nujabes - Aruarian\n"));

    // Second Auto arrival sees occupied targets and must route to Review rather than overwrite.
    let events2 = scheduler(&dir, MonitorMode::Auto).schedule(
        301,
        &[ready(&song, MonitorMode::Auto)?],
        ScheduleContext {
            profiles: &profiles,
            platform: &platform,
            ledger: &mut ledger,
            services: None,
            control: &mut NoCancellation,
        },
    )?;
    assert_eq!(events2.len(), 1);
    assert!(matches!(events2[0], SchedulerEvent::ReviewQueued { .. }));
    Ok(())
}

#[test]
fn s5_r3_p1_8_split_into_watched_dir_suppresses_every_part_and_manifest(
) -> Result<(), Box<dyn std::error::Error>> {
    use hajimi_core::executor::{Executor, Selection};
    use hajimi_core::ledger::ContentFingerprint;
    use hajimi_core::planner::{PlanInput, Planner, SourceSnapshot};
    use hajimi_core::watcher::scheduler::observe_source_with_platform;
    use sha2::{Digest, Sha256};
    use std::time::{Duration, Instant};

    let dir = TempDir::new("s5-r3-split-watch")?;
    let watch_dir = dir.path().join("watched");
    let src_dir = dir.path().join("src");
    fs::create_dir_all(&watch_dir)?;
    fs::create_dir_all(&src_dir)?;

    let source_path = src_dir.join("archive.bin");
    let payload: Vec<u8> = (0u8..=255).cycle().take(10_000).collect();
    fs::write(&source_path, &payload)?;

    let mut profile = Profile::new("p-split", "Split Watch");
    profile.rules.push(Rule {
        id: "r-split".into(),
        name: "Split".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![],
        actions: vec![ActionSpec::Split {
            destination_dir: watch_dir.to_string_lossy().replace('\\', "/"),
            chunk_bytes: 4096,
            delete_source: false,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });

    let platform = TestFs::default();
    let info = platform.inspect(&source_path)?;
    let meta = fs::symlink_metadata(&source_path)?;
    let snapshot = SourceSnapshot {
        path: source_path.to_string_lossy().replace('\\', "/"),
        size: info.size,
        mtime_nanos: info.modified.duration_since(UNIX_EPOCH)?.as_nanos() as i128,
        is_dir: false,
    };
    let observed = observe_source_with_platform(
        snapshot,
        &meta,
        &profile,
        1_700_000_000_000,
        Some(false),
        &platform,
        None,
    )
    .map_err(|m| io::Error::other(m.key))?;

    let mut input = PlanInput {
        profile: profile.clone(),
        sources: vec![observed],
        existing: vec![],
    };
    hajimi_core::discover_targets_fixed_point(&mut input, &platform)?;
    let plan = Planner::build_verified(&input, &platform)?;
    let mut ledger = open_ledger(&dir)?;
    let report = Executor::execute(
        &platform,
        &mut ledger,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![],
        },
        &mut NoCancellation,
    )?;
    assert!(!report.uncertain);
    assert_eq!(report.results.len(), 1);
    assert_eq!(report.results[0].status, ActionStatus::Succeeded);

    // Every `.part0001..0003` AND `.hajimi.parts.json` must be registered in watch_receipts.
    let expected_outputs = [
        watch_dir.join("archive.part0001"),
        watch_dir.join("archive.part0002"),
        watch_dir.join("archive.part0003"),
        watch_dir.join("archive.bin.hajimi.parts.json"),
    ];
    for path in &expected_outputs {
        assert!(path.is_file(), "expected output {}", path.display());
        let m = platform.inspect(path)?;
        let sha: [u8; 32] = Sha256::digest(fs::read(path)?).into();
        let fp = ContentFingerprint {
            size: m.size,
            mtime_nanos: m.modified.duration_since(UNIX_EPOCH)?.as_nanos() as i128,
            sha256: Some(sha),
        };
        assert!(
            ledger.is_watch_suppressed(path, &fp)?,
            "watch_receipts must suppress {}",
            path.display()
        );
    }

    // WatchScheduler::suppress_outputs must suppress EVERY split part + manifest in WatchEngine.
    let folder = WatchFolder {
        id: "watched".into(),
        path: watch_dir.clone(),
        profile_id: "p-split".into(),
        mode: MonitorMode::Auto,
        recursive: false,
    };
    let router = WatchRouter::new(vec![folder]);
    let sched = WatchScheduler::new(router.clone());
    let mut engine = WatchEngine::new(
        router,
        WatchConfig {
            debounce_window: Duration::ZERO,
            stability_window: Duration::ZERO,
            rescan_interval: Duration::from_secs(3600),
            self_move_ttl: Duration::from_secs(5),
        },
        |_: &Path| true,
    )?;
    let now = Instant::now();
    sched.suppress_outputs(&mut engine, &report.results, now);
    for path in &expected_outputs {
        engine.push_event(path.clone(), now + Duration::from_millis(1));
    }
    // Even without ledger, in-memory self-move suppression covers all 3 parts + manifest.
    let r1 = engine.poll_with_platform(now + Duration::from_millis(10), None, &platform)?;
    let r2 = engine.poll_with_platform(now + Duration::from_millis(80), None, &platform)?;
    assert!(r1.is_empty(), "Split outputs must be suppressed: {r1:?}");
    assert!(
        r2.is_empty(),
        "Split outputs must stay suppressed in WatchEngine: {r2:?}"
    );
    Ok(())
}

#[test]
fn s5_r3_p0_3_watch_scheduler_blocks_crafted_join_manifest_targeting_protected_files(
) -> Result<(), Box<dyn std::error::Error>> {
    use sha2::{Digest, Sha256};

    let dir = TempDir::new("s5-r3-join-reserved")?;
    let watch_dir = dir.path().join("inbox");
    let out_dir = dir.path().join("out");
    fs::create_dir_all(&watch_dir)?;
    fs::create_dir_all(&out_dir)?;

    let protected_file = watch_dir.join("profile.json");
    fs::write(&protected_file, b"{\"protected\":true}")?;
    let part1 = watch_dir.join("decoy.part0001");
    fs::write(&part1, b"decoy-bytes")?;

    let sha_hex = |bytes: &[u8]| -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };
    let mut combined = b"decoy-bytes".to_vec();
    combined.extend_from_slice(b"{\"protected\":true}");
    let manifest_path = watch_dir.join("decoy.hajimi.parts.json");
    let manifest_json = serde_json::json!({
        "schema_version": 1,
        "original_filename": "rejoined.bin",
        "total_bytes": combined.len(),
        "chunk_bytes": 4096,
        "sha256": sha_hex(&combined),
        "parts": [
            { "index": 1, "filename": "decoy.part0001", "size": 11, "sha256": sha_hex(b"decoy-bytes") },
            { "index": 2, "filename": "profile.json", "size": 18, "sha256": sha_hex(b"{\"protected\":true}") }
        ]
    });
    fs::write(&manifest_path, manifest_json.to_string())?;

    for delete_parts in [false, true] {
        let mut p = Profile::new("profile-inbox", "Join");
        p.rules.push(Rule {
            id: "r-join".into(),
            name: "Join".into(),
            enabled: true,
            target_kind: TargetKind::File,
            filter_mode: FilterMode::All,
            conditions: vec![],
            actions: vec![ActionSpec::Join {
                destination: out_dir
                    .join("rejoined.bin")
                    .to_string_lossy()
                    .replace('\\', "/"),
                delete_parts,
                conflict_policy: ConflictPolicy::Skip,
                on_error: OnError::Stop,
            }],
            continue_matching: false,
        });
        let profiles = HashMap::from([(p.id.clone(), p)]);
        let platform = TestFs::default();
        let mut ledger = open_ledger(&dir)?;
        let router = WatchRouter::new(vec![WatchFolder {
            id: "inbox".into(),
            path: watch_dir.clone(),
            profile_id: "profile-inbox".into(),
            mode: MonitorMode::Auto,
            recursive: false,
        }]);
        let mut sched = WatchScheduler::new(router);
        sched.protect_paths(std::slice::from_ref(&protected_file));
        let Err(err) = sched.schedule(
            400,
            &[ready(&manifest_path, MonitorMode::Auto)?],
            ScheduleContext {
                profiles: &profiles,
                platform: &platform,
                ledger: &mut ledger,
                services: None,
                control: &mut NoCancellation,
            },
        ) else {
            return Err("expected watch.reserved_path rejection".into());
        };
        assert_eq!(err.message.key, "watch.reserved_path");
        assert!(protected_file.is_file());
        assert!(!out_dir.join("rejoined.bin").exists());
    }
    Ok(())
}
