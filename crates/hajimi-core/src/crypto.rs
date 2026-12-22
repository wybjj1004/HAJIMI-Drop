//! Modern streaming AEAD file encryption & decryption (`XChaCha20-Poly1305` + `Argon2id`)
//! routed strictly through `FsPlatform`. Legacy `.fcrt` / RC4 formats are explicitly rejected.
use crate::{
    fs_ops::{
        error as fs_error, io_kind, manifest_with_control, Checkpoint, CleanupFailure, Entry,
        FsError, FsErrorKind, FsPlatform, Manifest, NodeKind, NodeMetadata, OperationControl,
    },
    LocalizedMessage,
};
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
    aead::{AeadInPlace, KeyInit},
    Key, XChaCha20Poly1305, XNonce,
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use zeroize::{Zeroize, Zeroizing};

/// Container magic + format version (`HJENC\x01`, 6 bytes).
pub const MAGIC: &[u8; 6] = b"HJENC\x01";
/// Fixed binary container header length in bytes.
pub const HEADER_LEN: usize = 62;
/// CSPRNG salt length in bytes.
pub const SALT_LEN: usize = 16;
/// XChaCha20-Poly1305 nonce length in bytes.
pub const NONCE_LEN: usize = 24;
/// Poly1305 authentication tag length in bytes.
pub const TAG_LEN: usize = 16;
/// Default plaintext chunk size (64 KiB).
pub const DEFAULT_CHUNK_SIZE: u32 = 65_536;
/// Minimum allowed plaintext chunk size (4 KiB).
pub const MIN_CHUNK_SIZE: u32 = 4_096;
/// Maximum allowed plaintext chunk size (1 MiB).
pub const MAX_CHUNK_SIZE: u32 = 1_048_576;

/// Safe Argon2id KDF parameter bounds enforced on both encryption and decryption.
pub const MIN_M_COST_KIB: u32 = 8;
pub const MAX_M_COST_KIB: u32 = 262_144; // 256 MiB upper bound to prevent crafted-header OOM/DoS
pub const MIN_T_COST: u32 = 1;
pub const MAX_T_COST: u32 = 16;
pub const MIN_P_COST: u32 = 1;
pub const MAX_P_COST: u32 = 8;
/// Combined Argon2id work cap (`m_cost_kib * t_cost`, equivalent to 256 MiB x 4 passes).
pub const MAX_KDF_WORK_PRODUCT: u64 = 1_048_576;

/// Argon2id key derivation parameters embedded in the self-describing container header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KdfParams {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

/// OWASP-recommended Argon2id defaults (64 MiB memory, 3 iterations, 1 lane).
pub const DEFAULT_KDF_PARAMS: KdfParams = KdfParams {
    m_cost_kib: 65_536,
    t_cost: 3,
    p_cost: 1,
};

/// Fast Argon2id preset intended exclusively for automated unit/integration tests.
pub const FAST_TEST_KDF_PARAMS: KdfParams = KdfParams {
    m_cost_kib: 1_024,
    t_cost: 1,
    p_cost: 1,
};

impl Default for KdfParams {
    fn default() -> Self {
        DEFAULT_KDF_PARAMS
    }
}

impl KdfParams {
    /// Returns a fast Argon2id parameter preset for test suites.
    pub const fn fast_for_testing() -> Self {
        FAST_TEST_KDF_PARAMS
    }

    /// Validates that parameters are within safe bounds, respect the combined work cap,
    /// and satisfy Argon2's `m >= 8*p` rule.
    pub const fn is_valid(&self) -> bool {
        self.m_cost_kib >= MIN_M_COST_KIB
            && self.m_cost_kib <= MAX_M_COST_KIB
            && self.t_cost >= MIN_T_COST
            && self.t_cost <= MAX_T_COST
            && self.p_cost >= MIN_P_COST
            && self.p_cost <= MAX_P_COST
            && (self.m_cost_kib as u64) * (self.t_cost as u64) <= MAX_KDF_WORK_PRODUCT
            && self.m_cost_kib >= self.p_cost.saturating_mul(8)
    }
}

/// Self-describing 62-byte binary header for `HJENC\x01` files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CryptoHeader {
    pub kdf: KdfParams,
    pub chunk_size: u32,
    pub salt: [u8; SALT_LEN],
    pub base_nonce: [u8; NONCE_LEN],
}

