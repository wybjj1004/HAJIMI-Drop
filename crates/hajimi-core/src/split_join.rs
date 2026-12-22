//! Binary-safe streaming file split and join engine routed strictly through `FsPlatform`.
//! Generates and verifies per-part and whole-file SHA-256 manifests and never deletes sources
//! or parts until all outputs have been verified and atomically committed.
pub use crate::crypto::PublishMode;
use crate::{
    crypto::{
        custom_error, hash_file_entry, paths_overlap, read_up_to, single_file_manifest,
        validate_absolute_file_path, validate_target_availability, verify_file_unchanged,
        OwnedTemps,
    },
    fs_ops::{
        error as fs_error, io_kind, Checkpoint, CleanupFailure, Entry, FsError, FsErrorKind,
        FsPlatform, Manifest, NodeKind, NodeMetadata, OperationControl,
    },
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Minimum allowed chunk size for `split_file` (4 KiB).
pub const MIN_CHUNK_BYTES: u64 = 4_096;
/// Maximum allowed number of split parts per file.
pub const MAX_PARTS: u32 = 10_000;
/// Manifest schema version produced and accepted by this engine.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;
/// Manifest filename suffix appended to the original leaf filename.
pub const PARTS_MANIFEST_SUFFIX: &str = ".hajimi.parts.json";

const STREAM_BUF_LEN: usize = 65_536;
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

/// JSON manifest written alongside split parts (`{filename}.hajimi.parts.json`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SplitManifest {
    pub schema_version: u32,
    pub original_filename: String,
    pub total_bytes: u64,
    pub chunk_bytes: u64,
    pub sha256: String,
    pub parts: Vec<PartEntry>,
}

/// Individual part record inside [`SplitManifest`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartEntry {
    pub index: u32,
    pub filename: String,
    pub size: u64,
    pub sha256: String,
}

/// Options controlling [`split_file`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitOptions {
    pub chunk_bytes: u64,
    pub delete_source: bool,
}

impl Default for SplitOptions {
    fn default() -> Self {
        Self {
            chunk_bytes: 10 * 1024 * 1024,
            delete_source: false,
        }
    }
}

/// Pure planned output layout returned by [`discover_split_targets`] for Planner preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitTargetPlan {
    pub original_filename: String,
    pub part_count: u32,
    pub part_paths: Vec<PathBuf>,
    pub manifest_path: PathBuf,
}

/// Verified outcome returned after [`split_file`] commits all parts and the manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitOutcome {
    pub total_bytes: u64,
    pub part_paths: Vec<PathBuf>,
    pub manifest_path: PathBuf,
    pub sha256: [u8; 32],
    pub source_deleted: bool,
}

/// Options controlling [`join_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinOptions {
    pub delete_parts: bool,
    pub publish_mode: PublishMode,
}

impl Default for JoinOptions {
    fn default() -> Self {
        Self {
            delete_parts: false,
            publish_mode: PublishMode::NoReplace,
        }
    }
}

/// Validated input part set discovered by [`discover_join_parts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredJoinParts {
    pub manifest_path: Option<PathBuf>,
    pub manifest: Option<SplitManifest>,
    pub part_paths: Vec<PathBuf>,
    pub total_bytes: u64,
}

/// Verified outcome returned after [`join_files`] commits the reconstructed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinOutcome {
    pub total_bytes: u64,
    pub parts_joined: u32,
    pub sha256: [u8; 32],
    pub parts_deleted: bool,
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

fn hex_lower(bytes: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn parse_sha256_hex(raw: &str) -> Option<[u8; 32]> {
    let bytes = raw.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        let hi = decode_lower_hex(bytes[i * 2])?;
        let lo = decode_lower_hex(bytes[i * 2 + 1])?;
        *slot = (hi << 4) | lo;
    }
    Some(out)
}

fn decode_lower_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

fn validate_leaf_filename(name: &str) -> Result<(), Failure> {
    if name.is_empty()
        || name.len() > 255
        || matches!(name, "." | "..")
        || name.ends_with(['.', ' '])
        || name.chars().any(|c| {
            c.is_control()
                || crate::template::is_bidi_control(c)
                || matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
        })
        || crate::is_windows_reserved_name(name)
    {
        return Err(Failure::Custom(
            FsErrorKind::InvalidPath,
            "split_join.unsafe_part_filename",
        ));
    }
    let mut comps = Path::new(name).components();
    if !matches!(comps.next(), Some(Component::Normal(_))) || comps.next().is_some() {
        return Err(Failure::Custom(
            FsErrorKind::InvalidPath,
            "split_join.unsafe_part_filename",
        ));
    }
    Ok(())
}

fn format_part_filename(stem: &str, index: u32) -> String {
    format!("{stem}.part{index:04}")
}

