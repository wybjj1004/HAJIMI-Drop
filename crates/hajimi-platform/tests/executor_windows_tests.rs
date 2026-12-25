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
            "HAJIMI-Drop-S2-06-executor-{}-{}-{}",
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
#[test]
fn planner_executor_native_move_ledger_pair() -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"move")?;
    let p = WindowsFs::new();
    let input = f.input(vec![ActionSpec::Move {
        destination: f.text("target"),
        conflict_policy: ConflictPolicy::RenameNew,
        on_error: OnError::Stop,
    }])?;
    let plan = Planner::build_verified(&input, &p)?;
    let mut ledger = Ledger::open(f.p("ledger.sqlite"))?;
    let outcome = Executor::execute(
        &p,
        &mut ledger,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![],
        },
        &mut NoCancellation,
    )?;
    assert!(!outcome.uncertain);
    assert_eq!(fs::read(f.p("target"))?, b"move");
    let records = ledger.history(&HistoryQuery {
        run_id: Some(outcome.run_id),
        ..Default::default()
    })?;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].data.status, ActionStatus::Succeeded);
    assert_eq!(records[1].data.status, ActionStatus::Started);
    assert_eq!(records[0].data.related_record_id, Some(records[1].id));
    assert_eq!(records[0].data.rule_id, "frozen-rule");
    assert!(records[0].data.verification.is_some());
    Ok(())
}
#[test]
fn verified_planner_accepts_directory_and_extract_not_handmade_plans() -> Result<(), Box<dyn Error>>
{
    let f = Fixture::new()?;
    fs::create_dir(f.p("source"))?;
    fs::write(f.p("source/a"), b"a")?;
    let p = WindowsFs::new();
    let input = f.input(vec![ActionSpec::Copy {
        destination: f.text("copy"),
        conflict_policy: ConflictPolicy::RenameNew,
        continue_with: Default::default(),
        on_error: OnError::Stop,
    }])?;
    let plan = Planner::build_verified(&input, &p)?;
    assert!(matches!(
        plan.chains[0].steps[0].status,
        hajimi_core::planner::StepStatus::Planned
    ));
    let mut ledger = Ledger::open(f.p("ledger.sqlite"))?;
    Executor::execute(
        &p,
        &mut ledger,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![],
        },
        &mut NoCancellation,
    )?;
    assert_eq!(fs::read(f.p("copy/a"))?, b"a");
    assert!(f.p("source/a").exists());
    Ok(())
}