impl CryptoHeader {
    /// Serializes the header into its canonical 62-byte big-endian representation.
    pub fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        out[0..6].copy_from_slice(MAGIC);
        out[6..10].copy_from_slice(&self.kdf.m_cost_kib.to_be_bytes());
        out[10..14].copy_from_slice(&self.kdf.t_cost.to_be_bytes());
        out[14..18].copy_from_slice(&self.kdf.p_cost.to_be_bytes());
        out[18..22].copy_from_slice(&self.chunk_size.to_be_bytes());
        out[22..38].copy_from_slice(&self.salt);
        out[38..62].copy_from_slice(&self.base_nonce);
        out
    }

    /// Parses and validates a 62-byte container header, enforcing magic and safe KDF/chunk bounds.
    pub fn from_bytes(bytes: &[u8; HEADER_LEN]) -> Result<Self, FsError> {
        if &bytes[0..6] != MAGIC {
            return Err(custom_error(
                FsErrorKind::Verification,
                "crypto.invalid_header",
                false,
            ));
        }
        let kdf = KdfParams {
            m_cost_kib: u32::from_be_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]),
            t_cost: u32::from_be_bytes([bytes[10], bytes[11], bytes[12], bytes[13]]),
            p_cost: u32::from_be_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]),
        };
        let chunk_size = u32::from_be_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
        if !kdf.is_valid() || !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&chunk_size) {
            return Err(custom_error(
                FsErrorKind::Unsupported,
                "crypto.unsafe_header_params",
                false,
            ));
        }
        let mut salt = [0u8; SALT_LEN];
        salt.copy_from_slice(&bytes[22..38]);
        let mut base_nonce = [0u8; NONCE_LEN];
        base_nonce.copy_from_slice(&bytes[38..62]);
        Ok(Self {
            kdf,
            chunk_size,
            salt,
            base_nonce,
        })
    }
}

/// Target publication strategy shared by atomic file producers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishMode {
    /// Publish strictly without replacing an existing file (`rename_noreplace`).
    NoReplace,
    /// Replace an explicitly frozen existing target manifest (`replace_verified`).
    ReplaceVerified {
        existing: Manifest,
        trash_existing: bool,
    },
}

/// Options controlling `encrypt_file`. Never stores passphrases or keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptOptions {
    pub kdf: KdfParams,
    pub chunk_size: u32,
    pub delete_source: bool,
    pub publish_mode: PublishMode,
}

impl Default for EncryptOptions {
    fn default() -> Self {
        Self {
            kdf: DEFAULT_KDF_PARAMS,
            chunk_size: DEFAULT_CHUNK_SIZE,
            delete_source: false,
            publish_mode: PublishMode::NoReplace,
        }
    }
}

/// Options controlling `decrypt_file`. Never stores passphrases or keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecryptOptions {
    pub delete_source: bool,
    pub publish_mode: PublishMode,
}

impl Default for DecryptOptions {
    fn default() -> Self {
        Self {
            delete_source: false,
            publish_mode: PublishMode::NoReplace,
        }
    }
}

/// Verified non-sensitive summary returned after encryption or decryption completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CryptoOutcome {
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub chunks_processed: u64,
    pub output_sha256: [u8; 32],
    pub source_deleted: bool,
}

#[derive(Debug)]
enum Failure {
    Fs(FsErrorKind),
    Custom(FsErrorKind, &'static str),
    Direct(FsError),
}

impl From<FsErrorKind> for Failure {
    fn from(kind: FsErrorKind) -> Self {
        Self::Fs(kind)
    }
}

impl From<FsError> for Failure {
    fn from(err: FsError) -> Self {
        Self::Direct(err)
    }
}

pub(crate) fn custom_error(kind: FsErrorKind, key: &'static str, committed: bool) -> FsError {
    FsError {
        kind,
        committed,
        message: LocalizedMessage::new(key),
        cleanup_failures: Vec::new(),
    }
}

fn finalize_failure(
    failure: Failure,
    committed: bool,
    cleanup_failures: Vec<CleanupFailure>,
) -> FsError {
    let mut err = match failure {
        Failure::Fs(kind) => fs_error(kind, committed),
        Failure::Custom(kind, key) => custom_error(kind, key, committed),
        Failure::Direct(mut direct) => {
            direct.committed |= committed;
            direct
        }
    };
    err.cleanup_failures.extend(cleanup_failures);
    err
}

/// Identity-bound guard for exclusively created temporary files that supports per-file
/// atomic publication (`rename_noreplace` / `replace_verified`) and safe LIFO cleanup.
pub(crate) struct OwnedTemps<'a> {
    platform: &'a dyn FsPlatform,
    entries: Vec<(PathBuf, NodeMetadata)>,
}

impl<'a> OwnedTemps<'a> {
    pub(crate) fn new(platform: &'a dyn FsPlatform) -> Self {
        Self {
            platform,
            entries: Vec::new(),
        }
    }

    pub(crate) fn create_file(
        &mut self,
        path: &Path,
    ) -> io::Result<(crate::fs_ops::BoundFile, NodeMetadata)> {
        let (file, metadata) = self.platform.create_file(path)?;
        self.entries.push((path.to_owned(), metadata.clone()));
        Ok((file, metadata))
    }

    pub(crate) fn owns_identity(&self, path: &Path, identity: &[u8]) -> bool {
        self.entries
            .iter()
            .any(|(p, m)| p == path && m.kind == NodeKind::File && m.identity == identity)
    }