fn parse_part_filename(leaf: &str) -> Option<(&str, u32, usize)> {
    let (stem, ext) = leaf.rsplit_once('.')?;
    if stem.is_empty() || ext.len() < 8 || !ext.is_ascii() {
        return None;
    }
    let (prefix, digits) = ext.split_at(4);
    if !prefix.eq_ignore_ascii_case("part")
        || digits.len() < 4
        || !digits.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let index = digits.parse::<u32>().ok()?;
    Some((stem, index, digits.len()))
}

fn temp_in_dir(dir: &Path, tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    dir.join(format!(
        ".hajimi-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn validate_existing_dir(platform: &dyn FsPlatform, dir: &Path) -> Result<(), Failure> {
    if !dir.is_absolute()
        || dir
            .components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return Err(FsErrorKind::InvalidPath.into());
    }
    for ancestor in dir.ancestors() {
        let meta = platform.inspect(ancestor).map_err(io_kind)?;
        if meta.identity.is_empty() || meta.kind == NodeKind::Unsupported {
            return Err(FsErrorKind::Unsupported.into());
        }
        if meta.kind != NodeKind::Directory {
            return Err(Failure::Custom(
                FsErrorKind::InvalidPath,
                "split_join.destination_dir_required",
            ));
        }
    }
    Ok(())
}

fn inspect_regular_file(platform: &dyn FsPlatform, path: &Path) -> Result<NodeMetadata, Failure> {
    let meta = platform.inspect(path).map_err(io_kind)?;
    if meta.identity.is_empty() {
        return Err(FsErrorKind::Unsupported.into());
    }
    if meta.kind != NodeKind::File {
        return Err(Failure::Custom(
            FsErrorKind::Unsupported,
            "split_join.regular_file_required",
        ));
    }
    Ok(meta)
}

/// Computes and validates all planned output paths for splitting `source` (of `source_size` bytes)
/// into `dest_dir` with `chunk_bytes`. Performs no filesystem I/O so `Planner` can reuse it directly.
pub fn discover_split_targets(
    source: &Path,
    source_size: u64,
    dest_dir: &Path,
    chunk_bytes: u64,
) -> Result<SplitTargetPlan, FsError> {
    discover_split_targets_inner(source, source_size, dest_dir, chunk_bytes)
        .map_err(|f| finalize_failure(f, false, Vec::new()))
}

fn discover_split_targets_inner(
    source: &Path,
    source_size: u64,
    dest_dir: &Path,
    chunk_bytes: u64,
) -> Result<SplitTargetPlan, Failure> {
    if chunk_bytes < MIN_CHUNK_BYTES {
        return Err(Failure::Custom(
            FsErrorKind::Unsupported,
            "split_join.invalid_chunk_size",
        ));
    }
    if !source.is_absolute()
        || !dest_dir.is_absolute()
        || source
            .components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
        || dest_dir
            .components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        return Err(FsErrorKind::InvalidPath.into());
    }
    let original_filename = source
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(FsErrorKind::InvalidPath)?;
    validate_leaf_filename(original_filename)?;

    let part_count_u64 = if source_size == 0 {
        1
    } else {
        source_size.div_ceil(chunk_bytes)
    };
    if part_count_u64 > u64::from(MAX_PARTS) {
        return Err(Failure::Custom(
            FsErrorKind::Unsupported,
            "split_join.too_many_parts",
        ));
    }
    let part_count = part_count_u64 as u32;

    let stem = Path::new(original_filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(original_filename);

    let mut seen_lower = BTreeSet::new();
    let mut part_paths = Vec::with_capacity(part_count as usize);
    for index in 1..=part_count {
        let leaf = format_part_filename(stem, index);
        validate_leaf_filename(&leaf)?;
        if !seen_lower.insert(leaf.to_lowercase()) {
            return Err(FsErrorKind::Conflict.into());
        }
        let path = dest_dir.join(&leaf);
        if paths_overlap(source, &path) {
            return Err(FsErrorKind::InvalidPath.into());
        }
        part_paths.push(path);
    }

    let manifest_leaf = format!("{original_filename}{PARTS_MANIFEST_SUFFIX}");
    validate_leaf_filename(&manifest_leaf)?;
    if !seen_lower.insert(manifest_leaf.to_lowercase()) {
        return Err(FsErrorKind::Conflict.into());
    }
    let manifest_path = dest_dir.join(&manifest_leaf);
    if paths_overlap(source, &manifest_path) {
        return Err(FsErrorKind::InvalidPath.into());
    }

    Ok(SplitTargetPlan {
        original_filename: original_filename.to_owned(),
        part_count,
        part_paths,
        manifest_path,
    })
}

fn validate_manifest(manifest: &SplitManifest) -> Result<[u8; 32], Failure> {
    if manifest.schema_version != MANIFEST_SCHEMA_VERSION {
        return Err(Failure::Custom(
            FsErrorKind::Unsupported,
            "split_join.unsupported_manifest_version",
        ));
    }
    validate_leaf_filename(&manifest.original_filename)?;
    if manifest.chunk_bytes < MIN_CHUNK_BYTES {
        return Err(Failure::Custom(
            FsErrorKind::Unsupported,
            "split_join.invalid_chunk_size",
        ));
    }
    let whole_sha = parse_sha256_hex(&manifest.sha256).ok_or(Failure::Custom(
        FsErrorKind::Verification,
        "split_join.invalid_manifest",
    ))?;
    if manifest.parts.is_empty() {
        return Err(Failure::Custom(
            FsErrorKind::Verification,
            "split_join.invalid_manifest",
        ));
    }
    if manifest.parts.len() > MAX_PARTS as usize {
        return Err(Failure::Custom(
            FsErrorKind::Unsupported,
            "split_join.too_many_parts",
        ));
    }

    let mut seen_names = BTreeSet::new();
    let mut sum_bytes = 0u64;
    for (idx, part) in manifest.parts.iter().enumerate() {
        let expected_index = (idx as u32) + 1;
        if part.index != expected_index {
            return Err(Failure::Custom(
                FsErrorKind::Verification,
                "split_join.invalid_manifest",
            ));
        }
        validate_leaf_filename(&part.filename)?;
        if !seen_names.insert(part.filename.to_lowercase()) {
            return Err(Failure::Custom(
                FsErrorKind::Conflict,
                "split_join.invalid_manifest",
            ));
        }
        if parse_sha256_hex(&part.sha256).is_none() {
            return Err(Failure::Custom(
                FsErrorKind::Verification,
                "split_join.invalid_manifest",
            ));
        }
        if part.size > manifest.chunk_bytes {
            return Err(Failure::Custom(
                FsErrorKind::Verification,
                "split_join.invalid_manifest",
            ));
        }
        sum_bytes = sum_bytes.checked_add(part.size).ok_or(Failure::Custom(
            FsErrorKind::Verification,
            "split_join.invalid_manifest",
        ))?;
    }
    if sum_bytes != manifest.total_bytes {
        return Err(Failure::Custom(
            FsErrorKind::Verification,
            "split_join.invalid_manifest",
        ));
    }
    Ok(whole_sha)
}

fn load_and_validate_manifest(
    platform: &dyn FsPlatform,
    manifest_path: &Path,
    meta: &NodeMetadata,
) -> Result<(SplitManifest, Entry), Failure> {
    if meta.size > MAX_MANIFEST_BYTES {
        return Err(Failure::Custom(
            FsErrorKind::Unsupported,
            "split_join.invalid_manifest",
        ));
    }
    let reader = platform.open_read(manifest_path, meta).map_err(io_kind)?;
    let mut limited = reader.take(MAX_MANIFEST_BYTES + 1);
    let mut bytes = Vec::with_capacity(meta.size.min(MAX_MANIFEST_BYTES) as usize);
    limited.read_to_end(&mut bytes).map_err(io_kind)?;
    drop(limited);

    if bytes.len() as u64 != meta.size || platform.inspect(manifest_path).map_err(io_kind)? != *meta
    {
        return Err(FsErrorKind::SourceChanged.into());
    }
    let manifest: SplitManifest = serde_json::from_slice(&bytes)
        .map_err(|_| Failure::Custom(FsErrorKind::Verification, "split_join.invalid_manifest"))?;
    validate_manifest(&manifest)?;
    let sha256: [u8; 32] = Sha256::digest(&bytes).into();
    Ok((
        manifest,
        Entry {
            metadata: meta.clone(),
            sha256: Some(sha256),
        },
    ))
}

fn resolve_manifest_parts(
    platform: &dyn FsPlatform,
    parent: &Path,
    manifest: &SplitManifest,
) -> Result<Vec<PathBuf>, Failure> {
    let mut paths = Vec::with_capacity(manifest.parts.len());
    for part in &manifest.parts {
        validate_leaf_filename(&part.filename)?;
        let part_path = parent.join(&part.filename);
        let meta = match platform.inspect(&part_path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(Failure::Custom(
                    FsErrorKind::Verification,
                    "split_join.missing_part",
                ));
            }
            Err(e) => return Err(io_kind(e).into()),
        };
        if meta.identity.is_empty() || meta.kind != NodeKind::File {
            return Err(Failure::Custom(
                FsErrorKind::Unsupported,
                "split_join.regular_file_required",
            ));
        }
        if meta.size != part.size {
            return Err(Failure::Custom(
                FsErrorKind::Verification,
                "split_join.part_corrupted",
            ));
        }
        paths.push(part_path);
    }
    Ok(paths)
}

