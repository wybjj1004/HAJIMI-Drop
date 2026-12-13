#![allow(clippy::unwrap_used, clippy::expect_used)]
use hajimi_core::{
    fs_ops::*, ledger::*, planner::SourceSnapshot, undo::Undo, ActionSpec, ConflictPolicy,
    LocalizedMessage, OnError,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let p = std::env::temp_dir().join(format!(
            "hajimi-undo-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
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