    fn verify_single_file_manifest(&self, temp: &Path, expected: &Manifest) -> io::Result<()> {
        if expected.entries.len() != 1 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let Some(entry) = expected.entries.get(Path::new("")) else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        if entry.metadata.kind != NodeKind::File
            || entry.sha256.is_none()
            || !self.owns_identity(temp, &entry.metadata.identity)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    fn disarm(&mut self, temp: &Path) {
        if let Some(pos) = self.entries.iter().position(|(p, _)| p == temp) {
            self.entries.remove(pos);
        }
    }

    pub(crate) fn publish_noreplace(
        &mut self,
        temp: &Path,
        target: &Path,
        expected: &Manifest,
    ) -> io::Result<()> {
        self.verify_single_file_manifest(temp, expected)?;
        self.platform.rename_noreplace(temp, target, expected)?;
        self.disarm(temp);
        Ok(())
    }

    pub(crate) fn publish_replace(
        &mut self,
        temp: &Path,
        target: &Path,
        expected: &Manifest,
        existing: &Manifest,
        trash_existing: bool,
    ) -> Result<(), FsError> {
        self.verify_single_file_manifest(temp, expected)
            .map_err(|e| fs_error(io_kind(e), false))?;
        match self
            .platform
            .replace_verified(temp, target, expected, existing, trash_existing)
        {
            Ok(()) => {
                self.disarm(temp);
                Ok(())
            }
            Err(err) => {
                if err.committed {
                    self.disarm(temp);
                }
                Err(err)
            }
        }
    }

    pub(crate) fn cleanup(&mut self) -> Vec<CleanupFailure> {
        let mut failures = Vec::new();
        let mut entries = std::mem::take(&mut self.entries);
        while let Some((path, owned)) = entries.pop() {
            let result = (|| {
                let current = match self.platform.inspect(&path) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                    other => other?,
                };
                if current.identity != owned.identity || current.kind != NodeKind::File {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                self.platform.remove_file_checked(
                    &path,
                    &Entry {
                        metadata: current,
                        sha256: None,
                    },
                )
            })();
            if let Err(err) = result {
                failures.push(CleanupFailure {
                    path,
                    kind: io_kind(err),
                });
            }
        }
        failures
    }
}

impl Drop for OwnedTemps<'_> {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

pub(crate) fn read_up_to<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0usize;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(total)
}

pub(crate) fn validate_absolute_file_path(
    platform: &dyn FsPlatform,
    path: &Path,
) -> Result<(), FsErrorKind> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
        || path.file_name().is_none()
    {
        return Err(FsErrorKind::InvalidPath);
    }
    for ancestor in path.ancestors().skip(1) {
        let meta = platform.inspect(ancestor).map_err(io_kind)?;
        if meta.identity.is_empty() || meta.kind == NodeKind::Unsupported {
            return Err(FsErrorKind::Unsupported);
        }
        if meta.kind != NodeKind::Directory {
            return Err(FsErrorKind::InvalidPath);
        }
    }
    Ok(())
}

pub(crate) fn paths_overlap(a: &Path, b: &Path) -> bool {
    let a_low = a.to_string_lossy().to_lowercase();
    let b_low = b.to_string_lossy().to_lowercase();
    a == b
        || b.starts_with(a)
        || a.starts_with(b)
        || a_low == b_low
        || b_low.starts_with(&(a_low.clone() + "/"))
        || b_low.starts_with(&(a_low.clone() + "\\"))
        || a_low.starts_with(&(b_low.clone() + "/"))
        || a_low.starts_with(&(b_low + "\\"))
}

pub(crate) fn validate_target_availability(
    platform: &dyn FsPlatform,
    target: &Path,
    publish_mode: &PublishMode,
    forbidden_identities: &[&[u8]],
    control: &mut dyn OperationControl,
) -> Result<(), FsErrorKind> {
    for ancestor in target.ancestors().skip(1) {
        let meta = platform.inspect(ancestor).map_err(io_kind)?;
        if forbidden_identities.contains(&meta.identity.as_slice()) {
            return Err(FsErrorKind::InvalidPath);
        }
    }
    match publish_mode {
        PublishMode::NoReplace => match platform.inspect(target) {
            Ok(_) => Err(FsErrorKind::Conflict),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_kind(e)),
        },
        PublishMode::ReplaceVerified { existing, .. } => {
            let Some(root) = existing.entries.get(Path::new("")) else {
                return Err(FsErrorKind::Verification);
            };
            if root.metadata.identity.is_empty()
                || forbidden_identities.contains(&root.metadata.identity.as_slice())
            {
                return Err(FsErrorKind::InvalidPath);
            }
            match manifest_with_control(platform, target, control) {
                Ok(actual) if actual == *existing => Ok(()),
                Err(FsErrorKind::Cancelled) => Err(FsErrorKind::Cancelled),
                _ => Err(FsErrorKind::Conflict),
            }
        }
    }
}

