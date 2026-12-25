//! 修改点(S7-01 测试): 精确去重三阶段哈希扫描、硬链接/重解析点隔离与安全回收站计划构造单元测试。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use hajimi_core::{
    dedup::{build_dedup_trash_plan, scan_duplicates, DedupScanOptions},
    fs_ops::{BoundFile, Entry, FsPlatform, Manifest, NoCancellation, NodeKind, NodeMetadata},
    planner::StepStatus,
    ActionSpec,
};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "hajimi-dedup-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }
    fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let mut p = self.0.clone();
        for seg in rel.split('/') {
            p.push(seg);
        }
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&p, bytes).unwrap();
        p
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 测试用 FsPlatform：可注入相同物理 identity（模拟硬链接）、伪造重解析点拒绝和自定义 mtime。
#[derive(Default)]
struct TestFs {
    identities: HashMap<PathBuf, Vec<u8>>,
    mtimes: HashMap<PathBuf, SystemTime>,
    blocked: HashSet<PathBuf>,
}

impl FsPlatform for TestFs {
    fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
        if self.blocked.contains(path) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "reparse point"));
        }
        let meta = fs::symlink_metadata(path)?;
        let kind = if meta.is_file() {
            NodeKind::File
        } else if meta.is_dir() {
            NodeKind::Directory
        } else {
            NodeKind::Unsupported
        };
        let identity = self.identities.get(path).cloned().unwrap_or_else(|| {
            path.to_string_lossy()
                .replace('\\', "/")
                .as_bytes()
                .to_vec()
        });
        let modified = self
            .mtimes
            .get(path)
            .copied()
            .unwrap_or_else(|| meta.modified().unwrap_or(UNIX_EPOCH));
        Ok(NodeMetadata {
            identity,
            kind,
            size: if kind == NodeKind::File {
                meta.len()
            } else {
                0
            },
            modified,
            hidden: Some(false),
        })
    }

    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(path)? {
            out.push(entry?.path());
        }
        Ok(out)
    }

    fn open_read(&self, path: &Path, expected: &NodeMetadata) -> io::Result<BoundFile> {
        let current = self.inspect(path)?;
        if current != *expected {
            return Err(io::Error::other("changed"));
        }
        Ok(BoundFile::from(File::open(path)?))
    }

    fn create_file(&self, _: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn create_dir(&self, _: &Path) -> io::Result<NodeMetadata> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn rename_noreplace(&self, _: &Path, _: &Path, _: &Manifest) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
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

#[test]
fn scan_distinguishes_exact_duplicates_middle_diff_hardlinks_and_reparse_skips() {
    let dir = TempDir::new("pipeline");
    // 1) > 8 KiB 文件：首尾完全相同但中间字节不同（验证阶段 3 全量 SHA-256 不会误判）
    let big_a = vec![0x41u8; 20_000];
    let mut big_b = big_a.clone();
    big_b[10_000] = 0x42;
    let big_dup = big_a.clone();
    let p_big_a = dir.write("big_a.bin", &big_a);
    let _p_big_b = dir.write("big_b.bin", &big_b);
    let p_big_dup = dir.write("sub/big_dup.bin", &big_dup);

    // 2) 小文件精确重复 + 硬链接同物理 identity（硬链接绝不能被当作重复副本）
    let p_small_old = dir.write("small_old.txt", b"hello-dedup");
    let p_small_new = dir.write("small_new.txt", b"hello-dedup");
    let p_hardlink = dir.write("small_hardlink.txt", b"hello-dedup");

    // 3) 0 字节文件（默认 min_bytes = 1 忽略）与被拒绝的重解析点
    let _p_empty1 = dir.write("empty1.txt", b"");
    let _p_empty2 = dir.write("empty2.txt", b"");
    let p_reparse = dir.write("reparse_link.txt", b"hello-dedup");

    let mut fs = TestFs::default();
    fs.identities
        .insert(p_small_old.clone(), b"inode-same".to_vec());
    fs.identities
        .insert(p_hardlink.clone(), b"inode-same".to_vec());
    fs.blocked.insert(p_reparse);
    let t_old = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let t_new = UNIX_EPOCH + Duration::from_secs(1_700_000_500);
    fs.mtimes.insert(p_big_a.clone(), t_old);
    fs.mtimes.insert(p_big_dup.clone(), t_new);
    fs.mtimes.insert(p_small_old.clone(), t_old);
    // 同一物理硬链接在真实文件系统上共享相同 mtime
    fs.mtimes.insert(p_hardlink.clone(), t_old);
    fs.mtimes.insert(p_small_new.clone(), t_new);

    let mut control = NoCancellation;
    let report = scan_duplicates(
        &fs,
        std::slice::from_ref(&dir.0),
        &DedupScanOptions::default(),
        &mut control,
    )
    .expect("scan succeeds");

    assert_eq!(report.scanned_files, 5); // 3 big + 2 small (hardlink deduped, 2 empty skipped, 1 reparse skipped)
    assert_eq!(report.skipped_entries, 1);
    assert!(!report.truncated);
    assert_eq!(report.groups.len(), 2);
    assert_eq!(report.total_duplicate_files, 2);
    assert_eq!(report.total_reclaimable_bytes, 20_000 + 11);

    // 最大可释放空间的组排第一，且较早修改的原件标记 recommended_keep = true
    assert_eq!(report.groups[0].size, 20_000);
    assert_eq!(report.groups[0].files.len(), 2);
    assert_eq!(report.groups[0].files[0].path, p_big_a.to_string_lossy());
    assert!(report.groups[0].files[0].recommended_keep);
    assert_eq!(report.groups[0].files[1].path, p_big_dup.to_string_lossy());
    assert!(!report.groups[0].files[1].recommended_keep);

    // 同一物理 inode（p_hardlink 与 p_small_old）只保留先扫到的一条，绝不两项同时进入重复组
    assert_eq!(report.groups[1].size, 11);
    assert_eq!(report.groups[1].files.len(), 2);
    assert_eq!(report.groups[1].files[0].path, p_hardlink.to_string_lossy());
    assert!(report.groups[1].files[0].recommended_keep);
    assert_eq!(
        report.groups[1].files[1].path,
        p_small_new.to_string_lossy()
    );
}

#[test]
fn scan_respects_non_recursive_max_files_and_rejects_invalid_roots() {
    let dir = TempDir::new("opts");
    dir.write("top1.txt", b"same");
    dir.write("top2.txt", b"same");
    dir.write("nested/top3.txt", b"same");

    let fs = TestFs::default();
    let mut control = NoCancellation;

    assert_eq!(
        scan_duplicates(&fs, &[], &DedupScanOptions::default(), &mut control)
            .expect_err("empty roots")
            .message
            .key,
        "dedup.roots_required"
    );
    assert_eq!(
        scan_duplicates(
            &fs,
            &[dir.0.join("top1.txt")],
            &DedupScanOptions::default(),
            &mut control
        )
        .expect_err("file as root")
        .message
        .key,
        "dedup.invalid_root"
    );

    let flat = scan_duplicates(
        &fs,
        std::slice::from_ref(&dir.0),
        &DedupScanOptions {
            recursive: false,
            min_bytes: 1,
            max_files: 100,
        },
        &mut control,
    )
    .expect("non-recursive scan");
    assert_eq!(flat.scanned_files, 2);
    assert_eq!(flat.groups.len(), 1);
    assert_eq!(flat.groups[0].files.len(), 2);

    let limited = scan_duplicates(
        &fs,
        std::slice::from_ref(&dir.0),
        &DedupScanOptions {
            recursive: true,
            min_bytes: 1,
            max_files: 2,
        },
        &mut control,
    )
    .expect("truncated scan");
    assert!(limited.truncated);
    assert_eq!(limited.scanned_files, 2);
}

#[test]
fn build_dedup_trash_plan_enforces_recycle_bin_only_and_rejects_empty_or_dirs() {
    let dir = TempDir::new("plan");
    let dup = dir.write("dup.txt", b"payload");
    dir.write("original.txt", b"payload");
    let fs = TestFs::default();

    let report = scan_duplicates(
        &fs,
        std::slice::from_ref(&dir.0),
        &DedupScanOptions::default(),
        &mut NoCancellation,
    )
    .unwrap();
    assert_eq!(
        build_dedup_trash_plan(&fs, &report, &[])
            .err()
            .expect("empty selection")
            .message
            .key,
        "dedup.selection_empty"
    );
    assert_eq!(
        build_dedup_trash_plan(&fs, &report, std::slice::from_ref(&dir.0))
            .err()
            .expect("dir rejected")
            .message
            .key,
        "dedup.invalid_target"
    );

    let guarded =
        build_dedup_trash_plan(&fs, &report, &[dup.clone(), dup.clone()]).expect("trash plan");
    let plan = guarded.plan();
    assert_eq!(plan.chains.len(), 1);
    assert_eq!(plan.chains[0].steps.len(), 1);
    assert_eq!(plan.chains[0].steps[0].status, StepStatus::Planned);
    assert_eq!(
        plan.chains[0].steps[0].action,
        ActionSpec::Delete {
            permanent: false,
            on_error: hajimi_core::OnError::Skip
        }
    );
}

#[test]
fn rejects_unscanned_all_selected_and_changed_files() {
    let dir = TempDir::new("stale");
    let a = dir.write("keep", b"same");
    let b = dir.write("copy", b"same");
    let other = dir.write("other", b"nope");
    let mut fs = TestFs::default();
    for path in [&a, &b] {
        fs.mtimes
            .insert(path.clone(), UNIX_EPOCH + Duration::from_secs(500));
    }
    let report = scan_duplicates(
        &fs,
        std::slice::from_ref(&dir.0),
        &DedupScanOptions::default(),
        &mut NoCancellation,
    )
    .unwrap();
    assert_eq!(report.total_duplicate_files, 1);
    assert!(build_dedup_trash_plan(&fs, &report, &[other]).is_err());
    assert!(build_dedup_trash_plan(&fs, &report, &[a.clone(), b.clone()]).is_err());
    dir.write("copy", b"edit");
    assert!(build_dedup_trash_plan(&fs, &report, std::slice::from_ref(&b)).is_err());
    dir.write("copy", b"same");
    dir.write("keep", b"edit");
    assert!(build_dedup_trash_plan(&fs, &report, std::slice::from_ref(&b)).is_err());
    dir.write("keep", b"same");
    fs.identities.insert(b.clone(), vec![7]);
    assert!(build_dedup_trash_plan(&fs, &report, std::slice::from_ref(&b)).is_err());
    fs.identities.clear();
    fs::rename(a, dir.0.join("moved")).unwrap();
    assert!(build_dedup_trash_plan(&fs, &report, &[b]).is_err());
}

#[test]
fn cancelling_mid_hash_returns_no_partial_report() {
    use hajimi_core::fs_ops::{Checkpoint, FsErrorKind};
    let dir = TempDir::new("cancel");
    dir.write("a", &vec![1; 150_000]);
    dir.write("b", &vec![1; 150_000]);
    let mut n = 0;
    let mut cancel = |_: Checkpoint, _: &Path, _: &Path| {
        n += 1;
        if n == 7 {
            Err(FsErrorKind::Cancelled)
        } else {
            Ok(())
        }
    };
    let err = scan_duplicates(
        &TestFs::default(),
        std::slice::from_ref(&dir.0),
        &DedupScanOptions::default(),
        &mut cancel,
    )
    .unwrap_err();
    assert_eq!(err.message.key, "dedup.cancelled");
}

#[test]
fn partial_selection_rejects_changed_second_keeper_but_ignores_untouched_groups() {
    let dir = TempDir::new("partial");
    for name in ["a", "b", "c"] {
        dir.write(name, b"same");
    }
    dir.write("other1", b"other");
    dir.write("other2", b"other");
    let fs = TestFs::default();
    let report = scan_duplicates(
        &fs,
        std::slice::from_ref(&dir.0),
        &DedupScanOptions::default(),
        &mut NoCancellation,
    )
    .unwrap();
    let group = &report.groups[0];
    assert_eq!(group.files.len(), 3);
    let paths = [PathBuf::from(&group.files[0].path)];
    dir.write("other1", b"moved");
    assert!(build_dedup_trash_plan(&fs, &report, &paths).is_ok());
    fs::write(&group.files[2].path, b"edit").unwrap();
    assert!(build_dedup_trash_plan(&fs, &report, &paths).is_err());
}
