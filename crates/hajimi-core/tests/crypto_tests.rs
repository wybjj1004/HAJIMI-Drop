#![allow(clippy::unwrap_used, clippy::expect_used)]
use hajimi_core::{
    crypto::{
        decrypt_file, encrypt_file, inspect_header, CryptoHeader, DecryptOptions, EncryptOptions,
        KdfParams, PublishMode, DEFAULT_CHUNK_SIZE, DEFAULT_KDF_PARAMS, HEADER_LEN, MAGIC, TAG_LEN,
    },
    fs_ops::*,
};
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

// Deterministic single-process test adapter implementing FsPlatform with fault injection.
struct Fixture {
    root: PathBuf,
    ids: Mutex<BTreeMap<PathBuf, Vec<u8>>>,
    fail_cleanup: bool,
    fail_source_remove: bool,
    publish_error: Option<io::ErrorKind>,
    replace_committed_error: bool,
    motw_calls: Mutex<Vec<(PathBuf, PathBuf)>>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "hajimi-s5-03-crypto-{}-{}-{}",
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
            fail_source_remove: false,
            publish_error: None,
            replace_committed_error: false,
            motw_calls: Mutex::new(Vec::new()),
        }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let path = self.p(rel);
        fs::write(&path, bytes).unwrap();
        path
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
        if let Some(kind) = self.publish_error {
            return Err(FsError {
                kind: match kind {
                    io::ErrorKind::PermissionDenied => FsErrorKind::PermissionDenied,
                    io::ErrorKind::AlreadyExists => FsErrorKind::Conflict,
                    _ => FsErrorKind::Io,
                },
                committed: false,
                message: hajimi_core::LocalizedMessage::new("fs.operation_failed"),
                cleanup_failures: Vec::new(),
            });
        }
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
        if self.replace_committed_error {
            // Recreate a bystander at the old staged path: if OwnedTemps::publish_replace did not
            // disarm on committed == true, cleanup() sees a new identity and adds a CleanupFailure.
            let _ = fs::write(staged, b"bystander");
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
        assert!(path.starts_with(&self.root) && preserved.starts_with(&self.root));
        if self.fail_source_remove {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.matches(preserved, copy)?;
        self.matches(path, expected)?;
        fs::remove_file(path)
    }

    fn set_directory_modified(&self, _: &Path, _: &NodeMetadata, _: SystemTime) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn propagate_motw(&self, source: &Path, target: &Path) -> io::Result<()> {
        assert!(source.starts_with(&self.root) && target.starts_with(&self.root));
        self.motw_calls
            .lock()
            .unwrap()
            .push((source.to_owned(), target.to_owned()));
        Ok(())
    }

    fn remove_empty_dir_checked(&self, path: &Path, identity: &[u8]) -> io::Result<()> {
        assert!(path.starts_with(&self.root));
        if self.inspect(path)?.identity != identity {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::remove_dir(path)
    }
}

fn fast_encrypt_opts() -> EncryptOptions {
    EncryptOptions {
        kdf: KdfParams::fast_for_testing(),
        chunk_size: DEFAULT_CHUNK_SIZE,
        delete_source: false,
        publish_mode: PublishMode::NoReplace,
    }
}

fn deterministic_payload(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i.wrapping_mul(31).wrapping_add(17)) & 0xff) as u8)
        .collect()
}