pub(crate) fn hash_file_entry(
    platform: &dyn FsPlatform,
    path: &Path,
    control: &mut dyn OperationControl,
) -> Result<Entry, FsErrorKind> {
    let metadata = platform.inspect(path).map_err(io_kind)?;
    if metadata.identity.is_empty() || metadata.kind != NodeKind::File {
        return Err(FsErrorKind::Unsupported);
    }
    let mut reader = platform.open_read(path, &metadata).map_err(io_kind)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65_536];
    let mut total = 0u64;
    loop {
        control.checkpoint(Checkpoint::ManifestChunk, path, path)?;
        let n = reader.read(&mut buf).map_err(io_kind)?;
        if n == 0 {
            break;
        }
        total = total
            .checked_add(n as u64)
            .filter(|v| *v <= metadata.size)
            .ok_or(FsErrorKind::Verification)?;
        hasher.update(&buf[..n]);
    }
    drop(reader);
    if total != metadata.size {
        return Err(FsErrorKind::Verification);
    }
    if platform.inspect(path).map_err(io_kind)? != metadata {
        return Err(FsErrorKind::SourceChanged);
    }
    Ok(Entry {
        metadata,
        sha256: Some(hasher.finalize().into()),
    })
}

pub(crate) fn verify_file_unchanged(
    platform: &dyn FsPlatform,
    path: &Path,
    expected: &Entry,
    control: &mut dyn OperationControl,
) -> Result<(), FsErrorKind> {
    let actual = hash_file_entry(platform, path, control).map_err(|k| {
        if matches!(k, FsErrorKind::Unsupported | FsErrorKind::Cancelled) {
            k
        } else {
            FsErrorKind::SourceChanged
        }
    })?;
    if actual != *expected {
        return Err(FsErrorKind::SourceChanged);
    }
    Ok(())
}

pub(crate) fn single_file_manifest(entry: Entry) -> Manifest {
    Manifest {
        entries: BTreeMap::from([(PathBuf::new(), entry)]),
    }
}

fn temp_crypto_path(target: &Path) -> Result<PathBuf, FsErrorKind> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = target.parent().ok_or(FsErrorKind::InvalidPath)?;
    Ok(parent.join(format!(
        ".hajimi-crypto-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )))
}

fn has_legacy_fcrt_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("fcrt"))
}

