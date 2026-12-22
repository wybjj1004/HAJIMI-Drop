#![allow(clippy::unwrap_used, clippy::expect_used)]
use hajimi_core::{
    fs_ops::*,
    split_join::{
        discover_join_parts, discover_split_targets, join_files, split_file,
        split_file_with_existing, JoinOptions, PublishMode, SplitManifest, SplitOptions,
        MANIFEST_SCHEMA_VERSION, MAX_PARTS, MIN_CHUNK_BYTES, PARTS_MANIFEST_SUFFIX,
    },
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    root: PathBuf,
    ids: Mutex<BTreeMap<PathBuf, Vec<u8>>>,
    fail_cleanup: bool,
    fail_remove_non_temp: bool,
    publish_error: Option<io::ErrorKind>,
    fail_publish_on_call: Option<usize>,
    publish_calls: AtomicUsize,
    replace_committed_error: bool,
    replace_committed_on_target: Option<PathBuf>,
    unsupported_inspect_paths: Vec<PathBuf>,
    inspect_error_paths: BTreeMap<PathBuf, io::ErrorKind>,
    motw_calls: Mutex<Vec<(PathBuf, PathBuf)>>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "hajimi-s5-03-split-{}-{}-{}",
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
            fail_remove_non_temp: false,
            publish_error: None,
            fail_publish_on_call: None,
            publish_calls: AtomicUsize::new(0),
            replace_committed_error: false,
            replace_committed_on_target: None,
            unsupported_inspect_paths: Vec::new(),
            inspect_error_paths: BTreeMap::new(),
            motw_calls: Mutex::new(Vec::new()),
        }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn dir(&self, rel: &str) -> PathBuf {
        let p = self.p(rel);
        fs::create_dir(&p).unwrap();
        p
    }

    fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let p = self.p(rel);
        fs::write(&p, bytes).unwrap();
        p
    }

    fn no_temps(&self) {
        fn scan(dir: &Path) {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let name = entry.file_name().to_string_lossy().into_owned();
                assert!(
                    !name.starts_with(".hajimi-"),
                    "orphan temp left behind: {:?}",
                    entry.path()
                );
                if entry.file_type().unwrap().is_dir() {
                    scan(&entry.path());
                }
            }
        }
        scan(&self.root);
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
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl FsPlatform for Fixture {
    fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
        if let Some(&err_kind) = self.inspect_error_paths.get(path) {
            return Err(err_kind.into());
        }
        let m = fs::symlink_metadata(path)?;
        let kind = if self.unsupported_inspect_paths.iter().any(|p| p == path)
            || m.file_type().is_symlink()
        {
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
        let call_num = self.publish_calls.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(target_call) = self.fail_publish_on_call {
            if call_num == target_call {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        if let Some(kind) = self.publish_error {
            return Err(kind.into());
        }
        if fs::symlink_metadata(to).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        for (rel, e) in &expected.entries {
            let p = if rel.as_os_str().is_empty() {
                from.to_owned()
            } else {
                from.join(rel)
            };
            self.matches(&p, e)?;
        }
        fs::rename(from, to)?;
        self.move_id(from, to);
        Ok(())
    }

    fn replace_verified(
        &self,
        staged: &Path,
        target: &Path,
        new: &Manifest,
        old: &Manifest,
        _trash_existing: bool,
    ) -> Result<(), FsError> {
        assert!(staged.starts_with(&self.root) && target.starts_with(&self.root));
        let check = (|| -> io::Result<()> {
            self.matches(staged, &new.entries[Path::new("")])?;
            self.matches(target, &old.entries[Path::new("")])?;
            fs::remove_file(target)?;
            fs::rename(staged, target)?;
            self.move_id(staged, target);
            Ok(())
        })();
        if let Err(e) = check {
            return Err(FsError {
                kind: if e.kind() == io::ErrorKind::InvalidData {
                    FsErrorKind::Conflict
                } else {
                    FsErrorKind::Io
                },
                committed: false,
                message: hajimi_core::LocalizedMessage::new("fs.operation_failed"),
                cleanup_failures: Vec::new(),
            });
        }
        let inject_committed_err = self.replace_committed_error
            || self
                .replace_committed_on_target
                .as_ref()
                .is_some_and(|p| p == target);
        if inject_committed_err {
            return Err(FsError {
                kind: FsErrorKind::Io,
                committed: true,
                message: hajimi_core::LocalizedMessage::new("fs.operation_failed"),
                cleanup_failures: Vec::new(),
            });
        }
        Ok(())
    }

    fn remove_file_checked(&self, path: &Path, expected: &Entry) -> io::Result<()> {
        assert!(path.starts_with(&self.root));
        let is_temp = path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".hajimi-");
        if self.fail_cleanup && is_temp {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if self.fail_remove_non_temp && !is_temp {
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
        assert!(path.starts_with(&self.root) && preserved.starts_with(&self.root));
        if self.fail_remove_non_temp {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.matches(preserved, copy)?;
        self.matches(path, expected)?;
        fs::remove_file(path)
    }

    fn propagate_motw(&self, source: &Path, target: &Path) -> io::Result<()> {
        assert!(source.starts_with(&self.root) && target.starts_with(&self.root));
        self.motw_calls
            .lock()
            .unwrap()
            .push((source.to_owned(), target.to_owned()));
        Ok(())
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

fn payload(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i.wrapping_mul(73).wrapping_add(19)) & 0xff) as u8)
        .collect()
}

#[test]
fn split_and_join_roundtrip_empty_one_byte_exact_and_large() -> TestResult {
    let cases: &[(usize, u64, usize)] = &[
        (0, MIN_CHUNK_BYTES, 1),
        (1, MIN_CHUNK_BYTES, 1),
        (8_192, MIN_CHUNK_BYTES, 2),
        (280_000, 65_536, 5),
    ];

    for &(size, chunk_bytes, expected_parts) in cases {
        let f = Fixture::new();
        let data = payload(size);
        let src = f.write("archive.bin", &data);
        let parts_dir = f.dir("parts");

        let plan = discover_split_targets(&src, size as u64, &parts_dir, chunk_bytes)?;
        assert_eq!(plan.part_count as usize, expected_parts);
        assert_eq!(plan.part_paths.len(), expected_parts);
        assert_eq!(
            plan.manifest_path,
            parts_dir.join(format!("archive.bin{PARTS_MANIFEST_SUFFIX}"))
        );

        let split_out = split_file(
            &f,
            &src,
            &parts_dir,
            &SplitOptions {
                chunk_bytes,
                delete_source: false,
            },
            &mut NoCancellation,
        )?;
        assert_eq!(split_out.total_bytes, size as u64);
        assert_eq!(split_out.part_paths, plan.part_paths);
        assert_eq!(split_out.manifest_path, plan.manifest_path);
        assert!(!split_out.source_deleted);

        let manifest: SplitManifest = serde_json::from_slice(&fs::read(&split_out.manifest_path)?)?;
        assert_eq!(manifest.schema_version, MANIFEST_SCHEMA_VERSION);
        assert_eq!(manifest.original_filename, "archive.bin");
        assert_eq!(manifest.total_bytes, size as u64);
        assert_eq!(manifest.chunk_bytes, chunk_bytes);
        assert_eq!(manifest.parts.len(), expected_parts);

        // 1. Join via manifest path
        let joined_manifest = f.p("joined_manifest.bin");
        let j1 = join_files(
            &f,
            &split_out.manifest_path,
            &joined_manifest,
            &JoinOptions::default(),
            &mut NoCancellation,
        )?;
        assert_eq!(j1.total_bytes, size as u64);
        assert_eq!(j1.parts_joined as usize, expected_parts);
        assert_eq!(j1.sha256, split_out.sha256);
        assert_eq!(fs::read(&joined_manifest)?, data);

        // 2. Join via .part0001 with sibling manifest present
        let joined_part1 = f.p("joined_part1.bin");
        let discovered = discover_join_parts(&f, &split_out.part_paths[0])?;
        assert_eq!(
            discovered.manifest_path,
            Some(split_out.manifest_path.clone())
        );
        let j2 = join_files(
            &f,
            &split_out.part_paths[0],
            &joined_part1,
            &JoinOptions::default(),
            &mut NoCancellation,
        )?;
        assert_eq!(j2.sha256, split_out.sha256);
        assert_eq!(fs::read(&joined_part1)?, data);

        // 3. Remove manifest and join via contiguous .part0001 sequence
        fs::remove_file(&split_out.manifest_path)?;
        let discovered_no_manifest = discover_join_parts(&f, &split_out.part_paths[0])?;
        assert!(discovered_no_manifest.manifest_path.is_none());
        assert_eq!(discovered_no_manifest.part_paths, split_out.part_paths);
        let joined_seq = f.p("joined_seq.bin");
        let j3 = join_files(
            &f,
            &split_out.part_paths[0],
            &joined_seq,
            &JoinOptions::default(),
            &mut NoCancellation,
        )?;
        assert_eq!(j3.total_bytes, size as u64);
        assert_eq!(j3.parts_joined as usize, expected_parts);
        assert_eq!(fs::read(&joined_seq)?, data);
        f.no_temps();
    }
    Ok(())
}

#[test]
fn invalid_chunk_size_and_part_limit_rejected_before_writes() -> TestResult {
    let f = Fixture::new();
    let src = f.write("sample.bin", &payload(10_000));
    let dest = f.dir("out");

    for bad_chunk in [0, 1, MIN_CHUNK_BYTES - 1] {
        let err = split_file(
            &f,
            &src,
            &dest,
            &SplitOptions {
                chunk_bytes: bad_chunk,
                delete_source: true,
            },
            &mut NoCancellation,
        )
        .unwrap_err();
        assert_eq!(err.kind, FsErrorKind::Unsupported);
        assert_eq!(err.message.key, "split_join.invalid_chunk_size");
        assert!(!err.committed);
        assert_eq!(fs::read_dir(&dest)?.count(), 0);
    }

    // Boundary: exactly MAX_PARTS succeeds in planning and formats 5-digit .part10000
    let ok_plan = discover_split_targets(
        &src,
        MIN_CHUNK_BYTES * u64::from(MAX_PARTS),
        &dest,
        MIN_CHUNK_BYTES,
    )?;
    assert_eq!(ok_plan.part_count, MAX_PARTS);
    assert!(ok_plan
        .part_paths
        .last()
        .unwrap()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .ends_with(".part10000"));

    // MAX_PARTS + 1 rejected before opening or reading file
    let huge = f.p("huge.bin");
    let huge_file = File::create(&huge)?;
    huge_file.set_len(MIN_CHUNK_BYTES * (u64::from(MAX_PARTS) + 1))?;
    drop(huge_file);

    let err = split_file(
        &f,
        &huge,
        &dest,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: true,
        },
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Unsupported);
    assert_eq!(err.message.key, "split_join.too_many_parts");
    assert!(!err.committed);
    assert!(huge.exists());
    assert_eq!(fs::read_dir(&dest)?.count(), 0);
    f.no_temps();
    Ok(())
}

#[test]
fn missing_part_corrupted_byte_and_whole_hash_mismatch_rejected() -> TestResult {
    let f = Fixture::new();
    let data = payload(10_000);
    let src = f.write("doc.bin", &data);
    let parts_dir = f.dir("parts");
    let split = split_file(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: false,
        },
        &mut NoCancellation,
    )?;
    assert_eq!(split.part_paths.len(), 3);

    // 1. Corrupt 1 byte in part 2 (same size) -> rejected via manifest AND via .part0001
    let orig_p2 = fs::read(&split.part_paths[1])?;
    let mut bad_p2 = orig_p2.clone();
    bad_p2[42] ^= 0x01;
    fs::write(&split.part_paths[1], &bad_p2)?;

    let err = join_files(
        &f,
        &split.manifest_path,
        &f.p("out_bad_p2"),
        &JoinOptions {
            delete_parts: true,
            publish_mode: PublishMode::NoReplace,
        },
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Verification);
    assert_eq!(err.message.key, "split_join.part_hash_mismatch");
    assert!(!err.committed);
    assert!(!f.p("out_bad_p2").exists());
    assert!(split.part_paths.iter().all(|p| p.exists()));
    assert!(split.manifest_path.exists());

    // Calling via .part0001 also picks up sibling manifest and catches corruption
    let err = join_files(
        &f,
        &split.part_paths[0],
        &f.p("out_bad_p2_via_p1"),
        &JoinOptions {
            delete_parts: true,
            publish_mode: PublishMode::NoReplace,
        },
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.message.key, "split_join.part_hash_mismatch");
    assert!(!f.p("out_bad_p2_via_p1").exists());
    fs::write(&split.part_paths[1], &orig_p2)?;

    // 2. Mismatched whole-file SHA-256 in manifest (while all per-part hashes remain valid)
    let orig_manifest_bytes = fs::read(&split.manifest_path)?;
    let mut tampered_manifest: SplitManifest = serde_json::from_slice(&orig_manifest_bytes)?;
    tampered_manifest.sha256 = "0".repeat(64);
    fs::write(
        &split.manifest_path,
        serde_json::to_vec_pretty(&tampered_manifest)?,
    )?;
    let err = join_files(
        &f,
        &split.manifest_path,
        &f.p("out_bad_whole"),
        &JoinOptions {
            delete_parts: true,
            publish_mode: PublishMode::NoReplace,
        },
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Verification);
    assert_eq!(err.message.key, "split_join.total_hash_mismatch");
    assert!(!f.p("out_bad_whole").exists());
    assert!(split.part_paths.iter().all(|p| p.exists()));
    fs::write(&split.manifest_path, &orig_manifest_bytes)?;

    // 3. Missing part 2 rejected via manifest AND as a gap via .part0001 without manifest
    fs::remove_file(&split.part_paths[1])?;
    let err = join_files(
        &f,
        &split.manifest_path,
        &f.p("out_missing"),
        &JoinOptions {
            delete_parts: true,
            publish_mode: PublishMode::NoReplace,
        },
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Verification);
    assert_eq!(err.message.key, "split_join.missing_part");
    assert!(!f.p("out_missing").exists());
    assert!(split.part_paths[0].exists() && split.part_paths[2].exists());

    fs::remove_file(&split.manifest_path)?;
    let err = join_files(
        &f,
        &split.part_paths[0],
        &f.p("out_gap"),
        &JoinOptions {
            delete_parts: true,
            publish_mode: PublishMode::NoReplace,
        },
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Verification);
    assert_eq!(err.message.key, "split_join.missing_part");
    assert!(!f.p("out_gap").exists());
    assert!(split.part_paths[0].exists() && split.part_paths[2].exists());
    f.no_temps();
    Ok(())
}

#[test]
fn path_traversal_and_malformed_manifests_rejected() -> TestResult {
    let f = Fixture::new();
    let src = f.write("ok.bin", &payload(5_000));
    let parts_dir = f.dir("parts");
    let split = split_file(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: false,
        },
        &mut NoCancellation,
    )?;
    let base_manifest: SplitManifest = serde_json::from_slice(&fs::read(&split.manifest_path)?)?;

    // Every unsafe filename / path traversal rejected before opening parts or creating targets
    for unsafe_name in [
        "../evil",
        "..\\evil",
        "sub/part0001",
        "sub\\part0001",
        "C:evil",
        "CON",
        "CON.part0001",
        "part0001.",
        "part0001 ",
        "bad\u{202E}name",
    ] {
        let mut m = base_manifest.clone();
        m.parts[0].filename = unsafe_name.to_owned();
        let bad_manifest = f.write(
            &format!(
                "bad_{}.hajimi.parts.json",
                NEXT.fetch_add(1, Ordering::Relaxed)
            ),
            &serde_json::to_vec_pretty(&m)?,
        );
        let target = f.p(&format!("target_{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        let err = join_files(
            &f,
            &bad_manifest,
            &target,
            &JoinOptions::default(),
            &mut NoCancellation,
        )
        .unwrap_err();
        assert_eq!(err.kind, FsErrorKind::InvalidPath, "{unsafe_name}");
        assert_eq!(
            err.message.key, "split_join.unsafe_part_filename",
            "{unsafe_name}"
        );
        assert!(!target.exists());
    }

    // Unsupported schema version
    let mut bad_ver = base_manifest.clone();
    bad_ver.schema_version = 2;
    let bad_ver_path = f.write(
        "v2.hajimi.parts.json",
        &serde_json::to_vec_pretty(&bad_ver)?,
    );
    let err = join_files(
        &f,
        &bad_ver_path,
        &f.p("out_v2"),
        &JoinOptions::default(),
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Unsupported);
    assert_eq!(err.message.key, "split_join.unsupported_manifest_version");

    // Unknown field rejected by deny_unknown_fields
    let mut raw: serde_json::Value = serde_json::to_value(&base_manifest)?;
    raw.as_object_mut()
        .unwrap()
        .insert("extra".into(), serde_json::json!(true));
    let extra_path = f.write("extra.hajimi.parts.json", &serde_json::to_vec_pretty(&raw)?);
    let err = join_files(
        &f,
        &extra_path,
        &f.p("out_extra"),
        &JoinOptions::default(),
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Verification);
    assert_eq!(err.message.key, "split_join.invalid_manifest");

    // Non-contiguous part indices, duplicate filenames, empty parts, unsafe original_filename
    let mut non_contig = base_manifest.clone();
    non_contig.parts[1].index = 3;
    let non_contig_path = f.write(
        "non_contig.hajimi.parts.json",
        &serde_json::to_vec_pretty(&non_contig)?,
    );
    assert_eq!(
        join_files(
            &f,
            &non_contig_path,
            &f.p("out_nc"),
            &JoinOptions::default(),
            &mut NoCancellation,
        )
        .unwrap_err()
        .message
        .key,
        "split_join.invalid_manifest"
    );

    let mut dup_names = base_manifest.clone();
    dup_names.parts[1].filename = dup_names.parts[0].filename.to_uppercase();
    let dup_path = f.write(
        "dup.hajimi.parts.json",
        &serde_json::to_vec_pretty(&dup_names)?,
    );
    assert_eq!(
        join_files(
            &f,
            &dup_path,
            &f.p("out_dup"),
            &JoinOptions::default(),
            &mut NoCancellation,
        )
        .unwrap_err()
        .kind,
        FsErrorKind::Conflict
    );

    let mut bad_orig = base_manifest.clone();
    bad_orig.original_filename = "../escape.bin".into();
    let bad_orig_path = f.write(
        "bad_orig.hajimi.parts.json",
        &serde_json::to_vec_pretty(&bad_orig)?,
    );
    assert_eq!(
        join_files(
            &f,
            &bad_orig_path,
            &f.p("out_bad_orig"),
            &JoinOptions::default(),
            &mut NoCancellation,
        )
        .unwrap_err()
        .message
        .key,
        "split_join.unsafe_part_filename"
    );

    // Non-manifest / non-part0001 input rejected
    let err = join_files(
        &f,
        &split.part_paths[1],
        &f.p("out_p2"),
        &JoinOptions::default(),
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Unsupported);
    assert_eq!(err.message.key, "split_join.invalid_input");
    f.no_temps();
    Ok(())
}

#[test]
fn delete_source_and_delete_parts_commit_guarantees_and_fault_injection() -> TestResult {
    let data = payload(10_000);

    // 1. Happy path: split delete_source = true, then join delete_parts = true
    let f = Fixture::new();
    let src = f.write("full.bin", &data);
    let parts_dir = f.dir("parts");
    let split = split_file(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: true,
        },
        &mut NoCancellation,
    )?;
    assert!(split.source_deleted);
    assert!(!src.exists());
    assert!(split.part_paths.iter().all(|p| p.exists()));
    assert!(split.manifest_path.exists());

    let restored = f.p("restored.bin");
    let joined = join_files(
        &f,
        &split.manifest_path,
        &restored,
        &JoinOptions {
            delete_parts: true,
            publish_mode: PublishMode::NoReplace,
        },
        &mut NoCancellation,
    )?;
    assert!(joined.parts_deleted);
    assert_eq!(fs::read(&restored)?, data);
    assert!(split.part_paths.iter().all(|p| !p.exists()));
    assert!(!split.manifest_path.exists());
    f.no_temps();

    // 2. Mid-publish fault injection on split (fail 2nd rename_noreplace after part 1 published):
    //    rolls back part 1, cleans remaining temps, and preserves source 100%.
    let mut f = Fixture::new();
    f.fail_publish_on_call = Some(2);
    let src = f.write("midfail.bin", &data);
    let parts_dir = f.dir("parts");
    let err = split_file(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: true,
        },
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::PermissionDenied);
    assert!(!err.committed);
    assert!(err.cleanup_failures.is_empty());
    assert_eq!(fs::read(&src)?, data);
    assert_eq!(fs::read_dir(&parts_dir)?.count(), 0);
    f.no_temps();

    // 3. Publish failure on join with delete_parts: true preserves all parts & manifest
    let mut f = Fixture::new();
    let src = f.write("joinfail.bin", &data);
    let parts_dir = f.dir("parts");
    let split = split_file(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: false,
        },
        &mut NoCancellation,
    )?;
    f.publish_error = Some(io::ErrorKind::PermissionDenied);
    let err = join_files(
        &f,
        &split.manifest_path,
        &f.p("out.bin"),
        &JoinOptions {
            delete_parts: true,
            publish_mode: PublishMode::NoReplace,
        },
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::PermissionDenied);
    assert!(!err.committed);
    assert!(!f.p("out.bin").exists());
    assert!(split.part_paths.iter().all(|p| p.exists()));
    assert!(split.manifest_path.exists());
    f.no_temps();

    // 4. Post-commit delete failure reports committed = true and keeps committed target intact
    let mut f = Fixture::new();
    let src = f.write("postdel.bin", &data);
    let parts_dir = f.dir("parts");
    let split = split_file(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: false,
        },
        &mut NoCancellation,
    )?;
    f.fail_remove_non_temp = true;
    let out = f.p("committed.bin");
    let err = join_files(
        &f,
        &split.manifest_path,
        &out,
        &JoinOptions {
            delete_parts: true,
            publish_mode: PublishMode::NoReplace,
        },
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::PermissionDenied);
    assert!(err.committed);
    assert_eq!(fs::read(&out)?, data);
    f.no_temps();
    Ok(())
}