#[test]
fn roundtrip_empty_one_byte_exact_chunk_and_multi_chunk() -> TestResult {
    let cases: &[(usize, u32, u64)] = &[
        (0, DEFAULT_CHUNK_SIZE, 1),
        (1, DEFAULT_CHUNK_SIZE, 1),
        (4_096, 4_096, 1),
        (65_536, DEFAULT_CHUNK_SIZE, 1),
        (65_537, DEFAULT_CHUNK_SIZE, 2),
        (270_000, DEFAULT_CHUNK_SIZE, 5),
    ];

    for &(size, chunk_size, expected_chunks) in cases {
        let f = Fixture::new();
        let plain = deterministic_payload(size);
        let src = f.write("plain.bin", &plain);
        let enc = f.p("plain.bin.hjenc");
        let dec = f.p("restored.bin");

        let mut opts = fast_encrypt_opts();
        opts.chunk_size = chunk_size;
        let enc_out = encrypt_file(
            &f,
            &src,
            &enc,
            b"strong-passphrase-123",
            &opts,
            &mut NoCancellation,
        )?;
        assert_eq!(enc_out.bytes_in, size as u64);
        assert_eq!(enc_out.chunks_processed, expected_chunks);
        assert!(!enc_out.source_deleted);
        assert_eq!(
            enc_out.output_sha256,
            <[u8; 32]>::from(Sha256::digest(fs::read(&enc)?))
        );

        let hdr = inspect_header(&f, &enc)?;
        assert_eq!(hdr.kdf, KdfParams::fast_for_testing());
        assert_eq!(hdr.chunk_size, chunk_size);

        let dec_out = decrypt_file(
            &f,
            &enc,
            &dec,
            b"strong-passphrase-123",
            &DecryptOptions::default(),
            &mut NoCancellation,
        )?;
        assert_eq!(dec_out.bytes_out, size as u64);
        assert_eq!(dec_out.chunks_processed, expected_chunks);
        assert!(!dec_out.source_deleted);
        assert_eq!(fs::read(&dec)?, plain);
        assert_eq!(
            dec_out.output_sha256,
            <[u8; 32]>::from(Sha256::digest(&plain))
        );
        assert_eq!(fs::read(&src)?, plain);
        f.no_temps();
    }
    Ok(())
}

#[test]
fn ciphertext_is_non_deterministic_with_distinct_salt_and_nonce() -> TestResult {
    let f = Fixture::new();
    let payload = deterministic_payload(10_000);
    let src = f.write("doc.bin", &payload);
    let enc_a = f.p("a.hjenc");
    let enc_b = f.p("b.hjenc");

    let opts = fast_encrypt_opts();
    encrypt_file(&f, &src, &enc_a, b"same-pass", &opts, &mut NoCancellation)?;
    encrypt_file(&f, &src, &enc_b, b"same-pass", &opts, &mut NoCancellation)?;

    let bytes_a = fs::read(&enc_a)?;
    let bytes_b = fs::read(&enc_b)?;
    assert_ne!(bytes_a, bytes_b);

    let hdr_a = inspect_header(&f, &enc_a)?;
    let hdr_b = inspect_header(&f, &enc_b)?;
    assert_ne!(hdr_a.salt, hdr_b.salt);
    assert_ne!(hdr_a.base_nonce, hdr_b.base_nonce);

    decrypt_file(
        &f,
        &enc_a,
        &f.p("out_a"),
        b"same-pass",
        &DecryptOptions::default(),
        &mut NoCancellation,
    )?;
    decrypt_file(
        &f,
        &enc_b,
        &f.p("out_b"),
        b"same-pass",
        &DecryptOptions::default(),
        &mut NoCancellation,
    )?;
    assert_eq!(fs::read(f.p("out_a"))?, payload);
    assert_eq!(fs::read(f.p("out_b"))?, payload);
    f.no_temps();
    Ok(())
}

#[test]
fn default_owasp_kdf_params_roundtrip() -> TestResult {
    let f = Fixture::new();
    let payload = b"owasp argon2id 64 MiB default test payload";
    let src = f.write("secret.txt", payload);
    let enc = f.p("secret.hjenc");
    let dec = f.p("secret.out");

    encrypt_file(
        &f,
        &src,
        &enc,
        b"owasp-pass",
        &EncryptOptions::default(),
        &mut NoCancellation,
    )?;
    let hdr = inspect_header(&f, &enc)?;
    assert_eq!(hdr.kdf, DEFAULT_KDF_PARAMS);
    assert_eq!(hdr.chunk_size, DEFAULT_CHUNK_SIZE);

    decrypt_file(
        &f,
        &enc,
        &dec,
        b"owasp-pass",
        &DecryptOptions::default(),
        &mut NoCancellation,
    )?;
    assert_eq!(fs::read(&dec)?, payload);
    f.no_temps();
    Ok(())
}

