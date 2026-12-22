//! Core boundary test: no OS/platform dependency and no forged preview authority.
use hajimi_core::{
    executor::{Executor, Selection},
    fs_ops::*,
    ledger::{LedgerError, RunStatus},
    planner::{PlanInput, Planner},
    LocalizedMessage, Profile,
};
use std::{
    cell::Cell,
    fs::File,
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};
struct Deny(Cell<usize>);
impl Deny {
    fn no<T>(&self) -> io::Result<T> {
        self.0.set(self.0.get() + 1);
        Err(io::ErrorKind::Unsupported.into())
    }
}
impl FsPlatform for Deny {
    fn inspect(&self, _: &Path) -> io::Result<NodeMetadata> {
        self.no()
    }
    fn children(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
        self.no()
    }
    fn open_read(&self, _: &Path, _: &NodeMetadata) -> io::Result<BoundFile> {
        self.no()
    }
    fn create_file(&self, _: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        self.no()
    }
    fn create_dir(&self, _: &Path) -> io::Result<NodeMetadata> {
        self.no()
    }
    fn rename_noreplace(&self, _: &Path, _: &Path, _: &Manifest) -> io::Result<()> {
        self.no()
    }
    fn remove_file_checked(&self, _: &Path, _: &Entry) -> io::Result<()> {
        self.no()
    }
    fn remove_source_file_checked(
        &self,
        _: &Path,
        _: &Entry,
        _: &Path,
        _: &Entry,
    ) -> io::Result<()> {
        self.no()
    }
    fn set_directory_modified(&self, _: &Path, _: &NodeMetadata, _: SystemTime) -> io::Result<()> {
        self.no()
    }
    fn remove_empty_dir_checked(&self, _: &Path, _: &[u8]) -> io::Result<()> {
        self.no()
    }
}
struct NoLedger;
impl hajimi_core::executor::ExecutionLedger for NoLedger {
    fn start(&mut self, _: &str, _: i64) -> Result<i64, LedgerError> {
        panic!("unverified plan must not touch ledger")
    }
    fn append(&mut self, _: &hajimi_core::executor::ExecutionEvent) -> Result<i64, LedgerError> {
        panic!("unverified plan must not touch ledger")
    }
    fn finish(
        &mut self,
        _: i64,
        _: i64,
        _: RunStatus,
        _: LocalizedMessage,
    ) -> Result<(), LedgerError> {
        panic!("unverified plan must not touch ledger")
    }
}
#[test]
fn pure_preview_cannot_authorize_execution() -> Result<(), Box<dyn std::error::Error>> {
    let plan = Planner::build_plan(&PlanInput {
        profile: Profile::new("id", "name"),
        sources: vec![],
        existing: vec![],
    })?;
    let platform = Deny(Cell::new(0));
    let error = Executor::execute(
        &platform,
        &mut NoLedger,
        &plan,
        &Selection::default(),
        &mut NoCancellation,
    )
    .err()
    .ok_or("expected refusal")?;
    assert_eq!(error.message.key, "executor.result");
    assert_eq!(platform.0.get(), 0);
    Ok(())
}
#[test]
fn ordinary_file_conversion_retains_standard_io() -> io::Result<()> {
    let _: fn(File) -> BoundFile = BoundFile::from;
    Ok(())
}

// ---------------------------------------------------------------------------
// S4.5-R2 P1-07 regression tests: Executor::run & Executor::replace cleanup/finish
// ---------------------------------------------------------------------------

struct MissingReceiptFs {
    suppress_publish_receipt: Cell<bool>,
    deleted_stage: Cell<bool>,
}

impl MissingReceiptFs {
    fn new(suppress_publish_receipt: bool) -> Self {
        Self {
            suppress_publish_receipt: Cell::new(suppress_publish_receipt),
            deleted_stage: Cell::new(false),
        }
    }
}

impl FsPlatform for MissingReceiptFs {
    fn same_volume(&self, _: &Path, _: &Path) -> io::Result<bool> {
        Ok(true)
    }

    fn bind_ancestors(&self, _: &[(PathBuf, Vec<u8>)]) -> io::Result<Box<dyn std::any::Any>> {
        Ok(Box::new(()))
    }

    fn take_publish_receipt(&self, _: &Path) -> Option<Manifest> {
        let _ = self.suppress_publish_receipt.get();
        None
    }

    fn delete_verified(&self, path: &Path, _: &Manifest) -> io::Result<()> {
        self.deleted_stage.set(true);
        std::fs::remove_file(path)
    }

    fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
        let meta = std::fs::symlink_metadata(path)?;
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
        std::fs::read_dir(path)?
            .map(|e| e.map(|entry| entry.path()))
            .collect()
    }

    fn open_read(&self, path: &Path, _: &NodeMetadata) -> io::Result<BoundFile> {
        File::open(path).map(Into::into)
    }

    fn create_file(&self, path: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        let file = File::create_new(path)?;
        Ok((file.into(), self.inspect(path)?))
    }

    fn create_dir(&self, _: &Path) -> io::Result<NodeMetadata> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn rename_noreplace(&self, from: &Path, to: &Path, _: &Manifest) -> io::Result<()> {
        std::fs::rename(from, to)
    }

    fn remove_file_checked(&self, path: &Path, _: &Entry) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    fn remove_source_file_checked(
        &self,
        path: &Path,
        _: &Entry,
        _: &Path,
        _: &Entry,
    ) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    fn set_directory_modified(&self, _: &Path, _: &NodeMetadata, _: SystemTime) -> io::Result<()> {
        Ok(())
    }

    fn remove_empty_dir_checked(&self, _: &Path, _: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[test]
fn executor_run_always_finishes_run_on_uncertain_and_replace_cleans_stage_without_receipt(
) -> Result<(), Box<dyn std::error::Error>> {
    use hajimi_core::{
        ledger::{ActionStatus, Ledger},
        planner::{NamespaceEntry, PlanSource, SourceSnapshot},
        ActionSpec, ConflictPolicy, FilterMode, OnError, Rule, TargetKind,
    };
    // 修改点(S6-05): 加入原子递增序号避免并发测试同纳秒目录碰撞
    static EXEC_DIR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let seq = EXEC_DIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "hajimi_s45_r2_exec_{}_{nanos}_{seq}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir)?;

    let src = dir.join("source.txt");
    let target = dir.join("target.txt");
    std::fs::write(&src, b"fresh")?;
    std::fs::write(&target, b"existing")?;
    let meta = std::fs::metadata(&src)?;
    let mtime_nanos = meta
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos() as i128;

    let mut profile = Profile::new("p-replace", "Replace Test");
    profile.rules.push(Rule {
        id: "r1".into(),
        name: "Overwrite".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![],
        actions: vec![ActionSpec::Move {
            destination: target.to_string_lossy().replace('\\', "/"),
            conflict_policy: ConflictPolicy::Overwrite,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });
    let plan_input = PlanInput {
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
        existing: vec![NamespaceEntry {
            path: target.to_string_lossy().replace('\\', "/"),
            is_dir: false,
        }],
    };
    let platform = MissingReceiptFs::new(true);
    let plan = Planner::build_verified(&plan_input, &platform)?;
    let mut ledger = Ledger::open(dir.join("history.sqlite"))?;

    let report = Executor::execute(
        &platform,
        &mut ledger,
        &plan,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![0],
        },
        &mut NoCancellation,
    )?;

    // Staging artifact left by missing publish receipt MUST be cleaned up, with no stray temp files.
    assert!(
        platform.deleted_stage.get(),
        "Executor::replace must clean up staged temp even when publish receipt is missing"
    );
    assert!(report.cleanup_failures.is_empty());
    assert_eq!(report.results[0].status, ActionStatus::Stale);
    let entries: Vec<_> = std::fs::read_dir(&dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !entries.iter().any(|name| name.contains(".hajimi-")),
        "stray temp files remained: {entries:?}"
    );
    // Run MUST be finalized in ledger (never left Running).
    let run = ledger.run(report.run_id)?.ok_or("missing run")?;
    assert_eq!(run.status, RunStatus::Failed);

    // Also test uncertain exit (ordinary move with missing publish receipt): ledger.finish() still runs.
    let mut profile2 = Profile::new("p-move", "Move Uncertain");
    let target2 = dir.join("moved.txt");
    profile2.rules.push(Rule {
        id: "r2".into(),
        name: "Move".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![],
        actions: vec![ActionSpec::Move {
            destination: target2.to_string_lossy().replace('\\', "/"),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });
    let plan2 = Planner::build_verified(
        &PlanInput {
            profile: profile2,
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
    )?;
    let report2 = Executor::execute(
        &platform,
        &mut ledger,
        &plan2,
        &Selection {
            selected_ids: vec![0],
            approved_high_risk_ids: vec![],
        },
        &mut NoCancellation,
    )?;
    assert!(report2.uncertain);
    let run2 = ledger.run(report2.run_id)?.ok_or("missing run2")?;
    assert_eq!(
        run2.status,
        RunStatus::Failed,
        "Executor::run must finalize ledger run even when report.uncertain is true"
    );

    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
