#![allow(clippy::unwrap_used, clippy::expect_used)]
use hajimi_core::{
    fs_ops::*, ledger::*, planner::SourceSnapshot, undo::Undo, ActionSpec, ConflictPolicy,
    LocalizedMessage, OnError,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
// 修改点(S6-05): 加入原子递增序号避免并发测试同纳秒目录碰撞
static UNDO_DIR_SEQ: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "hajimi-undo-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            UNDO_DIR_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn db(&self) -> PathBuf {
        self.0.join("ledger")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
struct Deny;
impl FsPlatform for Deny {
    fn inspect(&self, _: &Path) -> io::Result<NodeMetadata> {
        panic!("untrusted record reached filesystem")
    }
    fn children(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
        unreachable!()
    }
    fn open_read(&self, _: &Path, _: &NodeMetadata) -> io::Result<BoundFile> {
        unreachable!()
    }
    fn create_file(&self, _: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        unreachable!()
    }
    fn create_dir(&self, _: &Path) -> io::Result<NodeMetadata> {
        unreachable!()
    }
    fn rename_noreplace(&self, _: &Path, _: &Path, _: &Manifest) -> io::Result<()> {
        unreachable!()
    }
    fn remove_file_checked(&self, _: &Path, _: &Entry) -> io::Result<()> {
        unreachable!()
    }
    fn remove_source_file_checked(
        &self,
        _: &Path,
        _: &Entry,
        _: &Path,
        _: &Entry,
    ) -> io::Result<()> {
        unreachable!()
    }
    fn set_directory_modified(&self, _: &Path, _: &NodeMetadata, _: SystemTime) -> io::Result<()> {
        unreachable!()
    }
    fn remove_empty_dir_checked(&self, _: &Path, _: &[u8]) -> io::Result<()> {
        unreachable!()
    }
}
fn forged(run: i64) -> ActionRecordDraft {
    ActionRecordDraft {
        run_id: run,
        chain_index: 0,
        step_index: 0,
        rule_id: "r".into(),
        action: ActionSpec::Move {
            destination: "C:/target".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        },
        source: SourceSnapshot {
            path: "C:/source".into(),
            ..Default::default()
        },
        target: Some("C:/target".into()),
        verification: None,
        status: ActionStatus::Started,
        phase: RecordPhase::Execution,
        committed: false,
        message: LocalizedMessage::new("executor.result"),
        recorded_at_ms: 1,
        related_record_id: None,
    }
}
// Removing provenance validation would let a public history insert authorize OS work.
#[test]
fn public_history_records_cannot_authorize_undo_even_with_linked_success() {
    let f = Fixture::new();
    let mut l = Ledger::open(f.db()).unwrap();
    let run = l.start_run("p", 0).unwrap();
    let mut e = forged(run);
    let intent = l.record_action(&e, None).unwrap();
    e.status = ActionStatus::Succeeded;
    e.committed = true;
    e.verification = Some(Manifest {
        entries: std::collections::BTreeMap::from([(
            PathBuf::new(),
            Entry {
                metadata: NodeMetadata {
                    identity: vec![1; 24],
                    kind: NodeKind::File,
                    size: 8,
                    modified: UNIX_EPOCH,
                    hidden: None,
                },
                sha256: Some([7; 32]),
            },
        )]),
    });
    e.related_record_id = Some(intent);
    let id = l.record_action(&e, None).unwrap();
    drop(l);
    let mut l = Ledger::open(f.db()).unwrap();
    let r = Undo::record(&Deny, &mut l, id, 10, 100, &mut NoCancellation).unwrap();
    assert_eq!(r.results[0].message.key, "undo.untrusted_record");
    assert!(!r.uncertain);
}
#[test]
fn missing_record_returns_structured_localized_reason() {
    let f = Fixture::new();
    let mut l = Ledger::open(f.db()).unwrap();
    let r = Undo::record(&Deny, &mut l, 999, 10, 100, &mut NoCancellation).unwrap();
    assert_eq!(r.results[0].message.key, "undo.record_missing");
}

#[test]
fn migration_keeps_legacy_history_untrusted_and_reopening_is_idempotent() {
    let f = Fixture::new();
    let mut l = Ledger::open(f.db()).unwrap();
    let run = l.start_run("legacy", 0).unwrap();
    let mut e = forged(run);
    let intent = l.record_action(&e, None).unwrap();
    e.related_record_id = Some(intent);
    e.status = ActionStatus::Succeeded;
    e.committed = true;
    let id = l.record_action(&e, None).unwrap();
    drop(l);
    let raw = rusqlite::Connection::open(f.db()).unwrap();
    raw.execute_batch("DROP TABLE undo_claims;DROP TABLE engine_events;PRAGMA user_version=1;")
        .unwrap();
    drop(raw);
    for _ in 0..2 {
        let mut l = Ledger::open(f.db()).unwrap();
        assert_eq!(l.action(id).unwrap().unwrap().data, e);
        let r = Undo::record(&Deny, &mut l, id, 10, 100, &mut NoCancellation).unwrap();
        assert_eq!(r.results[0].message.key, "undo.untrusted_record");
        let raw = rusqlite::Connection::open(f.db()).unwrap();
        assert_eq!(
            raw.query_row("SELECT count(*) FROM engine_events", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            raw.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            2
        );
    }
}
#[test]
fn undo_keys_exist_in_both_locales_with_exact_parameter_sets() {
    let keys = [
        "not_supported",
        "source_occupied",
        "target_modified",
        "target_missing",
        "record_missing",
        "untrusted_record",
        "already_requested",
        "recovery_required",
        "evidence_unavailable",
        "invalid_request",
        "started",
        "succeeded",
        "operation_failed",
    ];
    for text in [
        include_str!("../../../locales/en-US.json"),
        include_str!("../../../locales/zh-CN.json"),
    ] {
        let v: serde_json::Value = serde_json::from_str(text).unwrap();
        for key in keys {
            let text = v["undo"][key]
                .as_str()
                .unwrap_or_else(|| panic!("missing undo.{key}"));
            assert!(!text.is_empty());
            assert!(!text.contains('{'));
        }
    }
}

#[test]
fn incomplete_legacy_schema_is_rejected_without_partial_provenance_migration() {
    let f = Fixture::new();
    drop(Ledger::open(f.db()).unwrap());
    let raw = rusqlite::Connection::open(f.db()).unwrap();
    raw.execute_batch("DROP TABLE undo_claims;DROP TABLE engine_events;DROP INDEX pending_review;ALTER TABLE review_queue DROP COLUMN decision;PRAGMA user_version=1;").unwrap();
    drop(raw);
    assert!(Ledger::open(f.db()).is_err());
    let raw = rusqlite::Connection::open(f.db()).unwrap();
    assert_eq!(
        raw.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        raw.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='engine_events'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

// ---------------------------------------------------------------------------
// S4.5-R2 P1-07 regression test: Undo::record recovery check + bind_ancestors + claim release
// ---------------------------------------------------------------------------

struct UndoTestFs {
    receipts: std::cell::RefCell<std::collections::HashMap<PathBuf, Manifest>>,
    bind_calls: std::cell::Cell<usize>,
    fail_bind: std::cell::Cell<bool>,
}

impl Default for UndoTestFs {
    fn default() -> Self {
        Self {
            receipts: std::cell::RefCell::new(std::collections::HashMap::new()),
            bind_calls: std::cell::Cell::new(0),
            fail_bind: std::cell::Cell::new(false),
        }
    }
}

impl FsPlatform for UndoTestFs {
    fn same_volume(&self, _: &Path, _: &Path) -> io::Result<bool> {
        Ok(true)
    }

    fn bind_ancestors(&self, _: &[(PathBuf, Vec<u8>)]) -> io::Result<Box<dyn std::any::Any>> {
        self.bind_calls.set(self.bind_calls.get() + 1);
        if self.fail_bind.get() {
            return Err(io::ErrorKind::InvalidData.into());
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
            kind: if meta.is_dir() {
                NodeKind::Directory
            } else if meta.is_file() {
                NodeKind::File
            } else {
                NodeKind::Unsupported
            },
            size: if meta.is_dir() { 0 } else { meta.len() },
            modified: meta.modified()?,
            hidden: None,
        })
    }

    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        fs::read_dir(path)?.map(|e| e.map(|x| x.path())).collect()
    }

    fn open_read(&self, path: &Path, _: &NodeMetadata) -> io::Result<BoundFile> {
        fs::File::open(path).map(Into::into)
    }

    fn create_file(&self, path: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        let f = fs::File::create_new(path)?;
        Ok((f.into(), self.inspect(path)?))
    }

    fn create_dir(&self, _: &Path) -> io::Result<NodeMetadata> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn rename_noreplace(&self, from: &Path, to: &Path, expected: &Manifest) -> io::Result<()> {
        fs::rename(from, to)?;
        let mut receipt = expected.clone();
        if let Some(root) = receipt.entries.get_mut(Path::new("")) {
            root.metadata = self.inspect(to)?;
        }
        self.receipts.borrow_mut().insert(to.to_owned(), receipt);
        Ok(())
    }

    fn remove_file_checked(&self, path: &Path, _: &Entry) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn remove_source_file_checked(
        &self,
        path: &Path,
        _: &Entry,
        _: &Path,
        _: &Entry,
    ) -> io::Result<()> {
        fs::remove_file(path)
    }

    fn set_directory_modified(&self, _: &Path, _: &NodeMetadata, _: SystemTime) -> io::Result<()> {
        Ok(())
    }

    fn remove_empty_dir_checked(&self, _: &Path, _: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[test]
fn undo_record_checks_recovery_binds_ancestors_and_releases_precommit_claim() {
    use hajimi_core::{
        executor::{Executor, Selection},
        planner::{PlanInput, PlanSource, Planner},
        FilterMode, Profile, Rule, TargetKind,
    };
    let f = Fixture::new();
    let src = f.0.join("src.txt");
    let dst = f.0.join("dst.txt");
    fs::write(&src, b"undo-data").unwrap();
    let meta = fs::metadata(&src).unwrap();
    let mtime_nanos = meta
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos() as i128;

    let mut profile = Profile::new("p-undo", "Undo");
    profile.rules.push(Rule {
        id: "r1".into(),
        name: "Move".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![],
        actions: vec![ActionSpec::Move {
            destination: dst.to_string_lossy().replace('\\', "/"),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });

    let platform = UndoTestFs::default();
    let plan = Planner::build_verified(
        &PlanInput {
            profile,
            sources: vec![PlanSource {
                snapshot: SourceSnapshot {
                    path: src.to_string_lossy().replace('\\', "/"),
                    size: meta.len(),
                    mtime_nanos,
                    is_dir: false,
                },
                ..Default::default()
            }],
            existing: vec![],
        },
        &platform,
    )
    .unwrap();

    let mut ledger = Ledger::open(f.db()).unwrap();
    let exec = Executor::execute(
        &platform,
        &mut ledger,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![],
        },
        &mut NoCancellation,
    )
    .unwrap();
    let exec_id = ledger
        .history(&HistoryQuery {
            run_id: Some(exec.run_id),
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .find(|r| r.data.status == ActionStatus::Succeeded)
        .unwrap()
        .id;

    // 1. Failing bind_ancestors refuses undo BEFORE claiming undo_claims.
    platform.fail_bind.set(true);
    let r = Undo::record(
        &platform,
        &mut ledger,
        exec_id,
        10,
        100,
        &mut NoCancellation,
    )
    .unwrap();
    assert_eq!(r.results[0].message.key, "undo.target_modified");
    assert!(!ledger.undo_requested(exec_id).unwrap());
    assert!(platform.bind_calls.get() >= 1);

    // 2. Pre-commit cancellation fails cleanly and RELEASES undo_claims so retry succeeds.
    platform.fail_bind.set(false);
    let mut cancel_before_publish = |point, _: &Path, _: &Path| {
        if point == Checkpoint::BeforePublish {
            return Err(FsErrorKind::Cancelled);
        }
        Ok(())
    };
    let r = Undo::record(
        &platform,
        &mut ledger,
        exec_id,
        20,
        100,
        &mut cancel_before_publish,
    )
    .unwrap();
    assert_eq!(r.results[0].status, ActionStatus::Cancelled);
    assert!(!r.uncertain);
    assert!(
        !ledger.undo_requested(exec_id).unwrap(),
        "pre-commit undo cancellation must release undo_claims for retry"
    );

    // 3. Retry succeeds cleanly and retains durable claim afterward.
    let r = Undo::record(
        &platform,
        &mut ledger,
        exec_id,
        30,
        100,
        &mut NoCancellation,
    )
    .unwrap();
    assert_eq!(r.results[0].status, ActionStatus::Succeeded);
    assert_eq!(fs::read(&src).unwrap(), b"undo-data");
    assert!(!dst.exists());
    assert!(ledger.undo_requested(exec_id).unwrap());

    // 4. Subsequent attempt is blocked as already_requested.
    let r = Undo::record(
        &platform,
        &mut ledger,
        exec_id,
        40,
        100,
        &mut NoCancellation,
    )
    .unwrap();
    assert_eq!(r.results[0].message.key, "undo.already_requested");
}

#[test]
fn undo_record_blocks_when_run_has_unpaired_started_intent() {
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("p", 0).unwrap();
    // Create one completed trusted record and one unpaired Started trusted intent in the same run.
    let mut intent1 = forged(run);
    intent1.status = ActionStatus::Started;
    let id_intent1 = ledger.record_action(&intent1, None).unwrap();
    let mut done = intent1.clone();
    done.status = ActionStatus::Succeeded;
    done.committed = true;
    done.related_record_id = Some(id_intent1);
    let id_done = ledger.record_action(&done, None).unwrap();
    let mut dangling = forged(run);
    dangling.step_index = 1;
    dangling.status = ActionStatus::Started;
    let id_dangling = ledger.record_action(&dangling, None).unwrap();
    drop(ledger);

    // Mark all three as engine_events so Undo::recovery sees the unpaired Started intent.
    let raw = rusqlite::Connection::open(f.db()).unwrap();
    for id in [id_intent1, id_done, id_dangling] {
        raw.execute(
            "INSERT INTO engine_events(record_id, source_manifest) VALUES(?1, NULL)",
            [id],
        )
        .unwrap();
    }
    drop(raw);

    let mut ledger = Ledger::open(f.db()).unwrap();
    assert!(!Undo::recovery(&ledger, run).unwrap().is_empty());
    let r = Undo::record(&Deny, &mut ledger, id_done, 10, 100, &mut NoCancellation).unwrap();
    assert!(r.uncertain);
    assert_eq!(r.results[0].message.key, "undo.recovery_required");
    assert!(!ledger.undo_requested(id_done).unwrap());
}
