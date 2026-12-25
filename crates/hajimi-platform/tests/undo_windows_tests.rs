#![allow(clippy::unwrap_used, clippy::expect_used)]
#![cfg(windows)]
use hajimi_core::{
    executor::{Executor, Selection},
    fs_ops::{FsPlatform, NoCancellation},
    ledger::{ActionStatus, HistoryQuery, Ledger},
    planner::{PlanInput, PlanSource, Planner, SourceSnapshot},
    ActionSpec, ConflictPolicy, OnError, Profile, Rule, TargetKind,
};
use hajimi_platform::windows_fs::WindowsFs;
use std::{
    error::Error,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
// 修改点(S6-05): 加入原子递增序号避免并发测试同纳秒目录碰撞
static FIXTURE_SEQ: AtomicU64 = AtomicU64::new(0);
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Result<Self, Box<dyn Error>> {
        let p = std::env::current_exe()?.with_file_name(format!(
            "HAJIMI-Drop-S2-07-undo-{}-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
            FIXTURE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p)?;
        Ok(Self(p))
    }
    fn p(&self, s: &str) -> PathBuf {
        self.0.join(s)
    }
    fn text(&self, s: &str) -> String {
        self.p(s).to_string_lossy().replace('\\', "/")
    }
    fn input(&self, actions: Vec<ActionSpec>) -> Result<PlanInput, Box<dyn Error>> {
        let m = WindowsFs::new().inspect(&self.p("source"))?;
        let mut profile = Profile::new("profile", "fixture");
        profile.rules.push(Rule {
            id: "frozen-rule".into(),
            name: "fixture".into(),
            enabled: true,
            target_kind: TargetKind::Both,
            filter_mode: Default::default(),
            conditions: vec![],
            actions,
            continue_matching: false,
        });
        Ok(PlanInput {
            profile,
            sources: vec![PlanSource {
                snapshot: SourceSnapshot {
                    path: self.text("source"),
                    size: m.size,
                    mtime_nanos: m.modified.duration_since(UNIX_EPOCH)?.as_nanos() as i128,
                    is_dir: m.kind == hajimi_core::fs_ops::NodeKind::Directory,
                },
                ..Default::default()
            }],
            existing: vec![],
        })
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
use hajimi_core::{
    ledger::{ActionRecord, RecordPhase},
    undo::Undo,
};
fn moving(f: &Fixture) -> ActionSpec {
    ActionSpec::Move {
        destination: f.text("target"),
        conflict_policy: ConflictPolicy::RenameNew,
        on_error: OnError::Stop,
    }
}
fn copying(f: &Fixture) -> ActionSpec {
    ActionSpec::Copy {
        destination: f.text("target"),
        conflict_policy: ConflictPolicy::RenameNew,
        continue_with: Default::default(),
        on_error: OnError::Stop,
    }
}
fn execute(
    f: &Fixture,
    p: &WindowsFs,
    actions: Vec<ActionSpec>,
) -> Result<(i64, i64), Box<dyn Error>> {
    let plan = Planner::build_verified(&f.input(actions)?, p)?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let r = Executor::execute(
        p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![0],
        },
        &mut NoCancellation,
    )?;
    assert!(!r.uncertain);
    let id = l.history(&HistoryQuery {
        run_id: Some(r.run_id),
        ..Default::default()
    })?[0]
        .id;
    Ok((r.run_id, id))
}
fn events(l: &Ledger, run: i64) -> Vec<ActionRecord> {
    l.history(&HistoryQuery {
        run_id: Some(run),
        ..Default::default()
    })
    .unwrap()
}
#[test]
fn move_rename_copy_survive_restart_and_undo_is_idempotent() -> Result<(), Box<dyn Error>> {
    for kind in 0..3 {
        let f = Fixture::new()?;
        fs::write(f.p("source"), b"original")?;
        let p = WindowsFs::new();
        let action = match kind {
            0 => moving(&f),
            1 => ActionSpec::Rename {
                template: "target".into(),
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
            _ => copying(&f),
        };
        let (run, id) = execute(&f, &p, vec![action])?;
        drop(p);
        let p = WindowsFs::new();
        let mut l = Ledger::open(f.p("ledger"))?;
        let r = Undo::record(&p, &mut l, id, 10, 100, &mut NoCancellation)?;
        assert_eq!(r.results[0].status, ActionStatus::Succeeded);
        assert!(!r.uncertain);
        assert_eq!(fs::read(f.p("source"))?, b"original");
        assert!(!f.p("target").exists());
        assert!(l.is_suppressed(&f.text("source"), "frozen-rule", 11)?);
        assert_eq!(
            events(&l, run)
                .iter()
                .filter(|e| e.data.phase == RecordPhase::Undo)
                .count(),
            2
        );
        drop(l);
        fs::write(f.p("target"), b"foreign")?;
        let mut l = Ledger::open(f.p("ledger"))?;
        let r = Undo::record(&p, &mut l, id, 20, 100, &mut NoCancellation)?;
        assert_eq!(r.results[0].message.key, "undo.already_requested");
        assert_eq!(fs::read(f.p("target"))?, b"foreign");
    }
    Ok(())
}
#[test]
fn occupied_source_and_edited_or_missing_target_never_mutate() -> Result<(), Box<dyn Error>> {
    for case in 0..4 {
        let f = Fixture::new()?;
        fs::write(f.p("source"), b"original")?;
        let p = WindowsFs::new();
        let (_, id) = execute(
            &f,
            &p,
            vec![if case == 1 { copying(&f) } else { moving(&f) }],
        )?;
        let want = match case {
            0 => {
                fs::write(f.p("source"), b"foreign")?;
                "undo.source_occupied"
            }
            1 => {
                fs::write(f.p("target"), b"edited")?;
                "undo.target_modified"
            }
            2 => {
                fs::remove_file(f.p("target"))?;
                "undo.target_missing"
            }
            _ => {
                fs::rename(f.p("target"), f.p("saved"))?;
                fs::write(f.p("target"), b"original")?;
                "undo.target_modified"
            }
        };
        let mut l = Ledger::open(f.p("ledger"))?;
        let r = Undo::record(&p, &mut l, id, 10, 100, &mut NoCancellation)?;
        assert_eq!(r.results[0].message.key, want);
        assert!(!r.uncertain);
        if case == 0 {
            assert_eq!(fs::read(f.p("source"))?, b"foreign");
            assert_eq!(fs::read(f.p("target"))?, b"original");
        }
        if case == 1 {
            assert_eq!(fs::read(f.p("source"))?, b"original");
            assert_eq!(fs::read(f.p("target"))?, b"edited");
        }
    }
    Ok(())
}
#[test]
fn run_undo_reverses_chain_and_refuses_modified_directory_membership() -> Result<(), Box<dyn Error>>
{
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"chain")?;
    let p = WindowsFs::new();
    let (run, _) = execute(
        &f,
        &p,
        vec![
            moving(&f),
            ActionSpec::Rename {
                template: "final".into(),
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
        ],
    )?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let r = Undo::run(&p, &mut l, run, 10, 100, &mut NoCancellation)?;
    assert_eq!(r.results.len(), 2);
    assert!(r
        .results
        .iter()
        .all(|x| x.status == ActionStatus::Succeeded));
    assert_eq!(fs::read(f.p("source"))?, b"chain");
    assert!(!f.p("final").exists());
    let f = Fixture::new()?;
    fs::create_dir(f.p("source"))?;
    fs::write(f.p("source/a"), b"a")?;
    let (_, id) = execute(&f, &p, vec![copying(&f)])?;
    fs::write(f.p("target/foreign"), b"foreign")?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let r = Undo::record(&p, &mut l, id, 10, 100, &mut NoCancellation)?;
    assert_eq!(r.results[0].message.key, "undo.target_modified");
    assert_eq!(fs::read(f.p("target/foreign"))?, b"foreign");
    Ok(())
}

// These execute real SQLite failures at the durable/OS boundary, then discard all in-memory state.
#[test]
fn execution_started_without_result_before_and_after_os_is_diagnostic_only(
) -> Result<(), Box<dyn Error>> {
    for after_os in [false, true] {
        let f = Fixture::new()?;
        fs::write(f.p("source"), b"recover")?;
        let p = WindowsFs::new();
        let plan = Planner::build_verified(&f.input(vec![moving(&f)])?, &p)?;
        let mut l = Ledger::open(f.p("ledger"))?;
        let raw = rusqlite::Connection::open(f.p("ledger"))?;
        raw.execute_batch("CREATE TRIGGER fail_result BEFORE INSERT ON action_records WHEN json_extract(NEW.payload,'$.status')!='started' BEGIN SELECT RAISE(ABORT,'injected result failure');END;")?;
        let mut stop = |point, _: &std::path::Path, _: &std::path::Path| {
            if !after_os && point == hajimi_core::fs_ops::Checkpoint::BeforePublish {
                Err(hajimi_core::fs_ops::FsErrorKind::Io)
            } else {
                Ok(())
            }
        };
        let report = Executor::execute(
            &p,
            &mut l,
            &plan,
            &Selection {
                selected_ids: vec![0],
                approved_high_risk_ids: vec![],
            },
            &mut stop,
        )?;
        assert!(report.uncertain);
        let run = report.run_id;
        let intent = events(&l, run)[0].id;
        drop(l);
        drop(raw);
        drop(p);
        let p = WindowsFs::new();
        let mut l = Ledger::open(f.p("ledger"))?;
        let pending = Undo::recovery(&l, run)?;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].intent_id, intent);
        assert_eq!(pending[0].phase, RecordPhase::Execution);
        let r = Undo::record(&p, &mut l, intent, 10, 100, &mut NoCancellation)?;
        assert!(r.uncertain);
        assert_eq!(r.results[0].message.key, "undo.recovery_required");
        let r = Undo::run(&p, &mut l, run, 10, 100, &mut NoCancellation)?;
        assert!(r.uncertain);
        assert_eq!(f.p("source").exists(), !after_os);
        assert_eq!(f.p("target").exists(), after_os);
    }
    Ok(())
}
#[test]
fn undo_os_success_but_result_or_suppression_failure_never_replays_after_restart(
) -> Result<(), Box<dyn Error>> {
    for copying in [false, true] {
        for guard_failure in [false, true] {
            let f = Fixture::new()?;
            fs::write(f.p("source"), b"recover")?;
            let p = WindowsFs::new();
            let (run, id) = execute(
                &f,
                &p,
                vec![if copying {
                    copying_action(&f)
                } else {
                    moving(&f)
                }],
            )?;
            let mut l = Ledger::open(f.p("ledger"))?;
            let raw = rusqlite::Connection::open(f.p("ledger"))?;
            raw.execute_batch(if guard_failure{"CREATE TRIGGER fail_guard BEFORE INSERT ON anti_retrigger BEGIN SELECT RAISE(ABORT,'injected guard failure');END;"}else{"CREATE TRIGGER fail_result BEFORE INSERT ON action_records WHEN json_extract(NEW.payload,'$.phase')='undo' AND json_extract(NEW.payload,'$.status')!='started' BEGIN SELECT RAISE(ABORT,'injected result failure');END;"})?;
            let r = Undo::record(&p, &mut l, id, 10, 100, &mut NoCancellation)?;
            assert!(r.uncertain);
            assert_eq!(r.results[0].message.key, "undo.recovery_required");
            assert_eq!(fs::read(f.p("source"))?, b"recover");
            assert!(!f.p("target").exists());
            assert!(!l.is_suppressed(&f.text("source"), "frozen-rule", 11)?);
            assert_eq!(
                events(&l, run)
                    .iter()
                    .filter(|e| e.data.phase == RecordPhase::Undo)
                    .count(),
                1
            );
            drop(l);
            drop(raw);
            drop(p);
            fs::write(f.p("target"), b"foreign after crash")?;
            let p = WindowsFs::new();
            let mut l = Ledger::open(f.p("ledger"))?;
            let pending = Undo::recovery(&l, run)?;
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].phase, RecordPhase::Undo);
            let r = Undo::record(&p, &mut l, id, 20, 100, &mut NoCancellation)?;
            assert!(r.uncertain);
            assert_eq!(fs::read(f.p("target"))?, b"foreign after crash");
            assert_eq!(fs::read(f.p("source"))?, b"recover");
        }
    }
    Ok(())
}
fn copying_action(f: &Fixture) -> ActionSpec {
    copying(f)
}
#[test]
fn undo_failure_is_durable_and_never_promises_application_restore_for_unsupported_actions(
) -> Result<(), Box<dyn Error>> {
    for action in 0..4 {
        let f = Fixture::new()?;
        fs::write(f.p("source"), b"original")?;
        let p = WindowsFs::new();
        let a = match action {
            0 => ActionSpec::Delete {
                permanent: true,
                on_error: OnError::Stop,
            },
            1 => ActionSpec::Compress {
                destination: f.text("target.zip"),
                format: hajimi_core::ArchiveFormat::Zip,
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
            2 => ActionSpec::Ignore {
                on_error: OnError::Stop,
            },
            _ => ActionSpec::Delete {
                permanent: false,
                on_error: OnError::Stop,
            },
        };
        let (run, id) = execute(&f, &p, vec![a])?;
        let mut l = Ledger::open(f.p("ledger"))?;
        let r = Undo::record(&p, &mut l, id, 10, 100, &mut NoCancellation)?;
        assert_eq!(r.results[0].message.key, "undo.not_supported");
        drop(l);
        let l = Ledger::open(f.p("ledger"))?;
        assert!(events(&l, run)
            .iter()
            .any(|e| e.data.phase == RecordPhase::Undo && e.data.status == ActionStatus::Skipped));
    }
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"original")?;
    let p = WindowsFs::new();
    let (run, id) = execute(&f, &p, vec![moving(&f)])?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let mut stop =
        |_, _: &std::path::Path, _: &std::path::Path| Err(hajimi_core::fs_ops::FsErrorKind::Io);
    let r = Undo::record(&p, &mut l, id, 10, 100, &mut stop)?;
    assert_eq!(r.results[0].message.key, "undo.operation_failed");
    assert!(!r.uncertain);
    drop(l);
    let mut l = Ledger::open(f.p("ledger"))?;
    assert!(Undo::recovery(&l, run)?.is_empty());
    assert!(events(&l, run)
        .iter()
        .any(|e| e.data.phase == RecordPhase::Undo && e.data.status == ActionStatus::Failed));
    // Pre-commit undo failure releases the claim so a subsequent retry can succeed cleanly.
    let r = Undo::record(&p, &mut l, id, 20, 100, &mut NoCancellation)?;
    assert_eq!(r.results[0].status, ActionStatus::Succeeded);
    assert_eq!(r.results[0].message.key, "undo.succeeded");
    assert_eq!(fs::read(f.p("source"))?, b"original");
    assert!(!f.p("target").exists());
    // Once committed and succeeded, any further retry stays permanently claimed.
    let r = Undo::record(&p, &mut l, id, 30, 100, &mut NoCancellation)?;
    assert_eq!(r.results[0].message.key, "undo.already_requested");
    Ok(())
}

