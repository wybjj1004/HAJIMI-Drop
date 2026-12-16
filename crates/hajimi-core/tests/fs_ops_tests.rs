#![allow(clippy::unwrap_used, clippy::expect_used)]
use hajimi_core::fs_ops::*;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};
type TestResult = Result<(), Box<dyn std::error::Error>>;
static NEXT: AtomicU64 = AtomicU64::new(0);

// Fixture adapter is single-process/deterministic only, NOT a production TOCTOU-safe platform.
struct Fixture {
    root: PathBuf,
    ids: Mutex<BTreeMap<PathBuf, Vec<u8>>>,
    fail_remove: bool,
    fail_cleanup: bool,
    deny_publish: bool,
    publish_error: Option<io::ErrorKind>,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "hajimi-s2-03-{}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self {
            root,
            ids: Mutex::new(BTreeMap::new()),
            fail_remove: false,
            fail_cleanup: false,
            deny_publish: false,
            publish_error: None,
        }
    }
    fn p(&self, p: &str) -> PathBuf {
        self.root.join(p)
    }
    fn source(&self) -> PathBuf {
        let p = self.p("source");
        fs::write(&p, vec![b'x'; 180_000]).unwrap();
        p
    }
    fn tree(&self) -> PathBuf {
        let p = self.p("source");
        fs::create_dir(&p).unwrap();
        fs::create_dir(p.join("nested")).unwrap();
        fs::write(p.join("a"), b"alpha").unwrap();
        fs::write(p.join("nested/b"), b"beta").unwrap();
        p
    }
    fn no_temps(&self) {
        assert!(!fs::read_dir(&self.root).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".hajimi-")));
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
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl FsPlatform for Fixture {
    fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
        // Ancestors are observed read-only; every fixture mutation stays inside root.
        let m = fs::symlink_metadata(path)?;
        let kind = if m.file_type().is_symlink() {
            NodeKind::Unsupported
        } else if m.is_dir() {
            NodeKind::Directory
        } else if m.is_file() {
            NodeKind::File
        } else {
            NodeKind::Unsupported
        };
        let mut ids = self.ids.lock().unwrap();
        let next = ids.len() as u64;
        let id = ids
            .entry(path.to_owned())
            .or_insert_with(|| next.to_le_bytes().to_vec())
            .clone();
        Ok(NodeMetadata {
            identity: id,
            kind,
            size: m.len(),
            modified: m.modified()?,
            hidden: None,
        })
    }
    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        fs::read_dir(path)?.map(|e| e.map(|e| e.path())).collect()
    }
    fn open_read(&self, path: &Path, expected: &NodeMetadata) -> io::Result<BoundFile> {
        if self.inspect(path)? != *expected {
            return Err(io::ErrorKind::InvalidData.into());
        }
        File::open(path).map(Into::into)
    }
    fn create_file(&self, path: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)?;
        Ok((f.into(), self.inspect(path)?))
    }
    fn create_dir(&self, path: &Path) -> io::Result<NodeMetadata> {
        fs::create_dir(path)?;
        self.inspect(path)
    }
    fn rename_noreplace(&self, from: &Path, to: &Path, expected: &Manifest) -> io::Result<()> {
        if let Some(kind) = self.publish_error {
            return Err(kind.into());
        }
        if self.deny_publish {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // Only controlled interleavings: this check+rename is not portable production authority.
        if fs::symlink_metadata(to).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        for (rel, e) in &expected.entries {
            self.matches(
                &if rel.as_os_str().is_empty() {
                    from.to_owned()
                } else {
                    from.join(rel)
                },
                e,
            )?;
        }
        let mut paths = Vec::new();
        fn walk(p: &Path, rel: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
            out.push(rel.to_owned());
            if fs::symlink_metadata(p)?.is_dir() {
                for e in fs::read_dir(p)? {
                    let e = e?;
                    walk(&e.path(), &rel.join(e.file_name()), out)?;
                }
            }
            Ok(())
        }
        walk(from, Path::new(""), &mut paths)?;
        if paths.len() != expected.entries.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::rename(from, to)?;
        let mut ids = self.ids.lock().unwrap();
        let moved: Vec<_> = ids
            .iter()
            .filter_map(|(p, id)| {
                p.strip_prefix(from).ok().map(|r| {
                    (
                        p.clone(),
                        if r.as_os_str().is_empty() {
                            to.to_owned()
                        } else {
                            to.join(r)
                        },
                        id.clone(),
                    )
                })
            })
            .collect();
        for (old, new, id) in moved {
            ids.remove(&old);
            ids.insert(new, id);
        }
        Ok(())
    }
    fn remove_file_checked(&self, path: &Path, expected: &Entry) -> io::Result<()> {
        if self.fail_remove && path.starts_with(self.p("source")) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if self.fail_cleanup
            && path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".hajimi-")
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.matches(path, expected)?;
        fs::remove_file(path)
    }
    fn remove_source_file_checked(
        &self,
        path: &Path,
        expected: &Entry,
        preserved: &Path,
        copy: &Entry,
    ) -> io::Result<()> {
        self.matches(preserved, copy)?;
        self.remove_file_checked(path, expected)
    }
    fn set_directory_modified(
        &self,
        path: &Path,
        expected: &NodeMetadata,
        modified: SystemTime,
    ) -> io::Result<()> {
        if self.inspect(path)? != *expected {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x02000000);
        }
        options.open(path)?.set_modified(modified)
    }
    fn remove_empty_dir_checked(&self, path: &Path, identity: &[u8]) -> io::Result<()> {
        if self.inspect(path)?.identity != identity {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::remove_dir(path)
    }
}
fn run(
    f: &Fixture,
    source: &Path,
    mode: MoveMode,
    control: &mut dyn OperationControl,
) -> Result<MoveOutcome, FsError> {
    move_path(f, source, &f.p("target"), mode, control)
}
fn reason(e: FsError, kind: FsErrorKind, committed: bool) {
    assert_eq!(e.kind, kind);
    assert_eq!(e.committed, committed);
    assert_eq!(e.message.key, "fs.operation_failed");
}