fn derive_key(passphrase: &[u8], header: &CryptoHeader) -> Result<Zeroizing<[u8; 32]>, Failure> {
    let params = Params::new(
        header.kdf.m_cost_kib,
        header.kdf.t_cost,
        header.kdf.p_cost,
        Some(32),
    )
    .map_err(|_| Failure::Custom(FsErrorKind::Unsupported, "crypto.unsafe_header_params"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(passphrase, &header.salt, key.as_mut())
        .map_err(|_| Failure::Custom(FsErrorKind::Verification, "crypto.kdf_failed"))?;
    Ok(key)
}

fn derive_chunk_nonce(
    base_nonce: &[u8; NONCE_LEN],
    chunk_index: u64,
) -> Result<[u8; NONCE_LEN], Failure> {
    if chunk_index == u64::MAX {
        return Err(Failure::Custom(
            FsErrorKind::Unsupported,
            "crypto.chunk_limit_exceeded",
        ));
    }
    let mut nonce = *base_nonce;
    let counter = chunk_index.to_be_bytes();
    for (dst, src) in nonce[16..24].iter_mut().zip(counter.iter()) {
        *dst ^= *src;
    }
    Ok(nonce)
}

fn build_aad(
    header_bytes: &[u8; HEADER_LEN],
    chunk_index: u64,
    is_final: bool,
) -> [u8; HEADER_LEN + 9] {
    let mut aad = [0u8; HEADER_LEN + 9];
    aad[..HEADER_LEN].copy_from_slice(header_bytes);
    aad[HEADER_LEN..HEADER_LEN + 8].copy_from_slice(&chunk_index.to_be_bytes());
    aad[HEADER_LEN + 8] = u8::from(is_final);
    aad
}

fn inspect_regular_source(
    platform: &dyn FsPlatform,
    source: &Path,
) -> Result<NodeMetadata, Failure> {
    let meta = platform.inspect(source).map_err(io_kind)?;
    if meta.identity.is_empty() {
        return Err(FsErrorKind::Unsupported.into());
    }
    if meta.kind != NodeKind::File {
        return Err(Failure::Custom(
            FsErrorKind::Unsupported,
            "crypto.regular_file_required",
        ));
    }
    Ok(meta)
}

/// Reads and validates the 62-byte `HJENC\x01` container header without deriving any key.
/// Explicitly rejects legacy `.fcrt` files, unknown magic, and out-of-bounds KDF parameters.
pub fn inspect_header(platform: &dyn FsPlatform, source: &Path) -> Result<CryptoHeader, FsError> {
    if has_legacy_fcrt_extension(source) {
        return Err(custom_error(
            FsErrorKind::Unsupported,
            "crypto.legacy_format_unsupported",
            false,
        ));
    }
    validate_absolute_file_path(platform, source).map_err(|k| fs_error(k, false))?;
    let meta = inspect_regular_source(platform, source)
        .map_err(|f| finalize_failure(f, false, Vec::new()))?;
    let mut reader = platform
        .open_read(source, &meta)
        .map_err(|e| fs_error(io_kind(e), false))?;
    let mut raw = [0u8; HEADER_LEN];
    let n = read_up_to(&mut reader, &mut raw).map_err(|e| fs_error(io_kind(e), false))?;
    if n < HEADER_LEN {
        return Err(custom_error(
            FsErrorKind::Verification,
            "crypto.invalid_header",
            false,
        ));
    }
    CryptoHeader::from_bytes(&raw)
}

/// Encrypts a regular file using chunked `XChaCha20-Poly1305` with an `Argon2id`-derived key.
///
/// Streams into an owned temporary file in `target.parent()`, flushes and `sync_all`s,
/// reads back and AEAD-verifies the staged container against the source SHA-256, and
/// atomically publishes the result. When `options.delete_source` is `true`, the source is
/// unlinked via `FsPlatform::remove_source_file_checked` only after verified target commit.
pub fn encrypt_file(
    platform: &dyn FsPlatform,
    source: &Path,
    target: &Path,
    passphrase: &[u8],
    options: &EncryptOptions,
    control: &mut dyn OperationControl,
) -> Result<CryptoOutcome, FsError> {
    let mut owned = OwnedTemps::new(platform);
    let mut committed = false;

    let result = (|| -> Result<CryptoOutcome, Failure> {
        if passphrase.is_empty() {
            return Err(Failure::Custom(
                FsErrorKind::Unsupported,
                "crypto.empty_passphrase",
            ));
        }
        if !options.kdf.is_valid()
            || !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&options.chunk_size)
        {
            return Err(Failure::Custom(
                FsErrorKind::Unsupported,
                "crypto.invalid_params",
            ));
        }

        validate_absolute_file_path(platform, source)?;
        validate_absolute_file_path(platform, target)?;
        if paths_overlap(source, target) {
            return Err(FsErrorKind::InvalidPath.into());
        }
        let source_meta = inspect_regular_source(platform, source)?;
        validate_target_availability(
            platform,
            target,
            &options.publish_mode,
            &[source_meta.identity.as_slice()],
            control,
        )?;

        let mut salt = [0u8; SALT_LEN];
        let mut base_nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut salt)
            .map_err(|_| Failure::Custom(FsErrorKind::Io, "crypto.rng_failed"))?;
        getrandom::fill(&mut base_nonce)
            .map_err(|_| Failure::Custom(FsErrorKind::Io, "crypto.rng_failed"))?;

        let header = CryptoHeader {
            kdf: options.kdf,
            chunk_size: options.chunk_size,
            salt,
            base_nonce,
        };
        let header_bytes = header.to_bytes();
        control.checkpoint(Checkpoint::CopyChunk, source, target)?;
        let key = derive_key(passphrase, &header)?;
        let cipher = XChaCha20Poly1305::new(Key::from_slice(key.as_ref()));

        let mut input = platform.open_read(source, &source_meta).map_err(io_kind)?;
        let temp = temp_crypto_path(target)?;
        let (mut output, owned_meta) = owned.create_file(&temp).map_err(io_kind)?;

        let mut source_hasher = Sha256::new();
        let mut out_hasher = Sha256::new();
        let mut bytes_in = 0u64;
        let mut bytes_out = 0u64;
        let mut chunks_processed = 0u64;

        output.write_all(&header_bytes).map_err(io_kind)?;
        out_hasher.update(header_bytes);
        bytes_out += HEADER_LEN as u64;

        let chunk_size = header.chunk_size as usize;
        // Lookahead of 1 byte tells us cleanly whether the current chunk is final, including
        // empty files (which still emit one authenticated 0-byte final chunk) and exact multiples.
        let mut plain_window = Zeroizing::new(vec![0u8; chunk_size + 1]);
        let mut work_buf = Zeroizing::new(Vec::with_capacity(chunk_size + TAG_LEN));
        let mut buffered = read_up_to(&mut input, &mut plain_window).map_err(io_kind)?;
        let mut chunk_index = 0u64;

        loop {
            control.checkpoint(Checkpoint::CopyChunk, source, &temp)?;
            let is_final = buffered <= chunk_size;
            let take_len = if is_final { buffered } else { chunk_size };

            bytes_in = bytes_in
                .checked_add(take_len as u64)
                .filter(|v| *v <= source_meta.size)
                .ok_or(FsErrorKind::SourceChanged)?;
            source_hasher.update(&plain_window[..take_len]);

            let nonce = derive_chunk_nonce(&header.base_nonce, chunk_index)?;
            let aad = build_aad(&header_bytes, chunk_index, is_final);
            work_buf.clear();
            work_buf.extend_from_slice(&plain_window[..take_len]);
            cipher
                .encrypt_in_place(XNonce::from_slice(&nonce), &aad, &mut *work_buf)
                .map_err(|_| {
                    Failure::Custom(FsErrorKind::Verification, "crypto.authentication_failed")
                })?;

            let ct_len = u32::try_from(work_buf.len())
                .map_err(|_| Failure::Custom(FsErrorKind::Unsupported, "crypto.invalid_params"))?;
            let ct_len_bytes = ct_len.to_be_bytes();
            output.write_all(&ct_len_bytes).map_err(io_kind)?;
            output.write_all(&work_buf).map_err(io_kind)?;
            out_hasher.update(ct_len_bytes);
            out_hasher.update(&work_buf[..]);
            bytes_out = bytes_out
                .checked_add(4 + work_buf.len() as u64)
                .ok_or(FsErrorKind::Unsupported)?;
            chunks_processed += 1;

            if is_final {
                break;
            }
            let carry = plain_window[chunk_size];
            plain_window.as_mut_slice().zeroize();
            plain_window[0] = carry;
            let more = read_up_to(&mut input, &mut plain_window[1..]).map_err(io_kind)?;
            buffered = 1 + more;
            chunk_index = chunk_index.checked_add(1).ok_or(Failure::Custom(
                FsErrorKind::Unsupported,
                "crypto.chunk_limit_exceeded",
            ))?;
        }
        plain_window.as_mut_slice().zeroize();
        work_buf.as_mut_slice().zeroize();
        drop(input);

        if bytes_in != source_meta.size || platform.inspect(source).map_err(io_kind)? != source_meta
        {
            return Err(FsErrorKind::SourceChanged.into());
        }

        output.flush().map_err(io_kind)?;
        output.sync_all().map_err(io_kind)?;
        drop(output);

        let source_sha256: [u8; 32] = source_hasher.finalize().into();
        let expected_out_sha256: [u8; 32] = out_hasher.finalize().into();
        let source_entry = Entry {
            metadata: source_meta,
            sha256: Some(source_sha256),
        };

        control.checkpoint(Checkpoint::BeforeVerify, source, &temp)?;
        let staged_entry = verify_staged_encrypted(
            platform,
            &temp,
            &owned_meta.identity,
            &header,
            &header_bytes,
            &cipher,
            bytes_out,
            chunks_processed,
            expected_out_sha256,
            source_sha256,
            control,
        )?;

        control.checkpoint(Checkpoint::BeforePublish, source, &temp)?;
        verify_file_unchanged(platform, source, &source_entry, control)?;

        let staged_manifest = single_file_manifest(staged_entry.clone());
        match &options.publish_mode {
            PublishMode::NoReplace => {
                owned
                    .publish_noreplace(&temp, target, &staged_manifest)
                    .map_err(io_kind)?;
            }
            PublishMode::ReplaceVerified {
                existing,
                trash_existing,
            } => {
                owned.publish_replace(
                    &temp,
                    target,
                    &staged_manifest,
                    existing,
                    *trash_existing,
                )?;
            }
        }
        committed = true;

        let mut source_deleted = false;
        if options.delete_source {
            control.checkpoint(Checkpoint::BeforeSourceRemove, source, target)?;
            platform
                .remove_source_file_checked(source, &source_entry, target, &staged_entry)
                .map_err(io_kind)?;
            source_deleted = true;
        }

        Ok(CryptoOutcome {
            bytes_in,
            bytes_out,
            chunks_processed,
            output_sha256: expected_out_sha256,
            source_deleted,
        })
    })();

    result.map_err(|failure| finalize_failure(failure, committed, owned.cleanup()))
}

