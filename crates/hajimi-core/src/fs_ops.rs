//! Verified move primitives. Filesystem authority is supplied by a fail-closed platform port.
use crate::LocalizedMessage;
use std::{
    collections::BTreeMap,
    fs::File,
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NodeKind {
    File,
    Directory,
    Unsupported,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NodeMetadata {
    pub identity: Vec<u8>,
    pub kind: NodeKind,
    pub size: u64,
    pub modified: SystemTime,
    #[serde(default)]
    pub hidden: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub metadata: NodeMetadata,
    pub sha256: Option<[u8; 32]>,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Manifest {
    pub entries: BTreeMap<PathBuf, Entry>,
}

/// Keeps platform authority (for example ancestor handles) alive until the I/O handle closes.
pub struct BoundFile {
    file: File,
    _authority: Option<Box<dyn std::any::Any>>,
}
impl BoundFile {
    pub fn new(file: File, authority: Box<dyn std::any::Any>) -> Self {
        Self {
            file,
            _authority: Some(authority),
        }
    }
}
impl From<File> for BoundFile {
    fn from(file: File) -> Self {
        Self {
            file,
            _authority: None,
        }
    }
}
impl std::ops::Deref for BoundFile {
    type Target = File;
    fn deref(&self) -> &File {
        &self.file
    }
}
impl std::ops::DerefMut for BoundFile {
    fn deref_mut(&mut self) -> &mut File {
        &mut self.file
    }
}
impl io::Read for BoundFile {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        io::Read::read(&mut self.file, bytes)
    }
}
impl io::Write for BoundFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        io::Write::write(&mut self.file, bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        io::Write::flush(&mut self.file)
    }
}
impl io::Seek for BoundFile {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        io::Seek::seek(&mut self.file, pos)
    }
}
/// Platform authority, not a plain std::fs wrapper. All methods must reject symlinks,
/// reparse points, unsupported objects, and linked/replaced ancestors without following them.
/// Identity must uniquely bind a live object (including volume); size/mtime are real observations.
/// Err from create_* MUST leave no unreported artifact. Successful creates are exclusive.
/// open_read binds the expected object without following links. rename_noreplace MUST atomically
/// reject an occupied destination on every OS, and protect/revalidate the complete manifest.
/// remove_file_checked MUST verify identity, size, mtime and SHA256 under exclusion until unlink;
/// remove_empty_dir_checked MUST bind identity and remove only an empty directory, never recurse.
/// An adapter unable to enforce a contract must return Unsupported, never emulate check+act.
/// The port belongs in the platform adapter; this module supplies no unsafe std fallback.
/// Methods must reject namespace aliases (including Windows ADS/device/trailing-dot names)
/// and bind/check ancestors at open and publish. Standard user-mode adapters do not prevent
/// privileged or in-place ancestor reparse mutation for the entire handle lifetime. Read
/// handles must bind regular objects; writes must not escape a created temporary tree.
/// Err from rename_noreplace guarantees NOT published (no ambiguous post-rename error).
/// An empty Entry.sha256 is permitted only for identity-bound owned-temporary cleanup.
pub trait FsPlatform {
    fn same_volume(&self, _source: &Path, _target_parent: &Path) -> io::Result<bool> {
        Err(io::ErrorKind::Unsupported.into())
    }
    /// Bind preview-observed ancestors for an entire executor step. No filesystem work on failure.
    fn bind_ancestors(
        &self,
        _expected: &[(PathBuf, Vec<u8>)],
    ) -> io::Result<Box<dyn std::any::Any>> {
        Err(io::ErrorKind::Unsupported.into())
    }
    /// Evidence captured under the successful publish authority, not a post-commit path rescan.
    fn take_publish_receipt(&self, _target: &Path) -> Option<Manifest> {
        None
    }
    /// Permanent deletion requires an isolated complete manifest, including membership.
    fn delete_verified(&self, _path: &Path, _expected: &Manifest) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
    /// Recycle the verified source, restoring its path on failure when possible.
    fn trash_verified(
        &self,
        _path: &Path,
        _isolation: &Path,
        _expected: &Manifest,
    ) -> Result<(), FsError> {
        Err(error(FsErrorKind::Unsupported, false))
    }
    /// Publish a staged verified object over a frozen target; Err reports any retained artifacts.
    fn replace_verified(
        &self,
        _staged: &Path,
        _target: &Path,
        _new: &Manifest,
        _old: &Manifest,
        _trash_existing: bool,
    ) -> Result<(), FsError> {
        Err(error(FsErrorKind::Unsupported, false))
    }
    fn inspect(&self, path: &Path) -> io::Result<NodeMetadata>;
    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>>;
    fn open_read(&self, path: &Path, expected: &NodeMetadata) -> io::Result<BoundFile>;
    fn create_file(&self, path: &Path) -> io::Result<(BoundFile, NodeMetadata)>;
    fn create_dir(&self, path: &Path) -> io::Result<NodeMetadata>;
    fn rename_noreplace(&self, from: &Path, to: &Path, expected: &Manifest) -> io::Result<()>;
    fn remove_file_checked(&self, path: &Path, expected: &Entry) -> io::Result<()>;
    /// Preserve and validate the committed counterpart under exclusion until source unlink.
    /// A modified/missing/replaced counterpart MUST prevent source deletion.
    fn remove_source_file_checked(
        &self,
        path: &Path,
        expected: &Entry,
        preserved: &Path,
        copy: &Entry,
    ) -> io::Result<()>;
    /// Bind directory identity without following links; set its actual mtime or fail closed.
    fn set_directory_modified(
        &self,
        path: &Path,
        expected: &NodeMetadata,
        modified: SystemTime,
    ) -> io::Result<()>;
    /// Propagate bounded browser Mark-of-the-Web (`:Zone.Identifier:$DATA`) metadata on copy.
    /// Unsupported target filesystems (e.g., FAT32/exFAT) silently ignore ADS writes.
    fn propagate_motw(&self, _source: &Path, _target: &Path) -> io::Result<()> {
        Ok(())
    }
    fn remove_empty_dir_checked(&self, path: &Path, identity: &[u8]) -> io::Result<()>;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsErrorKind {
    Conflict,
    Unsupported,
    PermissionDenied,
    InvalidPath,
    Verification,
    SourceChanged,
    Cancelled,
    Io,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupFailure {
    pub path: PathBuf,
    pub kind: FsErrorKind,
}
#[derive(Debug, Clone, PartialEq)]
pub struct FsError {
    pub kind: FsErrorKind,
    pub committed: bool,
    pub message: LocalizedMessage,
    pub cleanup_failures: Vec<CleanupFailure>,
}
impl std::fmt::Display for FsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message.key)
    }
}
impl std::error::Error for FsError {}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveMode {
    AtomicRename,
    CopyVerified,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveOutcome {
    Renamed,
    CopiedAndRemoved,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checkpoint {
    ManifestChunk,
    CopyChunk,
    BeforeVerify,
    BeforePublish,
    BeforeSourceRemove,
    BeforeEntryRemove,
}
pub trait OperationControl {
    fn checkpoint(
        &mut self,
        point: Checkpoint,
        source: &Path,
        target: &Path,
    ) -> Result<(), FsErrorKind>;
}
impl<F: FnMut(Checkpoint, &Path, &Path) -> Result<(), FsErrorKind>> OperationControl for F {
    fn checkpoint(&mut self, p: Checkpoint, s: &Path, t: &Path) -> Result<(), FsErrorKind> {
        self(p, s, t)
    }
}
pub struct NoCancellation;
impl OperationControl for NoCancellation {
    fn checkpoint(&mut self, _: Checkpoint, _: &Path, _: &Path) -> Result<(), FsErrorKind> {
        Ok(())
    }
}
/// Owns only successful exclusive creations. Drop is best-effort; explicit cleanup reports
/// failures. A committed tree is disarmed before any source removal. Never removes recursively.
pub struct OwnedArtifacts<'a> {
    platform: &'a dyn FsPlatform,
    entries: Vec<(PathBuf, NodeMetadata)>,
}
impl<'a> OwnedArtifacts<'a> {
    pub fn new(platform: &'a dyn FsPlatform) -> Self {
        Self {
            platform,
            entries: Vec::new(),
        }
    }
    pub fn create_file(&mut self, path: &Path) -> io::Result<BoundFile> {
        let (file, metadata) = self.platform.create_file(path)?;
        self.entries.push((path.to_owned(), metadata));
        Ok(file)
    }
    pub fn create_dir(&mut self, path: &Path) -> io::Result<()> {
        let metadata = self.platform.create_dir(path)?;
        self.entries.push((path.to_owned(), metadata));
        Ok(())
    }
    pub fn cleanup(&mut self) -> Vec<CleanupFailure> {
        let mut failures = Vec::new();
        let mut entries = std::mem::take(&mut self.entries);
        while let Some((path, owned)) = entries.pop() {
            let result = (|| {
                for (parent, metadata) in &entries {
                    if path.starts_with(parent)
                        && metadata.kind == NodeKind::Directory
                        && self.platform.inspect(parent)?.identity != metadata.identity
                    {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                }
                let current = match self.platform.inspect(&path) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                    other => other?,
                };
                if current.identity != owned.identity || current.kind != owned.kind {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                match current.kind {
                    NodeKind::File => self.platform.remove_file_checked(
                        &path,
                        &Entry {
                            metadata: current,
                            sha256: None,
                        },
                    ),
                    NodeKind::Directory => self
                        .platform
                        .remove_empty_dir_checked(&path, &owned.identity),
                    NodeKind::Unsupported => Err(io::ErrorKind::Unsupported.into()),
                }
            })();
            if let Err(error) = result {
                failures.push(CleanupFailure {
                    path,
                    kind: io_kind(error),
                });
            }
        }
        failures
    }
    /// Publish exactly this guard's complete owned tree through the platform authority.
    /// No adoption/disarm escape hatch: failure retains ownership for explicit cleanup.
    pub fn publish(&mut self, root: &Path, target: &Path, expected: &Manifest) -> io::Result<()> {
        if expected.entries.len() != self.entries.len() || self.entries.is_empty() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        for (rel, entry) in &expected.entries {
            if (entry.metadata.kind == NodeKind::File && entry.sha256.is_none())
                || entry.metadata.kind == NodeKind::Unsupported
                || rel.is_absolute()
                || rel
                    .components()
                    .any(|c| !matches!(c, std::path::Component::Normal(_)))
                || !self.entries.iter().any(|(path, metadata)| {
                    *path == at(root, rel)
                        && metadata.identity == entry.metadata.identity
                        && metadata.kind == entry.metadata.kind
                })
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        self.platform.rename_noreplace(root, target, expected)?;
        self.release();
        Ok(())
    }
    fn release(&mut self) {
        self.entries.clear();
    }
}
impl Drop for OwnedArtifacts<'_> {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

pub(crate) fn io_kind(error: io::Error) -> FsErrorKind {
    match error.kind() {
        io::ErrorKind::AlreadyExists => FsErrorKind::Conflict,
        io::ErrorKind::Unsupported => FsErrorKind::Unsupported,
        io::ErrorKind::PermissionDenied => FsErrorKind::PermissionDenied,
        io::ErrorKind::InvalidData => FsErrorKind::SourceChanged,
        _ => FsErrorKind::Io,
    }
}
pub(crate) fn error(kind: FsErrorKind, committed: bool) -> FsError {
    let mut message = LocalizedMessage::new("fs.operation_failed");
    let code = match kind {
        FsErrorKind::Conflict => "conflict",
        FsErrorKind::Unsupported => "unsupported",
        FsErrorKind::PermissionDenied => "permission_denied",
        FsErrorKind::InvalidPath => "invalid_path",
        FsErrorKind::Verification => "verification",
        FsErrorKind::SourceChanged => "source_changed",
        FsErrorKind::Cancelled => "cancelled",
        FsErrorKind::Io => "io",
    };
    message.params.insert("reason".into(), code.into());
    message.params.insert("committed".into(), committed.into());
    FsError {
        kind,
        committed,
        message,
        cleanup_failures: Vec::new(),
    }
}
fn regular(metadata: &NodeMetadata) -> Result<(), FsErrorKind> {
    if metadata.identity.is_empty() || metadata.kind == NodeKind::Unsupported {
        Err(FsErrorKind::Unsupported)
    } else {
        Ok(())
    }
}
fn hash(
    file: &mut BoundFile,
    path: &Path,
    control: &mut dyn OperationControl,
) -> Result<[u8; 32], FsErrorKind> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        control.checkpoint(Checkpoint::ManifestChunk, path, path)?;
        let n = file.read(&mut buffer).map_err(io_kind)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(digest.finalize().into())
}
fn at(root: &Path, rel: &Path) -> PathBuf {
    if rel.as_os_str().is_empty() {
        root.to_owned()
    } else {
        root.join(rel)
    }
}
pub fn manifest(platform: &dyn FsPlatform, root: &Path) -> Result<Manifest, FsErrorKind> {
    manifest_with_control(platform, root, &mut NoCancellation)
}
pub fn manifest_with_control(
    platform: &dyn FsPlatform,
    root: &Path,
    control: &mut dyn OperationControl,
) -> Result<Manifest, FsErrorKind> {
    fn walk(
        platform: &dyn FsPlatform,
        root: &Path,
        rel: &Path,
        entries: &mut BTreeMap<PathBuf, Entry>,
        depth: usize,
        control: &mut dyn OperationControl,
    ) -> Result<(), FsErrorKind> {
        if depth > 128 || entries.len() >= 65536 {
            return Err(FsErrorKind::Unsupported);
        }
        let path = at(root, rel);
        control.checkpoint(Checkpoint::ManifestChunk, &path, &path)?;
        let metadata = platform.inspect(&path).map_err(io_kind)?;
        regular(&metadata)?;
        let sha256 = if metadata.kind == NodeKind::File {
            let mut file = platform.open_read(&path, &metadata).map_err(io_kind)?;
            let digest = hash(&mut file, &path, control)?;
            if platform.inspect(&path).map_err(io_kind)? != metadata {
                return Err(FsErrorKind::SourceChanged);
            }
            Some(digest)
        } else {
            None
        };
        let is_dir = metadata.kind == NodeKind::Directory;
        entries.insert(rel.to_owned(), Entry { metadata, sha256 });
        if is_dir {
            let mut children = platform.children(&path).map_err(io_kind)?;
            children.sort();
            for child in children {
                if child.parent() != Some(path.as_path()) || child.file_name().is_none() {
                    return Err(FsErrorKind::InvalidPath);
                }
                let name = child.file_name().ok_or(FsErrorKind::InvalidPath)?;
                let next = rel.join(name);
                if entries.contains_key(&next) {
                    return Err(FsErrorKind::InvalidPath);
                }
                walk(platform, root, &next, entries, depth + 1, control)?;
            }
        }
        Ok(())
    }
    let mut result = Manifest {
        entries: BTreeMap::new(),
    };
    walk(
        platform,
        root,
        Path::new(""),
        &mut result.entries,
        0,
        control,
    )?;
    Ok(result)
}
fn unchanged(
    platform: &dyn FsPlatform,
    source: &Path,
    expected: &Manifest,
    control: &mut dyn OperationControl,
) -> Result<(), FsErrorKind> {
    if manifest_with_control(platform, source, control).map_err(|k| {
        if matches!(k, FsErrorKind::Unsupported | FsErrorKind::Cancelled) {
            k
        } else {
            FsErrorKind::SourceChanged
        }
    })? != *expected
    {
        return Err(FsErrorKind::SourceChanged);
    }
    Ok(())
}
pub(crate) fn checked_paths(
    platform: &dyn FsPlatform,
    source: &Path,
    target: &Path,
) -> Result<(), FsErrorKind> {
    use std::path::Component;
    for path in [source, target] {
        if !path.is_absolute()
            || path
                .components()
                .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
            || path.file_name().is_none()
        {
            return Err(FsErrorKind::InvalidPath);
        }
        for ancestor in path.ancestors().skip(1) {
            let m = platform.inspect(ancestor).map_err(io_kind)?;
            regular(&m)?;
            if m.kind != NodeKind::Directory {
                return Err(FsErrorKind::InvalidPath);
            }
        }
    }
    // Conservative case folding prevents Windows aliases without assuming Unix case-insensitivity.
    let s = source.to_string_lossy().to_lowercase();
    let t = target.to_string_lossy().to_lowercase();
    if source == target
        || target.starts_with(source)
        || s == t
        || t.starts_with(&(s.clone() + "/"))
        || t.starts_with(&(s + "\\"))
    {
        return Err(FsErrorKind::InvalidPath);
    }
    let source_metadata = platform.inspect(source).map_err(io_kind)?;
    regular(&source_metadata)?;
    for ancestor in target.ancestors().skip(1) {
        if platform.inspect(ancestor).map_err(io_kind)?.identity == source_metadata.identity {
            return Err(FsErrorKind::InvalidPath);
        }
    }
    match platform.inspect(target) {
        Ok(_) => Err(FsErrorKind::Conflict),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_kind(e)),
    }
}
pub(crate) fn temp_path(target: &Path) -> Result<PathBuf, FsErrorKind> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = target.parent().ok_or(FsErrorKind::InvalidPath)?;
    Ok(parent.join(format!(
        ".hajimi-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )))
}
fn copy_file(
    platform: &dyn FsPlatform,
    source: &Path,
    target: &Path,
    entry: &Entry,
    owned: &mut OwnedArtifacts<'_>,
    control: &mut dyn OperationControl,
) -> Result<(), FsErrorKind> {
    use std::io::{Read, Write};
    let mut input = platform
        .open_read(source, &entry.metadata)
        .map_err(io_kind)?;
    let mut output = owned.create_file(target).map_err(io_kind)?;
    let mut buffer = [0u8; 65536];
    loop {
        let n = input.read(&mut buffer).map_err(io_kind)?;
        if n == 0 {
            break;
        }
        output.write_all(&buffer[..n]).map_err(io_kind)?;
        control.checkpoint(Checkpoint::CopyChunk, source, target)?;
    }
    output.sync_all().map_err(io_kind)?;
    control.checkpoint(Checkpoint::BeforeVerify, source, target)?;
    use std::io::{Seek, SeekFrom};
    output.seek(SeekFrom::Start(0)).map_err(io_kind)?;
    if Some(hash(&mut output, target, control)?) != entry.sha256 {
        return Err(FsErrorKind::Verification);
    }
    if platform.inspect(source).map_err(io_kind)? != entry.metadata {
        return Err(FsErrorKind::SourceChanged);
    }
    // Propagate Mark-of-the-Web before restoring mtime so ADS writes do not clobber mtime.
    platform.propagate_motw(source, target).map_err(io_kind)?;
    // Actual source mtime, never the planner's requested timestamp.
    output
        .set_modified(entry.metadata.modified)
        .map_err(io_kind)?;
    output.sync_all().map_err(io_kind)?;
    Ok(())
}
/// Tolerates cross-volume timestamp quantization (FAT32: 2s, exFAT: 10ms) while SHA-256 + byte
/// size remain exact integrity authorities.
const MTIME_TOLERANCE: std::time::Duration = std::time::Duration::from_secs(2);

fn mtime_within_tolerance(actual: SystemTime, expected: SystemTime) -> bool {
    let diff = actual
        .duration_since(expected)
        .or_else(|_| expected.duration_since(actual));
    diff.is_ok_and(|delta| delta <= MTIME_TOLERANCE)
}
fn copy_tree(
    platform: &dyn FsPlatform,
    source: &Path,
    temp: &Path,
    original: &Manifest,
    owned: &mut OwnedArtifacts<'_>,
    control: &mut dyn OperationControl,
) -> Result<Manifest, FsErrorKind> {
    for (rel, entry) in &original.entries {
        let from = at(source, rel);
        let to = at(temp, rel);
        match entry.metadata.kind {
            NodeKind::Directory => owned.create_dir(&to).map_err(io_kind)?,
            NodeKind::File => copy_file(platform, &from, &to, entry, owned, control)?,
            NodeKind::Unsupported => return Err(FsErrorKind::Unsupported),
        }
    }
    // Directory mtimes change during copying; restore them bottom-up through bound handles.
    for (rel, entry) in original.entries.iter().rev() {
        if entry.metadata.kind == NodeKind::Directory {
            let path = at(temp, rel);
            let metadata = platform.inspect(&path).map_err(io_kind)?;
            let created = owned
                .entries
                .iter()
                .find(|(p, _)| p == &path)
                .ok_or(FsErrorKind::Verification)?;
            if metadata.identity != created.1.identity || metadata.kind != NodeKind::Directory {
                return Err(FsErrorKind::Verification);
            }
            platform
                .set_directory_modified(&path, &metadata, entry.metadata.modified)
                .map_err(io_kind)?;
        }
    }
    let copied = manifest_with_control(platform, temp, control)?;
    if copied.entries.len() != owned.entries.len() {
        return Err(FsErrorKind::Verification);
    }
    for (rel, entry) in &copied.entries {
        let expected = original.entries.get(rel).ok_or(FsErrorKind::Verification)?;
        let path = at(temp, rel);
        if !owned
            .entries
            .iter()
            .any(|(p, m)| p == &path && m.identity == entry.metadata.identity)
            || entry.metadata.kind != expected.metadata.kind
            || entry.sha256 != expected.sha256
            || !mtime_within_tolerance(entry.metadata.modified, expected.metadata.modified)
            || (entry.metadata.kind == NodeKind::File
                && entry.metadata.size != expected.metadata.size)
        {
            return Err(FsErrorKind::Verification);
        }
    }
    Ok(copied)
}
pub(crate) fn remove_source(
    platform: &dyn FsPlatform,
    source: &Path,
    target: &Path,
    expected: &Manifest,
    copied: &Manifest,
    control: &mut dyn OperationControl,
) -> Result<(), FsErrorKind> {
    unchanged(platform, source, expected, control)?;
    unchanged(platform, target, copied, control)?;
    for (rel, entry) in expected.entries.iter().rev() {
        let path = at(source, rel);
        control.checkpoint(Checkpoint::BeforeEntryRemove, &path, target)?;
        match entry.metadata.kind {
            NodeKind::File => {
                let copy = copied.entries.get(rel).ok_or(FsErrorKind::Verification)?;
                platform
                    .remove_source_file_checked(&path, entry, &at(target, rel), copy)
                    .map_err(io_kind)?;
            }
            NodeKind::Directory => platform
                .remove_empty_dir_checked(&path, &entry.metadata.identity)
                .map_err(io_kind)?,
            NodeKind::Unsupported => return Err(FsErrorKind::Unsupported),
        }
    }
    Ok(())
}

/// Target is a complete, absent leaf with existing parents. AtomicRename never falls back
/// to copy on an arbitrary rename error; CopyVerified explicitly exercises the copy path.
/// Err.committed means a verified target was published and is NEVER rolled back; source
/// removal may be partial. Cleanup failures name retained owned paths for caller inspection.
pub fn move_path(
    platform: &dyn FsPlatform,
    source: &Path,
    target: &Path,
    mode: MoveMode,
    control: &mut dyn OperationControl,
) -> Result<MoveOutcome, FsError> {
    let expected = manifest_with_control(platform, source, control).map_err(|k| error(k, false))?;
    move_verified(platform, source, target, mode, &expected, control)
}

/// Execute against the preview's immutable identity/content evidence, never recapture a new plan.
pub fn move_verified(
    platform: &dyn FsPlatform,
    source: &Path,
    target: &Path,
    mode: MoveMode,
    expected: &Manifest,
    control: &mut dyn OperationControl,
) -> Result<MoveOutcome, FsError> {
    let mut owned = OwnedArtifacts::new(platform);
    let mut committed = false;
    let result = (|| {
        checked_paths(platform, source, target)?;
        let original = expected.clone();
        unchanged(platform, source, &original, control)?;
        match mode {
            MoveMode::AtomicRename => {
                control.checkpoint(Checkpoint::BeforePublish, source, target)?;
                unchanged(platform, source, &original, control)?;
                platform
                    .rename_noreplace(source, target, &original)
                    .map_err(io_kind)?;
                Ok(MoveOutcome::Renamed)
            }
            MoveMode::CopyVerified => {
                let temp = temp_path(target)?;
                let copied = copy_tree(platform, source, &temp, &original, &mut owned, control)?;
                control.checkpoint(Checkpoint::BeforePublish, source, &temp)?;
                unchanged(platform, source, &original, control)?;
                platform
                    .rename_noreplace(&temp, target, &copied)
                    .map_err(io_kind)?;
                committed = true;
                owned.release();
                control.checkpoint(Checkpoint::BeforeSourceRemove, source, target)?;
                remove_source(platform, source, target, &original, &copied, control)?;
                Ok(MoveOutcome::CopiedAndRemoved)
            }
        }
    })();
    result.map_err(|kind| {
        let mut failure = error(kind, committed);
        failure.cleanup_failures = owned.cleanup();
        failure
    })
}

/// Copy without source deletion, publishing only the frozen preview manifest's content.
pub fn copy_verified(
    platform: &dyn FsPlatform,
    source: &Path,
    target: &Path,
    expected: &Manifest,
    control: &mut dyn OperationControl,
) -> Result<(), FsError> {
    let mut owned = OwnedArtifacts::new(platform);
    let result = (|| {
        checked_paths(platform, source, target)?;
        unchanged(platform, source, expected, control)?;
        let temp = temp_path(target)?;
        let copied = copy_tree(platform, source, &temp, expected, &mut owned, control)?;
        control.checkpoint(Checkpoint::BeforePublish, source, &temp)?;
        unchanged(platform, source, expected, control)?;
        owned.publish(&temp, target, &copied).map_err(io_kind)
    })();
    result.map_err(|kind| {
        let mut e = error(kind, false);
        e.cleanup_failures = owned.cleanup();
        e
    })
}