// Catches skipped streaming, lost mtime, wrong publish/delete ordering.
#[test]
fn forced_copy_file_roundtrip_preserves_real_mtime() -> TestResult {
    let f = Fixture::new();
    let s = f.source();
    let before = fs::metadata(&s)?.modified()?;
    let out = run(&f, &s, MoveMode::CopyVerified, &mut NoCancellation)?;
    assert_eq!(out, MoveOutcome::CopiedAndRemoved);
    assert!(!s.exists());
    assert_eq!(fs::read(f.p("target"))?, vec![b'x'; 180_000]);
    assert_eq!(fs::metadata(f.p("target"))?.modified()?, before);
    f.no_temps();
    Ok(())
}
#[test]
fn atomic_rename_file_and_tree() -> TestResult {
    for dir in [false, true] {
        let f = Fixture::new();
        let s = if dir { f.tree() } else { f.source() };
        assert_eq!(
            run(&f, &s, MoveMode::AtomicRename, &mut NoCancellation)?,
            MoveOutcome::Renamed
        );
        assert!(!s.exists());
        assert!(f.p("target").exists());
    }
    Ok(())
}
#[test]
fn forced_copy_tree_verifies_each_file_and_empty_dirs() -> TestResult {
    let f = Fixture::new();
    let s = f.tree();
    fs::create_dir(s.join("empty"))?;
    let mt = fs::metadata(s.join("nested/b"))?.modified()?;
    run(&f, &s, MoveMode::CopyVerified, &mut NoCancellation)?;
    assert_eq!(fs::read(f.p("target/nested/b"))?, b"beta");
    assert!(f.p("target/empty").is_dir());
    assert_eq!(fs::metadata(f.p("target/nested/b"))?.modified()?, mt);
    assert!(!s.exists());
    f.no_temps();
    Ok(())
}
#[test]
fn occupied_targets_are_never_overwritten_or_cleaned() {
    for mode in [MoveMode::AtomicRename, MoveMode::CopyVerified] {
        let f = Fixture::new();
        let s = f.source();
        fs::create_dir(f.p("target")).unwrap();
        fs::write(f.p("target/user"), b"keep").unwrap();
        reason(
            run(&f, &s, mode, &mut NoCancellation).unwrap_err(),
            FsErrorKind::Conflict,
            false,
        );
        assert!(s.exists());
        assert_eq!(fs::read(f.p("target/user")).unwrap(), b"keep");
        f.no_temps();
    }
}
#[test]
fn copy_interruption_and_cancellation_clean_only_owned() {
    for cancel in [false, true] {
        let f = Fixture::new();
        let s = f.source();
        let mut hook = |point, _: &Path, _: &Path| {
            if point == Checkpoint::CopyChunk {
                Err(if cancel {
                    FsErrorKind::Cancelled
                } else {
                    FsErrorKind::Io
                })
            } else {
                Ok(())
            }
        };
        reason(
            run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err(),
            if cancel {
                FsErrorKind::Cancelled
            } else {
                FsErrorKind::Io
            },
            false,
        );
        assert_eq!(fs::read(&s).unwrap(), vec![b'x'; 180_000]);
        assert!(!f.p("target").exists());
        f.no_temps();
    }
}
#[test]
fn corrupted_copy_must_not_delete_source() {
    let f = Fixture::new();
    let s = f.source();
    let mut hook = |point, _: &Path, temp: &Path| {
        if point == Checkpoint::BeforeVerify {
            fs::write(temp, b"corrupt").unwrap();
        }
        Ok(())
    };
    reason(
        run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err(),
        FsErrorKind::Verification,
        false,
    );
    assert!(s.exists());
    assert!(!f.p("target").exists());
    f.no_temps();
}
#[test]
fn committed_delete_failure_keeps_verified_target() {
    let mut f = Fixture::new();
    f.fail_remove = true;
    let s = f.source();
    reason(
        run(&f, &s, MoveMode::CopyVerified, &mut NoCancellation).unwrap_err(),
        FsErrorKind::PermissionDenied,
        true,
    );
    assert_eq!(fs::read(f.p("target")).unwrap(), fs::read(&s).unwrap());
    f.no_temps();
}
#[test]
fn directory_mid_copy_failure_cleans_owned_entries() {
    let f = Fixture::new();
    let s = f.tree();
    let mut n = 0;
    let mut hook = |p, _: &Path, _: &Path| {
        if p == Checkpoint::CopyChunk {
            n += 1;
            if n == 2 {
                return Err(FsErrorKind::Io);
            }
        }
        Ok(())
    };
    reason(
        run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err(),
        FsErrorKind::Io,
        false,
    );
    assert_eq!(fs::read(s.join("a")).unwrap(), b"alpha");
    assert_eq!(fs::read(s.join("nested/b")).unwrap(), b"beta");
    f.no_temps();
}
#[test]
fn owned_directory_with_foreign_content_is_not_recursively_cleaned() -> TestResult {
    let f = Fixture::new();
    let p = f.p("owned");
    {
        let mut guard = OwnedArtifacts::new(&f);
        guard.create_dir(&p)?;
        fs::write(p.join("foreign"), b"keep")?;
        let failures = guard.cleanup();
        assert_eq!(failures.len(), 1);
    }
    assert_eq!(fs::read(p.join("foreign"))?, b"keep");
    Ok(())
}
#[test]
fn owned_guard_never_adopts_existing_paths() -> TestResult {
    let f = Fixture::new();
    fs::create_dir(f.p("existing"))?;
    fs::write(f.p("file"), b"keep")?;
    let mut g = OwnedArtifacts::new(&f);
    assert!(g.create_dir(&f.p("existing")).is_err());
    assert!(g.create_file(&f.p("file")).is_err());
    drop(g);
    assert_eq!(fs::read(f.p("file"))?, b"keep");
    assert!(f.p("existing").exists());
    Ok(())
}
#[test]
fn source_mutations_at_boundaries_preserve_source() {
    for point in [
        Checkpoint::BeforeVerify,
        Checkpoint::BeforePublish,
        Checkpoint::BeforeSourceRemove,
    ] {
        let f = Fixture::new();
        let s = f.source();
        let mut hook = |p, src: &Path, _: &Path| {
            if p == point {
                fs::write(src, b"new user content").unwrap();
            }
            Ok(())
        };
        reason(
            run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err(),
            FsErrorKind::SourceChanged,
            point == Checkpoint::BeforeSourceRemove,
        );
        assert_eq!(fs::read(&s).unwrap(), b"new user content");
        assert_eq!(
            f.p("target").exists(),
            point == Checkpoint::BeforeSourceRemove
        );
        f.no_temps();
    }
}
#[test]
fn source_new_directory_content_is_never_recursively_removed() {
    for point in [Checkpoint::BeforePublish, Checkpoint::BeforeSourceRemove] {
        let f = Fixture::new();
        let s = f.tree();
        let mut hook = |p, src: &Path, _: &Path| {
            if p == point {
                fs::write(src.join("new"), b"user").unwrap();
            }
            Ok(())
        };
        reason(
            run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err(),
            FsErrorKind::SourceChanged,
            point == Checkpoint::BeforeSourceRemove,
        );
        assert_eq!(fs::read(s.join("new")).unwrap(), b"user");
        assert_eq!(fs::read(s.join("a")).unwrap(), b"alpha");
    }
}
#[test]
fn target_appearing_at_publish_is_protected() {
    for mode in [MoveMode::AtomicRename, MoveMode::CopyVerified] {
        let f = Fixture::new();
        let s = f.source();
        let mut hook = |p, _: &Path, _: &Path| {
            if p == Checkpoint::BeforePublish {
                fs::write(f.p("target"), b"user").unwrap();
            }
            Ok(())
        };
        reason(
            run(&f, &s, mode, &mut hook).unwrap_err(),
            FsErrorKind::Conflict,
            false,
        );
        assert!(s.exists());
        assert_eq!(fs::read(f.p("target")).unwrap(), b"user");
        f.no_temps();
    }
}
#[test]
fn same_and_nested_destination_fail_before_mutation() {
    let f = Fixture::new();
    let s = f.tree();
    for t in [s.clone(), s.join("child")] {
        reason(
            move_path(&f, &s, &t, MoveMode::CopyVerified, &mut NoCancellation).unwrap_err(),
            FsErrorKind::InvalidPath,
            false,
        );
        assert!(s.join("a").exists());
    }
}
#[test]
fn permission_failure_at_publish_preserves_source() {
    let mut f = Fixture::new();
    f.deny_publish = true;
    let s = f.source();
    reason(
        run(&f, &s, MoveMode::CopyVerified, &mut NoCancellation).unwrap_err(),
        FsErrorKind::PermissionDenied,
        false,
    );
    assert!(s.exists());
    f.no_temps();
}
#[test]
fn cleanup_failure_is_reported_not_silently_discarded() {
    let mut f = Fixture::new();
    f.fail_cleanup = true;
    let s = f.source();
    let mut hook = |p, _: &Path, _: &Path| {
        if p == Checkpoint::CopyChunk {
            Err(FsErrorKind::Cancelled)
        } else {
            Ok(())
        }
    };
    let e = run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err();
    assert_eq!(e.kind, FsErrorKind::Cancelled);
    assert!(!e.cleanup_failures.is_empty());
    assert!(s.exists());
}
#[test]
fn cancellation_after_commit_preserves_both_copies() {
    let f = Fixture::new();
    let s = f.source();
    let mut hook = |p, _: &Path, _: &Path| {
        if p == Checkpoint::BeforeSourceRemove {
            Err(FsErrorKind::Cancelled)
        } else {
            Ok(())
        }
    };
    reason(
        run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err(),
        FsErrorKind::Cancelled,
        true,
    );
    assert!(s.exists());
    assert!(f.p("target").exists());
}
#[test]
fn errors_and_bilingual_keys_have_identical_parameters() -> TestResult {
    for text in [
        include_str!("../../../locales/en-US.json"),
        include_str!("../../../locales/zh-CN.json"),
    ] {
        let v: serde_json::Value = serde_json::from_str(text)?;
        let message = v["fs"]["operation_failed"]
            .as_str()
            .ok_or("missing fs locale")?;
        for name in ["reason", "committed"] {
            assert!(message.contains(&format!("{{{name}}}")));
        }
    }
    Ok(())
}

