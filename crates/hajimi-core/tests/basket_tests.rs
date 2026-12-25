//! 修改点(S7-02 测试): 验证轻量暂存篮的路径校验、大小写去重、容量截断、移除与清空。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use hajimi_core::{
    basket::{StagingBasket, MAX_BASKET_ITEMS},
    fs_ops::{BoundFile, Entry, FsPlatform, Manifest, NodeKind, NodeMetadata},
};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "hajimi-basket-{tag}-{}-{}",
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
        let p = self.0.join(rel);
        fs::write(&p, bytes).unwrap();
        p
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct StubFs {
    blocked: HashSet<PathBuf>,
}

impl FsPlatform for StubFs {
    fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
        if self.blocked.contains(path) {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "reparse"));
        }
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
            size: if kind == NodeKind::File {
                meta.len()
            } else {
                0
            },
            modified: UNIX_EPOCH,
            hidden: Some(false),
        })
    }
    fn children(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
        Err(io::ErrorKind::Unsupported.into())
    }
    fn open_read(&self, _: &Path, _: &NodeMetadata) -> io::Result<BoundFile> {
        Err(io::ErrorKind::Unsupported.into())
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
fn basket_deduplicates_skips_unsafe_items_and_supports_remove_and_clear() {
    let dir = TempDir::new("ops");
    let f1 = dir.write("Alpha.txt", b"hello");
    let f2 = dir.write("beta.pdf", b"12345678");
    let blocked = dir.write("link.txt", b"x");

    let mut fs = StubFs::default();
    fs.blocked.insert(blocked.clone());

    let mut basket = StagingBasket::default();
    assert!(!basket.is_collecting());
    basket.set_collecting(true);
    assert!(basket.is_collecting());

    let alt_case = PathBuf::from(f1.to_string_lossy().to_uppercase());
    let report = basket.add_paths(
        &fs,
        &[f1.clone(), alt_case, f2.clone(), dir.0.clone(), blocked],
    );
    assert_eq!(report.added, 3);
    assert_eq!(report.duplicates, 1);
    assert_eq!(report.skipped, 1);
    assert!(!report.truncated);

    let snap = basket.snapshot();
    assert_eq!(snap.items.len(), 3);
    assert_eq!(snap.items[0].size, 5);
    assert!(!snap.items[0].is_dir);
    assert_eq!(snap.items[1].size, 8);
    assert!(snap.items[2].is_dir);
    assert_eq!(snap.items[2].size, 0);

    assert!(basket.remove_path(&f1.to_string_lossy().to_lowercase()));
    assert!(!basket.remove_path(&f1.to_string_lossy()));
    assert_eq!(basket.len(), 2);

    basket.clear();
    assert!(basket.is_empty());
}

#[test]
fn basket_directory_aliases_share_one_slot_and_removal_key() {
    let dir = TempDir::new("alias");
    let mut basket = StagingBasket::default();
    let file = dir.write("file.txt", b"plain file");
    let report = basket.add_paths(
        &StubFs::default(),
        &[dir.0.clone(), dir.0.join(""), file.join("")],
    );
    assert_eq!((report.added, report.duplicates), (1, 1));
    assert_eq!(report.skipped, 1);
    assert_eq!(basket.snapshot().last_add, Some(report));
    assert!(basket.remove_path(&format!("{}/", dir.0.display())));
    assert!(basket.is_empty());
    assert!(basket.snapshot().last_add.is_none());
}

#[test]
fn basket_enforces_max_capacity() {
    let dir = TempDir::new("cap");
    let fs = StubFs::default();
    let mut paths = Vec::with_capacity(MAX_BASKET_ITEMS + 5);
    for idx in 0..(MAX_BASKET_ITEMS + 5) {
        paths.push(dir.write(&format!("f{idx:04}.txt"), b"a"));
    }
    let mut basket = StagingBasket::default();
    let report = basket.add_paths(&fs, &paths);
    assert_eq!(report.added, MAX_BASKET_ITEMS);
    assert!(report.truncated);
    assert_eq!(basket.len(), MAX_BASKET_ITEMS);
}