#[allow(clippy::too_many_arguments)]
fn verify_staged_encrypted(
    platform: &dyn FsPlatform,
    temp: &Path,
    expected_identity: &[u8],
    header: &CryptoHeader,
    expected_header_bytes: &[u8; HEADER_LEN],
    cipher: &XChaCha20Poly1305,
    expected_bytes_out: u64,
    expected_chunks: u64,
    expected_out_sha256: [u8; 32],
    expected_plain_sha256: [u8; 32],
    control: &mut dyn OperationControl,
) -> Result<Entry, Failure> {
    let staged_meta = platform.inspect(temp).map_err(io_kind)?;
    if staged_meta.kind != NodeKind::File
        || staged_meta.identity != expected_identity
        || staged_meta.size != expected_bytes_out
    {
        return Err(FsErrorKind::Verification.into());
    }

    let mut reader = platform.open_read(temp, &staged_meta).map_err(io_kind)?;
    let mut raw_header = [0u8; HEADER_LEN];
    if read_up_to(&mut reader, &mut raw_header).map_err(io_kind)? != HEADER_LEN
        || raw_header != *expected_header_bytes
    {
        return Err(FsErrorKind::Verification.into());
    }

    let mut raw_hasher = Sha256::new();
    let mut plain_hasher = Sha256::new();
    raw_hasher.update(raw_header);

    let chunk_size = header.chunk_size as usize;
    let max_ct_len = chunk_size + TAG_LEN;
    let mut buf = Zeroizing::new(Vec::with_capacity(max_ct_len));
    let mut len_buf = [0u8; 4];
    let mut len_read = read_up_to(&mut reader, &mut len_buf).map_err(io_kind)?;
    if len_read == 0 {
        return Err(FsErrorKind::Verification.into());
    }

    let mut chunk_index = 0u64;
    let mut chunks_seen = 0u64;
    loop {
        control.checkpoint(Checkpoint::ManifestChunk, temp, temp)?;
        if len_read != 4 {
            return Err(FsErrorKind::Verification.into());
        }
        raw_hasher.update(len_buf);
        let ct_len = u32::from_be_bytes(len_buf) as usize;
        if !(TAG_LEN..=max_ct_len).contains(&ct_len) {
            return Err(FsErrorKind::Verification.into());
        }

        buf.resize(ct_len, 0);
        if read_up_to(&mut reader, &mut buf).map_err(io_kind)? != ct_len {
            return Err(FsErrorKind::Verification.into());
        }
        raw_hasher.update(&buf[..]);

        let mut next_len_buf = [0u8; 4];
        let next_len_read = read_up_to(&mut reader, &mut next_len_buf).map_err(io_kind)?;
        let is_final = next_len_read == 0;

        let nonce = derive_chunk_nonce(&header.base_nonce, chunk_index)?;
        let aad = build_aad(&raw_header, chunk_index, is_final);
        cipher
            .decrypt_in_place(XNonce::from_slice(&nonce), &aad, &mut *buf)
            .map_err(|_| FsErrorKind::Verification)?;
        plain_hasher.update(&buf[..]);
        buf.as_mut_slice().zeroize();
        chunks_seen += 1;

        if is_final {
            break;
        }
        chunk_index = chunk_index
            .checked_add(1)
            .ok_or(FsErrorKind::Verification)?;
        len_buf = next_len_buf;
        len_read = next_len_read;
    }
    drop(reader);

    let actual_out_sha256: [u8; 32] = raw_hasher.finalize().into();
    let actual_plain_sha256: [u8; 32] = plain_hasher.finalize().into();
    if chunks_seen != expected_chunks
        || actual_out_sha256 != expected_out_sha256
        || actual_plain_sha256 != expected_plain_sha256
        || platform.inspect(temp).map_err(io_kind)? != staged_meta
    {
        return Err(FsErrorKind::Verification.into());
    }

    Ok(Entry {
        metadata: staged_meta,
        sha256: Some(actual_out_sha256),
    })
}