/// Discovers and validates the input parts for [`join_files`]. Accepts either a
/// `.hajimi.parts.json` manifest or a `.part0001` first-part file (preferring any matching
/// sibling manifest, or validating a contiguous gap-free `.part0001..N` sequence).
pub fn discover_join_parts(
    platform: &dyn FsPlatform,
    input_path: &Path,
) -> Result<DiscoveredJoinParts, FsError> {
    discover_join_parts_inner(platform, input_path)
        .map(|(discovered, _)| discovered)
        .map_err(|f| finalize_failure(f, false, Vec::new()))
}

fn discover_join_parts_inner(
    platform: &dyn FsPlatform,
    input_path: &Path,
) -> Result<(DiscoveredJoinParts, Option<(PathBuf, Entry)>), Failure> {
    validate_absolute_file_path(platform, input_path)?;
    let input_meta = inspect_regular_file(platform, input_path)?;
    let parent = input_path.parent().ok_or(FsErrorKind::InvalidPath)?;
    let input_leaf = input_path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(FsErrorKind::InvalidPath)?;

    if input_leaf
        .to_ascii_lowercase()
        .ends_with(PARTS_MANIFEST_SUFFIX)
    {
        let (manifest, manifest_entry) =
            load_and_validate_manifest(platform, input_path, &input_meta)?;
        let part_paths = resolve_manifest_parts(platform, parent, &manifest)?;
        let total_bytes = manifest.total_bytes;
        let discovered = DiscoveredJoinParts {
            manifest_path: Some(input_path.to_owned()),
            manifest: Some(manifest),
            part_paths,
            total_bytes,
        };
        return Ok((discovered, Some((input_path.to_owned(), manifest_entry))));
    }

    let Some((stem, 1, width)) = parse_part_filename(input_leaf) else {
        return Err(Failure::Custom(
            FsErrorKind::Unsupported,
            "split_join.invalid_input",
        ));
    };

    let children = match platform.children(parent) {
        Ok(mut list) => {
            list.sort();
            Some(list)
        }
        Err(e) if e.kind() == io::ErrorKind::Unsupported => None,
        Err(e) => return Err(io_kind(e).into()),
    };

    // Prefer an authoritative sibling manifest if one matches this stem (`{stem}.hajimi.parts.json`
    // or `{stem}.{ext}.hajimi.parts.json` with a single extension segment) and references this part.
    let mut matched_manifest: Option<(PathBuf, SplitManifest, Entry)> = None;
    let exact_stem_manifest = format!("{stem}{PARTS_MANIFEST_SUFFIX}").to_lowercase();
    let stem_dot_prefix = format!("{stem}.").to_lowercase();
    let manifest_candidates: Vec<PathBuf> = if let Some(list) = &children {
        list.iter()
            .filter(|child| {
                child
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|leaf| {
                        let lower = leaf.to_lowercase();
                        if lower == exact_stem_manifest {
                            return true;
                        }
                        lower
                            .strip_prefix(&stem_dot_prefix)
                            .and_then(|rest| rest.strip_suffix(PARTS_MANIFEST_SUFFIX))
                            .is_some_and(|ext| !ext.is_empty() && !ext.contains('.'))
                    })
            })
            .cloned()
            .collect()
    } else {
        vec![parent.join(format!("{stem}{PARTS_MANIFEST_SUFFIX}"))]
    };

    for candidate in manifest_candidates {
        let cand_meta = match platform.inspect(&candidate) {
            Ok(meta) if meta.kind == NodeKind::File && !meta.identity.is_empty() => meta,
            Ok(_) => {
                return Err(Failure::Custom(
                    FsErrorKind::Unsupported,
                    "split_join.regular_file_required",
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(io_kind(e).into()),
        };
        let (manifest, entry) = load_and_validate_manifest(platform, &candidate, &cand_meta)?;
        if manifest
            .parts
            .first()
            .is_some_and(|p| p.filename.eq_ignore_ascii_case(input_leaf))
        {
            if matched_manifest.is_some() {
                return Err(FsErrorKind::Conflict.into());
            }
            matched_manifest = Some((candidate, manifest, entry));
        }
    }

    if let Some((manifest_path, manifest, manifest_entry)) = matched_manifest {
        let part_paths = resolve_manifest_parts(platform, parent, &manifest)?;
        let total_bytes = manifest.total_bytes;
        let discovered = DiscoveredJoinParts {
            manifest_path: Some(manifest_path.clone()),
            manifest: Some(manifest),
            part_paths,
            total_bytes,
        };
        return Ok((discovered, Some((manifest_path, manifest_entry))));
    }

    // No sibling manifest: discover contiguous `.part0001`, `.part0002`, ... and reject gaps.
    let mut part_paths = vec![input_path.to_owned()];
    let mut total_bytes = input_meta.size;
    let mut next_index = 2u32;
    loop {
        let candidate_name = format!("{stem}.part{next_index:0width$}");
        validate_leaf_filename(&candidate_name)?;
        let candidate_path = parent.join(&candidate_name);
        match platform.inspect(&candidate_path) {
            Ok(meta) => {
                if part_paths.len() >= MAX_PARTS as usize {
                    return Err(Failure::Custom(
                        FsErrorKind::Unsupported,
                        "split_join.too_many_parts",
                    ));
                }
                if meta.identity.is_empty() || meta.kind != NodeKind::File {
                    return Err(Failure::Custom(
                        FsErrorKind::Unsupported,
                        "split_join.regular_file_required",
                    ));
                }
                total_bytes = total_bytes
                    .checked_add(meta.size)
                    .ok_or(FsErrorKind::Unsupported)?;
                part_paths.push(candidate_path);
                next_index = next_index.checked_add(1).ok_or(Failure::Custom(
                    FsErrorKind::Unsupported,
                    "split_join.too_many_parts",
                ))?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(io_kind(e).into()),
        }
    }

    if let Some(list) = &children {
        let discovered_count = part_paths.len() as u32;
        for sibling in list {
            let Some(sib_leaf) = sibling.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some((sib_stem, sib_idx, _)) = parse_part_filename(sib_leaf) else {
                continue;
            };
            if !sib_stem.eq_ignore_ascii_case(stem) {
                continue;
            }
            if sib_idx == 0 || sib_idx > discovered_count {
                return Err(Failure::Custom(
                    FsErrorKind::Verification,
                    "split_join.missing_part",
                ));
            }
            let expected_leaf = part_paths[(sib_idx - 1) as usize]
                .file_name()
                .and_then(|s| s.to_str());
            if !expected_leaf.is_some_and(|e| e.eq_ignore_ascii_case(sib_leaf)) {
                return Err(Failure::Custom(
                    FsErrorKind::Verification,
                    "split_join.missing_part",
                ));
            }
        }
    }

    Ok((
        DiscoveredJoinParts {
            manifest_path: None,
            manifest: None,
            part_paths,
            total_bytes,
        },
        None,
    ))
}

struct StagedPart {
    temp_path: PathBuf,
    temp_identity: Vec<u8>,
    final_path: PathBuf,
    size: u64,
    sha256: [u8; 32],
}

/// Splits a regular file into binary-safe parts (`{stem}.part0001`..`partNNNN`) plus a verified
/// JSON manifest (`{filename}.hajimi.parts.json`) inside `dest_dir`.
///
/// Stages all parts and the manifest to owned temp files, readback-verifies every staged artifact
/// and source stability before publishing, rolls back uncommitted partial publications on failure,
/// and removes the source only after all outputs have committed and been re-verified.
pub fn split_file(
    platform: &dyn FsPlatform,
    source: &Path,
    dest_dir: &Path,
    options: &SplitOptions,
    control: &mut dyn OperationControl,
) -> Result<SplitOutcome, FsError> {
    split_file_with_existing(
        platform,
        source,
        dest_dir,
        options,
        &BTreeMap::new(),
        false,
        control,
    )
}

/// Splits a regular file like [`split_file`], additionally allowing explicitly verified existing
/// target paths in `existing_targets` to be atomically replaced (or trashed before replacement).
pub fn split_file_with_existing(
    platform: &dyn FsPlatform,
    source: &Path,
    dest_dir: &Path,
    options: &SplitOptions,
    existing_targets: &BTreeMap<PathBuf, Manifest>,
    trash_existing: bool,
    control: &mut dyn OperationControl,
) -> Result<SplitOutcome, FsError> {
    let mut owned = OwnedTemps::new(platform);
    let mut published: Vec<(PathBuf, Entry)> = Vec::new();
    let mut committed = false;

    let norm_key = |p: &Path| p.to_string_lossy().replace('\\', "/").to_lowercase();
    let existing_lookup: BTreeMap<String, &Manifest> = existing_targets
        .iter()
        .map(|(p, m)| (norm_key(p), m))
        .collect();

    let result = (|| -> Result<SplitOutcome, Failure> {
        if options.chunk_bytes < MIN_CHUNK_BYTES {
            return Err(Failure::Custom(
                FsErrorKind::Unsupported,
                "split_join.invalid_chunk_size",
            ));
        }

        validate_absolute_file_path(platform, source)?;
        validate_existing_dir(platform, dest_dir)?;
        let source_meta = inspect_regular_file(platform, source)?;
        let plan =
            discover_split_targets_inner(source, source_meta.size, dest_dir, options.chunk_bytes)?;

        // Fail fast on destination collisions or stale replacements before staging any files.
        for path in plan
            .part_paths
            .iter()
            .chain(std::iter::once(&plan.manifest_path))
        {
            let mode = match existing_lookup.get(&norm_key(path)) {
                Some(&existing) => PublishMode::ReplaceVerified {
                    existing: existing.clone(),
                    trash_existing,
                },
                None => PublishMode::NoReplace,
            };
            validate_target_availability(
                platform,
                path,
                &mode,
                &[source_meta.identity.as_slice()],
                control,
            )?;
        }

        let mut input = platform.open_read(source, &source_meta).map_err(io_kind)?;
        let mut whole_hasher = Sha256::new();
        let mut total_read = 0u64;
        let mut buf = [0u8; STREAM_BUF_LEN];
        let mut staged_parts = Vec::with_capacity(plan.part_count as usize);
        let mut part_entries = Vec::with_capacity(plan.part_count as usize);

        for (idx, final_path) in plan.part_paths.iter().enumerate() {
            let part_index = (idx as u32) + 1;
            let expected_len = if source_meta.size == 0 {
                0
            } else {
                (source_meta.size - total_read).min(options.chunk_bytes)
            };
            let temp_path = temp_in_dir(dest_dir, "split");
            let (mut out_file, temp_meta) = owned.create_file(&temp_path).map_err(io_kind)?;
            let mut part_hasher = Sha256::new();
            let mut part_written = 0u64;

            if expected_len == 0 {
                control.checkpoint(Checkpoint::CopyChunk, source, &temp_path)?;
            } else {
                while part_written < expected_len {
                    control.checkpoint(Checkpoint::CopyChunk, source, &temp_path)?;
                    let want = ((expected_len - part_written) as usize).min(buf.len());
                    let n = read_up_to(&mut input, &mut buf[..want]).map_err(io_kind)?;
                    if n == 0 {
                        return Err(FsErrorKind::SourceChanged.into());
                    }
                    out_file.write_all(&buf[..n]).map_err(io_kind)?;
                    part_hasher.update(&buf[..n]);
                    whole_hasher.update(&buf[..n]);
                    part_written += n as u64;
                    total_read += n as u64;
                }
            }

            out_file.flush().map_err(io_kind)?;
            out_file.sync_all().map_err(io_kind)?;
            drop(out_file);

            let part_sha: [u8; 32] = part_hasher.finalize().into();
            let leaf = final_path
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or(FsErrorKind::InvalidPath)?
                .to_owned();
            part_entries.push(PartEntry {
                index: part_index,
                filename: leaf,
                size: part_written,
                sha256: hex_lower(&part_sha),
            });
            staged_parts.push(StagedPart {
                temp_path,
                temp_identity: temp_meta.identity,
                final_path: final_path.clone(),
                size: part_written,
                sha256: part_sha,
            });
        }

        // Reject if source grew concurrently beyond observed metadata.size.
        let mut extra = [0u8; 1];
        if read_up_to(&mut input, &mut extra).map_err(io_kind)? != 0
            || total_read != source_meta.size
            || platform.inspect(source).map_err(io_kind)? != source_meta
        {
            return Err(FsErrorKind::SourceChanged.into());
        }
        drop(input);

        let whole_sha: [u8; 32] = whole_hasher.finalize().into();
        let source_entry = Entry {
            metadata: source_meta,
            sha256: Some(whole_sha),
        };

        let manifest = SplitManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            original_filename: plan.original_filename,
            total_bytes: total_read,
            chunk_bytes: options.chunk_bytes,
            sha256: hex_lower(&whole_sha),
            parts: part_entries,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|_| {
            Failure::Custom(FsErrorKind::Verification, "split_join.invalid_manifest")
        })?;
        let manifest_sha: [u8; 32] = Sha256::digest(&manifest_bytes).into();

        let temp_manifest = temp_in_dir(dest_dir, "split-manifest");
        let (mut manifest_file, manifest_temp_meta) =
            owned.create_file(&temp_manifest).map_err(io_kind)?;
        manifest_file.write_all(&manifest_bytes).map_err(io_kind)?;
        manifest_file.flush().map_err(io_kind)?;
        manifest_file.sync_all().map_err(io_kind)?;
        drop(manifest_file);

        control.checkpoint(Checkpoint::BeforeVerify, source, &temp_manifest)?;
        let mut verified_parts = Vec::with_capacity(staged_parts.len());
        for staged in &staged_parts {
            let entry = hash_file_entry(platform, &staged.temp_path, control)?;
            if entry.metadata.identity != staged.temp_identity
                || entry.metadata.size != staged.size
                || entry.sha256 != Some(staged.sha256)
            {
                return Err(FsErrorKind::Verification.into());
            }
            verified_parts.push((staged.temp_path.clone(), staged.final_path.clone(), entry));
        }

        let verified_manifest_entry = hash_file_entry(platform, &temp_manifest, control)?;
        if verified_manifest_entry.metadata.identity != manifest_temp_meta.identity
            || verified_manifest_entry.metadata.size != manifest_bytes.len() as u64
            || verified_manifest_entry.sha256 != Some(manifest_sha)
        {
            return Err(FsErrorKind::Verification.into());
        }

        verify_file_unchanged(platform, source, &source_entry, control)?;
        control.checkpoint(Checkpoint::BeforePublish, source, &plan.manifest_path)?;

        for (temp_path, final_path, entry) in verified_parts {
            let manifest_arg = single_file_manifest(entry.clone());
            if let Some(&existing) = existing_lookup.get(&norm_key(&final_path)) {
                if let Err(err) = owned.publish_replace(
                    &temp_path,
                    &final_path,
                    &manifest_arg,
                    existing,
                    trash_existing,
                ) {
                    if err.committed {
                        committed = true;
                    }
                    return Err(err.into());
                }
                // Once an existing target is overwritten/trashed, disk state has committed.
                committed = true;
            } else {
                owned
                    .publish_noreplace(&temp_path, &final_path, &manifest_arg)
                    .map_err(io_kind)?;
            }
            published.push((final_path, entry));
        }
        let manifest_publish_arg = single_file_manifest(verified_manifest_entry.clone());
        if let Some(&existing) = existing_lookup.get(&norm_key(&plan.manifest_path)) {
            if let Err(err) = owned.publish_replace(
                &temp_manifest,
                &plan.manifest_path,
                &manifest_publish_arg,
                existing,
                trash_existing,
            ) {
                if err.committed {
                    committed = true;
                }
                return Err(err.into());
            }
        } else {
            owned
                .publish_noreplace(&temp_manifest, &plan.manifest_path, &manifest_publish_arg)
                .map_err(io_kind)?;
        }
        published.push((plan.manifest_path.clone(), verified_manifest_entry));
        committed = true;

        let mut source_deleted = false;
        if options.delete_source {
            control.checkpoint(Checkpoint::BeforeSourceRemove, source, &plan.manifest_path)?;
            // Re-verify every committed part and manifest before removing the source file.
            for (path, entry) in &published {
                let actual = hash_file_entry(platform, path, control)?;
                if actual != *entry {
                    return Err(FsErrorKind::Verification.into());
                }
            }
            platform
                .remove_file_checked(source, &source_entry)
                .map_err(io_kind)?;
            source_deleted = true;
        }

        Ok(SplitOutcome {
            total_bytes: total_read,
            part_paths: plan.part_paths,
            manifest_path: plan.manifest_path,
            sha256: whole_sha,
            source_deleted,
        })
    })();

    result.map_err(|failure| {
        let mut cleanup_failures = owned.cleanup();
        let any_committed = committed || matches!(&failure, Failure::Direct(e) if e.committed);
        if !any_committed && !published.is_empty() {
            // Partial multi-file publish did not commit the manifest: roll back our freshly
            // published, identity-and-SHA256-verified parts so no partial output remains.
            while let Some((path, entry)) = published.pop() {
                if let Err(err) = platform.remove_file_checked(&path, &entry) {
                    committed = true;
                    cleanup_failures.push(CleanupFailure {
                        path,
                        kind: io_kind(err),
                    });
                }
            }
        }
        finalize_failure(failure, committed || any_committed, cleanup_failures)
    })
}

/// Joins split parts referenced by a `.hajimi.parts.json` manifest or contiguous `.part0001`
/// sequence into `target`.
///
/// Streams into an owned temp file in `target.parent()`, verifies per-part and whole-file SHA-256
/// hashes (when a manifest is present), readback-verifies the staged output before atomic publish,
/// and removes verified parts (and manifest, if used) only after verified target commit.
pub fn join_files(
    platform: &dyn FsPlatform,
    input_path: &Path,
    target: &Path,
    options: &JoinOptions,
    control: &mut dyn OperationControl,
) -> Result<JoinOutcome, FsError> {
    let mut owned = OwnedTemps::new(platform);
    let mut committed = false;

    let result = (|| -> Result<JoinOutcome, Failure> {
        let (discovered, manifest_entry) = discover_join_parts_inner(platform, input_path)?;
        validate_absolute_file_path(platform, target)?;

        let mut forbidden_identities: Vec<Vec<u8>> =
            Vec::with_capacity(discovered.part_paths.len() + 1);
        for part_path in &discovered.part_paths {
            if paths_overlap(part_path, target) {
                return Err(FsErrorKind::InvalidPath.into());
            }
            let meta = inspect_regular_file(platform, part_path)?;
            forbidden_identities.push(meta.identity);
        }
        if let Some((m_path, m_entry)) = &manifest_entry {
            if paths_overlap(m_path, target) {
                return Err(FsErrorKind::InvalidPath.into());
            }
            forbidden_identities.push(m_entry.metadata.identity.clone());
        }
        let forbidden_refs: Vec<&[u8]> = forbidden_identities.iter().map(Vec::as_slice).collect();
        validate_target_availability(
            platform,
            target,
            &options.publish_mode,
            &forbidden_refs,
            control,
        )?;

        let target_parent = target.parent().ok_or(FsErrorKind::InvalidPath)?;
        let temp = temp_in_dir(target_parent, "join");
        let (mut output, owned_meta) = owned.create_file(&temp).map_err(io_kind)?;

        let mut whole_hasher = Sha256::new();
        let mut total_written = 0u64;
        let mut buf = [0u8; STREAM_BUF_LEN];
        let mut verified_part_entries: Vec<(PathBuf, Entry)> =
            Vec::with_capacity(discovered.part_paths.len());

        for (idx, part_path) in discovered.part_paths.iter().enumerate() {
            let part_meta = inspect_regular_file(platform, part_path)?;
            if let Some(manifest) = &discovered.manifest {
                if part_meta.size != manifest.parts[idx].size {
                    return Err(Failure::Custom(
                        FsErrorKind::Verification,
                        "split_join.part_corrupted",
                    ));
                }
            }

            let mut reader = platform.open_read(part_path, &part_meta).map_err(io_kind)?;
            let mut part_hasher = Sha256::new();
            let mut part_read = 0u64;
            loop {
                control.checkpoint(Checkpoint::CopyChunk, part_path, &temp)?;
                let n = reader.read(&mut buf).map_err(io_kind)?;
                if n == 0 {
                    break;
                }
                part_read = part_read
                    .checked_add(n as u64)
                    .filter(|v| *v <= part_meta.size)
                    .ok_or(FsErrorKind::SourceChanged)?;
                output.write_all(&buf[..n]).map_err(io_kind)?;
                part_hasher.update(&buf[..n]);
                whole_hasher.update(&buf[..n]);
                total_written = total_written
                    .checked_add(n as u64)
                    .ok_or(FsErrorKind::Unsupported)?;
            }
            drop(reader);

            if part_read != part_meta.size
                || platform.inspect(part_path).map_err(io_kind)? != part_meta
            {
                return Err(FsErrorKind::SourceChanged.into());
            }

            let part_sha: [u8; 32] = part_hasher.finalize().into();
            if let Some(manifest) = &discovered.manifest {
                let expected_part_sha = parse_sha256_hex(&manifest.parts[idx].sha256).ok_or(
                    Failure::Custom(FsErrorKind::Verification, "split_join.invalid_manifest"),
                )?;
                if part_sha != expected_part_sha {
                    return Err(Failure::Custom(
                        FsErrorKind::Verification,
                        "split_join.part_hash_mismatch",
                    ));
                }
            }
            verified_part_entries.push((
                part_path.clone(),
                Entry {
                    metadata: part_meta,
                    sha256: Some(part_sha),
                },
            ));
        }

        let whole_sha: [u8; 32] = whole_hasher.finalize().into();
        if let Some(manifest) = &discovered.manifest {
            if total_written != manifest.total_bytes {
                return Err(Failure::Custom(
                    FsErrorKind::Verification,
                    "split_join.total_size_mismatch",
                ));
            }
            let expected_whole_sha = parse_sha256_hex(&manifest.sha256).ok_or(Failure::Custom(
                FsErrorKind::Verification,
                "split_join.invalid_manifest",
            ))?;
            if whole_sha != expected_whole_sha {
                return Err(Failure::Custom(
                    FsErrorKind::Verification,
                    "split_join.total_hash_mismatch",
                ));
            }
        }

        output.flush().map_err(io_kind)?;
        // Propagate browser Mark-of-the-Web from every input part (and manifest, if present)
        // onto the staged temp before final sync and readback verification.
        for (part_path, _) in &verified_part_entries {
            platform.propagate_motw(part_path, &temp).map_err(io_kind)?;
        }
        if let Some((m_path, _)) = &manifest_entry {
            platform.propagate_motw(m_path, &temp).map_err(io_kind)?;
        }
        output.sync_all().map_err(io_kind)?;
        drop(output);

        control.checkpoint(Checkpoint::BeforeVerify, input_path, &temp)?;
        let staged_entry = hash_file_entry(platform, &temp, control)?;
        if staged_entry.metadata.identity != owned_meta.identity
            || staged_entry.metadata.size != total_written
            || staged_entry.sha256 != Some(whole_sha)
        {
            return Err(FsErrorKind::Verification.into());
        }

        control.checkpoint(Checkpoint::BeforePublish, input_path, &temp)?;
        // Verify source parts and manifest have not mutated since read.
        for (part_path, part_entry) in &verified_part_entries {
            if platform.inspect(part_path).map_err(io_kind)? != part_entry.metadata {
                return Err(FsErrorKind::SourceChanged.into());
            }
        }
        if let Some((m_path, m_entry)) = &manifest_entry {
            if platform.inspect(m_path).map_err(io_kind)? != m_entry.metadata {
                return Err(FsErrorKind::SourceChanged.into());
            }
        }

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

        let mut parts_deleted = false;
        if options.delete_parts {
            control.checkpoint(Checkpoint::BeforeSourceRemove, input_path, target)?;
            verify_file_unchanged(platform, target, &staged_entry, control)?;
            for (part_path, part_entry) in &verified_part_entries {
                control.checkpoint(Checkpoint::BeforeEntryRemove, part_path, target)?;
                platform
                    .remove_source_file_checked(part_path, part_entry, target, &staged_entry)
                    .map_err(io_kind)?;
            }
            if let Some((m_path, m_entry)) = &manifest_entry {
                control.checkpoint(Checkpoint::BeforeEntryRemove, m_path, target)?;
                platform
                    .remove_source_file_checked(m_path, m_entry, target, &staged_entry)
                    .map_err(io_kind)?;
            }
            parts_deleted = true;
        }

        Ok(JoinOutcome {
            total_bytes: total_written,
            parts_joined: verified_part_entries.len() as u32,
            sha256: whole_sha,
            parts_deleted,
        })
    })();

    result.map_err(|failure| finalize_failure(failure, committed, owned.cleanup()))
}