#[test]
fn cancellation_in_place_split_and_replace_verified() -> TestResult {
    let data = payload(10_000);

    // Cancellation at CopyChunk, BeforeVerify, BeforePublish cleans temps and preserves source/parts
    for point in [
        Checkpoint::CopyChunk,
        Checkpoint::BeforeVerify,
        Checkpoint::BeforePublish,
    ] {
        let f = Fixture::new();
        let src = f.write("cancel.bin", &data);
        let parts_dir = f.dir("parts");
        let err = split_file(
            &f,
            &src,
            &parts_dir,
            &SplitOptions {
                chunk_bytes: MIN_CHUNK_BYTES,
                delete_source: true,
            },
            &mut |p, _: &Path, _: &Path| {
                if p == point {
                    Err(FsErrorKind::Cancelled)
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err();
        assert_eq!(err.kind, FsErrorKind::Cancelled);
        assert!(!err.committed);
        assert_eq!(fs::read(&src)?, data);
        assert_eq!(fs::read_dir(&parts_dir)?.count(), 0);
        f.no_temps();
    }

    // In-place split into source's own parent directory + Join with ReplaceVerified
    let f = Fixture::new();
    let src = f.write("report.pdf", &data);
    let split = split_file(
        &f,
        &src,
        &f.root,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: false,
        },
        &mut NoCancellation,
    )?;
    assert!(split.part_paths[0].ends_with("report.part0001"));

    let existing_target = f.write("rebuilt.pdf", b"old placeholder");
    let frozen = manifest(&f, &existing_target).unwrap();
    join_files(
        &f,
        &split.manifest_path,
        &existing_target,
        &JoinOptions {
            delete_parts: false,
            publish_mode: PublishMode::ReplaceVerified {
                existing: frozen,
                trash_existing: false,
            },
        },
        &mut NoCancellation,
    )?;
    assert_eq!(fs::read(&existing_target)?, data);

    // Join cancellation at every checkpoint preserves all parts & manifest and cleans temps
    for point in [
        Checkpoint::CopyChunk,
        Checkpoint::BeforeVerify,
        Checkpoint::BeforePublish,
    ] {
        let out = f.p(&format!("cancel_join_{point:?}"));
        let err = join_files(
            &f,
            &split.manifest_path,
            &out,
            &JoinOptions {
                delete_parts: true,
                publish_mode: PublishMode::NoReplace,
            },
            &mut |p, _: &Path, _: &Path| {
                if p == point {
                    Err(FsErrorKind::Cancelled)
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err();
        assert_eq!(err.kind, FsErrorKind::Cancelled);
        assert!(!err.committed);
        assert!(!out.exists());
        assert!(split.part_paths.iter().all(|p| p.exists()));
        assert!(split.manifest_path.exists());
        f.no_temps();
    }

    // BeforeVerify readback tamper caught in join_files without deleting parts
    let err = join_files(
        &f,
        &split.manifest_path,
        &f.p("tamper_join"),
        &JoinOptions {
            delete_parts: true,
            publish_mode: PublishMode::NoReplace,
        },
        &mut |p, _: &Path, temp: &Path| {
            if p == Checkpoint::BeforeVerify {
                let mut b = fs::read(temp).unwrap();
                b[0] ^= 0xff;
                fs::write(temp, b).unwrap();
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Verification);
    assert!(!err.committed);
    assert!(!f.p("tamper_join").exists());
    assert!(split.part_paths.iter().all(|p| p.exists()));
    f.no_temps();

    // Destination collision on split fails fast without modifying existing files or source
    let collide_err = split_file(
        &f,
        &src,
        &f.root,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: true,
        },
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(collide_err.kind, FsErrorKind::Conflict);
    assert!(!collide_err.committed);
    assert!(src.exists());

    // Delete manifest and join via .part0001 with delete_parts = true deletes all parts
    fs::remove_file(&split.manifest_path)?;
    let seq_target = f.p("seq_rebuilt.pdf");
    let seq_out = join_files(
        &f,
        &split.part_paths[0],
        &seq_target,
        &JoinOptions {
            delete_parts: true,
            publish_mode: PublishMode::NoReplace,
        },
        &mut NoCancellation,
    )?;
    assert!(seq_out.parts_deleted);
    assert_eq!(fs::read(&seq_target)?, data);
    assert!(split.part_paths.iter().all(|p| !p.exists()));

    // Edge filenames: no extension, dotfile, multi-dot; directory source & non-dir dest rejected
    for name in ["README", ".env", "backup.tar.gz"] {
        let sub = f.dir(&format!("sub_{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        let file = f.write(name, &data);
        let s = split_file(
            &f,
            &file,
            &sub,
            &SplitOptions {
                chunk_bytes: MIN_CHUNK_BYTES,
                delete_source: false,
            },
            &mut NoCancellation,
        )?;
        let out = f.p(&format!("rebuilt_{name}"));
        join_files(
            &f,
            &s.manifest_path,
            &out,
            &JoinOptions::default(),
            &mut NoCancellation,
        )?;
        assert_eq!(fs::read(&out)?, data);
    }

    let dir_src = f.dir("not_a_file");
    assert_eq!(
        split_file(
            &f,
            &dir_src,
            &f.root,
            &SplitOptions {
                chunk_bytes: MIN_CHUNK_BYTES,
                delete_source: false,
            },
            &mut NoCancellation,
        )
        .unwrap_err()
        .message
        .key,
        "split_join.regular_file_required"
    );
    assert_eq!(
        split_file(
            &f,
            &src,
            &seq_target,
            &SplitOptions {
                chunk_bytes: MIN_CHUNK_BYTES,
                delete_source: false,
            },
            &mut NoCancellation,
        )
        .unwrap_err()
        .message
        .key,
        "split_join.destination_dir_required"
    );
    f.no_temps();
    Ok(())
}

#[test]
fn non_ascii_extension_sibling_and_direct_input_do_not_panic() -> TestResult {
    let f = Fixture::new();
    let data = payload(6_000);
    let src = f.write("movie.bin", &data);
    let parts_dir = f.dir("parts");
    let split = split_file(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: false,
        },
        &mut NoCancellation,
    )?;
    assert_eq!(split.part_paths.len(), 2);
    // Remove manifest so discover_join_parts scans sibling files in parts_dir.
    fs::remove_file(&split.manifest_path)?;

    // Unrelated sibling whose extension is >= 8 UTF-8 bytes and non-ASCII (byte 4 splits '度').
    let non_ascii_sibling = parts_dir.join("2026.年度总结报告");
    fs::write(&non_ascii_sibling, b"unrelated report")?;

    // Manifestless join on movie.part0001 succeeds cleanly despite non-ASCII sibling.
    let discovered = discover_join_parts(&f, &split.part_paths[0])?;
    assert!(discovered.manifest_path.is_none());
    assert_eq!(discovered.part_paths, split.part_paths);
    let rebuilt = f.p("movie_rebuilt.bin");
    join_files(
        &f,
        &split.part_paths[0],
        &rebuilt,
        &JoinOptions::default(),
        &mut NoCancellation,
    )?;
    assert_eq!(fs::read(&rebuilt)?, data);

    // Direct discover_join_parts on 2026.年度总结报告 returns Err cleanly without panicking.
    let err = discover_join_parts(&f, &non_ascii_sibling).unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Unsupported);
    assert_eq!(err.message.key, "split_join.invalid_input");
    f.no_temps();
    Ok(())
}

#[test]
fn split_replace_committed_error_preserves_published_parts_and_reports_committed() -> TestResult {
    let data = payload(10_000); // 3 parts at MIN_CHUNK_BYTES (4096)

    // Case 1: part 1 publishes via noreplace, part 2's replace_verified commits on disk then
    // returns Err(committed: true) -> part 1 must NOT be rolled back and error reports committed.
    let mut f = Fixture::new();
    let src = f.write("video.bin", &data);
    let parts_dir = f.dir("parts");
    let existing_part2 = parts_dir.join("video.part0002");
    fs::write(&existing_part2, b"stale part 2")?;
    let frozen_part2 = manifest(&f, &existing_part2).unwrap();
    let existing_targets = BTreeMap::from([(existing_part2.clone(), frozen_part2)]);
    f.replace_committed_on_target = Some(existing_part2.clone());

    let err = split_file_with_existing(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: true,
        },
        &existing_targets,
        true,
        &mut NoCancellation,
    )
    .unwrap_err();
    assert!(err.committed);
    assert!(err.cleanup_failures.is_empty());
    let part1 = parts_dir.join("video.part0001");
    assert!(
        part1.exists(),
        "already-published part 1 must not be rolled back after committed replace error"
    );
    assert_eq!(fs::read(&part1)?, &data[..MIN_CHUNK_BYTES as usize]);
    assert_eq!(
        fs::read(&existing_part2)?,
        &data[MIN_CHUNK_BYTES as usize..(2 * MIN_CHUNK_BYTES as usize)]
    );
    assert!(
        src.exists(),
        "source must be preserved on partial split failure"
    );
    f.no_temps();

    // Case 2: parts 1..3 publish via noreplace, manifest replace_verified commits on disk then
    // returns Err(committed: true) -> all 3 published parts must remain intact.
    let mut f = Fixture::new();
    let src = f.write("video2.bin", &data);
    let parts_dir = f.dir("parts");
    let existing_manifest = parts_dir.join(format!("video2.bin{PARTS_MANIFEST_SUFFIX}"));
    fs::write(&existing_manifest, b"old manifest")?;
    let frozen_manifest = manifest(&f, &existing_manifest).unwrap();
    let existing_targets = BTreeMap::from([(existing_manifest.clone(), frozen_manifest)]);
    f.replace_committed_on_target = Some(existing_manifest.clone());

    let err = split_file_with_existing(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: true,
        },
        &existing_targets,
        true,
        &mut NoCancellation,
    )
    .unwrap_err();
    assert!(err.committed);
    assert!(err.cleanup_failures.is_empty());
    for idx in 1..=3 {
        assert!(
            parts_dir.join(format!("video2.part{idx:04}")).exists(),
            "part {idx} must be preserved when manifest replace commits with error"
        );
    }
    assert!(src.exists());
    f.no_temps();
    Ok(())
}

#[test]
fn sibling_manifest_symlink_dir_and_io_error_fail_closed() -> TestResult {
    let data = payload(6_000);

    // 1. Directory occupying sibling manifest path fails closed.
    let f = Fixture::new();
    let src = f.write("clip.bin", &data);
    let parts_dir = f.dir("parts");
    let split = split_file(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: false,
        },
        &mut NoCancellation,
    )?;
    fs::remove_file(&split.manifest_path)?;
    fs::create_dir(&split.manifest_path)?;
    let err = discover_join_parts(&f, &split.part_paths[0]).unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Unsupported);
    assert_eq!(err.message.key, "split_join.regular_file_required");

    // 2. Symlink/reparse point (NodeKind::Unsupported) occupying sibling manifest fails closed.
    let mut f = Fixture::new();
    let src = f.write("clip.bin", &data);
    let parts_dir = f.dir("parts");
    let split = split_file(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: false,
        },
        &mut NoCancellation,
    )?;
    f.unsupported_inspect_paths
        .push(split.manifest_path.clone());
    let err = discover_join_parts(&f, &split.part_paths[0]).unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Unsupported);
    assert_eq!(err.message.key, "split_join.regular_file_required");

    // 3. Non-NotFound I/O error (PermissionDenied) on sibling manifest fails closed.
    let mut f = Fixture::new();
    let src = f.write("clip.bin", &data);
    let parts_dir = f.dir("parts");
    let split = split_file(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: false,
        },
        &mut NoCancellation,
    )?;
    f.inspect_error_paths
        .insert(split.manifest_path.clone(), io::ErrorKind::PermissionDenied);
    let err = discover_join_parts(&f, &split.part_paths[0]).unwrap_err();
    assert_eq!(err.kind, FsErrorKind::PermissionDenied);
    Ok(())
}