// Catches disappearing/replaced namespace entries and guarding every destructive boundary.
#[test]
fn source_file_changed_immediately_before_unlink_is_preserved() {
    let f = Fixture::new();
    let s = f.source();
    let mut hook = |p, src: &Path, _: &Path| {
        if p == Checkpoint::BeforeEntryRemove {
            fs::write(src, b"late edit").unwrap();
        }
        Ok(())
    };
    reason(
        run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err(),
        FsErrorKind::SourceChanged,
        true,
    );
    assert_eq!(fs::read(&s).unwrap(), b"late edit");
    assert_eq!(fs::read(f.p("target")).unwrap(), vec![b'x'; 180_000]);
}
#[test]
fn target_changed_after_publish_cannot_trigger_source_delete() {
    for point in [
        Checkpoint::BeforeSourceRemove,
        Checkpoint::BeforeEntryRemove,
    ] {
        let f = Fixture::new();
        let s = f.source();
        let mut hook = |p, _: &Path, _: &Path| {
            if p == point {
                fs::write(f.p("target"), b"target edit").unwrap();
            }
            Ok(())
        };
        reason(
            run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err(),
            FsErrorKind::SourceChanged,
            true,
        );
        assert_eq!(fs::read(&s).unwrap(), vec![b'x'; 180_000]);
        assert_eq!(fs::read(f.p("target")).unwrap(), b"target edit");
    }
}
#[test]
fn directory_new_file_during_delete_is_retained_without_recursive_delete() {
    let f = Fixture::new();
    let s = f.tree();
    let mut hook = |p, src: &Path, _: &Path| {
        if p == Checkpoint::BeforeEntryRemove && src == s {
            fs::write(s.join("new"), b"late user content").unwrap();
        }
        Ok(())
    };
    let e = run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err();
    assert!(e.committed);
    assert_eq!(fs::read(s.join("new")).unwrap(), b"late user content");
    assert_eq!(fs::read(f.p("target/a")).unwrap(), b"alpha");
    assert_eq!(fs::read(f.p("target/nested/b")).unwrap(), b"beta");
}
#[test]
fn directory_partial_delete_failure_retains_committed_complete_copy() {
    let mut f = Fixture::new();
    f.fail_remove = true;
    let s = f.tree();
    reason(
        run(&f, &s, MoveMode::CopyVerified, &mut NoCancellation).unwrap_err(),
        FsErrorKind::PermissionDenied,
        true,
    );
    assert_eq!(fs::read(f.p("target/a")).unwrap(), b"alpha");
    assert_eq!(fs::read(s.join("nested/b")).unwrap(), b"beta");
}
#[test]
fn owned_guard_drop_removes_only_created_files_and_empty_dirs() -> TestResult {
    let f = Fixture::new();
    let d = f.p("owned");
    {
        let mut g = OwnedArtifacts::new(&f);
        g.create_dir(&d)?;
        let mut file = g.create_file(&d.join("own"))?;
        use std::io::Write;
        file.write_all(b"owned")?;
    }
    assert!(!d.exists());
    Ok(())
}
#[test]
fn owned_guard_retains_replaced_objects() -> TestResult {
    let f = Fixture::new();
    let p = f.p("owned");
    let mut g = OwnedArtifacts::new(&f);
    drop(g.create_file(&p)?);
    fs::remove_file(&p)?;
    fs::write(&p, b"foreign replacement")?;
    f.ids
        .lock()
        .unwrap()
        .insert(p.clone(), b"new-identity".to_vec());
    assert_eq!(g.cleanup().len(), 1);
    assert_eq!(fs::read(&p)?, b"foreign replacement");
    Ok(())
}
#[test]
fn cancellation_with_foreign_temp_content_preserves_it() {
    let f = Fixture::new();
    let s = f.tree();
    let mut foreign = None;
    let mut hook = |p, _: &Path, temp: &Path| {
        if p == Checkpoint::CopyChunk {
            let path = temp.parent().unwrap().join("foreign");
            fs::write(&path, b"user").unwrap();
            foreign = Some(path);
            return Err(FsErrorKind::Cancelled);
        }
        Ok(())
    };
    let e = run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err();
    assert_eq!(e.kind, FsErrorKind::Cancelled);
    assert!(!e.cleanup_failures.is_empty());
    assert_eq!(fs::read(foreign.unwrap()).unwrap(), b"user");
    assert_eq!(fs::read(s.join("a")).unwrap(), b"alpha");
}
#[test]
fn source_replaced_with_equal_bytes_and_mtime_is_preserved() {
    let f = Fixture::new();
    let s = f.source();
    let mut hook = |p, src: &Path, _: &Path| {
        if p == Checkpoint::BeforeSourceRemove {
            let bytes = fs::read(src).unwrap();
            let mt = fs::metadata(src).unwrap().modified().unwrap();
            fs::remove_file(src).unwrap();
            fs::write(src, bytes).unwrap();
            OpenOptions::new()
                .write(true)
                .open(src)
                .unwrap()
                .set_modified(mt)
                .unwrap();
            f.ids
                .lock()
                .unwrap()
                .insert(src.to_owned(), b"replacement".to_vec());
        }
        Ok(())
    };
    reason(
        run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err(),
        FsErrorKind::SourceChanged,
        true,
    );
    assert!(s.exists());
    assert!(f.p("target").exists());
}
#[test]
fn edited_source_with_restored_size_and_mtime_is_not_deleted() {
    let f = Fixture::new();
    let s = f.source();
    let mt = fs::metadata(&s).unwrap().modified().unwrap();
    let mut hook = |p, src: &Path, _: &Path| {
        if p == Checkpoint::BeforeSourceRemove {
            fs::write(src, vec![b'y'; 180_000]).unwrap();
            OpenOptions::new()
                .write(true)
                .open(src)
                .unwrap()
                .set_modified(mt)
                .unwrap();
        }
        Ok(())
    };
    reason(
        run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err(),
        FsErrorKind::SourceChanged,
        true,
    );
    assert_eq!(fs::read(&s).unwrap(), vec![b'y'; 180_000]);
}
#[test]
fn parent_components_and_relative_paths_are_rejected() {
    let f = Fixture::new();
    let s = f.source();
    for t in [PathBuf::from("relative"), f.p("sub/../target")] {
        reason(
            move_path(&f, &s, &t, MoveMode::CopyVerified, &mut NoCancellation).unwrap_err(),
            FsErrorKind::InvalidPath,
            false,
        );
        assert!(s.exists());
    }
}