#[test]
fn wrong_passphrase_and_empty_passphrase_rejected_without_leaking_secret() -> TestResult {
    let f = Fixture::new();
    let src = f.write("data.bin", b"top secret material");
    let enc = f.p("data.hjenc");
    let secret = b"ultra-secret-passphrase-xyz";
    let wrong = b"wrong-passphrase-abc";

    // Empty passphrase rejected on encrypt
    let empty_err = encrypt_file(
        &f,
        &src,
        &enc,
        b"",
        &fast_encrypt_opts(),
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(empty_err.kind, FsErrorKind::Unsupported);
    assert_eq!(empty_err.message.key, "crypto.empty_passphrase");
    assert!(!empty_err.committed);
    assert!(!enc.exists());
    f.no_temps();

    encrypt_file(
        &f,
        &src,
        &enc,
        secret,
        &fast_encrypt_opts(),
        &mut NoCancellation,
    )?;
    let enc_snapshot = fs::read(&enc)?;

    // Empty passphrase rejected on decrypt
    let empty_dec = decrypt_file(
        &f,
        &enc,
        &f.p("dec_empty"),
        b"",
        &DecryptOptions::default(),
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(empty_dec.kind, FsErrorKind::Unsupported);
    assert_eq!(empty_dec.message.key, "crypto.empty_passphrase");
    f.no_temps();

    // Wrong passphrase rejected cleanly even with delete_source: true
    let wrong_err = decrypt_file(
        &f,
        &enc,
        &f.p("dec_wrong"),
        wrong,
        &DecryptOptions {
            delete_source: true,
            publish_mode: PublishMode::NoReplace,
        },
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(wrong_err.kind, FsErrorKind::Verification);
    assert_eq!(wrong_err.message.key, "crypto.authentication_failed");
    assert!(!wrong_err.committed);
    let rendered = format!("{wrong_err:?} {wrong_err}");
    assert!(!rendered.contains("ultra-secret-passphrase-xyz"));
    assert!(!rendered.contains("wrong-passphrase-abc"));
    assert!(!f.p("dec_wrong").exists());
    assert_eq!(fs::read(&enc)?, enc_snapshot);
    f.no_temps();
    Ok(())
}

#[test]
fn single_bit_tamper_in_header_length_ciphertext_and_tag_rejected() -> TestResult {
    let f = Fixture::new();
    let payload = deterministic_payload(10_000);
    let src = f.write("multi.bin", &payload);
    let enc = f.p("multi.hjenc");
    let mut opts = fast_encrypt_opts();
    opts.chunk_size = 4_096; // produces 3 chunks: 4096, 4096, 1808
    encrypt_file(&f, &src, &enc, b"pass", &opts, &mut NoCancellation)?;
    let valid = fs::read(&enc)?;

    let chunk0_len_offset = HEADER_LEN;
    let chunk0_ct_offset = HEADER_LEN + 4;
    let chunk0_tag_offset = HEADER_LEN + 4 + 4_096 + TAG_LEN - 1;
    let chunk2_tag_offset = valid.len() - 1;

    let positions: &[(usize, &str)] = &[
        (0, "crypto.invalid_header"),                            // magic byte
        (9, "crypto.authentication_failed"), // header m_cost (valid range, covered by AAD+KDF)
        (21, "crypto.authentication_failed"), // header chunk_size (valid range, covered by AAD)
        (25, "crypto.authentication_failed"), // salt byte
        (45, "crypto.authentication_failed"), // base nonce byte
        (chunk0_len_offset + 3, "crypto.authentication_failed"), // chunk length
        (chunk0_ct_offset + 10, "crypto.authentication_failed"), // chunk 0 ciphertext
        (chunk0_tag_offset, "crypto.authentication_failed"), // chunk 0 Poly1305 tag
        (chunk2_tag_offset, "crypto.authentication_failed"), // final chunk Poly1305 tag
    ];

    for &(offset, expected_key) in positions {
        let mut tampered = valid.clone();
        tampered[offset] ^= 0x01;
        let bad_path = f.write(&format!("tampered_{offset}.hjenc"), &tampered);
        let out_path = f.p(&format!("out_{offset}"));
        let err = decrypt_file(
            &f,
            &bad_path,
            &out_path,
            b"pass",
            &DecryptOptions {
                delete_source: true,
                publish_mode: PublishMode::NoReplace,
            },
            &mut NoCancellation,
        )
        .unwrap_err();
        assert_eq!(err.kind, FsErrorKind::Verification, "offset {offset}");
        assert_eq!(err.message.key, expected_key, "offset {offset}");
        assert!(!err.committed);
        assert!(!out_path.exists());
        assert_eq!(fs::read(&bad_path)?, tampered);
        f.no_temps();
    }
    Ok(())
}

#[test]
fn chunk_reorder_truncation_and_trailing_garbage_rejected() -> TestResult {
    let f = Fixture::new();
    let payload = deterministic_payload(10_000);
    let src = f.write("multi.bin", &payload);
    let enc = f.p("multi.hjenc");
    let mut opts = fast_encrypt_opts();
    opts.chunk_size = 4_096; // 3 chunks
    encrypt_file(&f, &src, &enc, b"pass", &opts, &mut NoCancellation)?;
    let valid = fs::read(&enc)?;

    // Parse the 3 chunk frames: [4-byte len][ct + tag]
    let mut frames = Vec::new();
    let mut cursor = HEADER_LEN;
    while cursor < valid.len() {
        let len = u32::from_be_bytes([
            valid[cursor],
            valid[cursor + 1],
            valid[cursor + 2],
            valid[cursor + 3],
        ]) as usize;
        let end = cursor + 4 + len;
        frames.push(&valid[cursor..end]);
        cursor = end;
    }
    assert_eq!(frames.len(), 3);

    // 1. Swapped chunk 0 and chunk 1
    let mut swapped = valid[..HEADER_LEN].to_vec();
    swapped.extend_from_slice(frames[1]);
    swapped.extend_from_slice(frames[0]);
    swapped.extend_from_slice(frames[2]);

    // 2. Truncated after chunk 0 (dropped final chunks)
    let mut truncated_after_chunk0 = valid[..HEADER_LEN].to_vec();
    truncated_after_chunk0.extend_from_slice(frames[0]);

    // 3. Truncated right after header (0 chunks)
    let header_only = valid[..HEADER_LEN].to_vec();

    // 4. Truncated mid-chunk
    let mid_chunk = valid[..valid.len() - 5].to_vec();

    // 5. Appended 1 trailing garbage byte
    let mut trailing_one = valid.clone();
    trailing_one.push(0x00);

    // 6. Appended full duplicate chunk after final chunk
    let mut trailing_chunk = valid.clone();
    trailing_chunk.extend_from_slice(frames[0]);

    for (idx, mutated) in [
        swapped,
        truncated_after_chunk0,
        header_only,
        mid_chunk,
        trailing_one,
        trailing_chunk,
    ]
    .into_iter()
    .enumerate()
    {
        let bad = f.write(&format!("attack_{idx}.hjenc"), &mutated);
        let out = f.p(&format!("attack_out_{idx}"));
        let err = decrypt_file(
            &f,
            &bad,
            &out,
            b"pass",
            &DecryptOptions::default(),
            &mut NoCancellation,
        )
        .unwrap_err();
        assert_eq!(err.kind, FsErrorKind::Verification, "attack {idx}");
        assert_eq!(
            err.message.key, "crypto.authentication_failed",
            "attack {idx}"
        );
        assert!(!err.committed);
        assert!(!out.exists());
        f.no_temps();
    }

    // Empty file container truncation and trailing byte checks
    let empty_src = f.write("empty.bin", b"");
    let empty_enc = f.p("empty.hjenc");
    encrypt_file(
        &f,
        &empty_src,
        &empty_enc,
        b"pass",
        &opts,
        &mut NoCancellation,
    )?;
    let empty_valid = fs::read(&empty_enc)?;
    assert_eq!(empty_valid.len(), HEADER_LEN + 4 + TAG_LEN);

    let mut empty_plus_one = empty_valid.clone();
    empty_plus_one.push(0xff);
    let bad_empty = f.write("empty_trailing.hjenc", &empty_plus_one);
    let err = decrypt_file(
        &f,
        &bad_empty,
        &f.p("empty_out"),
        b"pass",
        &DecryptOptions::default(),
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.message.key, "crypto.authentication_failed");
    assert!(!f.p("empty_out").exists());
    f.no_temps();
    Ok(())
}

#[test]
fn legacy_fcrt_unknown_magic_and_hostile_kdf_headers_rejected() -> TestResult {
    let f = Fixture::new();

    // Legacy .fcrt extension rejected even before inspecting payload
    let fcrt = f.write("legacy.fcrt", b"RC4 legacy ciphertext");
    let err = decrypt_file(
        &f,
        &fcrt,
        &f.p("out_fcrt"),
        b"pass",
        &DecryptOptions::default(),
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Unsupported);
    assert_eq!(err.message.key, "crypto.legacy_format_unsupported");
    assert!(!f.p("out_fcrt").exists());

    // Unknown magic and short file rejected as invalid_header
    for (name, bytes) in [
        ("short.hjenc", b"HJENC\x01short".as_slice()),
        ("v2.hjenc", &[b"HJENC\x02".as_slice(), &[0u8; 64]].concat()),
        ("random.bin", &[0x55u8; 128]),
    ] {
        let p = f.write(name, bytes);
        let err = decrypt_file(
            &f,
            &p,
            &f.p(&format!("out_{name}")),
            b"pass",
            &DecryptOptions::default(),
            &mut NoCancellation,
        )
        .unwrap_err();
        assert_eq!(err.kind, FsErrorKind::Verification, "{name}");
        assert_eq!(err.message.key, "crypto.invalid_header", "{name}");
    }

    // Hostile KDF / chunk-size headers rejected instantaneously without OOM/DoS
    let hostile_cases: &[(u32, u32, u32, u32)] = &[
        (500_000, 3, 1, 65_536),  // m_cost above 256 MiB cap
        (4, 3, 1, 65_536),        // m_cost below min
        (1_024, 0, 1, 65_536),    // t_cost = 0
        (1_024, 99, 1, 65_536),   // t_cost above cap
        (1_024, 1, 0, 65_536),    // p_cost = 0
        (1_024, 1, 16, 65_536),   // p_cost above cap
        (8, 1, 2, 65_536),        // m_cost < 8 * p_cost
        (262_144, 16, 1, 65_536), // m_cost * t_cost exceeds combined work cap (4_194_304 > 1_048_576)
        (262_144, 5, 1, 65_536),  // m_cost * t_cost just above 1_048_576
        (1_024, 1, 1, 1_024),     // chunk_size below 4 KiB
        (1_024, 1, 1, 2_000_000), // chunk_size above 1 MiB
    ];
    for (idx, &(m, t, p, chunk)) in hostile_cases.iter().enumerate() {
        let mut raw = [0u8; HEADER_LEN + 20];
        raw[0..6].copy_from_slice(MAGIC);
        raw[6..10].copy_from_slice(&m.to_be_bytes());
        raw[10..14].copy_from_slice(&t.to_be_bytes());
        raw[14..18].copy_from_slice(&p.to_be_bytes());
        raw[18..22].copy_from_slice(&chunk.to_be_bytes());
        let path = f.write(&format!("hostile_{idx}.hjenc"), &raw);
        let err = decrypt_file(
            &f,
            &path,
            &f.p(&format!("out_hostile_{idx}")),
            b"pass",
            &DecryptOptions::default(),
            &mut NoCancellation,
        )
        .unwrap_err();
        assert_eq!(err.kind, FsErrorKind::Unsupported, "hostile case {idx}");
        assert_eq!(
            err.message.key, "crypto.unsafe_header_params",
            "hostile case {idx}"
        );
        assert!(CryptoHeader::from_bytes(raw[..HEADER_LEN].try_into().unwrap()).is_err());
    }
    f.no_temps();
    Ok(())
}

#[test]
fn delete_source_only_on_commit_and_fault_injection_preserves_source() -> TestResult {
    // 1. Happy path delete_source on both encrypt and decrypt
    let f = Fixture::new();
    let payload = deterministic_payload(9_000);
    let src = f.write("orig.bin", &payload);
    let enc = f.p("orig.hjenc");
    let dec = f.p("restored.bin");

    let mut enc_opts = fast_encrypt_opts();
    enc_opts.delete_source = true;
    let out = encrypt_file(&f, &src, &enc, b"pw", &enc_opts, &mut NoCancellation)?;
    assert!(out.source_deleted);
    assert!(!src.exists());
    assert!(enc.exists());

    let out_dec = decrypt_file(
        &f,
        &enc,
        &dec,
        b"pw",
        &DecryptOptions {
            delete_source: true,
            publish_mode: PublishMode::NoReplace,
        },
        &mut NoCancellation,
    )?;
    assert!(out_dec.source_deleted);
    assert!(!enc.exists());
    assert_eq!(fs::read(&dec)?, payload);
    f.no_temps();

    // 2. Publish failure preserves source 100% and cleans owned temp
    let mut f = Fixture::new();
    f.publish_error = Some(io::ErrorKind::PermissionDenied);
    let src = f.write("keep.bin", &payload);
    let enc = f.p("keep.hjenc");
    let err = encrypt_file(&f, &src, &enc, b"pw", &enc_opts, &mut NoCancellation).unwrap_err();
    assert_eq!(err.kind, FsErrorKind::PermissionDenied);
    assert!(!err.committed);
    assert!(!enc.exists());
    assert_eq!(fs::read(&src)?, payload);
    f.no_temps();

    // 3. Staged temp tampered before readback verification catches corruption and preserves source
    let f = Fixture::new();
    let src = f.write("verify.bin", &payload);
    let enc = f.p("verify.hjenc");
    let err = encrypt_file(
        &f,
        &src,
        &enc,
        b"pw",
        &enc_opts,
        &mut |point, _: &Path, temp: &Path| {
            if point == Checkpoint::BeforeVerify {
                let mut b = fs::read(temp).unwrap();
                let last = b.len() - 1;
                b[last] ^= 0xff;
                fs::write(temp, b).unwrap();
            }
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Verification);
    assert!(!err.committed);
    assert!(!enc.exists());
    assert_eq!(fs::read(&src)?, payload);
    f.no_temps();

    // 4. Failure during source removal after publish reports committed = true and keeps target
    let mut f = Fixture::new();
    f.fail_source_remove = true;
    let src = f.write("post.bin", &payload);
    let enc = f.p("post.hjenc");
    let err = encrypt_file(&f, &src, &enc, b"pw", &enc_opts, &mut NoCancellation).unwrap_err();
    assert_eq!(err.kind, FsErrorKind::PermissionDenied);
    assert!(err.committed);
    assert!(enc.exists());
    assert_eq!(fs::read(&src)?, payload);
    f.no_temps();

    // 5. Cleanup failure reported cleanly in FsError.cleanup_failures
    let mut f = Fixture::new();
    f.fail_cleanup = true;
    let src = f.write("clean.bin", &payload);
    let err = encrypt_file(
        &f,
        &src,
        &f.p("clean.hjenc"),
        b"pw",
        &enc_opts,
        &mut |point, _: &Path, _: &Path| {
            if point == Checkpoint::BeforePublish {
                Err(FsErrorKind::Cancelled)
            } else {
                Ok(())
            }
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Cancelled);
    assert!(!err.committed);
    assert!(!err.cleanup_failures.is_empty());
    assert_eq!(fs::read(&src)?, payload);
    Ok(())
}

#[test]
fn cancellation_at_checkpoints_preserves_source_and_cleans_temp() -> TestResult {
    let payload = deterministic_payload(12_000);
    let mut enc_opts = fast_encrypt_opts();
    enc_opts.chunk_size = 4_096;
    enc_opts.delete_source = true;

    for point in [
        Checkpoint::CopyChunk,
        Checkpoint::BeforeVerify,
        Checkpoint::BeforePublish,
    ] {
        let f = Fixture::new();
        let src = f.write("src.bin", &payload);
        let enc = f.p("dst.hjenc");
        let err = encrypt_file(
            &f,
            &src,
            &enc,
            b"pw",
            &enc_opts,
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
        assert!(!enc.exists());
        assert_eq!(fs::read(&src)?, payload);
        f.no_temps();

        // Now encrypt successfully and test cancellation on decrypt
        let mut keep_opts = enc_opts.clone();
        keep_opts.delete_source = false;
        encrypt_file(&f, &src, &enc, b"pw", &keep_opts, &mut NoCancellation)?;
        let dec = f.p("dec.bin");
        let err = decrypt_file(
            &f,
            &enc,
            &dec,
            b"pw",
            &DecryptOptions {
                delete_source: true,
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
        assert!(!dec.exists());
        assert!(enc.exists());
        f.no_temps();
    }
    Ok(())
}

#[test]
fn replace_verified_overlap_and_directory_checks() -> TestResult {
    let f = Fixture::new();
    let payload = b"fresh plaintext";
    let src = f.write("src.bin", payload);

    // Source == Target rejected
    let err = encrypt_file(
        &f,
        &src,
        &src,
        b"pw",
        &fast_encrypt_opts(),
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::InvalidPath);

    // Directory source rejected
    let dir = f.p("folder");
    fs::create_dir(&dir)?;
    let err = encrypt_file(
        &f,
        &dir,
        &f.p("folder.hjenc"),
        b"pw",
        &fast_encrypt_opts(),
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Unsupported);
    assert_eq!(err.message.key, "crypto.regular_file_required");

    // ReplaceVerified replaces frozen target cleanly
    let target = f.write("existing.hjenc", b"old target");
    let frozen = manifest(&f, &target).unwrap();
    let mut replace_opts = fast_encrypt_opts();
    replace_opts.publish_mode = PublishMode::ReplaceVerified {
        existing: frozen,
        trash_existing: false,
    };
    encrypt_file(&f, &src, &target, b"pw", &replace_opts, &mut NoCancellation)?;
    let out = f.p("decrypted.bin");
    decrypt_file(
        &f,
        &target,
        &out,
        b"pw",
        &DecryptOptions::default(),
        &mut NoCancellation,
    )?;
    assert_eq!(fs::read(&out)?, payload);
    f.no_temps();
    Ok(())
}

#[test]
fn kdf_work_cap_checkpoint_before_derive_key_motw_and_committed_replace_error() -> TestResult {
    // 1. Combined Argon2id work cap boundary checks.
    assert!(KdfParams {
        m_cost_kib: 262_144,
        t_cost: 4,
        p_cost: 1,
    }
    .is_valid());
    assert!(!KdfParams {
        m_cost_kib: 262_144,
        t_cost: 5,
        p_cost: 1,
    }
    .is_valid());
    assert!(!KdfParams {
        m_cost_kib: 262_144,
        t_cost: 16,
        p_cost: 1,
    }
    .is_valid());

    // 2. Cancellation checkpoint fires BEFORE Argon2id key derivation on both encrypt and decrypt.
    let f = Fixture::new();
    let payload = b"checkpoint-before-kdf";
    let src = f.write("kdf_cancel.bin", payload);
    let enc_cancel = f.p("kdf_cancel.hjenc");
    let heavy_opts = EncryptOptions {
        kdf: KdfParams {
            m_cost_kib: 262_144,
            t_cost: 4,
            p_cost: 1,
        },
        chunk_size: DEFAULT_CHUNK_SIZE,
        delete_source: false,
        publish_mode: PublishMode::NoReplace,
    };
    let start = std::time::Instant::now();
    let err = encrypt_file(
        &f,
        &src,
        &enc_cancel,
        b"pw",
        &heavy_opts,
        &mut |point, _: &Path, _: &Path| {
            if point == Checkpoint::CopyChunk {
                Err(FsErrorKind::Cancelled)
            } else {
                Ok(())
            }
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Cancelled);
    assert!(
        start.elapsed() < std::time::Duration::from_millis(500),
        "encrypt_file must cancel before running 256 MiB x 4 Argon2id; took {:?}",
        start.elapsed()
    );

    // Crafted valid header with 256 MiB x 4 KDF: decrypt cancels before derive_key too.
    let mut heavy_header = [0u8; HEADER_LEN + 24];
    heavy_header[0..6].copy_from_slice(MAGIC);
    heavy_header[6..10].copy_from_slice(&262_144u32.to_be_bytes());
    heavy_header[10..14].copy_from_slice(&4u32.to_be_bytes());
    heavy_header[14..18].copy_from_slice(&1u32.to_be_bytes());
    heavy_header[18..22].copy_from_slice(&65_536u32.to_be_bytes());
    let heavy_enc = f.write("heavy.hjenc", &heavy_header);
    let start = std::time::Instant::now();
    let err = decrypt_file(
        &f,
        &heavy_enc,
        &f.p("heavy.out"),
        b"pw",
        &DecryptOptions::default(),
        &mut |point, _: &Path, _: &Path| {
            if point == Checkpoint::CopyChunk {
                Err(FsErrorKind::Cancelled)
            } else {
                Ok(())
            }
        },
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Cancelled);
    assert!(
        start.elapsed() < std::time::Duration::from_millis(500),
        "decrypt_file must cancel before running 256 MiB x 4 Argon2id; took {:?}",
        start.elapsed()
    );
    f.no_temps();

    // 3. decrypt_file propagates MotW from encrypted source to staged temp BEFORE BeforeVerify.
    let enc = f.p("motw.hjenc");
    encrypt_file(
        &f,
        &src,
        &enc,
        b"pw",
        &fast_encrypt_opts(),
        &mut NoCancellation,
    )?;
    let dec = f.p("motw.out");
    let mut motw_at_verify = 0usize;
    decrypt_file(
        &f,
        &enc,
        &dec,
        b"pw",
        &DecryptOptions::default(),
        &mut |point, _: &Path, _: &Path| {
            if point == Checkpoint::BeforeVerify {
                motw_at_verify = f.motw_calls.lock().unwrap().len();
            }
            Ok(())
        },
    )?;
    assert_eq!(motw_at_verify, 1);
    let calls = f.motw_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, enc);
    assert!(calls[0]
        .1
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with(".hajimi-crypto-"));
    f.no_temps();

    // 4. replace_verified returning Err(committed: true) disarms temp and reports committed == true.
    let mut f = Fixture::new();
    let src = f.write("rep.bin", payload);
    let enc = f.p("rep.hjenc");
    encrypt_file(
        &f,
        &src,
        &enc,
        b"pw",
        &fast_encrypt_opts(),
        &mut NoCancellation,
    )?;
    let existing = f.write("existing.out", b"old content");
    let frozen = manifest(&f, &existing).unwrap();
    f.replace_committed_error = true;
    let err = decrypt_file(
        &f,
        &enc,
        &existing,
        b"pw",
        &DecryptOptions {
            delete_source: true,
            publish_mode: PublishMode::ReplaceVerified {
                existing: frozen,
                trash_existing: true,
            },
        },
        &mut NoCancellation,
    )
    .unwrap_err();
    assert!(err.committed);
    assert!(err.cleanup_failures.is_empty());
    assert_eq!(fs::read(&existing)?, payload);
    assert!(enc.exists());
    let bystanders: Vec<_> = fs::read_dir(&f.root)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".hajimi-crypto-")
        })
        .collect();
    assert_eq!(bystanders.len(), 1);
    assert_eq!(fs::read(&bystanders[0])?, b"bystander");
    fs::remove_file(&bystanders[0])?;
    f.no_temps();
    Ok(())
}