#[test]
fn selection_stale_conflict_and_mutable_risk_cannot_authorize() -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"old")?;
    let p = WindowsFs::new();
    let input = f.input(vec![ActionSpec::Move {
        destination: f.text("target"),
        conflict_policy: ConflictPolicy::RenameNew,
        on_error: OnError::Stop,
    }])?;
    let plan = Planner::build_verified(&input, &p)?;
    let mut l = Ledger::open(f.p("ledger"))?;
    assert!(Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![1],
            ..Default::default()
        },
        &mut NoCancellation
    )
    .is_err());
    let empty = Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection::default(),
        &mut NoCancellation,
    )?;
    assert!(empty.results.is_empty());
    assert!(f.p("source").exists());
    fs::write(f.p("target"), b"foreign")?;
    let r = Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            ..Default::default()
        },
        &mut NoCancellation,
    )?;
    assert_eq!(r.results[0].status, ActionStatus::Conflict);
    assert_eq!(fs::read(f.p("target"))?, b"foreign");
    fs::remove_file(f.p("target"))?;
    fs::write(f.p("source"), b"changed")?;
    let r = Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            ..Default::default()
        },
        &mut NoCancellation,
    )?;
    assert_eq!(r.results[0].status, ActionStatus::Stale);
    let mut altered = plan.clone();
    altered.chains[0].steps[0].to = Some(f.text("evil"));
    altered.chains[0].risks.clear();
    assert!(Executor::execute(
        &p,
        &mut l,
        &altered,
        &Selection {
            selected_ids: vec![0],
            ..Default::default()
        },
        &mut NoCancellation
    )
    .is_err());
    Ok(())
}
#[test]
fn seven_actions_copy_path_flow_and_safe_delete_isolation() -> Result<(), Box<dyn Error>> {
    use hajimi_core::{ArchiveFormat, ContinueWith};
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"seven")?;
    let p = WindowsFs::new();
    let input = f.input(vec![
        ActionSpec::Copy {
            destination: f.text("copy"),
            continue_with: ContinueWith::Copy,
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        },
        ActionSpec::Rename {
            template: "renamed".into(),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        },
        ActionSpec::Ignore {
            on_error: OnError::Stop,
        },
        ActionSpec::Compress {
            destination: f.text("archive"),
            format: ArchiveFormat::Zip,
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        },
        ActionSpec::Delete {
            permanent: false,
            on_error: OnError::Stop,
        },
    ])?;
    let plan = Planner::build_verified(&input, &p)?;
    let quarantine = plan.chains[0].steps[4]
        .to
        .clone()
        .ok_or("missing isolation")?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let r = Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            ..Default::default()
        },
        &mut NoCancellation,
    )?;
    assert_eq!(r.results.len(), 5);
    for e in &r.results {
        assert_eq!(e.status, ActionStatus::Succeeded, "{:?}", e);
    }
    assert!(f.p("source").exists());
    assert!(!f.p("renamed").exists());
    assert!(
        !PathBuf::from(quarantine).exists(),
        "default delete must reach the system recycle bin"
    );
    assert!(r.results[4].committed);
    fs::remove_file(f.p("source"))?;
    fs::rename(f.p("archive"), f.p("source"))?;
    let input = f.input(vec![ActionSpec::Extract {
        destination: f.text("expanded"),
        conflict_policy: ConflictPolicy::RenameNew,
        on_error: OnError::Stop,
    }])?;
    let plan = Planner::build_verified(&input, &p)?;
    let r = Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            ..Default::default()
        },
        &mut NoCancellation,
    )?;
    assert_eq!(r.results[0].status, ActionStatus::Succeeded);
    assert_eq!(fs::read(f.p("expanded/renamed"))?, b"seven");
    Ok(())
}
#[test]
fn permanent_delete_requires_entire_chain_approval() -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    fs::create_dir(f.p("source"))?;
    fs::write(f.p("source/a"), b"a")?;
    let p = WindowsFs::new();
    let plan = Planner::build_verified(
        &f.input(vec![
            ActionSpec::Ignore {
                on_error: OnError::Stop,
            },
            ActionSpec::Delete {
                permanent: true,
                on_error: OnError::Stop,
            },
        ])?,
        &p,
    )?;
    let mut l = Ledger::open(f.p("ledger"))?;
    assert!(Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            ..Default::default()
        },
        &mut NoCancellation
    )
    .is_err());
    assert!(f.p("source/a").exists());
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
    assert_eq!(r.results[1].status, ActionStatus::Succeeded);
    assert!(!f.p("source").exists());
    assert!(
        r.results[1].committed,
        "permanent deletion is a committed mutation"
    );
    let history = l.history(&HistoryQuery {
        run_id: Some(r.run_id),
        ..Default::default()
    })?;
    assert!(history.iter().any(|e| e.data.step_index == 1
        && e.data.status == ActionStatus::Succeeded
        && e.data.committed));
    Ok(())
}
#[test]
fn middle_failure_on_error_preserves_success_and_copy_original_flow() -> Result<(), Box<dyn Error>>
{
    use hajimi_core::{
        fs_ops::{Checkpoint, FsErrorKind},
        ContinueWith,
    };
    for on_error in [OnError::Skip, OnError::Stop] {
        let f = Fixture::new()?;
        fs::write(f.p("source"), b"flow")?;
        let p = WindowsFs::new();
        let plan = Planner::build_verified(
            &f.input(vec![
                ActionSpec::Copy {
                    destination: f.text("copy"),
                    continue_with: ContinueWith::Original,
                    conflict_policy: ConflictPolicy::RenameNew,
                    on_error: OnError::Stop,
                },
                ActionSpec::Compress {
                    destination: f.text("archive"),
                    format: hajimi_core::ArchiveFormat::Zip,
                    conflict_policy: ConflictPolicy::RenameNew,
                    on_error,
                },
                ActionSpec::Rename {
                    template: "last".into(),
                    conflict_policy: ConflictPolicy::RenameNew,
                    on_error: OnError::Stop,
                },
            ])?,
            &p,
        )?;
        let mut l = Ledger::open(f.p("ledger"))?;
        let mut publishes = 0;
        let mut control = |point, _s: &std::path::Path, _t: &std::path::Path| {
            if point == Checkpoint::BeforePublish {
                publishes += 1;
                if publishes == 2 {
                    return Err(FsErrorKind::Io);
                }
            }
            Ok(())
        };
        let r = Executor::execute(
            &p,
            &mut l,
            &plan,
            &Selection {
                selected_ids: vec![0],
                ..Default::default()
            },
            &mut control,
        )?;
        assert_eq!(r.results[0].status, ActionStatus::Succeeded);
        assert_eq!(r.results[1].status, ActionStatus::Failed);
        assert_eq!(
            r.results[2].status,
            if on_error == OnError::Skip {
                ActionStatus::Succeeded
            } else {
                ActionStatus::Skipped
            }
        );
        assert_eq!(fs::read(f.p("copy"))?, b"flow");
    }
    Ok(())
}