#[cfg(windows)]
#[test]
fn windows_junctions_in_source_and_destination_ancestors_fail_closed() -> TestResult {
    let f = Fixture::new();
    let outside = f.p("outside");
    fs::create_dir(&outside)?;
    fs::write(outside.join("user"), b"keep")?;
    let source = f.tree();
    let link = source.join("junction");
    let output = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&link)
        .arg(&outside)
        .output()?;
    assert!(output.status.success(), "junction fixture creation failed");
    for mode in [MoveMode::AtomicRename, MoveMode::CopyVerified] {
        reason(
            run(&f, &source, mode, &mut NoCancellation).unwrap_err(),
            FsErrorKind::Unsupported,
            false,
        );
    }
    let file = f.p("file");
    fs::write(&file, b"source")?;
    reason(
        move_path(
            &f,
            &file,
            &link.join("target"),
            MoveMode::CopyVerified,
            &mut NoCancellation,
        )
        .unwrap_err(),
        FsErrorKind::Unsupported,
        false,
    );
    assert_eq!(fs::read(outside.join("user"))?, b"keep");
    assert!(file.exists());
    fs::remove_dir(&link)?;
    Ok(())
}
#[cfg(unix)]
#[test]
fn unix_symlink_is_never_followed() -> TestResult {
    let f = Fixture::new();
    let s = f.tree();
    let outside = f.p("outside");
    fs::write(&outside, b"keep")?;
    std::os::unix::fs::symlink(&outside, s.join("link"))?;
    reason(
        run(&f, &s, MoveMode::CopyVerified, &mut NoCancellation).unwrap_err(),
        FsErrorKind::Unsupported,
        false,
    );
    assert_eq!(fs::read(outside)?, b"keep");
    Ok(())
}

