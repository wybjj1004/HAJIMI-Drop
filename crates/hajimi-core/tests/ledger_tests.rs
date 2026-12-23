#![allow(clippy::unwrap_used, clippy::expect_used)]
use hajimi_core::{
    fs_ops::{Entry, Manifest, NodeKind, NodeMetadata},
    ledger::*,
    planner::SourceSnapshot,
    ActionSpec, LocalizedMessage, OnError,
};
use rusqlite::Connection;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc, Barrier,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "hajimi-s2-05-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn db(&self) -> PathBuf {
        self.0.join("ledger.sqlite")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn draft(run_id: i64, path: &str, rule: &str, time: i64) -> ActionRecordDraft {
    ActionRecordDraft {
        run_id,
        chain_index: 0,
        step_index: 0,
        rule_id: rule.into(),
        action: ActionSpec::Copy {
            destination: "C:/out/a.txt".into(),
            conflict_policy: Default::default(),
            continue_with: Default::default(),
            on_error: OnError::Stop,
        },
        source: SourceSnapshot {
            path: path.into(),
            size: u64::MAX,
            mtime_nanos: i128::from(i64::MAX) * 1_000_000_000,
            is_dir: false,
        },
        target: Some("C:/out/a.txt".into()),
        verification: Some(Manifest {
            entries: BTreeMap::from([(
                PathBuf::new(),
                Entry {
                    metadata: NodeMetadata {
                        identity: vec![1, 2, 3],
                        kind: NodeKind::File,
                        size: u64::MAX,
                        modified: UNIX_EPOCH + Duration::from_nanos(123),
                        hidden: None,
                    },
                    sha256: Some([42; 32]),
                },
            )]),
        }),
        status: ActionStatus::Succeeded,
        phase: RecordPhase::Execution,
        committed: true,
        message: LocalizedMessage::new("status.success"),
        recorded_at_ms: time,
        related_record_id: None,
    }
}
fn query() -> HistoryQuery {
    HistoryQuery {
        limit: 50,
        ..Default::default()
    }
}

#[test]
fn real_file_reopen_retains_typed_actions_runs_guards_and_reviews() {
    let f = Fixture::new();
    let (run, id, review, expected);
    {
        let mut ledger = Ledger::open(f.db()).unwrap();
        run = ledger.start_run("profile", 10).unwrap();
        expected = draft(run, "C:\\源\\100%_a.txt", "rule", 11);
        id = ledger
            .record_action(
                &expected,
                Some(&AntiRetriggerDraft {
                    path: "C:/out/a.txt".into(),
                    rule_id: "rule".into(),
                    expires_at_ms: 100,
                }),
            )
            .unwrap();
        review = ledger
            .enqueue_review(&ReviewDraft {
                run_id: run,
                chain_index: 2,
                source: expected.source.clone(),
                reason: LocalizedMessage::new("risk.deceptive_executable"),
                created_at_ms: 12,
            })
            .unwrap();
        ledger
            .finish_run(
                run,
                13,
                RunStatus::Completed,
                LocalizedMessage::new("status.success"),
            )
            .unwrap();
    }
    assert!(fs::metadata(f.db()).unwrap().len() > 0);
    let mut ledger = Ledger::open(f.db()).unwrap();
    let record = ledger.action(id).unwrap().unwrap();
    assert_eq!(record.id, id);
    assert_eq!(record.data, expected);
    assert_eq!(ledger.history(&query()).unwrap(), vec![record]);
    let saved_run = ledger.run(run).unwrap().unwrap();
    assert_eq!(saved_run.profile_id, "profile");
    assert_eq!(saved_run.started_at_ms, 10);
    assert_eq!(saved_run.finished_at_ms, Some(13));
    assert_eq!(saved_run.status, RunStatus::Completed);
    assert_eq!(saved_run.message.unwrap().key, "status.success");
    assert!(!ledger.is_suppressed("C:/out/a.txt", "rule", 10).unwrap());
    assert!(ledger.is_suppressed("C:/out/a.txt", "rule", 11).unwrap());
    assert!(ledger.is_suppressed("C:/out/a.txt", "rule", 99).unwrap());
    assert!(!ledger.is_suppressed("C:/out/a.txt", "rule", 100).unwrap());
    assert!(!ledger.is_suppressed("C:/out/a.txt", "other", 20).unwrap());
    let items = ledger.pending_reviews(10, 0).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, review);
    assert_eq!(items[0].data.source, expected.source);
    assert_eq!(items[0].data.chain_index, 2);
    ledger
        .resolve_review(review, ReviewDecision::Approved)
        .unwrap();
    assert!(ledger.pending_reviews(10, 0).unwrap().is_empty());
    assert!(ledger
        .resolve_review(review, ReviewDecision::Rejected)
        .is_err());
    let raw = Connection::open(f.db()).unwrap();
    assert_eq!(
        raw.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
    assert_eq!(
        raw.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        LEDGER_SCHEMA_VERSION
    );
    for table in ["runs", "action_records", "anti_retrigger", "review_queue"] {
        let exists: bool = raw
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
                [table],
                |r| r.get(0),
            )
            .unwrap();
        assert!(exists);
    }
}