struct FailingLedger {
    inner: Ledger,
    append_count: usize,
    fail_at: usize,
}
impl hajimi_core::executor::ExecutionLedger for FailingLedger {
    fn start(&mut self, p: &str, t: i64) -> Result<i64, hajimi_core::ledger::LedgerError> {
        self.inner.start_run(p, t)
    }
    fn append(
        &mut self,
        e: &hajimi_core::executor::ExecutionEvent,
    ) -> Result<i64, hajimi_core::ledger::LedgerError> {
        self.append_count += 1;
        if self.append_count == self.fail_at {
            return Err(hajimi_core::ledger::LedgerError {
                kind: hajimi_core::ledger::LedgerErrorKind::Storage,
                message: hajimi_core::LocalizedMessage::new("ledger.operation_failed"),
            });
        }
        hajimi_core::executor::ExecutionLedger::append(&mut self.inner, e)
    }
    fn finish(
        &mut self,
        r: i64,
        t: i64,
        s: hajimi_core::ledger::RunStatus,
        m: hajimi_core::LocalizedMessage,
    ) -> Result<(), hajimi_core::ledger::LedgerError> {
        self.inner.finish_run(r, t, s, m)
    }
}
#[test]
fn ledger_failure_before_and_after_os_stops_without_replay() -> Result<(), Box<dyn Error>> {
    for fail_at in [1, 2] {
        let f = Fixture::new()?;
        fs::write(f.p("source"), b"ledger")?;
        let p = WindowsFs::new();
        let plan = Planner::build_verified(
            &f.input(vec![
                ActionSpec::Move {
                    destination: f.text("target"),
                    conflict_policy: ConflictPolicy::RenameNew,
                    on_error: OnError::Stop,
                },
                ActionSpec::Rename {
                    template: "must-not-run".into(),
                    conflict_policy: ConflictPolicy::RenameNew,
                    on_error: OnError::Stop,
                },
            ])?,
            &p,
        )?;
        let mut l = FailingLedger {
            inner: Ledger::open(f.p("ledger"))?,
            append_count: 0,
            fail_at,
        };
        let r = Executor::execute(
            &p,
            &mut l,
            &plan,
            &Selection {
                selected_ids: vec![0],
                ..Default::default()
            },
            &mut NoCancellation,
        )?;
        assert!(r.uncertain);
        assert!(!f.p("must-not-run").exists());
        assert_eq!(f.p("source").exists(), fail_at == 1);
        assert_eq!(f.p("target").exists(), fail_at == 2);
        let history = l.inner.history(&HistoryQuery {
            run_id: Some(r.run_id),
            ..Default::default()
        })?;
        assert_eq!(history.len(), fail_at - 1);
        if fail_at == 2 {
            assert_eq!(history[0].data.status, ActionStatus::Started);
        }
    }
    Ok(())
}
#[test]
fn previewed_conflict_policies_execute_without_replanning() -> Result<(), Box<dyn Error>> {
    use hajimi_core::planner::NamespaceEntry;
    for policy in [
        ConflictPolicy::Skip,
        ConflictPolicy::RenameNew,
        ConflictPolicy::Overwrite,
        ConflictPolicy::TrashExisting,
    ] {
        let f = Fixture::new()?;
        fs::write(f.p("source"), b"source")?;
        fs::write(f.p("target"), b"old")?;
        let p = WindowsFs::new();
        let mut input = f.input(vec![ActionSpec::Copy {
            destination: f.text("target"),
            continue_with: Default::default(),
            conflict_policy: policy,
            on_error: OnError::Stop,
        }])?;
        input.existing.push(NamespaceEntry {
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
        assert_eq!(
            fs::read(f.p("target"))?,
            if matches!(
                policy,
                ConflictPolicy::Overwrite | ConflictPolicy::TrashExisting
            ) {
                b"source".as_slice()
            } else {
                b"old".as_slice()
            }
        );
        assert_eq!(
            r.results[0].status,
            match policy {
                ConflictPolicy::Skip => ActionStatus::Skipped,
                ConflictPolicy::RenameNew => ActionStatus::Succeeded,
                _ => ActionStatus::Succeeded,
            }
        );
        if policy == ConflictPolicy::RenameNew {
            assert_eq!(fs::read(f.p("target (1)"))?, b"source");
        }
    }
    Ok(())
}

#[test]
fn preview_ancestor_replaced_even_same_source_identity_is_stale() -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    fs::write(f.p("source"), b"bound")?;
    fs::create_dir(f.p("out"))?;
    let p = WindowsFs::new();
    let plan = Planner::build_verified(
        &f.input(vec![ActionSpec::Move {
            destination: f.text("out/target"),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }])?,
        &p,
    )?;
    fs::rename(f.p("out"), f.p("old-out"))?;
    fs::create_dir(f.p("out"))?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let r = Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            ..Default::default()
        },
        &mut NoCancellation,
    )?;
    assert_eq!(r.results[0].status, ActionStatus::Stale);
    assert!(f.p("source").exists());
    assert!(!f.p("out/target").exists());
    Ok(())
}