#[test]
fn copied_tree_must_not_publish_foreign_content() {
    let f = Fixture::new();
    let s = f.tree();
    let mut foreign = None;
    let mut hook = |p, _: &Path, temp: &Path| {
        if p == Checkpoint::BeforePublish {
            let path = temp.join("foreign");
            fs::write(&path, b"user").unwrap();
            foreign = Some(path);
        }
        Ok(())
    };
    let e = run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err();
    assert!(!e.committed);
    assert!(!e.cleanup_failures.is_empty());
    assert_eq!(fs::read(foreign.unwrap()).unwrap(), b"user");
    assert_eq!(fs::read(s.join("a")).unwrap(), b"alpha");
    assert!(!f.p("target").exists());
}
#[test]
fn occupied_file_target_bytes_are_preserved() {
    for mode in [MoveMode::AtomicRename, MoveMode::CopyVerified] {
        let f = Fixture::new();
        let s = f.source();
        fs::write(f.p("target"), b"original target").unwrap();
        reason(
            run(&f, &s, mode, &mut NoCancellation).unwrap_err(),
            FsErrorKind::Conflict,
            false,
        );
        assert_eq!(fs::read(f.p("target")).unwrap(), b"original target");
        assert!(s.exists());
    }
}
#[test]
fn temp_collision_must_not_be_adopted_or_retried_destructively() -> TestResult {
    let f = Fixture::new();
    let s = f.source();
    let mut g = OwnedArtifacts::new(&f);
    let p = f.p("collision");
    fs::write(&p, b"preexisting")?;
    assert!(g.create_file(&p).is_err());
    assert!(g.cleanup().is_empty());
    assert_eq!(fs::read(p)?, b"preexisting");
    assert!(s.exists());
    Ok(())
}
#[test]
fn serialized_errors_contain_only_stable_parameters() {
    let f = Fixture::new();
    let s = f.source();
    let e = move_path(&f, &s, &s, MoveMode::AtomicRename, &mut NoCancellation).unwrap_err();
    assert_eq!(
        e.message.params,
        BTreeMap::from([
            ("reason".to_owned(), serde_json::json!("invalid_path")),
            ("committed".to_owned(), serde_json::json!(false))
        ])
    );
    assert_eq!(e.to_string(), "fs.operation_failed");
    let _: &dyn std::error::Error = &e;
}