#[test]
fn join_delete_parts_preserves_parts_if_target_tampered_at_before_entry_remove() -> TestResult {
    let f = Fixture::new();
    let data = payload(10_000);
    let src = f.write("archive.bin", &data);
    let parts_dir = f.dir("parts");
    let split = split_file(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: false,
        },
        &mut NoCancellation,
    )?;
    let target = f.p("joined.bin");
    let mut tampered_once = false;
    let err = join_files(
        &f,
        &split.manifest_path,
        &target,
        &JoinOptions {
            delete_parts: true,
            publish_mode: PublishMode::NoReplace,
        },
        &mut |point, _src: &Path, dst: &Path| {
            if point == Checkpoint::BeforeEntryRemove && !tampered_once {
                tampered_once = true;
                let mut bytes = fs::read(dst).unwrap();
                bytes[0] ^= 0xff;
                fs::write(dst, bytes).unwrap();
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert!(tampered_once);
    assert!(err.committed);
    assert_eq!(err.kind, FsErrorKind::SourceChanged);
    assert!(
        split.part_paths.iter().all(|p| p.exists()),
        "all source parts must be preserved when target is tampered before unlink"
    );
    assert!(
        split.manifest_path.exists(),
        "manifest must be preserved when target is tampered before unlink"
    );
    f.no_temps();
    Ok(())
}

#[test]
fn join_files_propagates_motw_from_parts_and_manifest_before_verify() -> TestResult {
    let f = Fixture::new();
    let data = payload(9_000);
    let src = f.write("bundle.bin", &data);
    let parts_dir = f.dir("parts");
    let split = split_file(
        &f,
        &src,
        &parts_dir,
        &SplitOptions {
            chunk_bytes: MIN_CHUNK_BYTES,
            delete_source: false,
        },
        &mut NoCancellation,
    )?;

    let mut motw_at_verify = 0usize;
    let target = f.p("rebuilt.bin");
    join_files(
        &f,
        &split.manifest_path,
        &target,
        &JoinOptions::default(),
        &mut |point, _: &Path, _: &Path| {
            if point == Checkpoint::BeforeVerify {
                motw_at_verify = f.motw_calls.lock().unwrap().len();
            }
            Ok(())
        },
    )?;

    let calls = f.motw_calls.lock().unwrap().clone();
    // Every part plus the manifest propagated to the staged temp before BeforeVerify.
    assert_eq!(motw_at_verify, split.part_paths.len() + 1);
    assert_eq!(calls.len(), split.part_paths.len() + 1);
    for (idx, part_path) in split.part_paths.iter().enumerate() {
        assert_eq!(&calls[idx].0, part_path);
        assert!(calls[idx]
            .1
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".hajimi-join-"));
    }
    assert_eq!(calls.last().unwrap().0, split.manifest_path);
    f.no_temps();
    Ok(())
}