#[test]
fn history_filters_literal_basename_rule_half_open_time_and_stable_pages() {
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("p", 0).unwrap();
    for (path, rule, time) in [
        ("/100%_/no.txt", "r", 10),
        ("C:\\src\\100%_报告.txt", "r' OR 1=1 --", 20),
        ("/src/100xx报告.txt", "r", 20),
        ("/src/报告.txt", "r", 30),
    ] {
        ledger
            .record_action(&draft(run, path, rule, time), None)
            .unwrap();
    }
    let all = ledger.history(&query()).unwrap();
    assert_eq!(
        all.iter()
            .map(|r| r.data.recorded_at_ms)
            .collect::<Vec<_>>(),
        vec![30, 20, 20, 10]
    );
    assert!(all[1].id > all[2].id);
    let mut q = query();
    q.filename_contains = Some("100%_".into());
    assert_eq!(ledger.history(&q).unwrap().len(), 1);
    q.rule_id = Some("r' OR 1=1 --".into());
    assert_eq!(
        ledger.history(&q).unwrap()[0].data.source.path,
        "C:\\src\\100%_报告.txt"
    );
    q.rule_id = Some("r".into());
    assert!(ledger.history(&q).unwrap().is_empty());
    let q = HistoryQuery {
        from_ms: Some(20),
        to_ms: Some(30),
        ..query()
    };
    assert_eq!(ledger.history(&q).unwrap().len(), 2);
    let q = HistoryQuery {
        from_ms: Some(20),
        to_ms: Some(20),
        ..query()
    };
    assert!(ledger.history(&q).unwrap().is_empty());
    let q = HistoryQuery {
        limit: 2,
        offset: 2,
        ..query()
    };
    assert_eq!(ledger.history(&q).unwrap(), all[2..]);
    assert!(ledger
        .history(&HistoryQuery {
            offset: 4,
            ..query()
        })
        .unwrap()
        .is_empty());
    assert_eq!(
        ledger
            .history(&HistoryQuery {
                run_id: Some(run),
                ..query()
            })
            .unwrap()
            .len(),
        4
    );
    assert!(ledger
        .history(&HistoryQuery {
            run_id: Some(run + 1),
            ..query()
        })
        .unwrap()
        .is_empty());
    for q in [
        HistoryQuery {
            limit: 0,
            ..query()
        },
        HistoryQuery {
            limit: 501,
            ..query()
        },
        HistoryQuery {
            offset: u64::MAX,
            ..query()
        },
        HistoryQuery {
            from_ms: Some(30),
            to_ms: Some(20),
            ..query()
        },
    ] {
        assert_eq!(
            ledger.history(&q).unwrap_err().kind,
            LedgerErrorKind::InvalidInput
        );
    }
}

#[test]
fn failed_guard_or_foreign_key_rolls_back_record_without_losing_history() {
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("p", 0).unwrap();
    let first = ledger
        .record_action(&draft(run, "/a", "r", 10), None)
        .unwrap();
    let bad_guard = AntiRetriggerDraft {
        path: "/a".into(),
        rule_id: "r".into(),
        expires_at_ms: 10,
    };
    assert!(ledger
        .record_action(&draft(run, "/b", "r", 10), Some(&bad_guard))
        .is_err());
    assert!(ledger
        .record_action(&draft(run + 10, "/b", "r", 11), None)
        .is_err());
    let mut linked = draft(run, "/b", "r", 12);
    linked.related_record_id = Some(first + 999);
    assert!(ledger.record_action(&linked, None).is_err());
    let other = ledger.start_run("other", 0).unwrap();
    linked.run_id = other;
    linked.related_record_id = Some(first);
    assert!(ledger.record_action(&linked, None).is_err());
    assert_eq!(ledger.history(&query()).unwrap().len(), 1);
    assert_eq!(
        ledger.action(first).unwrap().unwrap().data.source.path,
        "/a"
    );
    assert!(ledger.action(999).unwrap().is_none());
    assert!(ledger.run(999).unwrap().is_none());
    linked.run_id = run;
    linked.phase = RecordPhase::Undo;
    let second = ledger.record_action(&linked, None).unwrap();
    assert!(second > first);
    assert_eq!(
        ledger
            .action(second)
            .unwrap()
            .unwrap()
            .data
            .related_record_id,
        Some(first)
    );
    assert_eq!(
        ledger.action(first).unwrap().unwrap().data.phase,
        RecordPhase::Execution
    );
}