// Force the existing verified-copy move path without requiring a second physical volume.
struct CopyMove<'a>(&'a WindowsFs);
impl FsPlatform for CopyMove<'_> {
    fn same_volume(&self, _: &std::path::Path, _: &std::path::Path) -> std::io::Result<bool> {
        Ok(false)
    }
    fn bind_ancestors(
        &self,
        expected: &[(PathBuf, Vec<u8>)],
    ) -> std::io::Result<Box<dyn std::any::Any>> {
        self.0.bind_ancestors(expected)
    }
    fn take_publish_receipt(&self, p: &std::path::Path) -> Option<hajimi_core::fs_ops::Manifest> {
        self.0.take_publish_receipt(p)
    }
    fn delete_verified(
        &self,
        p: &std::path::Path,
        m: &hajimi_core::fs_ops::Manifest,
    ) -> std::io::Result<()> {
        self.0.delete_verified(p, m)
    }
    fn inspect(&self, p: &std::path::Path) -> std::io::Result<hajimi_core::fs_ops::NodeMetadata> {
        self.0.inspect(p)
    }
    fn children(&self, p: &std::path::Path) -> std::io::Result<Vec<PathBuf>> {
        self.0.children(p)
    }
    fn open_read(
        &self,
        p: &std::path::Path,
        m: &hajimi_core::fs_ops::NodeMetadata,
    ) -> std::io::Result<hajimi_core::fs_ops::BoundFile> {
        self.0.open_read(p, m)
    }
    fn create_file(
        &self,
        p: &std::path::Path,
    ) -> std::io::Result<(
        hajimi_core::fs_ops::BoundFile,
        hajimi_core::fs_ops::NodeMetadata,
    )> {
        self.0.create_file(p)
    }
    fn create_dir(
        &self,
        p: &std::path::Path,
    ) -> std::io::Result<hajimi_core::fs_ops::NodeMetadata> {
        self.0.create_dir(p)
    }
    fn rename_noreplace(
        &self,
        f: &std::path::Path,
        t: &std::path::Path,
        m: &hajimi_core::fs_ops::Manifest,
    ) -> std::io::Result<()> {
        self.0.rename_noreplace(f, t, m)
    }
    fn remove_file_checked(
        &self,
        p: &std::path::Path,
        e: &hajimi_core::fs_ops::Entry,
    ) -> std::io::Result<()> {
        self.0.remove_file_checked(p, e)
    }
    fn remove_source_file_checked(
        &self,
        p: &std::path::Path,
        e: &hajimi_core::fs_ops::Entry,
        t: &std::path::Path,
        c: &hajimi_core::fs_ops::Entry,
    ) -> std::io::Result<()> {
        self.0.remove_source_file_checked(p, e, t, c)
    }
    fn set_directory_modified(
        &self,
        p: &std::path::Path,
        m: &hajimi_core::fs_ops::NodeMetadata,
        t: SystemTime,
    ) -> std::io::Result<()> {
        self.0.set_directory_modified(p, m, t)
    }
    fn remove_empty_dir_checked(&self, p: &std::path::Path, id: &[u8]) -> std::io::Result<()> {
        self.0.remove_empty_dir_checked(p, id)
    }
}
#[test]
fn copy_move_undo_preserves_identity_lineage_for_reverse_chain() -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"chain")?;
    let p = WindowsFs::new();
    let (run, _) = execute(
        &f,
        &p,
        vec![
            moving(&f),
            ActionSpec::Rename {
                template: "final".into(),
                conflict_policy: ConflictPolicy::RenameNew,
                on_error: OnError::Stop,
            },
        ],
    )?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let r = Undo::run(&CopyMove(&p), &mut l, run, 10, 100, &mut NoCancellation)?;
    assert!(
        r.results
            .iter()
            .all(|x| x.status == ActionStatus::Succeeded),
        "{r:?}"
    );
    assert_eq!(fs::read(f.p("source"))?, b"chain");
    Ok(())
}
#[test]
fn undo_copy_delete_and_move_source_remove_failures_are_retained_after_reopen(
) -> Result<(), Box<dyn Error>> {
    use hajimi_core::fs_ops::{Checkpoint, FsErrorKind};
    for copying in [true, false] {
        for point in [
            Checkpoint::BeforeSourceRemove,
            Checkpoint::BeforeEntryRemove,
        ] {
            if copying && point == Checkpoint::BeforeSourceRemove {
                continue;
            }
            let f = Fixture::new()?;
            fs::write(f.p("source"), b"preserved")?;
            let p = WindowsFs::new();
            let (run, id) = execute(
                &f,
                &p,
                vec![if copying {
                    copying_action(&f)
                } else {
                    moving(&f)
                }],
            )?;
            let mut l = Ledger::open(f.p("ledger"))?;
            let mut stop = |at, _: &std::path::Path, _: &std::path::Path| {
                if at == point {
                    Err(FsErrorKind::Io)
                } else {
                    Ok(())
                }
            };
            let r = Undo::record(&CopyMove(&p), &mut l, id, 10, 100, &mut stop)?;
            assert_eq!(r.results[0].status, ActionStatus::Failed);
            assert!(!r.uncertain);
            assert_eq!(fs::read(f.p("target"))?, b"preserved");
            assert!(f.p("source").exists());
            drop(l);
            let l = Ledger::open(f.p("ledger"))?;
            let records = events(&l, run);
            let failure = &records.iter().max_by_key(|e| e.id).unwrap().data;
            assert_eq!(failure.phase, RecordPhase::Undo);
            assert_eq!(failure.status, ActionStatus::Failed);
            assert_eq!(failure.message.params["reason"], "io");
            assert_eq!(failure.committed, !copying);
        }
    }
    Ok(())
}
#[test]
fn failed_undo_cleanup_reports_structured_retained_owned_path() -> Result<(), Box<dyn Error>> {
    use hajimi_core::fs_ops::{Checkpoint, FsErrorKind};
    use std::{fs::OpenOptions, os::windows::fs::OpenOptionsExt};
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"cleanup")?;
    let p = WindowsFs::new();
    let (run, id) = execute(&f, &p, vec![moving(&f)])?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let mut held = None;
    let mut retained = None;
    let mut stop = |point, _: &std::path::Path, t: &std::path::Path| {
        if point == Checkpoint::BeforePublish {
            held = Some(
                OpenOptions::new()
                    .read(true)
                    .share_mode(1)
                    .open(t)
                    .map_err(|_| FsErrorKind::Io)?,
            );
            retained = Some(t.to_owned());
            return Err(FsErrorKind::Io);
        }
        Ok(())
    };
    let r = Undo::record(&CopyMove(&p), &mut l, id, 10, 100, &mut stop)?;
    assert_eq!(r.cleanup_failures.len(), 1);
    assert_eq!(Some(&r.cleanup_failures[0].path), retained.as_ref());
    assert_eq!(fs::read(f.p("target"))?, b"cleanup");
    assert!(!f.p("source").exists());
    drop(held);
    drop(l);
    let l = Ledger::open(f.p("ledger"))?;
    assert_eq!(
        events(&l, run)
            .iter()
            .max_by_key(|e| e.id)
            .unwrap()
            .data
            .message
            .params["cleanup_failures"][0]["path"],
        retained.as_ref().unwrap().to_string_lossy().as_ref()
    );
    fs::remove_file(retained.ok_or("missing owned path")?)?;
    Ok(())
}

