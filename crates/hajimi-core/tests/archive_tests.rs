#![allow(clippy::unwrap_used, clippy::expect_used)]
use hajimi_core::{
    archive::{compress, compress_verified, extract, extract_verified, preview_extract},
    fs_ops::*,
    ArchiveFormat,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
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
    fail_cleanup: bool,
    publish_error: Option<io::ErrorKind>,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "hajimi-s2-04-{}-{}-{}",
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
            fail_cleanup: false,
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
        assert!(path.starts_with(&self.root));
        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)?;
        Ok((f.into(), self.inspect(path)?))
    }
    fn create_dir(&self, path: &Path) -> io::Result<NodeMetadata> {
        assert!(path.starts_with(&self.root));
        fs::create_dir(path)?;
        self.inspect(path)
    }
    fn rename_noreplace(&self, from: &Path, to: &Path, expected: &Manifest) -> io::Result<()> {
        assert!(from.starts_with(&self.root) && to.starts_with(&self.root));
        if let Some(kind) = self.publish_error {
            return Err(kind.into());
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
        assert!(path.starts_with(&self.root));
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
    fn remove_empty_dir_checked(&self, path: &Path, identity: &[u8]) -> io::Result<()> {
        assert!(path.starts_with(&self.root));
        if self.inspect(path)?.identity != identity {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::remove_dir(path)
    }
}

const FORMATS: [ArchiveFormat; 3] = [
    ArchiveFormat::Zip,
    ArchiveFormat::SevenZip,
    ArchiveFormat::TarGz,
];

// Catches fake formats, missing entries, discarded Unicode/empty data, and source mutation.
#[test]
fn all_formats_file_directory_empty_unicode_roundtrip() -> TestResult {
    for format in FORMATS {
        for directory in [false, true] {
            let f = Fixture::new();
            let source = if directory { f.tree() } else { f.source() };
            if directory {
                fs::create_dir(source.join("空目录"))?;
                fs::write(source.join("空文件"), [])?;
                fs::write(source.join("你好.txt"), "逐字节🦀".as_bytes())?;
            }
            let archive = f.p("archive");
            compress(&f, &source, &archive, format, &mut NoCancellation)?;
            let bytes = fs::read(&archive)?;
            let magic: &[u8] = match format {
                ArchiveFormat::Zip => b"PK\x03\x04",
                ArchiveFormat::SevenZip => b"7z\xbc\xaf\x27\x1c",
                ArchiveFormat::TarGz => b"\x1f\x8b",
            };
            assert!(bytes.starts_with(magic));
            extract(&f, &archive, &f.p("out"), &mut NoCancellation)?;
            if directory {
                assert_eq!(fs::read(f.p("out/source/a"))?, b"alpha");
                assert_eq!(fs::read(f.p("out/source/nested/b"))?, b"beta");
                assert_eq!(fs::read(f.p("out/source/你好.txt"))?, "逐字节🦀".as_bytes());
                assert!(f.p("out/source/空目录").is_dir());
                assert_eq!(fs::read(f.p("out/source/空文件"))?, b"");
                assert_eq!(fs::read(source.join("a"))?, b"alpha");
            } else {
                assert_eq!(fs::read(f.p("out/source"))?, vec![b'x'; 180_000]);
                assert_eq!(fs::read(&source)?, vec![b'x'; 180_000]);
            }
            f.no_temps();
        }
    }
    Ok(())
}

// Catches public disarm/adopt or publication of an incomplete owned tree.
#[test]
fn owned_publish_rejects_unowned_or_incomplete_manifests() -> TestResult {
    let f = Fixture::new();
    let root = f.p("temp");
    let mut owned = OwnedArtifacts::new(&f);
    owned.create_dir(&root)?;
    owned.create_file(&root.join("a"))?;
    let manifest = Manifest {
        entries: BTreeMap::from([(
            PathBuf::new(),
            Entry {
                metadata: f.inspect(&root)?,
                sha256: None,
            },
        )]),
    };
    assert!(owned.publish(&root, &f.p("target"), &manifest).is_err());
    assert!(!f.p("target").exists());
    assert!(owned.cleanup().is_empty());
    Ok(())
}

fn crafted(f: &Fixture, format: ArchiveFormat, entries: &[(&str, u8, &[u8])]) -> TestResult {
    use std::io::Write;
    let mut file = OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .open(f.p("bad"))?;
    match format {
        ArchiveFormat::Zip => {
            let mut z = zip::ZipWriter::new(&mut file);
            for (name, kind, data) in entries {
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored);
                if *kind == b'2' {
                    z.add_symlink(*name, "elsewhere", options)?;
                } else if *kind == b'5' {
                    z.add_directory(*name, options)?;
                } else {
                    z.start_file(*name, options)?;
                    z.write_all(data)?;
                }
            }
            z.finish()?;
        }
        ArchiveFormat::SevenZip => {
            let mut z = sevenz_rust2::ArchiveWriter::new(&mut file)?;
            for (name, kind, data) in entries {
                let mut e = if *kind == b'5' {
                    sevenz_rust2::ArchiveEntry::new_directory(name)
                } else {
                    sevenz_rust2::ArchiveEntry::new_file(name)
                };
                if *kind == b'2' {
                    e.has_windows_attributes = true;
                    e.windows_attributes = 0xa000_8000;
                }
                z.push_archive_entry(e, Some(*data))?;
            }
            z.finish()?;
        }
        ArchiveFormat::TarGz => {
            let gzip = flate2::write::GzEncoder::new(&mut file, flate2::Compression::fast());
            let mut tar = tar::Builder::new(gzip);
            for (name, kind, data) in entries {
                let mut h = tar::Header::new_ustar();
                h.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
                h.set_entry_type(tar::EntryType::new(*kind));
                h.set_mode(0o644);
                h.set_size(data.len() as u64);
                h.set_cksum();
                tar.append(&h, *data)?;
            }
            tar.into_inner()?.finish()?;
        }
    }
    file.sync_all()?;
    Ok(())
}

// Catches host-dependent normalization: validate original names BEFORE PathBuf joins.
#[test]
fn every_format_rejects_untrusted_paths_without_publication() -> TestResult {
    for format in FORMATS {
        for name in [
            "../escape",
            "a/../../escape",
            "/absolute",
            "C:/escape",
            "a/C:escape",
            "\\\\server\\share",
            "a\\..\\escape",
            "a:stream",
            "CON.txt",
            "a/nul",
            "a./x",
            "a /x",
            "a//b",
            "./a",
        ] {
            let f = Fixture::new();
            fs::write(f.p("user"), b"preserve")?;
            crafted(&f, format, &[(name, b'0', b"bad")])?;
            let err = extract(&f, &f.p("bad"), &f.p("out"), &mut NoCancellation).unwrap_err();
            assert_eq!(err.kind, FsErrorKind::InvalidPath, "{format:?} {name}");
            assert!(!err.committed);
            assert!(!f.p("out").exists());
            assert_eq!(fs::read(f.p("user"))?, b"preserve");
            f.no_temps();
        }
    }
    Ok(())
}
#[test]
fn links_and_special_entries_are_rejected() -> TestResult {
    for format in FORMATS {
        let kinds: &[u8] = if format == ArchiveFormat::TarGz {
            b"123467xgLK"
        } else {
            b"2"
        };
        for kind in kinds {
            let f = Fixture::new();
            crafted(&f, format, &[("link", *kind, b"")])?;
            assert_eq!(
                extract(&f, &f.p("bad"), &f.p("out"), &mut NoCancellation)
                    .unwrap_err()
                    .kind,
                FsErrorKind::Unsupported
            );
            assert!(!f.p("out").exists());
            f.no_temps();
        }
    }
    Ok(())
}
#[test]
fn duplicate_case_and_file_directory_conflicts_are_rejected() -> TestResult {
    for format in FORMATS {
        for entries in [
            vec![("same", b'0', &b"a"[..]), ("SAME", b'0', &b"b"[..])],
            vec![("a", b'0', &b"a"[..]), ("a/b", b'0', &b"b"[..])],
            vec![("a/b", b'0', &b"a"[..]), ("a", b'0', &b"b"[..])],
        ] {
            let f = Fixture::new();
            crafted(&f, format, &entries)?;
            assert_eq!(
                extract(&f, &f.p("bad"), &f.p("out"), &mut NoCancellation)
                    .unwrap_err()
                    .kind,
                FsErrorKind::Conflict
            );
            assert!(!f.p("out").exists());
            f.no_temps();
        }
    }
    Ok(())
}
#[test]
fn truncated_and_damaged_archives_never_publish() -> TestResult {
    for format in FORMATS {
        for truncate in [true, false] {
            let f = Fixture::new();
            let s = f.source();
            compress(&f, &s, &f.p("archive"), format, &mut NoCancellation)?;
            let mut bytes = fs::read(f.p("archive"))?;
            if truncate {
                bytes.truncate(bytes.len() / 2);
            } else {
                let index = if format == ArchiveFormat::SevenZip {
                    32
                } else {
                    bytes.len() / 2
                };
                bytes[index] ^= 0xff;
            }
            fs::write(f.p("archive"), bytes)?;
            assert!(
                extract(&f, &f.p("archive"), &f.p("out"), &mut NoCancellation).is_err(),
                "{format:?}"
            );
            assert!(!f.p("out").exists());
            f.no_temps();
        }
    }
    Ok(())
}
#[test]
fn compression_verifies_temp_contents_before_publishing() -> TestResult {
    for format in FORMATS {
        let f = Fixture::new();
        let s = f.source();
        let err = compress(
            &f,
            &s,
            &f.p("archive"),
            format,
            &mut |p, _: &Path, t: &Path| {
                if p == Checkpoint::BeforeVerify {
                    let mut bytes = fs::read(t).unwrap();
                    bytes[0] ^= 0xff;
                    fs::write(t, bytes).unwrap();
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.kind, FsErrorKind::Verification);
        assert_eq!(fs::read(&s)?, vec![b'x'; 180_000]);
        assert!(!f.p("archive").exists());
        f.no_temps();
    }
    Ok(())
}
#[test]
fn cancellation_and_io_interruptions_preserve_source_and_clean_only_owned() -> TestResult {
    for format in FORMATS {
        for point in [
            Checkpoint::CopyChunk,
            Checkpoint::BeforeVerify,
            Checkpoint::BeforePublish,
        ] {
            for kind in [FsErrorKind::Cancelled, FsErrorKind::Io] {
                let f = Fixture::new();
                let s = f.source();
                fs::write(f.p("user"), b"keep")?;
                let err = compress(
                    &f,
                    &s,
                    &f.p("archive"),
                    format,
                    &mut |p, _: &Path, _: &Path| {
                        if p == point {
                            Err(kind)
                        } else {
                            Ok(())
                        }
                    },
                )
                .unwrap_err();
                assert_eq!(err.kind, kind);
                assert!(!err.committed);
                assert_eq!(fs::read(&s)?, vec![b'x'; 180_000]);
                assert_eq!(fs::read(f.p("user"))?, b"keep");
                assert!(!f.p("archive").exists());
                f.no_temps();
            }
        }
    }
    Ok(())
}
#[test]
fn occupied_nonempty_targets_and_publish_races_preserve_user_data() -> TestResult {
    for format in FORMATS {
        let f = Fixture::new();
        let s = f.source();
        fs::create_dir(f.p("target"))?;
        fs::write(f.p("target/user"), b"keep")?;
        assert_eq!(
            compress(&f, &s, &f.p("target"), format, &mut NoCancellation)
                .unwrap_err()
                .kind,
            FsErrorKind::Conflict
        );
        compress(&f, &s, &f.p("archive"), format, &mut NoCancellation)?;
        assert_eq!(
            extract(&f, &f.p("archive"), &f.p("target"), &mut NoCancellation)
                .unwrap_err()
                .kind,
            FsErrorKind::Conflict
        );
        assert_eq!(fs::read(f.p("target/user"))?, b"keep");
        let err = extract(
            &f,
            &f.p("archive"),
            &f.p("out"),
            &mut |p, _: &Path, _: &Path| {
                if p == Checkpoint::BeforePublish {
                    fs::create_dir(f.p("out")).unwrap();
                    fs::write(f.p("out/user"), b"race").unwrap();
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.kind, FsErrorKind::Conflict);
        assert!(!err.committed);
        assert_eq!(fs::read(f.p("out/user"))?, b"race");
        f.no_temps();
    }
    Ok(())
}
#[test]
fn extraction_cancel_and_foreign_temp_content_are_reported_not_deleted() -> TestResult {
    for format in FORMATS {
        let f = Fixture::new();
        let s = f.source();
        compress(&f, &s, &f.p("archive"), format, &mut NoCancellation)?;
        let err = extract(
            &f,
            &f.p("archive"),
            &f.p("out"),
            &mut |p, _: &Path, t: &Path| {
                if p == Checkpoint::BeforePublish {
                    fs::write(t.join("user"), b"keep").unwrap();
                    return Err(FsErrorKind::Cancelled);
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.kind, FsErrorKind::Cancelled);
        assert!(!err.cleanup_failures.is_empty());
        assert_eq!(
            fs::read(err.cleanup_failures.last().unwrap().path.join("user"))?,
            b"keep"
        );
        assert!(!f.p("out").exists());
    }
    Ok(())
}
#[test]
fn cleanup_failure_and_unsupported_authority_are_visible() -> TestResult {
    let mut f = Fixture::new();
    f.fail_cleanup = true;
    let s = f.source();
    let err = compress(
        &f,
        &s,
        &f.p("archive"),
        ArchiveFormat::Zip,
        &mut |_, _: &Path, _: &Path| Err(FsErrorKind::Cancelled),
    )
    .unwrap_err();
    assert_eq!(err.message.key, "fs.operation_failed");
    assert!(!err.cleanup_failures.is_empty());
    assert!(!err.committed);
    assert!(s.exists());
    let mut f = Fixture::new();
    f.publish_error = Some(io::ErrorKind::Unsupported);
    let s = f.source();
    let err = compress(
        &f,
        &s,
        &f.p("archive"),
        ArchiveFormat::Zip,
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Unsupported);
    assert!(!f.p("archive").exists());
    f.no_temps();
    Ok(())
}

// Catches a public publish bypass that substitutes identity-only cleanup entries for verified data.
#[test]
fn owned_publish_requires_hashes_and_retains_ownership_on_failure() -> TestResult {
    let f = Fixture::new();
    let path = f.p("temp");
    let mut owned = OwnedArtifacts::new(&f);
    owned.create_file(&path)?.write_all(b"owned")?;
    let manifest = Manifest {
        entries: BTreeMap::from([(
            PathBuf::new(),
            Entry {
                metadata: f.inspect(&path)?,
                sha256: None,
            },
        )]),
    };
    assert!(owned.publish(&path, &f.p("target"), &manifest).is_err());
    assert!(!f.p("target").exists());
    assert!(owned.cleanup().is_empty());
    Ok(())
}
#[test]
fn empty_file_and_empty_directory_are_real_archives() -> TestResult {
    for format in FORMATS {
        for dir in [true, false] {
            let f = Fixture::new();
            let source = f.p("empty");
            if dir {
                fs::create_dir(&source)?;
            } else {
                fs::write(&source, [])?;
            }
            compress(&f, &source, &f.p("archive"), format, &mut NoCancellation)?;
            extract(&f, &f.p("archive"), &f.p("out"), &mut NoCancellation)?;
            if dir {
                assert!(f.p("out/empty").is_dir());
            } else {
                assert_eq!(fs::read(f.p("out/empty"))?, b"");
            }
            f.no_temps();
        }
    }
    Ok(())
}
#[test]
fn entry_count_and_declared_size_bombs_fail_before_publication() -> TestResult {
    for format in FORMATS {
        let f = Fixture::new();
        let names: Vec<_> = (0..4097).map(|i| format!("item{i}")).collect();
        let entries: Vec<_> = names.iter().map(|n| (n.as_str(), b'0', &b""[..])).collect();
        crafted(&f, format, &entries)?;
        assert_eq!(
            extract(&f, &f.p("bad"), &f.p("out"), &mut NoCancellation)
                .unwrap_err()
                .kind,
            FsErrorKind::Unsupported
        );
        assert!(!f.p("out").exists());
        f.no_temps();
    }
    // A tiny tar with an enormous declared file is rejected without producing the bytes.
    let f = Fixture::new();
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(f.p("bad"))?;
    let mut gzip = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
    let mut h = tar::Header::new_ustar();
    h.set_path("bomb")?;
    h.set_mode(0o644);
    h.set_size(128 * 1024 * 1024 + 1);
    h.set_cksum();
    gzip.write_all(h.as_bytes())?;
    gzip.finish()?;
    assert_eq!(
        extract(&f, &f.p("bad"), &f.p("out"), &mut NoCancellation)
            .unwrap_err()
            .kind,
        FsErrorKind::Unsupported
    );
    assert!(!f.p("out").exists());
    f.no_temps();
    Ok(())
}
#[test]
fn exact_duplicate_entries_are_not_silently_lost() -> TestResult {
    for format in FORMATS {
        let f = Fixture::new();
        crafted(&f, format, &[("abc", b'0', b"a"), ("abd", b'0', b"b")])?;
        let mut bytes = fs::read(f.p("bad"))?;
        if format == ArchiveFormat::Zip {
            // Names are not part of payload CRC; patch both central/local names consistently.
            for i in 0..bytes.len() - 2 {
                if &bytes[i..i + 3] == b"abd" {
                    bytes[i + 2] = b'c';
                }
            }
            fs::write(f.p("bad"), bytes)?;
        } else {
            fs::remove_file(f.p("bad"))?;
            crafted(&f, format, &[("abc", b'0', b"a"), ("abc", b'0', b"b")])?;
        }
        assert_eq!(
            extract(&f, &f.p("bad"), &f.p("out"), &mut NoCancellation)
                .unwrap_err()
                .kind,
            FsErrorKind::Conflict
        );
        assert!(!f.p("out").exists());
        f.no_temps();
    }
    Ok(())
}
#[test]
fn extraction_readback_and_publish_manifest_detect_tampering() -> TestResult {
    for format in FORMATS {
        for point in [Checkpoint::BeforeVerify, Checkpoint::BeforePublish] {
            let f = Fixture::new();
            let source = f.source();
            compress(&f, &source, &f.p("archive"), format, &mut NoCancellation)?;
            assert!(extract(
                &f,
                &f.p("archive"),
                &f.p("out"),
                &mut |p, _: &Path, t: &Path| {
                    if p == point {
                        fs::write(t.join("source"), b"tampered").unwrap();
                    }
                    Ok(())
                }
            )
            .is_err());
            assert!(!f.p("out").exists());
            f.no_temps();
        }
        let f = Fixture::new();
        let source = f.source();
        assert!(compress(
            &f,
            &source,
            &f.p("archive"),
            format,
            &mut |p, _: &Path, t: &Path| {
                if p == Checkpoint::BeforePublish {
                    fs::write(t, b"damaged").unwrap();
                }
                Ok(())
            }
        )
        .is_err());
        assert!(!f.p("archive").exists());
        f.no_temps();
    }
    Ok(())
}
#[test]
fn source_changes_and_source_nested_destination_are_rejected() -> TestResult {
    for format in FORMATS {
        let f = Fixture::new();
        let source = f.tree();
        assert_eq!(
            compress(
                &f,
                &source,
                &source.join("archive"),
                format,
                &mut NoCancellation
            )
            .unwrap_err()
            .kind,
            FsErrorKind::InvalidPath
        );
        let err = compress(
            &f,
            &source,
            &f.p("archive"),
            format,
            &mut |p, _: &Path, _: &Path| {
                if p == Checkpoint::BeforeVerify {
                    fs::write(source.join("a"), b"changed").unwrap();
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.kind, FsErrorKind::SourceChanged);
        assert_eq!(fs::read(source.join("a"))?, b"changed");
        assert!(!f.p("archive").exists());
        f.no_temps();
    }
    Ok(())
}

#[test]
fn zip_reparse_attributes_and_dual_headers_fail_closed() -> TestResult {
    for reparse in [true, false] {
        let f = Fixture::new();
        crafted(&f, ArchiveFormat::Zip, &[("file", b'0', b"data")])?;
        let mut bytes = fs::read(f.p("bad"))?;
        if reparse {
            let i = bytes.windows(4).position(|p| p == b"PK\x01\x02").unwrap();
            let attrs = u32::from_le_bytes(bytes[i + 38..i + 42].try_into().unwrap()) | 0x400;
            bytes[i + 38..i + 42].copy_from_slice(&attrs.to_le_bytes());
        } else {
            bytes[30] = b'x';
        }
        fs::write(f.p("bad"), bytes)?;
        let err = extract(&f, &f.p("bad"), &f.p("out"), &mut NoCancellation).unwrap_err();
        assert_eq!(
            err.kind,
            if reparse {
                FsErrorKind::Unsupported
            } else {
                FsErrorKind::Verification
            }
        );
        assert!(!f.p("out").exists());
        f.no_temps();
    }
    Ok(())
}
#[test]
fn injected_ancestor_link_and_source_special_objects_are_rejected() -> TestResult {
    for format in FORMATS {
        let f = Fixture::new();
        let source = f.source();
        fs::create_dir(f.p("linked"))?;
        let rejecting = RejectInspect {
            inner: &f,
            reject: f.p("linked"),
        };
        assert_eq!(
            compress(
                &rejecting,
                &source,
                &f.p("linked/archive"),
                format,
                &mut NoCancellation
            )
            .unwrap_err()
            .kind,
            FsErrorKind::Unsupported
        );
        let rejecting = RejectInspect {
            inner: &f,
            reject: source.clone(),
        };
        assert_eq!(
            compress(
                &rejecting,
                &source,
                &f.p("archive"),
                format,
                &mut NoCancellation
            )
            .unwrap_err()
            .kind,
            FsErrorKind::Unsupported
        );
        f.no_temps();
    }
    Ok(())
}
// Contract injection, not a claim that this adapter identifies a native Windows reparse race.
struct RejectInspect<'a> {
    inner: &'a Fixture,
    reject: PathBuf,
}
impl FsPlatform for RejectInspect<'_> {
    fn inspect(&self, p: &Path) -> io::Result<NodeMetadata> {
        let mut m = self.inner.inspect(p)?;
        if p == self.reject {
            m.kind = NodeKind::Unsupported;
        }
        Ok(m)
    }
    fn children(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
        self.inner.children(p)
    }
    fn open_read(&self, p: &Path, e: &NodeMetadata) -> io::Result<BoundFile> {
        self.inner.open_read(p, e)
    }
    fn create_file(&self, p: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        self.inner.create_file(p)
    }
    fn create_dir(&self, p: &Path) -> io::Result<NodeMetadata> {
        self.inner.create_dir(p)
    }
    fn rename_noreplace(&self, f: &Path, t: &Path, m: &Manifest) -> io::Result<()> {
        self.inner.rename_noreplace(f, t, m)
    }
    fn remove_file_checked(&self, p: &Path, e: &Entry) -> io::Result<()> {
        self.inner.remove_file_checked(p, e)
    }
    fn remove_source_file_checked(
        &self,
        p: &Path,
        e: &Entry,
        t: &Path,
        c: &Entry,
    ) -> io::Result<()> {
        self.inner.remove_source_file_checked(p, e, t, c)
    }
    fn set_directory_modified(&self, p: &Path, e: &NodeMetadata, m: SystemTime) -> io::Result<()> {
        self.inner.set_directory_modified(p, e, m)
    }
    fn remove_empty_dir_checked(&self, p: &Path, i: &[u8]) -> io::Result<()> {
        self.inner.remove_empty_dir_checked(p, i)
    }
}

#[test]
fn compression_rejects_valid_archive_of_wrong_format() -> TestResult {
    let f = Fixture::new();
    let s = f.source();
    compress(
        &f,
        &s,
        &f.p("alternate"),
        ArchiveFormat::SevenZip,
        &mut NoCancellation,
    )?;
    let bytes = fs::read(f.p("alternate"))?;
    let error = compress(
        &f,
        &s,
        &f.p("archive"),
        ArchiveFormat::Zip,
        &mut |p, _: &Path, t: &Path| {
            if p == Checkpoint::BeforeVerify {
                fs::write(t, &bytes).unwrap();
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(error.kind, FsErrorKind::Verification);
    assert!(!f.p("archive").exists());
    f.no_temps();
    Ok(())
}
#[test]
fn owned_publish_cannot_adopt_unowned_identity() -> TestResult {
    let f = Fixture::new();
    let mut owned = OwnedArtifacts::new(&f);
    let temp = f.p("temp");
    owned.create_file(&temp)?.write_all(b"a")?;
    fs::write(f.p("foreign"), b"foreign")?;
    let manifest = Manifest {
        entries: BTreeMap::from([(
            PathBuf::new(),
            Entry {
                metadata: f.inspect(&f.p("foreign"))?,
                sha256: Some(Sha256::digest(b"foreign").into()),
            },
        )]),
    };
    assert!(owned
        .publish(&f.p("foreign"), &f.p("target"), &manifest)
        .is_err());
    assert!(owned.cleanup().is_empty());
    assert_eq!(fs::read(f.p("foreign"))?, b"foreign");
    Ok(())
}
#[test]
fn every_cancellation_point_also_stops_extraction() -> TestResult {
    for format in FORMATS {
        for point in [
            Checkpoint::CopyChunk,
            Checkpoint::BeforeVerify,
            Checkpoint::BeforePublish,
        ] {
            let f = Fixture::new();
            let s = f.source();
            compress(&f, &s, &f.p("archive"), format, &mut NoCancellation)?;
            let before = fs::read(f.p("archive"))?;
            let e = extract(
                &f,
                &f.p("archive"),
                &f.p("out"),
                &mut |p, _: &Path, _: &Path| {
                    if p == point {
                        Err(FsErrorKind::Cancelled)
                    } else {
                        Ok(())
                    }
                },
            )
            .unwrap_err();
            assert_eq!(e.kind, FsErrorKind::Cancelled);
            assert!(!e.committed);
            assert!(e.cleanup_failures.is_empty());
            assert_eq!(fs::read(f.p("archive"))?, before);
            assert!(!f.p("out").exists());
            f.no_temps();
        }
    }
    Ok(())
}
#[test]
fn full_locale_key_and_placeholder_sets_remain_equal() -> TestResult {
    fn leaves(v: &serde_json::Value, prefix: &str, out: &mut BTreeMap<String, Vec<String>>) {
        if let Some(text) = v.as_str() {
            let re = regex::Regex::new(r"\{([^{}]+)\}").unwrap();
            let mut params: Vec<_> = re.captures_iter(text).map(|c| c[1].to_owned()).collect();
            params.sort();
            params.dedup();
            out.insert(prefix.into(), params);
        } else if let Some(map) = v.as_object() {
            for (k, v) in map {
                if k != "_meta" {
                    leaves(v, &format!("{prefix}/{k}"), out);
                }
            }
        }
    }
    let mut en = BTreeMap::new();
    let mut zh = BTreeMap::new();
    leaves(
        &serde_json::from_str(include_str!("../../../locales/en-US.json"))?,
        "",
        &mut en,
    );
    leaves(
        &serde_json::from_str(include_str!("../../../locales/zh-CN.json"))?,
        "",
        &mut zh,
    );
    assert_eq!(en, zh);
    assert_eq!(en["/fs/operation_failed"], vec!["committed", "reason"]);
    Ok(())
}

#[test]
fn tar_requires_both_end_markers_even_with_valid_gzip_crc() -> TestResult {
    for zeros in [0, 512] {
        let f = Fixture::new();
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(f.p("bad"))?;
        let mut gzip = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut h = tar::Header::new_ustar();
        h.set_path("empty")?;
        h.set_mode(0o644);
        h.set_size(0);
        h.set_cksum();
        gzip.write_all(h.as_bytes())?;
        gzip.write_all(&vec![0; zeros])?;
        gzip.finish()?;
        assert_eq!(
            extract(&f, &f.p("bad"), &f.p("out"), &mut NoCancellation)
                .unwrap_err()
                .kind,
            FsErrorKind::Verification
        );
        assert!(!f.p("out").exists());
        f.no_temps();
    }
    Ok(())
}
#[test]
fn compression_checks_decoded_content_not_only_crc_and_names() -> TestResult {
    for format in FORMATS {
        let f = Fixture::new();
        let source = f.source();
        let evil = f.p("evil");
        fs::create_dir(&evil)?;
        let evil_source = evil.join("source");
        fs::write(&evil_source, vec![b'y'; 180_000])?;
        compress(
            &f,
            &evil_source,
            &f.p("alternate"),
            format,
            &mut NoCancellation,
        )?;
        let bytes = fs::read(f.p("alternate"))?;
        let e = compress(
            &f,
            &source,
            &f.p("archive"),
            format,
            &mut |p, _: &Path, t: &Path| {
                if p == Checkpoint::BeforeVerify {
                    fs::write(t, &bytes).unwrap();
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(e.kind, FsErrorKind::Verification);
        assert!(!f.p("archive").exists());
        assert_eq!(fs::read(&source)?, vec![b'x'; 180_000]);
        f.no_temps();
    }
    Ok(())
}

#[test]
fn zip_preallocation_uses_both_eocd_counts_and_rejects_zip64() -> TestResult {
    for zip64 in [false, true] {
        let f = Fixture::new();
        crafted(&f, ArchiveFormat::Zip, &[("file", b'0', b"data")])?;
        let mut bytes = fs::read(f.p("bad"))?;
        let i = bytes.windows(4).position(|p| p == b"PK\x05\x06").unwrap();
        if zip64 {
            // Insert a 56-byte ZIP64 EOCD record (PK\x06\x06) + 20-byte ZIP64 EOCD locator
            // (PK\x06\x07) immediately before the EOCD per APPNOTE.TXT.
            let mut z64 = Vec::with_capacity(56 + 20);
            z64.extend_from_slice(b"PK\x06\x06");
            z64.extend_from_slice(&44u64.to_le_bytes());
            z64.extend_from_slice(&[0u8; 44]);
            z64.extend_from_slice(b"PK\x06\x07");
            z64.extend_from_slice(&0u32.to_le_bytes());
            z64.extend_from_slice(&(i as u64).to_le_bytes());
            z64.extend_from_slice(&1u32.to_le_bytes());
            bytes.splice(i..i, z64);
        } else {
            bytes[i + 8..i + 10].copy_from_slice(&4097u16.to_le_bytes());
            bytes[i + 10..i + 12].copy_from_slice(&0u16.to_le_bytes());
        }
        fs::write(f.p("bad"), bytes)?;
        assert_eq!(
            extract(&f, &f.p("bad"), &f.p("out"), &mut NoCancellation)
                .unwrap_err()
                .kind,
            FsErrorKind::Unsupported
        );
        assert!(!f.p("out").exists());
        f.no_temps();
    }
    Ok(())
}

#[test]
fn every_format_rejects_windows_reserved_device_name_variants() -> TestResult {
    for format in FORMATS {
        for bad_name in [
            "CON .txt",
            "NUL .pdf",
            "CONIN$.txt",
            "COM¹",
            "LPT0",
            "CLOCK$.bin",
            "dir/CON .txt",
            "invoice_\u{202E}fdp.exe",
        ] {
            let f = Fixture::new();
            crafted(&f, format, &[(bad_name, b'0', b"bad")])?;
            let err = extract(&f, &f.p("bad"), &f.p("out"), &mut NoCancellation).unwrap_err();
            assert_eq!(err.kind, FsErrorKind::InvalidPath, "{format:?} {bad_name}");
            assert!(!f.p("out").exists());
            f.no_temps();
        }
    }
    Ok(())
}

#[test]
fn store_mode_nested_zip_and_docx_roundtrip_without_preflight_false_positive() -> TestResult {
    // Build a genuine inner ZIP and an inner Office-style .docx (ZIP containing XML + embedded PK signatures).
    let mut inner_zip = Vec::new();
    {
        let mut z = zip::ZipWriter::new(io::Cursor::new(&mut inner_zip));
        z.start_file("hello.txt", zip::write::SimpleFileOptions::default())?;
        z.write_all(b"nested payload")?;
        z.finish()?;
    }
    assert!(inner_zip.windows(4).any(|w| w == b"PK\x05\x06"));

    let mut inner_docx = Vec::new();
    {
        let mut z = zip::ZipWriter::new(io::Cursor::new(&mut inner_docx));
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("[Content_Types].xml", stored)?;
        z.write_all(b"<Types/>")?;
        // Include literal PK\x06\x06, PK\x06\x07, and forged PK\x05\x06 with high counts inside payload.
        let mut fake_sig_payload = Vec::new();
        fake_sig_payload.extend_from_slice(b"PK\x06\x06PK\x06\x07PK\x05\x06");
        fake_sig_payload.extend_from_slice(&[0xffu8; 18]);
        z.start_file("word/media/sigs.bin", stored)?;
        z.write_all(&fake_sig_payload)?;
        z.finish()?;
    }
    assert!(inner_docx.windows(4).any(|w| w == b"PK\x06\x06"));
    assert!(inner_docx.windows(4).any(|w| w == b"PK\x06\x07"));
    assert!(inner_docx.windows(4).any(|w| w == b"PK\x05\x06"));

    // 1) Round-trip folder containing nested .zip and .docx via compress_verified + extract_verified.
    let f = Fixture::new();
    let folder = f.p("bundle");
    fs::create_dir(&folder)?;
    fs::write(folder.join("nested.zip"), &inner_zip)?;
    fs::write(folder.join("report.docx"), &inner_docx)?;
    let source_manifest = manifest(&f, &folder).unwrap();
    let archive_path = f.p("bundle.zip");
    compress_verified(
        &f,
        &folder,
        &archive_path,
        ArchiveFormat::Zip,
        &source_manifest,
        &mut NoCancellation,
    )?;
    preview_extract(&f, &archive_path)?;
    let archive_snap = manifest(&f, &archive_path).unwrap();
    extract_verified(
        &f,
        &archive_path,
        &f.p("out_deflated"),
        &archive_snap,
        &mut NoCancellation,
    )?;
    assert_eq!(fs::read(f.p("out_deflated/bundle/nested.zip"))?, inner_zip);
    assert_eq!(
        fs::read(f.p("out_deflated/bundle/report.docx"))?,
        inner_docx
    );

    // 2) Store-mode outer ZIP containing verbatim nested .zip and .docx (uncompressed PK signatures!).
    let stored_path = f.p("stored_outer.zip");
    {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stored_path)?;
        let mut z = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        z.start_file("nested.zip", opts)?;
        z.write_all(&inner_zip)?;
        z.start_file("report.docx", opts)?;
        z.write_all(&inner_docx)?;
        z.finish()?;
    }
    preview_extract(&f, &stored_path)?;
    let stored_snap = manifest(&f, &stored_path).unwrap();
    extract_verified(
        &f,
        &stored_path,
        &f.p("out_stored"),
        &stored_snap,
        &mut NoCancellation,
    )?;
    assert_eq!(fs::read(f.p("out_stored/nested.zip"))?, inner_zip);
    assert_eq!(fs::read(f.p("out_stored/report.docx"))?, inner_docx);
    f.no_temps();
    Ok(())
}

#[test]
fn zip_preflight_rejects_trailing_bytes_and_appended_polyglot() -> TestResult {
    let f = Fixture::new();
    crafted(&f, ArchiveFormat::Zip, &[("a.txt", b'0', b"one")])?;
    let base = fs::read(f.p("bad"))?;

    let mut second_zip = Vec::new();
    {
        let mut z = zip::ZipWriter::new(io::Cursor::new(&mut second_zip));
        z.start_file("b.txt", zip::write::SimpleFileOptions::default())?;
        z.write_all(b"two")?;
        z.finish()?;
    }

    for suffix in [b"trailing".as_slice(), b"PK\x06\x06", second_zip.as_slice()] {
        let mut tampered = base.clone();
        tampered.extend_from_slice(suffix);
        fs::write(f.p("bad"), &tampered)?;
        assert_eq!(
            preview_extract(&f, &f.p("bad")).unwrap_err().kind,
            FsErrorKind::Verification
        );
        assert_eq!(
            extract(&f, &f.p("bad"), &f.p("out"), &mut NoCancellation)
                .unwrap_err()
                .kind,
            FsErrorKind::Verification
        );
        assert!(!f.p("out").exists());
        f.no_temps();
    }
    Ok(())
}

#[test]
fn preview_extract_and_extract_share_512mib_archive_limit() {
    struct SizeGatePlatform {
        archive: PathBuf,
        size: u64,
        open_calls: AtomicU64,
    }
    impl FsPlatform for SizeGatePlatform {
        fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
            let kind = if path == self.archive {
                NodeKind::File
            } else {
                NodeKind::Directory
            };
            Ok(NodeMetadata {
                identity: vec![1, 2, 3, 4],
                kind,
                size: if kind == NodeKind::File { self.size } else { 0 },
                modified: UNIX_EPOCH,
                hidden: None,
            })
        }
        fn children(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
            Ok(Vec::new())
        }
        fn open_read(&self, _: &Path, _: &NodeMetadata) -> io::Result<BoundFile> {
            self.open_calls.fetch_add(1, Ordering::Relaxed);
            Err(io::ErrorKind::PermissionDenied.into())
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
        fn set_directory_modified(
            &self,
            _: &Path,
            _: &NodeMetadata,
            _: SystemTime,
        ) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn remove_empty_dir_checked(&self, _: &Path, _: &[u8]) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    let archive = PathBuf::from("/virtual/big.zip");
    let target = PathBuf::from("/virtual/out");

    // 129 MiB (above old 128 MiB MAX_FILE) and exact 512 MiB both pass the size gate in BOTH APIs.
    for size in [129 * 1024 * 1024, 512 * 1024 * 1024] {
        let p = SizeGatePlatform {
            archive: archive.clone(),
            size,
            open_calls: AtomicU64::new(0),
        };
        assert_eq!(
            preview_extract(&p, &archive).unwrap_err().kind,
            FsErrorKind::PermissionDenied
        );
        assert_eq!(
            extract(&p, &archive, &target, &mut NoCancellation)
                .unwrap_err()
                .kind,
            FsErrorKind::PermissionDenied
        );
        assert_eq!(p.open_calls.load(Ordering::Relaxed), 2);
    }

    // 512 MiB + 1 byte is rejected before open_read in BOTH preview_extract and extract.
    let over = SizeGatePlatform {
        archive: archive.clone(),
        size: 512 * 1024 * 1024 + 1,
        open_calls: AtomicU64::new(0),
    };
    assert_eq!(
        preview_extract(&over, &archive).unwrap_err().kind,
        FsErrorKind::Unsupported
    );
    assert_eq!(
        extract(&over, &archive, &target, &mut NoCancellation)
            .unwrap_err()
            .kind,
        FsErrorKind::Unsupported
    );
    assert_eq!(over.open_calls.load(Ordering::Relaxed), 0);
}

#[test]
fn expansion_ratio_bombs_are_rejected_with_bomb_suspected_key() -> TestResult {
    let zeros = vec![0u8; 15 * 1024 * 1024];
    for format in FORMATS {
        let f = Fixture::new();
        let bomb_path = f.p("bomb");
        match format {
            ArchiveFormat::Zip => {
                let file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&bomb_path)?;
                let mut z = zip::ZipWriter::new(file);
                z.start_file(
                    "zeros.bin",
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated),
                )?;
                z.write_all(&zeros)?;
                z.finish()?;
            }
            ArchiveFormat::TarGz => {
                let file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&bomb_path)?;
                let gzip = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
                let mut tar = tar::Builder::new(gzip);
                let mut header = tar::Header::new_ustar();
                header.set_path("zeros.bin")?;
                header.set_mode(0o644);
                header.set_size(zeros.len() as u64);
                header.set_cksum();
                tar.append(&header, zeros.as_slice())?;
                tar.into_inner()?.finish()?;
            }
            ArchiveFormat::SevenZip => {
                let file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&bomb_path)?;
                let mut w = sevenz_rust2::ArchiveWriter::new(file)?;
                w.set_content_methods(vec![sevenz_rust2::EncoderConfiguration::new(
                    sevenz_rust2::EncoderMethod::LZMA2,
                )
                .with_options(sevenz_rust2::encoder_options::Lzma2Options::from_level(1).into())]);
                w.push_archive_entry(
                    sevenz_rust2::ArchiveEntry::new_file("zeros.bin"),
                    Some(zeros.as_slice()),
                )?;
                w.finish()?;
            }
        }
        assert!(
            fs::metadata(&bomb_path)?.len() < 150 * 1024,
            "{format:?} bomb should compress tightly"
        );
        let start = std::time::Instant::now();
        let preview_err = preview_extract(&f, &bomb_path).unwrap_err();
        let extract_err = extract(&f, &bomb_path, &f.p("out"), &mut NoCancellation).unwrap_err();
        assert!(
            start.elapsed() < std::time::Duration::from_millis(500),
            "{format:?} bomb rejection took {:?}",
            start.elapsed()
        );
        for err in [preview_err, extract_err] {
            assert_eq!(err.kind, FsErrorKind::Unsupported, "{format:?}");
            assert_eq!(err.message.key, "archive.bomb_suspected", "{format:?}");
        }
        assert!(!f.p("out").exists());
        f.no_temps();
    }

    // Excessive trailing zero-block padding after tar EOF is also capped immediately.
    let f = Fixture::new();
    let pad_path = f.p("trailing_zeros.tar.gz");
    {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&pad_path)?;
        let mut gzip = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut header = tar::Header::new_ustar();
        header.set_path("tiny.txt")?;
        header.set_mode(0o644);
        header.set_size(1);
        header.set_cksum();
        gzip.write_all(header.as_bytes())?;
        let mut block = [0u8; 512];
        block[0] = b'x';
        gzip.write_all(&block)?;
        gzip.write_all(&zeros)?;
        gzip.finish()?;
    }
    let start = std::time::Instant::now();
    assert_eq!(
        preview_extract(&f, &pad_path).unwrap_err().kind,
        FsErrorKind::Unsupported
    );
    assert_eq!(
        extract(&f, &pad_path, &f.p("out"), &mut NoCancellation)
            .unwrap_err()
            .kind,
        FsErrorKind::Unsupported
    );
    assert!(start.elapsed() < std::time::Duration::from_millis(200));
    assert!(!f.p("out").exists());
    f.no_temps();
    Ok(())
}