#[test]
fn schema_rejects_future_and_unversioned_content_without_mutating_it() {
    for version in [3, -1, 0] {
        let f = Fixture::new();
        {
            let raw = Connection::open(f.db()).unwrap();
            raw.execute_batch("CREATE TABLE keep(value TEXT); INSERT INTO keep VALUES('history');")
                .unwrap();
            raw.pragma_update(None, "user_version", version).unwrap();
        }
        let bytes = fs::read(f.db()).unwrap();
        let error = Ledger::open(f.db()).err().unwrap();
        assert_eq!(
            error.kind,
            if version == 0 {
                LedgerErrorKind::InvalidData
            } else {
                LedgerErrorKind::UnsupportedSchema
            }
        );
        assert_eq!(fs::read(f.db()).unwrap(), bytes);
        let raw = Connection::open(f.db()).unwrap();
        assert_eq!(
            raw.query_row("SELECT value FROM keep", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "history"
        );
    }
}

#[test]
fn initialization_lock_failure_is_bounded_and_retry_migrates_once() {
    let f = Fixture::new();
    let raw = Connection::open(f.db()).unwrap();
    raw.execute_batch("PRAGMA journal_mode=WAL; BEGIN IMMEDIATE;")
        .unwrap();
    let start = Instant::now();
    let error = Ledger::open(f.db()).err().unwrap();
    assert_eq!(error.kind, LedgerErrorKind::Busy);
    assert!(start.elapsed() >= Duration::from_secs(1));
    assert!(start.elapsed() < Duration::from_secs(4));
    raw.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        raw.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        raw.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type='table'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("p", 0).unwrap();
    drop(ledger);
    let ledger = Ledger::open(f.db()).unwrap();
    assert!(ledger.run(run).unwrap().is_some());
}

#[test]
fn wal_reader_snapshot_does_not_block_committing_writer() {
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let first = ledger.start_run("p", 0).unwrap();
    let reader = Connection::open(f.db()).unwrap();
    reader.execute_batch("BEGIN; SELECT * FROM runs;").unwrap();
    let path = f.db();
    let writer = thread::spawn(move || {
        let mut writer = Ledger::open(path).unwrap();
        writer.start_run("second", 1)
    });
    let second = writer.join().unwrap().unwrap();
    assert!(second > first);
    assert_eq!(
        reader
            .query_row("SELECT count(*) FROM runs", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    reader.execute_batch("COMMIT").unwrap();
    assert_eq!(
        reader
            .query_row("SELECT count(*) FROM runs", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[test]
fn busy_timeout_waits_for_writer_while_independent_reader_still_reads() {
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("p", 0).unwrap();
    let raw = Connection::open(f.db()).unwrap();
    raw.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let path = f.db();
    let worker = thread::spawn(move || {
        let mut other = Ledger::open(path).unwrap();
        started_tx.send(()).unwrap();
        let result = other.record_action(&draft(run, "/wait", "r", 1), None);
        done_tx.send(result).unwrap();
    });
    started_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(matches!(
        done_rx.recv_timeout(Duration::from_millis(150)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert!(ledger.history(&query()).unwrap().is_empty());
    raw.execute_batch("COMMIT").unwrap();
    let result = done_rx.recv_timeout(Duration::from_secs(10));
    worker.join().unwrap();
    assert!(result.unwrap().is_ok());
    assert_eq!(ledger.history(&query()).unwrap().len(), 1);
}

#[test]
fn independent_threads_open_migrate_and_write_without_lost_events() {
    let f = Fixture::new();
    let barrier = Arc::new(Barrier::new(5));
    let workers: Vec<_> = (0..4)
        .map(|index| {
            let path = f.db();
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                let mut ledger = Ledger::open(path).unwrap();
                let run = ledger.start_run(&format!("p{index}"), 0).unwrap();
                for time in 0..20 {
                    ledger
                        .record_action(&draft(run, "/file", "r", time), None)
                        .unwrap();
                    assert!(!ledger.history(&query()).unwrap().is_empty());
                }
            })
        })
        .collect();
    barrier.wait();
    let results: Vec<_> = workers.into_iter().map(|worker| worker.join()).collect();
    assert!(results.iter().all(|result| result.is_ok()));
    let ledger = Ledger::open(f.db()).unwrap();
    let rows = ledger
        .history(&HistoryQuery {
            limit: 500,
            ..query()
        })
        .unwrap();
    assert_eq!(rows.len(), 80);
    assert_eq!(rows.iter().map(|r| r.id).collect::<BTreeSet<_>>().len(), 80);
}

#[test]
fn invalid_database_and_corrupt_payload_are_errors_not_empty_history() {
    let f = Fixture::new();
    fs::write(f.db(), b"not a sqlite database").unwrap();
    assert!(Ledger::open(f.db()).is_err());
    fs::remove_file(f.db()).unwrap();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("p", 0).unwrap();
    let id = ledger
        .record_action(&draft(run, "/a", "r", 1), None)
        .unwrap();
    let raw = Connection::open(f.db()).unwrap();
    raw.execute("UPDATE action_records SET payload='{}' WHERE id=?1", [id])
        .unwrap();
    assert_eq!(
        ledger.history(&query()).unwrap_err().kind,
        LedgerErrorKind::InvalidData
    );
    assert!(ledger.action(id).is_err());
}

#[test]
fn invalid_inputs_and_terminal_run_updates_do_not_change_prior_state() {
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    assert!(ledger.start_run("", 0).is_err());
    let rollback_run = ledger.start_run("p", 10).unwrap();
    ledger
        .finish_run(
            rollback_run,
            9,
            RunStatus::Completed,
            LocalizedMessage::new("status.success"),
        )
        .unwrap();
    let rolled = ledger.run(rollback_run).unwrap().unwrap();
    assert_eq!(rolled.status, RunStatus::Completed);
    assert_eq!(rolled.finished_at_ms, Some(10));
    let run = ledger.start_run("p", 10).unwrap();
    assert!(ledger
        .finish_run(
            run,
            11,
            RunStatus::Running,
            LocalizedMessage::new("status.success")
        )
        .is_err());
    ledger
        .finish_run(
            run,
            12,
            RunStatus::Failed,
            LocalizedMessage::new("status.failed"),
        )
        .unwrap();
    assert!(ledger
        .finish_run(
            run,
            13,
            RunStatus::Completed,
            LocalizedMessage::new("status.success")
        )
        .is_err());
    assert_eq!(ledger.run(run).unwrap().unwrap().status, RunStatus::Failed);
    assert!(ledger.pending_reviews(0, 0).is_err());
    let review = ReviewDraft {
        run_id: 999,
        chain_index: 0,
        source: SourceSnapshot::default(),
        reason: LocalizedMessage::new("risk.deceptive_executable"),
        created_at_ms: 0,
    };
    assert!(ledger.enqueue_review(&review).is_err());
    assert!(ledger
        .resolve_review(999, ReviewDecision::Rejected)
        .is_err());
    let mut bad = draft(run, "", "r", 12);
    assert!(ledger.record_action(&bad, None).is_err());
    bad.source.path = "/a".into();
    bad.message.key.clear();
    assert!(ledger.record_action(&bad, None).is_err());
    assert!(ledger.history(&query()).unwrap().is_empty());
}

#[test]
fn all_locale_keys_and_placeholder_sets_match_including_ledger_errors() {
    fn flatten(
        value: &serde_json::Value,
        prefix: &str,
        out: &mut BTreeMap<String, BTreeSet<String>>,
    ) {
        for (key, value) in value.as_object().unwrap() {
            if key == "_meta" {
                continue;
            }
            let name = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            if let Some(text) = value.as_str() {
                let placeholders = text
                    .split('{')
                    .skip(1)
                    .map(|part| part.split('}').next().unwrap().to_string())
                    .collect();
                out.insert(name, placeholders);
            } else {
                flatten(value, &name, out);
            }
        }
    }
    let mut en = BTreeMap::new();
    let mut zh = BTreeMap::new();
    flatten(
        &serde_json::from_str(include_str!("../../../locales/en-US.json")).unwrap(),
        "",
        &mut en,
    );
    flatten(
        &serde_json::from_str(include_str!("../../../locales/zh-CN.json")).unwrap(),
        "",
        &mut zh,
    );
    assert_eq!(en, zh);
    assert_eq!(
        en.get("ledger.operation_failed").unwrap(),
        &BTreeSet::from(["reason".into()])
    );
    assert_eq!(
        en.get("ledger.schema_unsupported").unwrap(),
        &BTreeSet::from(["actual".into(), "expected".into()])
    );
}

#[test]
fn event_links_must_refer_to_prior_records_not_the_new_event_itself() {
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("p", 0).unwrap();
    let mut record = draft(run, "/a", "r", 1);
    record.related_record_id = Some(1);
    assert!(ledger.record_action(&record, None).is_err());
    assert!(ledger.history(&query()).unwrap().is_empty());
}

#[test]
fn held_writer_exhausts_busy_timeout_without_losing_prior_history() {
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("p", 0).unwrap();
    let first = ledger
        .record_action(&draft(run, "/old", "r", 1), None)
        .unwrap();
    let raw = Connection::open(f.db()).unwrap();
    raw.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = Instant::now();
    let error = ledger
        .record_action(&draft(run, "/new", "r", 2), None)
        .unwrap_err();
    assert_eq!(error.kind, LedgerErrorKind::Busy);
    assert_eq!(error.message.key, "ledger.operation_failed");
    assert_eq!(error.message.params["reason"], "busy");
    assert_eq!(error.to_string(), "ledger.operation_failed");
    assert!(start.elapsed() >= Duration::from_secs(1));
    assert!(start.elapsed() < Duration::from_secs(4));
    assert_eq!(ledger.history(&query()).unwrap().len(), 1);
    raw.execute_batch("ROLLBACK").unwrap();
    assert!(
        ledger
            .record_action(&draft(run, "/new", "r", 2), None)
            .unwrap()
            > first
    );
}

#[test]
fn review_fifo_pages_duplicate_and_resolution_preserve_audit() {
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("p", 0).unwrap();
    let mut review = ReviewDraft {
        run_id: run,
        chain_index: 0,
        source: draft(run, "/x", "r", 0).source,
        reason: LocalizedMessage::new("risk.permanent_delete"),
        created_at_ms: 2,
    };
    let first = ledger.enqueue_review(&review).unwrap();
    assert!(ledger.enqueue_review(&review).is_err());
    review.chain_index = 1;
    review.created_at_ms = 1;
    let second = ledger.enqueue_review(&review).unwrap();
    assert_eq!(ledger.pending_review_count().unwrap(), 2);
    assert_eq!(ledger.pending_reviews(1, 0).unwrap()[0].id, second);
    assert_eq!(ledger.pending_reviews(1, 1).unwrap()[0].id, first);
    assert!(ledger.pending_reviews(1, 2).unwrap().is_empty());
    ledger
        .resolve_review(first, ReviewDecision::Rejected)
        .unwrap();
    drop(ledger);
    let ledger = Ledger::open(f.db()).unwrap();
    assert_eq!(ledger.pending_reviews(20, 0).unwrap().len(), 1);
    assert_eq!(ledger.pending_review_count().unwrap(), 1);
    let raw = Connection::open(f.db()).unwrap();
    assert_eq!(
        raw.query_row(
            "SELECT decision FROM review_queue WHERE id=?1",
            [first],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "\"rejected\""
    );
    assert_eq!(
        raw.query_row("SELECT count(*) FROM review_queue", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[test]
fn failed_record_can_retain_committed_target_and_missing_evidence_is_not_invented() {
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("p", 0).unwrap();
    let mut record = draft(run, "/x", "r", 1);
    record.status = ActionStatus::Started;
    record.committed = false;
    record.verification = None;
    let intent = ledger.record_action(&record, None).unwrap();
    record.status = ActionStatus::Failed;
    record.committed = true;
    record.related_record_id = Some(intent);
    record.message = LocalizedMessage::new("fs.operation_failed");
    record
        .message
        .params
        .insert("reason".into(), serde_json::json!("io"));
    record
        .message
        .params
        .insert("committed".into(), serde_json::json!(true));
    let outcome = ledger.record_action(&record, None).unwrap();
    drop(ledger);
    let ledger = Ledger::open(f.db()).unwrap();
    assert_eq!(ledger.action(outcome).unwrap().unwrap().data, record);
    assert_eq!(
        ledger.action(intent).unwrap().unwrap().data.status,
        ActionStatus::Started
    );
    assert!(ledger
        .action(outcome)
        .unwrap()
        .unwrap()
        .data
        .verification
        .is_none());
}

#[test]
fn incomplete_v1_is_rejected_without_rebuilding_and_missing_parent_fails() {
    let f = Fixture::new();
    assert!(Ledger::open(f.0.join("missing/ledger.sqlite")).is_err());
    let ledger = Ledger::open(f.db()).unwrap();
    drop(ledger);
    let raw = Connection::open(f.db()).unwrap();
    raw.execute_batch("DROP TABLE review_queue").unwrap();
    drop(raw);
    assert!(Ledger::open(f.db()).is_err());
    let raw = Connection::open(f.db()).unwrap();
    assert_eq!(
        raw.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name='review_queue'",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        raw.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        LEDGER_SCHEMA_VERSION
    );
}

#[test]
fn all_m1_actions_and_structured_parameters_survive_reopen_without_coercion() {
    use hajimi_core::{ArchiveFormat, ConflictPolicy, ContinueWith};
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("p", 0).unwrap();
    let actions = vec![
        ActionSpec::Move {
            destination: "/dest".into(),
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Skip,
        },
        ActionSpec::Copy {
            destination: "/dest".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            continue_with: ContinueWith::Copy,
            on_error: OnError::Stop,
        },
        ActionSpec::Rename {
            template: "{name}".into(),
            conflict_policy: ConflictPolicy::Overwrite,
            on_error: OnError::Skip,
        },
        ActionSpec::Delete {
            permanent: false,
            on_error: OnError::Stop,
        },
        ActionSpec::Ignore {
            on_error: OnError::Skip,
        },
        ActionSpec::Compress {
            destination: "/archive".into(),
            format: ArchiveFormat::SevenZip,
            conflict_policy: ConflictPolicy::TrashExisting,
            on_error: OnError::Stop,
        },
        ActionSpec::Extract {
            destination: "/dir".into(),
            conflict_policy: ConflictPolicy::Skip,
            on_error: OnError::Skip,
        },
    ];
    let mut ids = vec![];
    for action in &actions {
        let mut record = draft(run, "/a", "r", 1);
        record.action = action.clone();
        record.target = None;
        record.verification = None;
        ids.push(ledger.record_action(&record, None).unwrap());
    }
    drop(ledger);
    let ledger = Ledger::open(f.db()).unwrap();
    for (id, action) in ids.into_iter().zip(actions) {
        assert_eq!(ledger.action(id).unwrap().unwrap().data.action, action);
    }
}

#[test]
fn uncommitted_schema_and_event_transactions_recover_on_reopen() {
    let f = Fixture::new();
    {
        let mut raw = Connection::open(f.db()).unwrap();
        raw.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
        let tx = raw.transaction().unwrap();
        tx.execute_batch("CREATE TABLE runs(partial TEXT); PRAGMA user_version=1;")
            .unwrap();
        // Close an uncommitted transaction, simulating an interrupted migration boundary.
    }
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("p", 0).unwrap();
    let id = ledger
        .record_action(&draft(run, "/safe", "r", 1), None)
        .unwrap();
    drop(ledger);
    {
        let mut raw = Connection::open(f.db()).unwrap();
        let tx = raw.transaction().unwrap();
        tx.execute("DELETE FROM action_records WHERE id=?1", [id])
            .unwrap();
        tx.execute("UPDATE runs SET profile_id='lost' WHERE id=?1", [run])
            .unwrap();
    }
    let ledger = Ledger::open(f.db()).unwrap();
    assert_eq!(
        ledger.action(id).unwrap().unwrap().data.source.path,
        "/safe"
    );
    assert_eq!(ledger.run(run).unwrap().unwrap().profile_id, "p");
}

// ---------------------------------------------------------------------------
// S4.5-R2 P1-07 regression tests
// ---------------------------------------------------------------------------

#[test]
fn anti_retrigger_uses_path_key_index_and_respects_mtime_and_expiry_with_1000_plus_rows() {
    use std::path::Path;
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("perf-profile", 1_000).unwrap();

    // Seed 1,050 distinct anti_retrigger rows to ensure indexed lookup scales cleanly.
    for i in 0..1050u64 {
        let mut rec = draft(
            run,
            &format!("C:/Inbox/file_{i}.txt"),
            "r-move",
            2_000 + i as i64,
        );
        rec.source.size = 16;
        rec.source.mtime_nanos = 123_456;
        rec.verification = Some(Manifest {
            entries: BTreeMap::from([(
                PathBuf::new(),
                Entry {
                    metadata: NodeMetadata {
                        identity: vec![1, 2, 3],
                        kind: NodeKind::File,
                        size: 16,
                        modified: UNIX_EPOCH + Duration::from_nanos(123_400),
                        hidden: None,
                    },
                    sha256: Some([9; 32]),
                },
            )]),
        });
        let guard = AntiRetriggerDraft {
            path: format!("C:/Inbox/file_{i}.txt"),
            rule_id: "r-move".into(),
            expires_at_ms: 10_000 + i as i64,
        };
        ledger.record_action(&rec, Some(&guard)).unwrap();
    }

    // Verify SQLite query planner uses the anti_retrigger_path_key index (no full table scan).
    let raw = Connection::open(f.db()).unwrap();
    let mut stmt = raw
        .prepare(
            "EXPLAIN QUERY PLAN \
             SELECT a.payload FROM anti_retrigger g \
             JOIN action_records a ON a.id = g.record_id \
             WHERE g.path_key = ?1 ORDER BY g.record_id DESC LIMIT 1",
        )
        .unwrap();
    let plan_lines: Vec<String> = stmt
        .query_map(["[]"], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    assert!(
        plan_lines
            .iter()
            .any(|line| line.contains("anti_retrigger_path_key")),
        "expected index scan on anti_retrigger_path_key, got: {plan_lines:?}"
    );
    drop(stmt);
    drop(raw);

    let target = Path::new("C:/Inbox/file_999.txt");
    let matching_fp = ContentFingerprint {
        size: 16,
        mtime_nanos: 123_400,
        sha256: Some([9; 32]),
    };
    let redownloaded_fp = ContentFingerprint {
        size: 16,
        mtime_nanos: 999_900,
        sha256: Some([9; 32]),
    };
    // Exact match is protected.
    assert!(ledger
        .is_anti_retrigger_protected(target, &matching_fp)
        .unwrap());
    // Re-downloaded same-content file with newer mtime_nanos is NOT permanently rejected.
    assert!(!ledger
        .is_anti_retrigger_protected(target, &redownloaded_fp)
        .unwrap());
    // Windowed check respects expires_at_ms (created=2999, expires=10999).
    assert!(ledger
        .is_anti_retrigger_protected_at(target, &matching_fp, 5_000)
        .unwrap());
    assert!(!ledger
        .is_anti_retrigger_protected_at(target, &matching_fp, 15_000)
        .unwrap());

    // Simulate legacy DB lacking path_key column and verify idempotent migration backfills it.
    drop(ledger);
    let raw = Connection::open(f.db()).unwrap();
    raw.execute_batch(
        "DROP INDEX anti_retrigger_path_key; ALTER TABLE anti_retrigger DROP COLUMN path_key;",
    )
    .unwrap();
    drop(raw);

    let migrated = Ledger::open(f.db()).unwrap();
    assert!(migrated
        .is_anti_retrigger_protected(target, &matching_fp)
        .unwrap());
    assert!(!migrated
        .is_anti_retrigger_protected(target, &redownloaded_fp)
        .unwrap());
}

#[test]
fn anti_retrigger_protects_children_of_undone_directory() {
    use std::path::Path;
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("dir-undo", 100).unwrap();
    let mut rec = draft(run, "C:/Inbox/Project", "r-dir", 200);
    rec.source.is_dir = true;
    rec.verification = Some(Manifest {
        entries: BTreeMap::from([
            (
                PathBuf::new(),
                Entry {
                    metadata: NodeMetadata {
                        identity: vec![1],
                        kind: NodeKind::Directory,
                        size: 0,
                        modified: UNIX_EPOCH + Duration::from_nanos(500),
                        hidden: None,
                    },
                    sha256: None,
                },
            ),
            (
                PathBuf::from("sub/doc.txt"),
                Entry {
                    metadata: NodeMetadata {
                        identity: vec![2],
                        kind: NodeKind::File,
                        size: 42,
                        modified: UNIX_EPOCH + Duration::from_nanos(700),
                        hidden: None,
                    },
                    sha256: Some([3; 32]),
                },
            ),
        ]),
    });
    let guard = AntiRetriggerDraft {
        path: "C:/Inbox/Project".into(),
        rule_id: "r-dir".into(),
        expires_at_ms: 5_000,
    };
    ledger.record_action(&rec, Some(&guard)).unwrap();

    let child = Path::new("C:/Inbox/Project/sub/doc.txt");
    let matching = ContentFingerprint {
        size: 42,
        mtime_nanos: 700,
        sha256: Some([3; 32]),
    };
    let changed = ContentFingerprint {
        size: 42,
        mtime_nanos: 800,
        sha256: Some([3; 32]),
    };
    assert!(ledger
        .is_anti_retrigger_protected(child, &matching)
        .unwrap());
    assert!(!ledger.is_anti_retrigger_protected(child, &changed).unwrap());
}

#[test]
fn startup_reopen_cleans_orphaned_watch_intents_left_after_crash() {
    use std::path::Path;
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("crash-sim", 100).unwrap();
    let mut started = draft(run, "C:/Inbox/a.txt", "r-move", 200);
    started.status = ActionStatus::Started;
    started.committed = false;
    started.target = Some("C:/Inbox/out".into());
    started.verification = None;
    let intent_id = ledger.record_action(&started, None).unwrap();
    drop(ledger);

    // Inject an orphaned watch_intents row simulating a process crash before outcome write.
    let raw = Connection::open(f.db()).unwrap();
    let key = serde_json::to_string(&hajimi_core::watcher::normalize_components(Path::new(
        "C:/Inbox/out",
    )))
    .unwrap();
    raw.execute(
        "INSERT INTO watch_intents(record_id, path) VALUES(?1, ?2)",
        rusqlite::params![intent_id, key],
    )
    .unwrap();
    assert_eq!(
        raw.query_row("SELECT count(*) FROM watch_intents", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    drop(raw);

    // Reopening the ledger cleans stale watch_intents so descendants are never permanently blinded.
    let _reopened = Ledger::open(f.db()).unwrap();
    let raw = Connection::open(f.db()).unwrap();
    assert_eq!(
        raw.query_row("SELECT count(*) FROM watch_intents", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn startup_reopen_cleans_orphaned_watch_extra_intents_for_split_parts() {
    use hajimi_core::ledger::ContentFingerprint;
    use std::path::Path;
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("split-crash-sim", 100).unwrap();
    let mut started = draft(run, "C:/Inbox/a.bin", "r-split", 200);
    started.status = ActionStatus::Started;
    started.committed = false;
    started.target = Some("C:/Inbox/a.bin.hajimi.parts.json".into());
    started.verification = None;
    let intent_id = ledger.record_action(&started, None).unwrap();

    // Inject an orphaned watch_extra_intents row simulating a mid-Split crash.
    let raw = Connection::open(f.db()).unwrap();
    let part_key = serde_json::to_string(&hajimi_core::watcher::normalize_components(Path::new(
        "C:/Inbox/a.part0001",
    )))
    .unwrap();
    raw.execute(
        "INSERT INTO watch_extra_intents(record_id, path) VALUES(?1, ?2)",
        rusqlite::params![intent_id, part_key],
    )
    .unwrap();
    drop(raw);

    let fp = ContentFingerprint {
        size: 4096,
        mtime_nanos: 123,
        sha256: None,
    };
    assert!(ledger
        .is_watch_suppressed(Path::new("C:/Inbox/a.part0001"), &fp)
        .unwrap());
    drop(ledger);

    // Reopening the ledger cleans stale watch_extra_intents.
    let reopened = Ledger::open(f.db()).unwrap();
    assert!(!reopened
        .is_watch_suppressed(Path::new("C:/Inbox/a.part0001"), &fp)
        .unwrap());
    let raw = Connection::open(f.db()).unwrap();
    assert_eq!(
        raw.query_row("SELECT count(*) FROM watch_extra_intents", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

// 修改点(P1 观测去重/原子事务/目录待审回执前缀回归测试):
// 1) has_observation 超过 8 条同名文件且分隔符不同仍命中去重；
// 2) record_observations 遇非法条目原子回滚，不残留 Running 孤立 run；
// 3) clear_resolved_review_receipts 在待审项为目录时保护其子树下 review_only 回执。
#[test]
fn observation_dedup_atomic_rollback_and_dir_review_receipt_prefix_work() {
    use std::path::Path;
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();

    // 1. 超过 8 个同名不同子目录的观测记录 + 正反斜杠归一化
    let mut items = Vec::new();
    for i in 0..12 {
        items.push((
            SourceSnapshot {
                path: format!(r"C:\Inbox\dir{i}\index.html"),
                is_dir: false,
                size: 100 + i as u64,
                mtime_nanos: 1_000 + i as i128,
            },
            "_ignored",
            LocalizedMessage::new("history.ignored_by_rule"),
        ));
    }
    ledger.record_observations("p1", 1_000, &items).unwrap();

    let slash_variant = SourceSnapshot {
        path: "C:/Inbox/dir0/index.html".into(),
        is_dir: false,
        size: 100,
        mtime_nanos: 1_000,
    };
    assert!(ledger.has_observation("_ignored", &slash_variant).unwrap());

    // 2. 非法条目导致整个事务回滚，不产生 Running 孤立 run
    let bad_items = vec![
        (
            SourceSnapshot {
                path: r"C:\Inbox\good.txt".into(),
                is_dir: false,
                size: 1,
                mtime_nanos: 2,
            },
            "_unmatched",
            LocalizedMessage::new("history.unmatched"),
        ),
        (
            SourceSnapshot {
                path: "".into(),
                is_dir: false,
                size: 1,
                mtime_nanos: 2,
            },
            "_unmatched",
            LocalizedMessage::new("history.unmatched"),
        ),
    ];
    assert!(ledger.record_observations("p1", 2_000, &bad_items).is_err());
    let raw = Connection::open(f.db()).unwrap();
    let running_runs: i64 = raw
        .query_row(
            "SELECT count(*) FROM runs WHERE status='\"running\"'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(running_runs, 0);

    // 3. 目录待审保护其子文件 review_only 回执，同目录下其他已结回执正常清理
    let run = ledger.start_run("p1", 3_000).unwrap();
    ledger
        .enqueue_review(&ReviewDraft {
            run_id: run,
            chain_index: 0,
            source: SourceSnapshot {
                path: r"C:\Inbox\PendingDir".into(),
                is_dir: true,
                size: 0,
                mtime_nanos: 10,
            },
            reason: LocalizedMessage::new("review.manual"),
            created_at_ms: 3_000,
        })
        .unwrap();
    let child_key = serde_json::to_string(&hajimi_core::watcher::normalize_components(Path::new(
        r"C:\Inbox\PendingDir\nested.txt",
    )))
    .unwrap();
    let resolved_key = serde_json::to_string(&hajimi_core::watcher::normalize_components(
        Path::new(r"C:\Inbox\done.txt"),
    ))
    .unwrap();
    let receipt_json = r#"{"size":10,"mtime_nanos":10,"sha256":null,"review_only":true}"#;
    raw.execute(
        "INSERT INTO watch_receipts(path, fingerprint) VALUES(?1, ?2)",
        rusqlite::params![&child_key, receipt_json],
    )
    .unwrap();
    raw.execute(
        "INSERT INTO watch_receipts(path, fingerprint) VALUES(?1, ?2)",
        rusqlite::params![&resolved_key, receipt_json],
    )
    .unwrap();
    drop(raw);

    let cleared = ledger
        .clear_resolved_review_receipts(Path::new(r"C:\Inbox"))
        .unwrap();
    assert_eq!(cleared, 1);
    let raw = Connection::open(f.db()).unwrap();
    let remaining: Vec<String> = {
        let mut stmt = raw.prepare("SELECT path FROM watch_receipts").unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap()
    };
    assert_eq!(remaining, vec![child_key]);
}

// 修改点(历史页移植): 验证 history_display 仅靠 related_record_id 折叠已配对 Started 意图、
// 不按路径/时间猜测未配对 Started、支持统一字面量搜索与折叠后精确分页，同时不改变原有 history API。
#[test]
fn history_display_collapses_only_linked_started_intents_and_pages_accurately() {
    let f = Fixture::new();
    let mut ledger = Ledger::open(f.db()).unwrap();
    let run = ledger.start_run("p1", 1_000).unwrap();

    // 1) 已配对 Execution: Started(t=100) -> Succeeded(t=110)
    let mut exec_intent = draft(run, "C:/Inbox/Report_100%.pdf", "rule-pdf", 100);
    exec_intent.status = ActionStatus::Started;
    exec_intent.committed = false;
    exec_intent.verification = None;
    let exec_intent_id = ledger.record_action(&exec_intent, None).unwrap();

    let mut exec_done = draft(run, "C:/Inbox/Report_100%.pdf", "rule-pdf", 110);
    exec_done.target = Some("D:/Archive/Report_100%.pdf".into());
    exec_done.related_record_id = Some(exec_intent_id);
    let exec_done_id = ledger.record_action(&exec_done, None).unwrap();

    // 2) 已配对失败 Execution: Started(t=120) -> Failed(t=130)
    let mut fail_intent = draft(run, "C:/Inbox/conflict.docx", "rule-doc", 120);
    fail_intent.status = ActionStatus::Started;
    fail_intent.committed = false;
    fail_intent.verification = None;
    let fail_intent_id = ledger.record_action(&fail_intent, None).unwrap();

    let mut fail_done = draft(run, "C:/Inbox/conflict.docx", "rule-doc", 130);
    fail_done.status = ActionStatus::Failed;
    fail_done.committed = false;
    fail_done.related_record_id = Some(fail_intent_id);
    let fail_done_id = ledger.record_action(&fail_done, None).unwrap();

    // 3) 已配对 Undo: Started(t=140, related=exec_done_id) -> Succeeded(t=150, related=undo_intent_id)
    let mut undo_intent = draft(run, "C:/Inbox/Report_100%.pdf", "rule-pdf", 140);
    undo_intent.phase = RecordPhase::Undo;
    undo_intent.status = ActionStatus::Started;
    undo_intent.committed = false;
    undo_intent.verification = None;
    undo_intent.related_record_id = Some(exec_done_id);
    let undo_intent_id = ledger.record_action(&undo_intent, None).unwrap();

    let mut undo_done = draft(run, "C:/Inbox/Report_100%.pdf", "rule-pdf", 150);
    undo_done.phase = RecordPhase::Undo;
    undo_done.status = ActionStatus::Succeeded;
    undo_done.related_record_id = Some(undo_intent_id);
    let undo_done_id = ledger.record_action(&undo_done, None).unwrap();

    // 4) 同路径同时间附近的孤立 Started（无 related_record_id 结果指向它）绝不可靠路径/时间猜配对
    let mut orphan_exec = draft(run, "C:/Inbox/Report_100%.pdf", "rule-pdf", 109);
    orphan_exec.status = ActionStatus::Started;
    orphan_exec.committed = false;
    orphan_exec.verification = None;
    let orphan_exec_id = ledger.record_action(&orphan_exec, None).unwrap();

    // 5) 未配对 Undo/Started 必须保留
    let mut orphan_undo = draft(run, "C:/Inbox/audio.m4a", "rule-audio", 160);
    orphan_undo.phase = RecordPhase::Undo;
    orphan_undo.status = ActionStatus::Started;
    orphan_undo.committed = false;
    orphan_undo.verification = None;
    let orphan_undo_id = ledger.record_action(&orphan_undo, None).unwrap();

    // 原有 history() 仍保留全部 8 条原始记录，不受 UI 折叠影响
    assert_eq!(ledger.history(&query()).unwrap().len(), 8);

    // history_display(collapse_started=true) 精确收拢 3 条已配对 Started，剩余 5 条
    let display_all = ledger
        .history_display(&DisplayHistoryQuery {
            base: query(),
            status_group: HistoryStatusGroup::All,
            text_contains: None,
            collapse_started: true,
        })
        .unwrap();
    let ids: Vec<i64> = display_all.iter().map(|row| row.record.id).collect();
    assert_eq!(
        ids,
        vec![
            orphan_undo_id,
            undo_done_id,
            fail_done_id,
            exec_done_id,
            orphan_exec_id,
        ]
    );
    assert_eq!(display_all[0].started_at_ms, None);
    assert_eq!(display_all[1].started_at_ms, Some(140));
    assert_eq!(display_all[2].started_at_ms, Some(120));
    assert_eq!(display_all[3].started_at_ms, Some(100));
    assert_eq!(display_all[4].started_at_ms, None);

    // Executed 分组不再包含已配对失败记录的 Started 意图
    let executed = ledger
        .history_display(&DisplayHistoryQuery {
            base: query(),
            status_group: HistoryStatusGroup::Executed,
            text_contains: None,
            collapse_started: true,
        })
        .unwrap();
    assert_eq!(
        executed.iter().map(|r| r.record.id).collect::<Vec<_>>(),
        vec![orphan_undo_id, undo_done_id, exec_done_id, orphan_exec_id]
    );

    // Failed 分组仅含失败结果，且带回意图时间
    let failed = ledger
        .history_display(&DisplayHistoryQuery {
            base: query(),
            status_group: HistoryStatusGroup::Failed,
            text_contains: None,
            collapse_started: true,
        })
        .unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].record.id, fail_done_id);
    assert_eq!(failed[0].started_at_ms, Some(120));

    // 精确分页：折叠后每页 2 条，3 页合并后与全量严格一致
    let mut paged = Vec::new();
    for offset in [0u64, 2, 4] {
        paged.extend(
            ledger
                .history_display(&DisplayHistoryQuery {
                    base: HistoryQuery {
                        limit: 2,
                        offset,
                        ..query()
                    },
                    status_group: HistoryStatusGroup::All,
                    text_contains: None,
                    collapse_started: true,
                })
                .unwrap(),
        );
    }
    assert_eq!(paged, display_all);

    // 统一字面量搜索：不把 % 当通配符，ASCII 忽略大小写，可匹配目标路径和规则 ID
    let by_target = ledger
        .history_display(&DisplayHistoryQuery {
            base: query(),
            status_group: HistoryStatusGroup::All,
            text_contains: Some("d:/archive/report_100%".into()),
            collapse_started: true,
        })
        .unwrap();
    assert_eq!(by_target.len(), 1);
    assert_eq!(by_target[0].record.id, exec_done_id);

    let by_rule = ledger
        .history_display(&DisplayHistoryQuery {
            base: query(),
            status_group: HistoryStatusGroup::All,
            text_contains: Some("RULE-AUDIO".into()),
            collapse_started: true,
        })
        .unwrap();
    assert_eq!(by_rule.len(), 1);
    assert_eq!(by_rule[0].record.id, orphan_undo_id);
}