#[test]
fn replaced_temp_directory_must_not_have_its_mtime_modified() {
    let f = Fixture::new();
    let s = f.tree();
    let mut foreign = None;
    let stamp = UNIX_EPOCH + std::time::Duration::from_secs(123456789);
    let mut hook = |p, _: &Path, temp: &Path| {
        if p == Checkpoint::BeforeVerify && temp.ends_with("b") {
            let root = temp.parent().unwrap().parent().unwrap().to_owned();
            f.ids
                .lock()
                .unwrap()
                .insert(root.clone(), b"foreign-directory".to_vec());
            let m = f.inspect(&root).unwrap();
            f.set_directory_modified(&root, &m, stamp).unwrap();
            foreign = Some(root);
        }
        Ok(())
    };
    let e = run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err();
    assert!(!e.committed);
    assert_eq!(
        fs::metadata(foreign.unwrap()).unwrap().modified().unwrap(),
        stamp
    );
    assert!(s.join("a").exists());
}

#[test]
fn failure_after_one_source_file_removed_keeps_complete_target() {
    for cancelled in [false, true] {
        let f = Fixture::new();
        let s = f.tree();
        let mut hook = |p, src: &Path, _: &Path| {
            if p == Checkpoint::BeforeEntryRemove && src == s.join("a") {
                return Err(if cancelled {
                    FsErrorKind::Cancelled
                } else {
                    FsErrorKind::PermissionDenied
                });
            }
            Ok(())
        };
        let e = run(&f, &s, MoveMode::CopyVerified, &mut hook).unwrap_err();
        assert!(e.committed);
        assert!(!s.join("nested/b").exists());
        assert_eq!(fs::read(s.join("a")).unwrap(), b"alpha");
        assert_eq!(fs::read(f.p("target/a")).unwrap(), b"alpha");
        assert_eq!(fs::read(f.p("target/nested/b")).unwrap(), b"beta");
    }
}