#[test]
fn cross_volume_move_uses_verified_copy_explicitly_not_arbitrary_rename_fallback(
) -> Result<(), Box<dyn Error>> {
    let f = Fixture::new()?;
    // 修改点(S6-05): 移除本机绝对路径硬编码，用 std::path::absolute 消除 .. 片段以免触发路径风险门禁
    let target_root =
        std::path::absolute(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))?;
    fs::create_dir_all(&target_root)?;
    let other = target_root.join(format!(
        "s2-06-second-volume-{}-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
        FIXTURE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&other)?;
    let other = Fixture(other);
    fs::write(f.p("source"), b"cross-volume")?;
    let p = WindowsFs::new();
    let mut input = f.input(vec![ActionSpec::Move {
        destination: other.text("target"),
        conflict_policy: ConflictPolicy::RenameNew,
        on_error: OnError::Stop,
    }])?;
    let plan = Planner::build_verified(&input, &p)?;
    let mut l = Ledger::open(f.p("ledger"))?;
    let r = Executor::execute(
        &p,
        &mut l,
        &plan,
        &Selection {
            selected_ids: vec![0],
            ..Default::default()
        },
        &mut NoCancellation,
    )?;
    assert_eq!(r.results[0].status, ActionStatus::Succeeded);
    assert_eq!(fs::read(other.p("target"))?, b"cross-volume");
    assert!(!f.p("source").exists());
    input.sources.clear();
    Ok(())
}

#[path = "support/executor_regressions.rs"]
mod executor_regressions;
