use hajimi_core::executor::{Executor, Selection};
use hajimi_core::fs_ops::{
    BoundFile, Entry, FsPlatform, Manifest, NoCancellation, NodeKind, NodeMetadata,
};
use hajimi_core::ledger::{ActionStatus, HistoryQuery, Ledger};
use hajimi_core::model::{
    ActionSpec, ConflictPolicy, MonitorMode, OnError, Profile, Rule, TargetKind,
};
use hajimi_core::planner::{PlanInput, PlanSource, Planner, SourceSnapshot};
use hajimi_core::undo::Undo;
use hajimi_core::watcher::{
    WatchConfig, WatchEngine, WatchFolder, WatchRouter, DROPITIGNORE_FILENAME,
};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "hajimi_s3_02_{prefix}_{}_{nanos}_{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn watch_folder(id: &str, path: &Path, recursive: bool) -> WatchFolder {
    WatchFolder {
        id: id.to_owned(),
        path: path.to_path_buf(),
        profile_id: format!("profile-{id}"),
        mode: MonitorMode::Auto,
        recursive,
    }
}

#[derive(Default)]
struct LocalTestFs {
    receipts: Mutex<HashMap<PathBuf, Manifest>>,
}

impl FsPlatform for LocalTestFs {
    fn same_volume(&self, _source: &Path, _target_parent: &Path) -> io::Result<bool> {
        Ok(true)
    }

    fn bind_ancestors(
        &self,
        _expected: &[(PathBuf, Vec<u8>)],
    ) -> io::Result<Box<dyn std::any::Any>> {
        Ok(Box::new(()))
    }

    fn take_publish_receipt(&self, target: &Path) -> Option<Manifest> {
        self.receipts
            .lock()
            .ok()
            .and_then(|mut map| map.remove(target))
    }

    fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
        let meta = fs::symlink_metadata(path)?;
        let kind = if meta.is_file() {
            NodeKind::File
        } else if meta.is_dir() {
            NodeKind::Directory
        } else {
            NodeKind::Unsupported
        };
        Ok(NodeMetadata {
            identity: path.to_string_lossy().as_bytes().to_vec(),
            kind,
            size: meta.len(),
            modified: meta.modified()?,
        })
    }

    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        fs::read_dir(path)?.map(|e| e.map(|e| e.path())).collect()
    }

    fn open_read(&self, path: &Path, _expected: &NodeMetadata) -> io::Result<BoundFile> {
        File::open(path).map(Into::into)
    }

    fn create_file(&self, _path: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn create_dir(&self, _path: &Path) -> io::Result<NodeMetadata> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn rename_noreplace(&self, from: &Path, to: &Path, expected: &Manifest) -> io::Result<()> {
        if fs::symlink_metadata(to).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(from, to)?;
        let mut receipt = expected.clone();
        if let Some(entry) = receipt.entries.get_mut(Path::new("")) {
            entry.metadata = self.inspect(to)?;
        }
        if let Ok(mut map) = self.receipts.lock() {
            map.insert(to.to_path_buf(), receipt);
        }
        Ok(())
    }

    fn remove_file_checked(&self, _path: &Path, _expected: &Entry) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn remove_source_file_checked(
        &self,
        _source: &Path,
        _source_entry: &Entry,
        _target: &Path,
        _target_entry: &Entry,
    ) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn set_directory_modified(
        &self,
        _path: &Path,
        _expected: &NodeMetadata,
        _modified: SystemTime,
    ) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn remove_empty_dir_checked(&self, _path: &Path, _identity: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

fn execute_and_undo_move(
    ledger: &mut Ledger,
    source: &Path,
    target: &Path,
    undo_now_ms: i64,
    expires_at_ms: i64,
) -> Result<String, Box<dyn std::error::Error>> {
    let platform = LocalTestFs::default();
    let meta = platform.inspect(source)?;
    let source_text = source.to_string_lossy().replace('\\', "/");
    let target_text = target.to_string_lossy().replace('\\', "/");

    let mut profile = Profile::new("profile-inbox", "Inbox");
    profile.rules.push(Rule {
        id: "rule-move-txt".to_owned(),
        name: "Move txt".to_owned(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: Default::default(),
        conditions: vec![],
        actions: vec![ActionSpec::Move {
            destination: target_text,
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });

    let plan = Planner::build_verified(
        &PlanInput {
            profile,
            sources: vec![PlanSource {
                snapshot: SourceSnapshot {
                    path: source_text.clone(),
                    size: meta.size,
                    mtime_nanos: meta.modified.duration_since(UNIX_EPOCH)?.as_nanos() as i128,
                    is_dir: false,
                },
                ..Default::default()
            }],
            existing: vec![],
        },
        &platform,
    )?;

    let exec_report = Executor::execute(
        &platform,
        ledger,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![],
        },
        &mut NoCancellation,
    )?;
    assert!(!exec_report.uncertain);
    let exec_id = ledger.history(&HistoryQuery {
        run_id: Some(exec_report.run_id),
        ..Default::default()
    })?[0]
        .id;

    let undo_report = Undo::record(
        &platform,
        ledger,
        exec_id,
        undo_now_ms,
        expires_at_ms,
        &mut NoCancellation,
    )?;
    assert!(!undo_report.uncertain);
    assert_eq!(undo_report.results[0].status, ActionStatus::Succeeded);
    Ok(source_text)
}

#[test]
fn recursive_self_move_does_not_trigger_infinite_loop() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("self_move")?;
    let inbox = tmp.path().join("Inbox");
    let sorted = inbox.join("Sorted");
    fs::create_dir_all(&sorted)?;

    let router = WatchRouter::new(vec![watch_folder("inbox", &inbox, true)]);
    let config = WatchConfig {
        debounce_window: Duration::from_millis(20),
        stability_window: Duration::from_millis(20),
        rescan_interval: Duration::from_millis(100),
        self_move_ttl: Duration::from_secs(5),
    };
    let mut engine = WatchEngine::new(router, config, |_: &Path| true)?;
    engine.start()?;

    let source = inbox.join("report.pdf");
    fs::write(&source, b"quarterly report")?;

    // Wait for notify to deliver the initial creation event and become stable.
    let mut first_ready = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let ready = engine.poll(Instant::now(), None)?;
        if !ready.is_empty() {
            first_ready = ready;
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert_eq!(first_ready.len(), 1);
    assert_eq!(first_ready[0].path, source);

    // Simulate organizing the file into a subdirectory inside the same recursive watch folder.
    let target = sorted.join("report.pdf");
    fs::rename(&source, &target)?;
    engine.record_self_move(&target, Instant::now());

    // Even after notify fires for `Sorted/report.pdf` and periodic rescan runs, it must not re-trigger.
    for _ in 0..8 {
        thread::sleep(Duration::from_millis(25));
        let ready = engine.poll(Instant::now(), None)?;
        assert!(
            ready.is_empty(),
            "self-moved target inside recursive watch must not re-trigger: {ready:?}"
        );
    }

    // Stop live notify watcher before driving deterministic post-TTL synthetic events.
    engine.stop();

    // Explicit rescan after TTL expiry should still not re-trigger unchanged self-moved file.
    let after_ttl = Instant::now() + Duration::from_secs(10);
    engine.rescan(after_ttl);
    let ready = engine.poll(after_ttl + Duration::from_millis(50), None)?;
    assert!(ready.is_empty());

    // Late path event after TTL expiry for the unchanged self-moved target must stay suppressed.
    let t_late = after_ttl + Duration::from_millis(100);
    engine.push_event(&target, t_late);
    let _ = engine.poll(t_late + Duration::from_millis(25), None)?;
    let late_ready = engine.poll(t_late + Duration::from_millis(55), None)?;
    assert!(
        late_ready.is_empty(),
        "late post-TTL event for unchanged self-moved target must remain suppressed: {late_ready:?}"
    );

    // Real modification to the self-moved target after TTL must resume triggering.
    fs::write(&target, b"quarterly report v2")?;
    let t_modified = t_late + Duration::from_millis(100);
    engine.push_event(&target, t_modified);
    let _ = engine.poll(t_modified + Duration::from_millis(25), None)?;
    let modified_ready = engine.poll(t_modified + Duration::from_millis(55), None)?;
    assert_eq!(modified_ready.len(), 1);
    assert_eq!(modified_ready[0].path, target);

    // Ordinary (non-self-moved) file events must NOT be implicitly deduplicated by `seen_emitted`.
    let ordinary = inbox.join("ordinary.txt");
    fs::write(&ordinary, b"hello")?;
    let t_ord1 = t_modified + Duration::from_millis(100);
    engine.push_event(&ordinary, t_ord1);
    let _ = engine.poll(t_ord1 + Duration::from_millis(25), None)?;
    let ord_ready1 = engine.poll(t_ord1 + Duration::from_millis(55), None)?;
    assert_eq!(ord_ready1.len(), 1);
    assert_eq!(ord_ready1[0].path, ordinary);

    let t_ord2 = t_ord1 + Duration::from_millis(100);
    engine.push_event(&ordinary, t_ord2);
    let _ = engine.poll(t_ord2 + Duration::from_millis(25), None)?;
    let ord_ready2 = engine.poll(t_ord2 + Duration::from_millis(55), None)?;
    assert_eq!(ord_ready2.len(), 1);
    assert_eq!(ord_ready2[0].path, ordinary);

    Ok(())
}

#[test]
fn undone_file_is_suppressed_until_content_changes() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("anti_retrigger")?;
    let inbox = tmp.path().join("Inbox");
    let archive = tmp.path().join("Archive");
    fs::create_dir_all(&inbox)?;
    fs::create_dir_all(&archive)?;
    let db_path = tmp.path().join("ledger.sqlite");
    let mut ledger = Ledger::open(&db_path)?;

    let restored = inbox.join("restored.txt");
    let archived = archive.join("restored.txt");
    let original_bytes = b"original undone content";
    fs::write(&restored, original_bytes)?;

    let undo_now_ms = 10_000;
    let expires_at_ms = 20_000;
    let source_text = execute_and_undo_move(
        &mut ledger,
        &restored,
        &archived,
        undo_now_ms,
        expires_at_ms,
    )?;
    assert!(restored.exists());
    assert!(!archived.exists());

    // S2 historical TTL semantics remain intact on `is_suppressed`.
    assert!(ledger.is_suppressed(&source_text, "rule-move-txt", 15_000)?);
    assert!(!ledger.is_suppressed(&source_text, "rule-move-txt", 25_000)?);

    // Close and reopen the ledger to simulate a service restart after the old TTL has expired.
    drop(ledger);
    let reopened_ledger = Ledger::open(&db_path)?;
    assert!(!reopened_ledger.is_suppressed(&source_text, "rule-move-txt", 99_999)?);

    let router = WatchRouter::new(vec![watch_folder("inbox", &inbox, true)]);
    let config = WatchConfig {
        debounce_window: Duration::from_millis(10),
        stability_window: Duration::from_millis(10),
        rescan_interval: Duration::from_secs(60),
        self_move_ttl: Duration::from_secs(5),
    };
    let mut engine = WatchEngine::new(router, config, |_: &Path| true)?;

    let t0 = Instant::now();
    engine.push_event(&restored, t0);
    // First poll takes stability sample.
    let sample_ready = engine.poll(t0 + Duration::from_millis(15), Some(&reopened_ledger))?;
    assert!(sample_ready.is_empty());

    // Second poll completes stability window; S3 content protection must still suppress
    // unchanged undone content even after old TTL expiry and ledger reopen.
    let suppressed_ready = engine.poll(t0 + Duration::from_millis(30), Some(&reopened_ledger))?;
    assert!(
        suppressed_ready.is_empty(),
        "undone file with unchanged content must remain protected after TTL expiry and reopen"
    );
    assert_eq!(engine.pending_count(), 0);

    // Modify the undone file's content -> triggering must resume.
    fs::write(&restored, b"modified content after undo")?;
    let t1 = t0 + Duration::from_millis(50);
    engine.push_event(&restored, t1);
    let _ = engine.poll(t1 + Duration::from_millis(15), Some(&reopened_ledger))?;
    let resumed_ready = engine.poll(t1 + Duration::from_millis(30), Some(&reopened_ledger))?;
    assert_eq!(resumed_ready.len(), 1);
    assert_eq!(resumed_ready[0].path, restored);

    Ok(())
}

#[test]
fn periodic_rescan_catches_missed_events_without_notify() -> Result<(), Box<dyn std::error::Error>>
{
    let tmp = TempDir::new("rescan")?;
    let inbox = tmp.path().join("Inbox");
    let nested = inbox.join("sub");
    fs::create_dir_all(&nested)?;

    let router = WatchRouter::new(vec![watch_folder("inbox", &inbox, true)]);
    let config = WatchConfig {
        debounce_window: Duration::from_millis(10),
        stability_window: Duration::from_millis(10),
        rescan_interval: Duration::from_millis(50),
        self_move_ttl: Duration::from_secs(5),
    };
    // Deliberately do NOT call engine.start() or engine.push_event().
    let mut engine = WatchEngine::new(router, config, |_: &Path| true)?;

    let missed_file = nested.join("missed.txt");
    fs::write(&missed_file, b"created while watcher missed event")?;

    let t_rescan = Instant::now() + Duration::from_millis(60);
    // Poll triggers rescan and queues `missed.txt`.
    let r1 = engine.poll(t_rescan, None)?;
    assert!(r1.is_empty());
    assert_eq!(engine.pending_count(), 1);

    // After debounce, take stability sample.
    let r2 = engine.poll(t_rescan + Duration::from_millis(15), None)?;
    assert!(r2.is_empty());

    // After stability window, file is emitted.
    let r3 = engine.poll(t_rescan + Duration::from_millis(30), None)?;
    assert_eq!(r3.len(), 1);
    assert_eq!(r3[0].path, missed_file);
    assert_eq!(r3[0].folder_id, "inbox");

    // Subsequent rescan must not repeatedly emit the same unchanged file.
    let t_next_rescan = t_rescan + Duration::from_millis(120);
    let r4 = engine.poll(t_next_rescan, None)?;
    assert!(r4.is_empty());
    assert_eq!(engine.pending_count(), 0);

    Ok(())
}

#[test]
fn router_ignore_debounce_and_lock_probe_work_together() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("combined")?;
    let inbox = tmp.path().join("Inbox");
    let sibling = tmp.path().join("Inbox-old");
    fs::create_dir_all(&inbox)?;
    fs::create_dir_all(&sibling)?;
    fs::write(inbox.join(DROPITIGNORE_FILENAME), "*.skip\n")?;

    let ignored_download = inbox.join("video.mp4.crdownload");
    let ignored_custom = inbox.join("draft.skip");
    let outside_sibling = sibling.join("other.txt");
    let valid_file = inbox.join("invoice.pdf");

    fs::write(&ignored_download, b"partial")?;
    fs::write(&ignored_custom, b"skip me")?;
    fs::write(&outside_sibling, b"not watched")?;
    fs::write(&valid_file, b"invoice body")?;

    let is_unlocked = Arc::new(AtomicBool::new(false));
    let probe_flag = Arc::clone(&is_unlocked);

    let router = WatchRouter::new(vec![watch_folder("inbox", &inbox, true)]);
    let config = WatchConfig {
        debounce_window: Duration::from_millis(50),
        stability_window: Duration::from_millis(30),
        rescan_interval: Duration::from_secs(60),
        self_move_ttl: Duration::from_secs(5),
    };
    let mut engine = WatchEngine::new(router, config, move |_: &Path| {
        probe_flag.load(Ordering::SeqCst)
    })?;

    let t0 = Instant::now();
    // Ignored and outside-router paths must never enter the debounce queue.
    engine.push_event(&ignored_download, t0);
    engine.push_event(&ignored_custom, t0);
    engine.push_event(&outside_sibling, t0);
    assert_eq!(engine.pending_count(), 0);

    // Burst of duplicate events for the same file coalesces into a single entry and resets debounce.
    engine.push_event(&valid_file, t0);
    engine.push_event(&valid_file, t0 + Duration::from_millis(20));
    engine.push_event(&valid_file, t0 + Duration::from_millis(40));
    assert_eq!(engine.pending_count(), 1);

    // Before debounce finishes (40ms + 50ms = 90ms), nothing is ready.
    let r_early = engine.poll(t0 + Duration::from_millis(80), None)?;
    assert!(r_early.is_empty());

    // After debounce finishes, file is still locked -> delayed, not dropped.
    let r_locked = engine.poll(t0 + Duration::from_millis(100), None)?;
    assert!(r_locked.is_empty());
    assert_eq!(engine.pending_count(), 1);

    // Unlock file -> first poll samples, second poll after stability_window emits.
    is_unlocked.store(true, Ordering::SeqCst);
    let r_sample = engine.poll(t0 + Duration::from_millis(110), None)?;
    assert!(r_sample.is_empty());
    let r_ready = engine.poll(t0 + Duration::from_millis(145), None)?;
    assert_eq!(r_ready.len(), 1);
    assert_eq!(r_ready[0].path, valid_file);
    assert_eq!(r_ready[0].folder_id, "inbox");
    assert_eq!(r_ready[0].profile_id, "profile-inbox");

    Ok(())
}

#[test]
fn growing_file_waits_until_size_stabilizes() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = TempDir::new("stability")?;
    let inbox = tmp.path().join("Inbox");
    fs::create_dir_all(&inbox)?;
    let growing = inbox.join("upload.bin");
    fs::write(&growing, b"chunk1")?;

    let router = WatchRouter::new(vec![watch_folder("inbox", &inbox, true)]);
    let config = WatchConfig {
        debounce_window: Duration::from_millis(10),
        stability_window: Duration::from_millis(30),
        rescan_interval: Duration::from_secs(60),
        self_move_ttl: Duration::from_secs(5),
    };
    let mut engine = WatchEngine::new(router, config, |_: &Path| true)?;

    let t0 = Instant::now();
    engine.push_event(&growing, t0);

    // First sample captures size 6.
    assert!(engine
        .poll(t0 + Duration::from_millis(15), None)?
        .is_empty());

    // File grows before stability window completes -> sample must reset.
    fs::write(&growing, b"chunk1+chunk2")?;
    assert!(engine
        .poll(t0 + Duration::from_millis(50), None)?
        .is_empty());

    // Still within new stability window (50ms + 30ms = 80ms).
    assert!(engine
        .poll(t0 + Duration::from_millis(70), None)?
        .is_empty());

    // Now stable with final size 13.
    let ready = engine.poll(t0 + Duration::from_millis(85), None)?;
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].path, growing);
    assert_eq!(ready[0].size, 13);

    Ok(())
}