#[test]
fn replacement_undo_does_not_restore_disposed_old_target_or_overwrite_foreign_source(
) -> Result<(), Box<dyn Error>> {
    for policy in [ConflictPolicy::Overwrite, ConflictPolicy::TrashExisting] {
        let f = Fixture::new()?;
        fs::write(f.p("source"), b"new")?;
        fs::write(f.p("target"), b"old")?;
        let p = WindowsFs::new();
        let mut input = f.input(vec![ActionSpec::Move {
            destination: f.text("target"),
            conflict_policy: policy,
            on_error: OnError::Stop,
        }])?;
        input.existing.push(hajimi_core::planner::NamespaceEntry {
            path: f.text("target"),
            is_dir: false,
        });
        let plan = Planner::build_verified(&input, &p)?;
        let mut l = Ledger::open(f.p("ledger"))?;
        let r = Executor::execute(
            &p,
            &mut l,
            &plan,
            &Selection {
                selected_ids: vec![0],
                approved_high_risk_ids: vec![0],
            },
            &mut NoCancellation,
        )?;
        assert_eq!(r.results[0].status, ActionStatus::Succeeded);
        let id = events(&l, r.run_id)[0].id;
        let r = Undo::record(&p, &mut l, id, 10, 100, &mut NoCancellation)?;
        assert_eq!(r.results[0].status, ActionStatus::Succeeded);
        assert_eq!(fs::read(f.p("source"))?, b"new");
        assert!(!f.p("target").exists());
    }
    Ok(())
}
#[test]
fn extract_is_not_application_undoable_and_missing_complete_evidence_refuses(
) -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"payload")?;
    let p = WindowsFs::new();
    let (run, _) = execute(
        &f,
        &p,
        vec![ActionSpec::Compress {
            destination: f.text("archive.zip"),
            format: hajimi_core::ArchiveFormat::Zip,
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
    )?;
    let mut input = f.input(vec![ActionSpec::Extract {
        destination: f.text("extracted"),
        conflict_policy: ConflictPolicy::RenameNew,
        on_error: OnError::Stop,
    }])?;
    input.sources[0].snapshot.path = f.text("archive.zip");
    let m = p.inspect(&f.p("archive.zip"))?;
    input.sources[0].snapshot.size = m.size;
    input.sources[0].snapshot.mtime_nanos =
        m.modified.duration_since(UNIX_EPOCH)?.as_nanos() as i128;
    let plan = Planner::build_verified(&input, &p)?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let r = Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![0],
        },
        &mut NoCancellation,
    )?;
    let id = events(&l, r.run_id)[0].id;
    let r = Undo::record(&p, &mut l, id, 10, 100, &mut NoCancellation)?;
    assert_eq!(r.results[0].message.key, "undo.not_supported");
    assert_eq!(fs::read(f.p("extracted/source"))?, b"payload");
    assert!(Undo::recovery(&l, run)?.is_empty());
    Ok(())
}
#[test]
fn copy_undo_ignores_original_edits_and_rejects_race_at_delete() -> Result<(), Box<dyn Error>> {
    use hajimi_core::fs_ops::{Checkpoint, FsErrorKind};
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"old")?;
    let p = WindowsFs::new();
    let (_, id) = execute(&f, &p, vec![copying(&f)])?;
    fs::write(f.p("source"), b"user edited original")?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let mut race = |at, _: &std::path::Path, _: &std::path::Path| {
        if at == Checkpoint::BeforeEntryRemove {
            fs::write(f.p("target"), b"foreign edit").map_err(|_| FsErrorKind::Io)?;
        }
        Ok(())
    };
    let r = Undo::record(&p, &mut l, id, 10, 100, &mut race)?;
    assert_eq!(r.results[0].status, ActionStatus::Failed);
    assert_eq!(fs::read(f.p("target"))?, b"foreign edit");
    assert_eq!(fs::read(f.p("source"))?, b"user edited original");
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"old")?;
    let (_, id) = execute(&f, &p, vec![copying(&f)])?;
    fs::write(f.p("source"), b"user edit")?;
    let mut l = Ledger::open(f.p("ledger"))?;
    assert_eq!(
        Undo::record(&p, &mut l, id, 10, 100, &mut NoCancellation)?.results[0].status,
        ActionStatus::Succeeded
    );
    assert_eq!(fs::read(f.p("source"))?, b"user edit");
    Ok(())
}