#[test]
fn unsupported_authority_is_structured_and_never_deletes_source() {
    let mut f = Fixture::new();
    f.publish_error = Some(io::ErrorKind::Unsupported);
    let s = f.source();
    for mode in [MoveMode::AtomicRename, MoveMode::CopyVerified] {
        reason(
            run(&f, &s, mode, &mut NoCancellation).unwrap_err(),
            FsErrorKind::Unsupported,
            false,
        );
        assert_eq!(fs::read(&s).unwrap(), vec![b'x'; 180_000]);
        assert!(!f.p("target").exists());
        f.no_temps();
    }
}

#[test]
fn aliased_destination_ancestor_is_rejected_by_identity() {
    let f = Fixture::new();
    let s = f.tree();
    let identity = f.inspect(&s).unwrap().identity;
    f.ids.lock().unwrap().insert(f.root.clone(), identity);
    reason(
        run(&f, &s, MoveMode::CopyVerified, &mut NoCancellation).unwrap_err(),
        FsErrorKind::InvalidPath,
        false,
    );
    assert!(s.join("a").exists());
    assert!(!f.p("target").exists());
    f.no_temps();
}

#[test]
fn manifest_with_control_honors_cancellation_checkpoint() {
    let f = Fixture::new();
    let s = f.source();
    let mut chunks = 0usize;
    let mut cancel_on_second_chunk = |point, _: &Path, _: &Path| {
        if point == Checkpoint::ManifestChunk {
            chunks += 1;
            if chunks >= 2 {
                return Err(FsErrorKind::Cancelled);
            }
        }
        Ok(())
    };
    let err = manifest_with_control(&f, &s, &mut cancel_on_second_chunk).unwrap_err();
    assert_eq!(err, FsErrorKind::Cancelled);
    assert!(chunks >= 2);
}

