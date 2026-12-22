//! 修改点(S6-05): 大批量端到端整理与撤销回归压测（500+ 文件 Planner -> Executor -> Ledger -> Undo + WatchEngine 风暴）。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use hajimi_core::{
    discover_targets_fixed_point,
    executor::{Executor, Selection},
    fs_ops::*,
    ledger::{ActionStatus, HistoryQuery, Ledger},
    model::*,
    planner::{PlanInput, PlanSource, Planner, SourceSnapshot},
    undo::Undo,
    watcher::{WatchConfig, WatchEngine, WatchFolder, WatchRouter},
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;
static NEXT: AtomicU64 = AtomicU64::new(0);

fn norm_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase()
}

struct BatchLocalFs {
    root: PathBuf,
    ids: Mutex<BTreeMap<String, Vec<u8>>>,
    receipts: Mutex<HashMap<String, Manifest>>,
}

impl BatchLocalFs {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "hajimi-s6-stress-{tag}-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&root).unwrap();
        Self {
            root,
            ids: Mutex::new(BTreeMap::new()),
            receipts: Mutex::new(HashMap::new()),
        }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn s(&self, rel: &str) -> String {
        self.p(rel).to_string_lossy().replace('\\', "/")
    }

    fn matches(&self, p: &Path, e: &Entry) -> io::Result<()> {
        let now = self.inspect(p)?;
        if now != e.metadata {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if let Some(hash) = e.sha256 {
            if <[u8; 32]>::from(Sha256::digest(fs::read(p)?)) != hash {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(())
    }

    fn move_id(&self, from: &Path, to: &Path) {
        let mut ids = self.ids.lock().unwrap();
        if let Some(id) = ids.remove(&norm_key(from)) {
            ids.insert(norm_key(to), id);
        }
    }
}

impl Drop for BatchLocalFs {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl FsPlatform for BatchLocalFs {
    fn same_volume(&self, _: &Path, _: &Path) -> io::Result<bool> {
        Ok(true)
    }

    fn bind_ancestors(&self, _: &[(PathBuf, Vec<u8>)]) -> io::Result<Box<dyn std::any::Any>> {
        Ok(Box::new(()))
    }

    fn take_publish_receipt(&self, target: &Path) -> Option<Manifest> {
        self.receipts.lock().unwrap().remove(&norm_key(target))
    }

    fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
        let m = fs::symlink_metadata(path)?;
        let kind = if m.file_type().is_symlink() {
            NodeKind::Unsupported
        } else if m.is_file() {
            NodeKind::File
        } else if m.is_dir() {
            NodeKind::Directory
        } else {
            NodeKind::Unsupported
        };
        let mut ids = self.ids.lock().unwrap();
        let identity = ids
            .entry(norm_key(path))
            .or_insert_with(|| NEXT.fetch_add(1, Ordering::Relaxed).to_le_bytes().to_vec())
            .clone();
        Ok(NodeMetadata {
            identity,
            kind,
            size: if kind == NodeKind::File { m.len() } else { 0 },
            modified: m.modified()?,
            hidden: Some(false),
        })
    }

    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for e in fs::read_dir(path)? {
            out.push(e?.path());
        }
        Ok(out)
    }

    fn open_read(&self, path: &Path, expected: &NodeMetadata) -> io::Result<BoundFile> {
        let now = self.inspect(path)?;
        if now != *expected || now.kind != NodeKind::File {
            return Err(io::ErrorKind::InvalidData.into());
        }
        File::open(path).map(Into::into)
    }

    fn create_file(&self, path: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let meta = self.inspect(path)?;
        Ok((file.into(), meta))
    }

    fn create_dir(&self, path: &Path) -> io::Result<NodeMetadata> {
        fs::create_dir(path)?;
        self.inspect(path)
    }

    fn rename_noreplace(&self, from: &Path, to: &Path, expected: &Manifest) -> io::Result<()> {
        if fs::symlink_metadata(to).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if let Some(e) = expected.entries.get(Path::new("")) {
            self.matches(from, e)?;
        }
        fs::rename(from, to)?;
        self.move_id(from, to);
        let mut receipt = expected.clone();
        if let Some(root) = receipt.entries.get_mut(Path::new("")) {
            root.metadata = self.inspect(to)?;
        }
        self.receipts.lock().unwrap().insert(norm_key(to), receipt);
        Ok(())
    }

    fn replace_verified(
        &self,
        _: &Path,
        _: &Path,
        _: &Manifest,
        _: &Manifest,
        _: bool,
    ) -> Result<(), FsError> {
        Err(FsError {
            kind: FsErrorKind::Unsupported,
            committed: false,
            message: hajimi_core::LocalizedMessage::new("fs.unsupported"),
            cleanup_failures: Vec::new(),
        })
    }

    fn trash_verified(&self, _: &Path, _: &Path, _: &Manifest) -> Result<(), FsError> {
        Err(FsError {
            kind: FsErrorKind::Unsupported,
            committed: false,
            message: hajimi_core::LocalizedMessage::new("fs.unsupported"),
            cleanup_failures: Vec::new(),
        })
    }

    fn delete_verified(&self, path: &Path, expected: &Manifest) -> io::Result<()> {
        if let Some(e) = expected.entries.get(Path::new("")) {
            self.matches(path, e)?;
        }
        fs::remove_file(path)?;
        self.ids.lock().unwrap().remove(&norm_key(path));
        Ok(())
    }

    fn remove_file_checked(&self, path: &Path, expected: &Entry) -> io::Result<()> {
        self.matches(path, expected)?;
        fs::remove_file(path)?;
        self.ids.lock().unwrap().remove(&norm_key(path));
        Ok(())
    }

    fn remove_source_file_checked(
        &self,
        source: &Path,
        expected_source: &Entry,
        target: &Path,
        expected_target: &Entry,
    ) -> io::Result<()> {
        self.matches(source, expected_source)?;
        self.matches(target, expected_target)?;
        fs::remove_file(source)?;
        self.ids.lock().unwrap().remove(&norm_key(source));
        Ok(())
    }

    fn remove_empty_dir_checked(&self, path: &Path, _: &[u8]) -> io::Result<()> {
        fs::remove_dir(path)
    }

    fn set_directory_modified(&self, _: &Path, _: &NodeMetadata, _: SystemTime) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn stress_500_files_plan_execute_ledger_and_undo_round_trip() -> TestResult {
    const COUNT: usize = 500;
    let fs = BatchLocalFs::new("batch500");
    fs::create_dir_all(fs.p("inbox"))?;
    fs::create_dir_all(fs.p("sorted/txt"))?;
    fs::create_dir_all(fs.p("sorted/log"))?;

    let mut sources = Vec::with_capacity(COUNT);
    for i in 0..COUNT {
        let ext = if i % 2 == 0 { "txt" } else { "log" };
        let rel = format!("inbox/item_{i:04}.{ext}");
        let path = fs.p(&rel);
        fs::write(&path, format!("payload-{i:04}").as_bytes())?;
        let meta = fs.inspect(&path)?;
        sources.push(PlanSource {
            snapshot: SourceSnapshot {
                path: fs.s(&rel),
                size: meta.size,
                mtime_nanos: meta.modified.duration_since(UNIX_EPOCH)?.as_nanos() as i128,
                is_dir: false,
            },
            created: None,
            accessed: None,
            read_only: Some(false),
            hidden: Some(false),
            content: Default::default(),
            date: None,
            counter: Some((i + 1) as u64),
        });
    }

    let mut profile = Profile::new("stress-500", "Stress 500");
    profile.rules.push(Rule {
        id: "r-move".into(),
        name: "Move by ext".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![],
        actions: vec![ActionSpec::Move {
            destination: fs.s("sorted/{ext}/{filename}"),
            conflict_policy: ConflictPolicy::RenameNew,
            on_error: OnError::Stop,
        }],
        continue_matching: false,
    });

    let mut input = PlanInput {
        profile,
        sources,
        existing: Vec::new(),
    };
    discover_targets_fixed_point(&mut input, &fs)?;
    let plan = Planner::build_verified(&input, &fs)?;
    assert_eq!(plan.chains.len(), COUNT);

    let mut ledger = Ledger::open(fs.p("ledger.db"))?;
    let selected_ids: Vec<usize> = (0..COUNT).collect();
    let report = Executor::execute(
        &fs,
        &mut ledger,
        &plan,
        &Selection {
            selected_ids,
            approved_high_risk_ids: Vec::new(),
        },
        &mut NoCancellation,
    )?;
    assert_eq!(report.results.len(), COUNT);
    assert!(report
        .results
        .iter()
        .all(|r| r.status == ActionStatus::Succeeded));

    // 确认所有 500 个文件均已迁入 sorted/{ext} 且 inbox 已空
    assert_eq!(fs::read_dir(fs.p("inbox"))?.count(), 0);
    assert_eq!(fs::read_dir(fs.p("sorted/txt"))?.count(), COUNT / 2);
    assert_eq!(fs::read_dir(fs.p("sorted/log"))?.count(), COUNT / 2);

    // 按 run_id 整批撤销，确认 500 个文件 100% 完整回到 inbox
    let undo_rep = Undo::run(
        &fs,
        &mut ledger,
        report.run_id,
        1_700_000_100_000,
        1_700_000_200_000,
        &mut NoCancellation,
    )?;
    assert_eq!(undo_rep.results.len(), COUNT);
    assert!(undo_rep
        .results
        .iter()
        .all(|r| r.status == ActionStatus::Succeeded));
    assert_eq!(fs::read_dir(fs.p("inbox"))?.count(), COUNT);
    // 修改点(S6-05): Ledger::history 单页上限为 500，严格按上限查询验证全部 500 条记录完整落库
    assert_eq!(
        ledger
            .history(&HistoryQuery {
                run_id: Some(report.run_id),
                limit: 500,
                ..Default::default()
            })?
            .len(),
        COUNT
    );
    Ok(())
}

#[test]
fn stress_watcher_event_storm_deduplicates_500_files_and_suppresses_self_outputs() -> TestResult {
    const COUNT: usize = 500;
    let fs = BatchLocalFs::new("watch500");
    let root = fs.p("watch_root");
    fs::create_dir_all(&root)?;

    let router = WatchRouter::new(vec![WatchFolder {
        id: "w1".into(),
        path: root.clone(),
        profile_id: "p1".into(),
        mode: MonitorMode::Review,
        recursive: false,
    }]);
    let mut engine = WatchEngine::new(
        router,
        WatchConfig {
            debounce_window: Duration::from_millis(20),
            stability_window: Duration::from_millis(20),
            rescan_interval: Duration::from_secs(60),
            self_move_ttl: Duration::from_secs(5),
        },
        |_: &Path| true,
    )?;

    let t0 = Instant::now();
    // 10 个自产输出路径应被静默屏蔽
    for i in 0..10 {
        let p = root.join(format!("self_out_{i}.txt"));
        fs::write(&p, b"self")?;
        engine.record_self_move(&p, t0);
        engine.push_event(&p, t0);
    }
    // 500 个真实文件每个重复触发 3 次抖动事件，去重后应恰好产出 500 个就绪项
    for i in 0..COUNT {
        let p = root.join(format!("drop_{i:04}.txt"));
        fs::write(&p, b"event-data")?;
        engine.push_event(&p, t0);
        engine.push_event(&p, t0 + Duration::from_millis(5));
        engine.push_event(&p, t0 + Duration::from_millis(10));
    }

    // 第一次 poll 完成防抖并采集稳定性基线
    let first = engine.poll(t0 + Duration::from_millis(40), None)?;
    assert!(first.is_empty());
    // 第二次 poll 通过稳定性窗口后全部 500 项就绪且不含自产路径
    let ready = engine.poll(t0 + Duration::from_millis(80), None)?;
    assert_eq!(ready.len(), COUNT);
    assert!(ready
        .iter()
        .all(|item| !item.path.to_string_lossy().contains("self_out_")));
    Ok(())
}