/// Decrypts an `HJENC\x01` file encrypted by `encrypt_file`.
///
/// Explicitly rejects empty passphrases, legacy `.fcrt` files, unknown magic, out-of-bounds
/// header parameters, wrong passphrases, chunk tampering/reordering, truncation, and trailing
/// appended bytes. Cleans up owned temp files and preserves the source on any failure.
pub fn decrypt_file(
    platform: &dyn FsPlatform,
    source: &Path,
    target: &Path,
    passphrase: &[u8],
    options: &DecryptOptions,
    control: &mut dyn OperationControl,
) -> Result<CryptoOutcome, FsError> {
    let mut owned = OwnedTemps::new(platform);
    let mut committed = false;

    let result = (|| -> Result<CryptoOutcome, Failure> {
        if passphrase.is_empty() {
            return Err(Failure::Custom(
                FsErrorKind::Unsupported,
                "crypto.empty_passphrase",
            ));
        }
        if has_legacy_fcrt_extension(source) {
            return Err(Failure::Custom(
                FsErrorKind::Unsupported,
                "crypto.legacy_format_unsupported",
            ));
        }

        validate_absolute_file_path(platform, source)?;
        validate_absolute_file_path(platform, target)?;
        if paths_overlap(source, target) {
            return Err(FsErrorKind::InvalidPath.into());
        }
        let source_meta = inspect_regular_source(platform, source)?;
        validate_target_availability(
            platform,
            target,
            &options.publish_mode,
            &[source_meta.identity.as_slice()],
            control,
        )?;

        let mut input = platform.open_read(source, &source_meta).map_err(io_kind)?;
        let mut header_bytes = [0u8; HEADER_LEN];
        let header_read = read_up_to(&mut input, &mut header_bytes).map_err(io_kind)?;
        if header_read < HEADER_LEN {
            return Err(Failure::Custom(
                FsErrorKind::Verification,
                "crypto.invalid_header",
            ));
        }
        let header = CryptoHeader::from_bytes(&header_bytes)?;
        control.checkpoint(Checkpoint::CopyChunk, source, target)?;
        let key = derive_key(passphrase, &header)?;
        let cipher = XChaCha20Poly1305::new(Key::from_slice(key.as_ref()));

        let temp = temp_crypto_path(target)?;
        let (mut output, owned_meta) = owned.create_file(&temp).map_err(io_kind)?;

        let mut source_hasher = Sha256::new();
        let mut out_hasher = Sha256::new();
        source_hasher.update(header_bytes);
        let mut bytes_in = HEADER_LEN as u64;
        let mut bytes_out = 0u64;
        let mut chunks_processed = 0u64;

        let max_ct_len = header.chunk_size as usize + TAG_LEN;
        let mut buf = Zeroizing::new(Vec::with_capacity(max_ct_len));
        let mut len_buf = [0u8; 4];
        let mut len_read = read_up_to(&mut input, &mut len_buf).map_err(io_kind)?;
        if len_read == 0 {
            return Err(Failure::Custom(
                FsErrorKind::Verification,
                "crypto.authentication_failed",
            ));
        }

        let mut chunk_index = 0u64;
        loop {
            control.checkpoint(Checkpoint::CopyChunk, source, &temp)?;
            if len_read != 4 {
                return Err(Failure::Custom(
                    FsErrorKind::Verification,
                    "crypto.authentication_failed",
                ));
            }
            bytes_in = bytes_in
                .checked_add(4)
                .filter(|v| *v <= source_meta.size)
                .ok_or(FsErrorKind::SourceChanged)?;
            source_hasher.update(len_buf);

            let ct_len = u32::from_be_bytes(len_buf) as usize;
            if !(TAG_LEN..=max_ct_len).contains(&ct_len) {
                return Err(Failure::Custom(
                    FsErrorKind::Verification,
                    "crypto.authentication_failed",
                ));
            }

            buf.resize(ct_len, 0);
            let actual_ct = read_up_to(&mut input, &mut buf).map_err(io_kind)?;
            if actual_ct != ct_len {
                return Err(Failure::Custom(
                    FsErrorKind::Verification,
                    "crypto.authentication_failed",
                ));
            }
            bytes_in = bytes_in
                .checked_add(ct_len as u64)
                .filter(|v| *v <= source_meta.size)
                .ok_or(FsErrorKind::SourceChanged)?;
            source_hasher.update(&buf[..]);

            // Lookahead determines finality: any trailing byte flips is_final to false and
            // fails AEAD verification; premature EOF flips is_final to true and also fails AEAD.
            let mut next_len_buf = [0u8; 4];
            let next_len_read = read_up_to(&mut input, &mut next_len_buf).map_err(io_kind)?;
            let is_final = next_len_read == 0;

            let nonce = derive_chunk_nonce(&header.base_nonce, chunk_index)?;
            let aad = build_aad(&header_bytes, chunk_index, is_final);
            cipher
                .decrypt_in_place(XNonce::from_slice(&nonce), &aad, &mut *buf)
                .map_err(|_| {
                    Failure::Custom(FsErrorKind::Verification, "crypto.authentication_failed")
                })?;

            output.write_all(&buf).map_err(io_kind)?;
            out_hasher.update(&buf[..]);
            bytes_out = bytes_out
                .checked_add(buf.len() as u64)
                .ok_or(FsErrorKind::Unsupported)?;
            buf.as_mut_slice().zeroize();
            chunks_processed += 1;

            if is_final {
                break;
            }
            chunk_index = chunk_index.checked_add(1).ok_or(Failure::Custom(
                FsErrorKind::Unsupported,
                "crypto.chunk_limit_exceeded",
            ))?;
            len_buf = next_len_buf;
            len_read = next_len_read;
        }
        buf.as_mut_slice().zeroize();
        drop(input);

        if bytes_in != source_meta.size || platform.inspect(source).map_err(io_kind)? != source_meta
        {
            return Err(FsErrorKind::SourceChanged.into());
        }

        output.flush().map_err(io_kind)?;
        // Propagate browser Mark-of-the-Web before final sync and readback hash (matches fs_ops).
        platform.propagate_motw(source, &temp).map_err(io_kind)?;
        output.sync_all().map_err(io_kind)?;
        drop(output);

        let source_sha256: [u8; 32] = source_hasher.finalize().into();
        let expected_out_sha256: [u8; 32] = out_hasher.finalize().into();
        let source_entry = Entry {
            metadata: source_meta,
            sha256: Some(source_sha256),
        };

        control.checkpoint(Checkpoint::BeforeVerify, source, &temp)?;
        let staged_entry = hash_file_entry(platform, &temp, control)?;
        if staged_entry.metadata.identity != owned_meta.identity
            || staged_entry.metadata.size != bytes_out
            || staged_entry.sha256 != Some(expected_out_sha256)
        {
            return Err(FsErrorKind::Verification.into());
        }

        control.checkpoint(Checkpoint::BeforePublish, source, &temp)?;
        verify_file_unchanged(platform, source, &source_entry, control)?;

        let staged_manifest = single_file_manifest(staged_entry.clone());
        match &options.publish_mode {
            PublishMode::NoReplace => {
                owned
                    .publish_noreplace(&temp, target, &staged_manifest)
                    .map_err(io_kind)?;
            }
            PublishMode::ReplaceVerified {
                existing,
                trash_existing,
            } => {
                owned.publish_replace(
                    &temp,
                    target,
                    &staged_manifest,
                    existing,
                    *trash_existing,
                )?;
            }
        }
        committed = true;

        let mut source_deleted = false;
        if options.delete_source {
            control.checkpoint(Checkpoint::BeforeSourceRemove, source, target)?;
            platform
                .remove_source_file_checked(source, &source_entry, target, &staged_entry)
                .map_err(io_kind)?;
            source_deleted = true;
        }

        Ok(CryptoOutcome {
            bytes_in,
            bytes_out,
            chunks_processed,
            output_sha256: expected_out_sha256,
            source_deleted,
        })
    })();

    result.map_err(|failure| finalize_failure(failure, committed, owned.cleanup()))
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn chunk_nonce_rejects_u64_max_and_is_distinct_per_chunk() {
        let base = [0xAA; NONCE_LEN];
        let n0 = derive_chunk_nonce(&base, 0);
        let n1 = derive_chunk_nonce(&base, 1);
        assert!(n0.is_ok());
        assert!(n1.is_ok());
        assert_ne!(n0.ok(), n1.ok());
        assert!(derive_chunk_nonce(&base, u64::MAX).is_err());
    }
}