// P1-01: Cross-volume copies onto FAT32/exFAT quantize mtime (2s / 10ms); SHA-256 + byte size
// remain authoritative while mtime drift within 2s passes and drift > 2s fails verification.
#[test]
fn copy_tree_tolerates_fat32_two_second_mtime_granularity_and_rejects_large_drift() -> TestResult {
    struct Fat32MtimeAdapter {
        inner: Fixture,
        target_prefix: PathBuf,
        shift_secs: Option<u64>,
    }
    impl Fat32MtimeAdapter {
        fn quantize(&self, path: &Path, t: SystemTime) -> SystemTime {
            if !path.starts_with(&self.target_prefix)
                && !path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(".hajimi-"))
            {
                return t;
            }
            let secs = t.duration_since(UNIX_EPOCH).unwrap().as_secs();
            if let Some(shift) = self.shift_secs {
                UNIX_EPOCH + std::time::Duration::from_secs(secs.saturating_sub(shift))
            } else {
                // FAT32 rounds timestamps down to 2-second boundaries with 0 sub-second nanos.
                UNIX_EPOCH + std::time::Duration::from_secs(secs - (secs % 2))
            }
        }
    }
    impl FsPlatform for Fat32MtimeAdapter {
        fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
            let mut m = self.inner.inspect(path)?;
            m.modified = self.quantize(path, m.modified);
            Ok(m)
        }
        fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
            self.inner.children(path)
        }
        fn open_read(&self, path: &Path, expected: &NodeMetadata) -> io::Result<BoundFile> {
            let mut m = self.inner.inspect(path)?;
            m.modified = self.quantize(path, m.modified);
            if m != *expected {
                return Err(io::ErrorKind::InvalidData.into());
            }
            File::open(path).map(Into::into)
        }
        fn create_file(&self, path: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
            let (f, mut m) = self.inner.create_file(path)?;
            m.modified = self.quantize(path, m.modified);
            Ok((f, m))
        }
        fn create_dir(&self, path: &Path) -> io::Result<NodeMetadata> {
            let mut m = self.inner.create_dir(path)?;
            m.modified = self.quantize(path, m.modified);
            Ok(m)
        }
        fn rename_noreplace(&self, from: &Path, to: &Path, expected: &Manifest) -> io::Result<()> {
            for (rel, e) in &expected.entries {
                let p = if rel.as_os_str().is_empty() {
                    from.to_owned()
                } else {
                    from.join(rel)
                };
                if self.inspect(&p)? != e.metadata {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
            fs::rename(from, to)?;
            // Mirror Fixture's identity tracking across rename so post-publish checks see the same identity.
            let mut ids = self.inner.ids.lock().unwrap();
            if let Some(id) = ids.remove(from) {
                ids.insert(to.to_owned(), id);
            }
            Ok(())
        }
        fn remove_file_checked(&self, path: &Path, expected: &Entry) -> io::Result<()> {
            if self.inspect(path)? != expected.metadata {
                return Err(io::ErrorKind::InvalidData.into());
            }
            fs::remove_file(path)
        }
        fn remove_source_file_checked(
            &self,
            path: &Path,
            expected: &Entry,
            preserved: &Path,
            copy: &Entry,
        ) -> io::Result<()> {
            if self.inspect(preserved)? != copy.metadata {
                return Err(io::ErrorKind::InvalidData.into());
            }
            self.remove_file_checked(path, expected)
        }
        fn set_directory_modified(
            &self,
            path: &Path,
            expected: &NodeMetadata,
            modified: SystemTime,
        ) -> io::Result<()> {
            if self.inspect(path)? != *expected {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut options = OpenOptions::new();
            options.read(true).write(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.custom_flags(0x02000000);
            }
            options.open(path)?.set_modified(modified)
        }
        fn remove_empty_dir_checked(&self, path: &Path, identity: &[u8]) -> io::Result<()> {
            self.inner.remove_empty_dir_checked(path, identity)
        }
    }

    // Odd-second + 900ms mtime quantized down by 1.9s (<= 2s FAT32 tolerance) must succeed.
    let f = Fixture::new();
    let s = f.p("source.bin");
    fs::write(&s, b"fat32-payload")?;
    let odd_ts = UNIX_EPOCH
        + std::time::Duration::from_secs(1_700_000_001)
        + std::time::Duration::from_millis(900);
    OpenOptions::new()
        .write(true)
        .open(&s)?
        .set_modified(odd_ts)?;
    let target = f.p("target.bin");
    let adapter = Fat32MtimeAdapter {
        inner: f,
        target_prefix: target.clone(),
        shift_secs: None,
    };
    assert_eq!(
        move_path(
            &adapter,
            &s,
            &target,
            MoveMode::CopyVerified,
            &mut NoCancellation
        )?,
        MoveOutcome::CopiedAndRemoved
    );
    assert_eq!(fs::read(&target)?, b"fat32-payload");
    assert!(!s.exists());

    // Drift of 5s (> 2s tolerance) must still fail verification without deleting source.
    let f2 = Fixture::new();
    let s2 = f2.p("source2.bin");
    fs::write(&s2, b"keep-me")?;
    let target2 = f2.p("target2.bin");
    let bad_adapter = Fat32MtimeAdapter {
        inner: f2,
        target_prefix: target2.clone(),
        shift_secs: Some(5),
    };
    let err = move_path(
        &bad_adapter,
        &s2,
        &target2,
        MoveMode::CopyVerified,
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Verification);
    assert!(!err.committed);
    assert_eq!(fs::read(&s2)?, b"keep-me");
    assert!(!target2.exists());
    Ok(())
}