#[test]
fn forged_undo_completion_cannot_hide_incomplete_durable_claim() -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"original")?;
    let p = WindowsFs::new();
    let (run, id) = execute(&f, &p, vec![moving(&f)])?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let raw = rusqlite::Connection::open(f.p("ledger"))?;
    raw.execute_batch("CREATE TRIGGER fail_guard BEFORE INSERT ON anti_retrigger BEGIN SELECT RAISE(ABORT,'injected');END;")?;
    assert!(Undo::record(&p, &mut l, id, 10, 100, &mut NoCancellation)?.uncertain);
    let mut fake = events(&l, run)
        .into_iter()
        .find(|e| e.data.phase == RecordPhase::Undo)
        .ok_or("intent missing")?;
    fake.data.related_record_id = Some(fake.id);
    fake.data.status = ActionStatus::Succeeded;
    fake.data.committed = true;
    l.record_action(&fake.data, None)?;
    let r = Undo::record(&p, &mut l, id, 20, 100, &mut NoCancellation)?;
    assert!(r.uncertain);
    assert_eq!(r.results[0].message.key, "undo.recovery_required");
    assert_eq!(Undo::recovery(&l, run)?.len(), 1);
    Ok(())
}

#[test]
fn durable_undo_intent_failure_never_touches_os_and_can_be_safely_requested_later(
) -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"original")?;
    let p = WindowsFs::new();
    let (run, id) = execute(&f, &p, vec![moving(&f)])?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let raw = rusqlite::Connection::open(f.p("ledger"))?;
    raw.execute_batch("CREATE TRIGGER fail_claim BEFORE INSERT ON undo_claims BEGIN SELECT RAISE(ABORT,'injected claim failure');END;")?;
    assert!(Undo::record(&p, &mut l, id, 10, 100, &mut NoCancellation).is_err());
    assert_eq!(fs::read(f.p("target"))?, b"original");
    assert!(!f.p("source").exists());
    assert_eq!(events(&l, run).len(), 2);
    raw.execute_batch("DROP TRIGGER fail_claim;")?;
    drop(raw);
    drop(l);
    let mut l = Ledger::open(f.p("ledger"))?;
    assert!(Undo::recovery(&l, run)?.is_empty());
    assert_eq!(
        Undo::record(&p, &mut l, id, 20, 100, &mut NoCancellation)?.results[0].status,
        ActionStatus::Succeeded
    );
    Ok(())
}
#[test]
fn forged_linked_outcome_and_status_only_records_do_not_authorize_mutation(
) -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"original")?;
    let p = WindowsFs::new();
    let (run, id) = execute(&f, &p, vec![moving(&f)])?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let original = l.action(id)?.ok_or("execution missing")?;
    let mut fake = original.data;
    fake.verification = None;
    let fake_id = l.record_action(&fake, None)?;
    let r = Undo::record(&p, &mut l, fake_id, 10, 100, &mut NoCancellation)?;
    assert_eq!(r.results[0].message.key, "undo.untrusted_record");
    let r = Undo::record(&p, &mut l, id, 10, 100, &mut NoCancellation)?;
    assert_eq!(r.results[0].message.key, "undo.evidence_unavailable");
    assert_eq!(fs::read(f.p("target"))?, b"original");
    assert!(!f.p("source").exists());
    assert!(Undo::recovery(&l, run)?.is_empty());
    Ok(())
}

#[test]
fn complete_directory_undo_restores_or_removes_only_verified_tree() -> Result<(), Box<dyn Error>> {
    for copy in [false, true] {
        let f = Fixture::new()?;
        fs::create_dir(f.p("source"))?;
        fs::create_dir(f.p("source/empty"))?;
        fs::write(f.p("source/a"), b"a")?;
        let p = WindowsFs::new();
        let (_, id) = execute(&f, &p, vec![if copy { copying(&f) } else { moving(&f) }])?;
        let mut l = Ledger::open(f.p("ledger"))?;
        assert_eq!(
            Undo::record(&p, &mut l, id, 10, 100, &mut NoCancellation)?.results[0].status,
            ActionStatus::Succeeded
        );
        assert_eq!(fs::read(f.p("source/a"))?, b"a");
        assert!(f.p("source/empty").is_dir());
        assert!(!f.p("target").exists());
    }
    Ok(())
}
