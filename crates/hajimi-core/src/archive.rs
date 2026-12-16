//! Streaming ZIP, standard 7z and tar.gz through injected filesystem authority.
//! Sources are never removed. No production filesystem adapter or check+rename fallback lives here.
use crate::{fs_ops::*, ArchiveFormat};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

const MAX_ENTRIES: usize = 4096;
const MAX_FILE: u64 = 128 * 1024 * 1024;
const MAX_TOTAL: u64 = 256 * 1024 * 1024;
const MAX_ARCHIVE: u64 = 512 * 1024 * 1024;
const MEMORY_KB: usize = 16 * 1024;
const MAX_TAR: u64 = MAX_TOTAL + MAX_ENTRIES as u64 * 1536 + 1024;
const MAX_TAR_TRAILING_ZEROS: u64 = 64 * 1024;
const BOMB_MIN_EXPANDED: u64 = 10 * 1024 * 1024;
const BOMB_MAX_RATIO: u64 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveFailure {
    Fs(FsErrorKind),
    BombSuspected,
}
impl From<FsErrorKind> for ArchiveFailure {
    fn from(kind: FsErrorKind) -> Self {
        Self::Fs(kind)
    }
}
type Result<T> = std::result::Result<T, ArchiveFailure>;

#[derive(Clone, Copy)]
struct BombGuard {
    compressed: u64,
    expanded: u64,
}
impl BombGuard {
    fn new(compressed: u64) -> Self {
        Self {
            compressed: compressed.max(1),
            expanded: 0,
        }
    }
    fn check_total(&self, total: u64) -> Result<()> {
        if total > BOMB_MIN_EXPANDED && total / self.compressed > BOMB_MAX_RATIO {
            return Err(ArchiveFailure::BombSuspected);
        }
        Ok(())
    }
    fn add(&mut self, delta: u64) -> Result<()> {
        self.expanded = self.expanded.checked_add(delta).ok_or_else(limit)?;
        self.check_total(self.expanded)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Content {
    dir: bool,
    size: u64,
    hash: Option<[u8; 32]>,
}
type Contents = BTreeMap<String, Content>;

fn invalid<T>(_: T) -> ArchiveFailure {
    ArchiveFailure::Fs(FsErrorKind::Verification)
}
fn limit() -> ArchiveFailure {
    ArchiveFailure::Fs(FsErrorKind::Unsupported)
}
fn io_fail(err: io::Error) -> ArchiveFailure {
    ArchiveFailure::Fs(io_kind(err))
}
fn archive_error(failure: ArchiveFailure, committed: bool) -> FsError {
    match failure {
        ArchiveFailure::Fs(kind) => error(kind, committed),
        ArchiveFailure::BombSuspected => FsError {
            kind: FsErrorKind::Unsupported,
            committed,
            message: crate::LocalizedMessage::new("archive.bomb_suspected"),
            cleanup_failures: Vec::new(),
        },
    }
}

// Validate original text before host-specific Path normalization; never repair an unsafe name.
fn name(raw: &str, dir: bool) -> Result<String> {
    let raw = if dir {
        raw.strip_suffix('/').unwrap_or(raw)
    } else {
        raw
    };
    if raw.is_empty() || raw.len() > 1024 || raw.contains('\\') || raw.split('/').count() > 32 {
        return Err(FsErrorKind::InvalidPath.into());
    }
    for part in raw.split('/') {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with(['.', ' '])
            || part.chars().any(|c| {
                c.is_control()
                    || crate::template::is_bidi_control(c)
                    || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*')
            })
            || crate::is_windows_reserved_name(part)
        {
            return Err(FsErrorKind::InvalidPath.into());
        }
    }
    Ok(raw.to_owned())
}

// Includes implicit parents, so aliases/conflicts cannot hide in a later entry.
#[derive(Default)]
struct Names {
    nodes: BTreeMap<String, (String, bool, bool)>,
    entries: usize,
    total: u64,
}
impl Names {
    fn add(&mut self, raw: &str, dir: bool, size: u64) -> Result<String> {
        let path = name(raw, dir)?;
        if self.entries >= MAX_ENTRIES || size > MAX_FILE || (dir && size != 0) {
            return Err(limit());
        }
        self.total = self
            .total
            .checked_add(size)
            .filter(|n| *n <= MAX_TOTAL)
            .ok_or_else(limit)?;
        self.entries += 1;
        let parts: Vec<_> = path.split('/').collect();
        for i in 1..=parts.len() {
            let p = parts[..i].join("/");
            let key = p.to_lowercase();
            let leaf = i == parts.len();
            let is_dir = !leaf || dir;
            match self.nodes.get_mut(&key) {
                Some((old, old_dir, explicit)) => {
                    if old != &p || *old_dir != is_dir || (leaf && *explicit) {
                        return Err(FsErrorKind::Conflict.into());
                    }
                    if leaf {
                        *explicit = true;
                    }
                }
                None => {
                    self.nodes.insert(key, (p, is_dir, leaf));
                }
            }
            if self.nodes.len() > MAX_ENTRIES * 32 {
                return Err(limit());
            }
        }
        Ok(path)
    }
}

fn stream(
    input: &mut dyn Read,
    output: &mut dyn Write,
    expected: u64,
    mut guard: Option<&mut BombGuard>,
    control: &mut dyn OperationControl,
    source: &Path,
    target: &Path,
) -> Result<[u8; 32]> {
    if expected > MAX_FILE {
        return Err(limit());
    }
    let mut digest = Sha256::new();
    let mut count = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        let n = input.read(&mut buffer).map_err(invalid)?;
        if n == 0 {
            break;
        }
        count = count
            .checked_add(n as u64)
            .filter(|v| *v <= expected)
            .ok_or(FsErrorKind::Verification)?;
        if let Some(bomb) = guard.as_deref_mut() {
            bomb.add(n as u64)?;
        }
        output.write_all(&buffer[..n]).map_err(io_fail)?;
        digest.update(&buffer[..n]);
        control.checkpoint(Checkpoint::CopyChunk, source, target)?;
    }
    if count != expected {
        return Err(FsErrorKind::Verification.into());
    }
    Ok(digest.finalize().into())
}

fn snapshot(platform: &dyn FsPlatform, root: &Path) -> Result<Manifest> {
    fn walk(
        p: &dyn FsPlatform,
        path: &Path,
        rel: &Path,
        entries: &mut BTreeMap<PathBuf, Entry>,
        total: &mut u64,
        depth: usize,
    ) -> Result<()> {
        if depth > 32 || entries.len() >= MAX_ENTRIES {
            return Err(limit());
        }
        let metadata = p.inspect(path).map_err(io_fail)?;
        if metadata.identity.is_empty() || metadata.kind == NodeKind::Unsupported {
            return Err(limit());
        }
        let sha256 = if metadata.kind == NodeKind::File {
            *total = total
                .checked_add(metadata.size)
                .filter(|v| *v <= MAX_TOTAL)
                .ok_or_else(limit)?;
            let hash = stream(
                &mut p.open_read(path, &metadata).map_err(io_fail)?,
                &mut io::sink(),
                metadata.size,
                None,
                &mut NoCancellation,
                path,
                path,
            )?;
            if p.inspect(path).map_err(io_fail)? != metadata {
                return Err(FsErrorKind::SourceChanged.into());
            }
            Some(hash)
        } else {
            None
        };
        let dir = metadata.kind == NodeKind::Directory;
        entries.insert(rel.to_owned(), Entry { metadata, sha256 });
        if dir {
            let mut children = p.children(path).map_err(io_fail)?;
            if children.len() > MAX_ENTRIES {
                return Err(limit());
            }
            children.sort();
            for child in children {
                if child.parent() != Some(path) {
                    return Err(FsErrorKind::InvalidPath.into());
                }
                let leaf = child
                    .file_name()
                    .and_then(|s| s.to_str())
                    .ok_or(FsErrorKind::InvalidPath)?;
                name(leaf, false)?;
                let next = rel.join(leaf);
                if entries.contains_key(&next) {
                    return Err(FsErrorKind::Conflict.into());
                }
                walk(p, &child, &next, entries, total, depth + 1)?;
            }
        }
        Ok(())
    }
    let mut entries = BTreeMap::new();
    walk(platform, root, Path::new(""), &mut entries, &mut 0, 0)?;
    Ok(Manifest { entries })
}
fn at(root: &Path, rel: &Path) -> PathBuf {
    if rel.as_os_str().is_empty() {
        root.to_owned()
    } else {
        root.join(rel)
    }
}
fn expected_name(source: &Path, rel: &Path) -> Result<String> {
    let leaf = source
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(FsErrorKind::InvalidPath)?;
    at(Path::new(leaf), rel)
        .components()
        .map(|c| {
            c.as_os_str()
                .to_str()
                .ok_or(ArchiveFailure::Fs(FsErrorKind::InvalidPath))
        })
        .collect::<Result<Vec<_>>>()
        .map(|c| c.join("/"))
}
fn expected_contents(source: &Path, manifest: &Manifest) -> Result<Contents> {
    let mut names = Names::default();
    let mut out = BTreeMap::new();
    for (rel, entry) in &manifest.entries {
        let path = expected_name(source, rel)?;
        let dir = entry.metadata.kind == NodeKind::Directory;
        let size = if dir { 0 } else { entry.metadata.size };
        let path = names.add(&path, dir, size)?;
        out.insert(
            path,
            Content {
                dir,
                size,
                hash: entry.sha256,
            },
        );
    }
    Ok(out)
}
fn temporary(target: &Path) -> Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    Ok(target
        .parent()
        .ok_or(FsErrorKind::InvalidPath)?
        .join(format!(
            ".hajimi-archive-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )))
}

fn encode(
    platform: &dyn FsPlatform,
    source: &Path,
    temp: &Path,
    file: &mut BoundFile,
    format: ArchiveFormat,
    original: &Manifest,
    control: &mut dyn OperationControl,
) -> Result<()> {
    let contents = expected_contents(source, original)?;
    match format {
        ArchiveFormat::Zip => {
            let mut writer = zip::ZipWriter::new(file);
            for (rel, entry) in &original.entries {
                let archive_name = expected_name(source, rel)?;
                let name = &archive_name;
                let content = &contents[name];
                let options = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated);
                if content.dir {
                    writer.add_directory(name, options).map_err(invalid)?;
                } else {
                    writer.start_file(name, options).map_err(invalid)?;
                    let path = at(source, rel);
                    let hash = stream(
                        &mut platform
                            .open_read(&path, &entry.metadata)
                            .map_err(io_fail)?,
                        &mut writer,
                        content.size,
                        None,
                        control,
                        source,
                        temp,
                    )?;
                    if Some(hash) != content.hash {
                        return Err(FsErrorKind::SourceChanged.into());
                    }
                }
            }
            writer.finish().map_err(invalid)?;
        }
        ArchiveFormat::TarGz => {
            let gzip = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
            let mut writer = tar::Builder::new(gzip);
            for (rel, entry) in &original.entries {
                let archive_name = expected_name(source, rel)?;
                let name = &archive_name;
                let content = &contents[name];
                let mut header = tar::Header::new_ustar();
                header.set_path(name).map_err(|_| limit())?;
                header.set_mode(if content.dir { 0o755 } else { 0o644 });
                header.set_entry_type(if content.dir {
                    tar::EntryType::Directory
                } else {
                    tar::EntryType::Regular
                });
                header.set_size(content.size);
                header.set_cksum();
                if content.dir {
                    writer.append(&header, io::empty()).map_err(invalid)?;
                } else {
                    let path = at(source, rel);
                    let mut reader = ControlledReader {
                        inner: platform
                            .open_read(&path, &entry.metadata)
                            .map_err(io_fail)?
                            .take(content.size + 1),
                        control,
                        source,
                        temp,
                        failure: None,
                    };
                    let result = writer.append(&header, &mut reader);
                    if let Some(kind) = reader.failure {
                        return Err(kind.into());
                    }
                    result.map_err(invalid)?;
                }
            }
            writer
                .into_inner()
                .map_err(invalid)?
                .finish()
                .map_err(invalid)?;
        }
        ArchiveFormat::SevenZip => {
            let mut writer = sevenz_rust2::ArchiveWriter::new(file).map_err(invalid)?;
            writer.set_content_methods(vec![sevenz_rust2::EncoderConfiguration::new(
                sevenz_rust2::EncoderMethod::LZMA2,
            )
            .with_options(sevenz_rust2::encoder_options::Lzma2Options::from_level(1).into())]);
            for (rel, entry) in &original.entries {
                let archive_name = expected_name(source, rel)?;
                let name = &archive_name;
                let content = &contents[name];
                let e = if content.dir {
                    sevenz_rust2::ArchiveEntry::new_directory(name)
                } else {
                    sevenz_rust2::ArchiveEntry::new_file(name)
                };
                if content.dir {
                    writer
                        .push_archive_entry::<io::Empty>(e, None)
                        .map_err(invalid)?;
                } else {
                    let path = at(source, rel);
                    let mut reader = ControlledReader {
                        inner: platform
                            .open_read(&path, &entry.metadata)
                            .map_err(io_fail)?
                            .take(content.size + 1),
                        control,
                        source,
                        temp,
                        failure: None,
                    };
                    let result = writer.push_archive_entry(e, Some(&mut reader));
                    if let Some(kind) = reader.failure {
                        return Err(kind.into());
                    }
                    result.map_err(invalid)?;
                }
            }
            writer.finish().map_err(invalid)?;
        }
    }
    Ok(())
}
struct ControlledReader<'a, R> {
    inner: R,
    control: &'a mut dyn OperationControl,
    source: &'a Path,
    temp: &'a Path,
    failure: Option<FsErrorKind>,
}
impl<R: Read> Read for ControlledReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Err(kind) = self
            .control
            .checkpoint(Checkpoint::CopyChunk, self.source, self.temp)
        {
            self.failure = Some(kind);
            return Err(io::ErrorKind::Other.into());
        }
        self.inner.read(buf)
    }
}

// Inspect only the trailing EOCD window (22 + 65,535 bytes) so Store-mode nested ZIP/Office
// files inside payloads never trigger false positives, while still bounding allocations,
// rejecting ZIP64/multi-disk archives, and blocking trailing garbage or appended polyglot ZIPs.
fn zip_preflight(file: &mut BoundFile) -> Result<()> {
    let file_len = file.seek(SeekFrom::End(0)).map_err(io_fail)?;
    if file_len < 22 {
        return Err(FsErrorKind::Verification.into());
    }
    let tail_len = file_len.min(65_557) as usize;
    let tail_start = file_len - tail_len as u64;
    file.seek(SeekFrom::Start(tail_start)).map_err(io_fail)?;
    let mut tail = vec![0u8; tail_len];
    file.read_exact(&mut tail).map_err(io_fail)?;

    let mut eocd_rel = None;
    for i in (0..=tail_len - 22).rev() {
        if tail[i..i + 4] == *b"PK\x05\x06" {
            let comment_len = u16::from_le_bytes([tail[i + 20], tail[i + 21]]) as usize;
            if i + 22 + comment_len == tail_len {
                eocd_rel = Some(i);
                break;
            }
        }
    }
    let Some(rel) = eocd_rel else {
        return Err(FsErrorKind::Verification.into());
    };
    let e = &tail[rel..rel + 22];
    let disk_no = u16::from_le_bytes([e[4], e[5]]);
    let cd_disk = u16::from_le_bytes([e[6], e[7]]);
    let disk_count = u16::from_le_bytes([e[8], e[9]]);
    let total_count = u16::from_le_bytes([e[10], e[11]]);
    let cd_size = u32::from_le_bytes([e[12], e[13], e[14], e[15]]);
    let cd_offset = u32::from_le_bytes([e[16], e[17], e[18], e[19]]);

    let eocd_offset = tail_start + rel as u64;
    let has_zip64_locator = if rel >= 20 {
        tail[rel - 20..rel - 16] == *b"PK\x06\x07"
    } else if eocd_offset >= 20 {
        let mut sig = [0u8; 4];
        file.seek(SeekFrom::Start(eocd_offset - 20))
            .map_err(io_fail)?;
        file.read_exact(&mut sig).map_err(io_fail)?;
        sig == *b"PK\x06\x07"
    } else {
        false
    };
    if has_zip64_locator
        || disk_no != 0
        || cd_disk != 0
        || disk_count == u16::MAX
        || total_count == u16::MAX
        || cd_size == u32::MAX
        || cd_offset == u32::MAX
    {
        return Err(limit());
    }
    if usize::from(total_count.max(disk_count)) > MAX_ENTRIES
        || u64::from(cd_size) > 8 * 1024 * 1024
    {
        return Err(limit());
    }
    let cd_end = u64::from(cd_offset)
        .checked_add(u64::from(cd_size))
        .ok_or(FsErrorKind::Verification)?;
    if cd_end != eocd_offset {
        return Err(FsErrorKind::Verification.into());
    }
    if cd_size > 0 {
        let mut cd_sig = [0u8; 4];
        file.seek(SeekFrom::Start(u64::from(cd_offset)))
            .map_err(io_fail)?;
        file.read_exact(&mut cd_sig).map_err(io_fail)?;
        if cd_sig != *b"PK\x01\x02" {
            return Err(FsErrorKind::Verification.into());
        }
    }
    file.seek(SeekFrom::Start(0)).map_err(io_fail)?;
    Ok(())
}

struct Counted<R> {
    inner: R,
    count: u64,
    compressed: Option<u64>,
    bomb: bool,
}
impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count = self.count.saturating_add(n as u64);
        if let Some(compressed) = self.compressed {
            if self.count > BOMB_MIN_EXPANDED && self.count / compressed.max(1) > BOMB_MAX_RATIO {
                self.bomb = true;
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(n)
    }
}

fn seven_error(e: sevenz_rust2::Error) -> ArchiveFailure {
    match e {
        sevenz_rust2::Error::MaxMemLimited { .. }
        | sevenz_rust2::Error::Unsupported(_)
        | sevenz_rust2::Error::UnsupportedCompressionMethod(_)
        | sevenz_rust2::Error::PasswordRequired => limit(),
        _ => ArchiveFailure::Fs(FsErrorKind::Verification),
    }
}
fn mode_allowed(mode: u32, dir: bool) -> Result<()> {
    let kind = mode & 0o170000;
    if kind != 0 && kind != if dir { 0o040000 } else { 0o100000 } {
        return Err(limit());
    }
    Ok(())
}

// All decoders call this same sink; no library is permitted to create filesystem paths.
fn decode(
    platform: &dyn FsPlatform,
    path: &Path,
    metadata: &NodeMetadata,
    check_ratio: bool,
    mut visit: impl FnMut(&str, bool, u64, &mut dyn Read, Option<&mut BombGuard>) -> Result<()>,
) -> Result<()> {
    if metadata.identity.is_empty()
        || metadata.kind != NodeKind::File
        || metadata.size > MAX_ARCHIVE
    {
        return Err(limit());
    }
    let mut guard = check_ratio.then(|| BombGuard::new(metadata.size));
    let mut declared_total = 0u64;
    let mut file = platform.open_read(path, metadata).map_err(io_fail)?;
    let mut magic = [0u8; 6];
    file.read_exact(&mut magic).map_err(invalid)?;
    file.seek(SeekFrom::Start(0)).map_err(io_fail)?;
    if magic.starts_with(b"PK") {
        zip_preflight(&mut file)?;
        let mut zip = zip::ZipArchive::new(file).map_err(invalid)?;
        if zip.metadata().has_duplicate_names() {
            return Err(FsErrorKind::Conflict.into());
        }
        zip.validate_header_consistency().map_err(invalid)?;
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index).map_err(invalid)?;
            let dir = entry.is_dir();
            mode_allowed(entry.unix_mode().unwrap_or(0), dir)?;
            if zip::HasZipMetadata::get_metadata(&entry).external_attributes & 0x440 != 0 {
                return Err(limit());
            }
            if entry.encrypted() {
                return Err(limit());
            }
            let name = entry.name().map_err(invalid)?.into_owned();
            let size = entry.size();
            if let Some(bomb) = guard.as_ref() {
                declared_total = declared_total.checked_add(size).ok_or_else(limit)?;
                bomb.check_total(declared_total)?;
            }
            visit(&name, dir, size, &mut entry, guard.as_mut())?;
        }
    } else if magic == *b"7z\xbc\xaf\x27\x1c" {
        let mut seven = sevenz_rust2::ArchiveReader::new_with_memory_limit(
            file,
            sevenz_rust2::Password::empty(),
            MEMORY_KB,
        )
        .map_err(seven_error)?;
        seven.set_thread_count(1);
        let mut names = Names::default();
        for entry in &seven.archive().files {
            if let Some(bomb) = guard.as_ref() {
                declared_total = declared_total.checked_add(entry.size).ok_or_else(limit)?;
                bomb.check_total(declared_total)?;
            }
            names.add(&entry.name, entry.is_directory, entry.size)?;
            if entry.is_anti_item
                || (entry.has_windows_attributes && entry.windows_attributes & 0x440 != 0)
            {
                return Err(limit());
            }
            if entry.has_windows_attributes && entry.windows_attributes & 0x8000 != 0 {
                mode_allowed(entry.windows_attributes >> 16, entry.is_directory)?;
            }
        }
        let mut failure = None;
        seven
            .for_each_entries(|entry, reader| {
                if let Err(err) = visit(
                    &entry.name,
                    entry.is_directory,
                    entry.size,
                    reader,
                    guard.as_mut(),
                ) {
                    failure = Some(err);
                    return Err(io::Error::from(io::ErrorKind::InvalidData).into());
                }
                Ok(true)
            })
            .map_err(|e| failure.unwrap_or_else(|| seven_error(e)))?;
    } else if magic.starts_with(b"\x1f\x8b") {
        let gzip = flate2::read::MultiGzDecoder::new(file).take(MAX_TAR + 1);
        let mut tar = tar::Archive::new(Counted {
            inner: gzip,
            count: 0,
            compressed: check_ratio.then_some(metadata.size.max(1)),
            bomb: false,
        });
        let mut required_end = 1024u64;
        let mut loop_err: Option<ArchiveFailure> = None;
        match tar.entries() {
            Ok(entries) => {
                for entry in entries.raw(true) {
                    let mut entry = match entry {
                        Ok(entry) => entry,
                        Err(_) => {
                            loop_err = Some(ArchiveFailure::Fs(FsErrorKind::Verification));
                            break;
                        }
                    };
                    let kind = entry.header().entry_type();
                    if !kind.is_file() && !kind.is_dir() {
                        loop_err = Some(limit());
                        break;
                    }
                    if entry.header().link_name_bytes().is_some() {
                        loop_err = Some(limit());
                        break;
                    }
                    let path = entry.path_bytes();
                    let name = match std::str::from_utf8(&path) {
                        Ok(s) => s.to_owned(),
                        Err(_) => {
                            loop_err = Some(ArchiveFailure::Fs(FsErrorKind::InvalidPath));
                            break;
                        }
                    };
                    let size = entry.size();
                    if let Some(bomb) = guard.as_ref() {
                        match declared_total.checked_add(size) {
                            Some(next) => {
                                declared_total = next;
                                if let Err(err) = bomb.check_total(declared_total) {
                                    loop_err = Some(err);
                                    break;
                                }
                            }
                            None => {
                                loop_err = Some(limit());
                                break;
                            }
                        }
                    }
                    match entry
                        .raw_file_position()
                        .checked_add(size.div_ceil(512) * 512)
                        .and_then(|v| v.checked_add(1024))
                    {
                        Some(end) => required_end = end,
                        None => {
                            loop_err = Some(limit());
                            break;
                        }
                    }
                    if let Err(err) = visit(&name, kind.is_dir(), size, &mut entry, guard.as_mut())
                    {
                        loop_err = Some(err);
                        break;
                    }
                }
            }
            Err(_) => loop_err = Some(ArchiveFailure::Fs(FsErrorKind::Verification)),
        }
        let mut remainder = tar.into_inner();
        if remainder.bomb {
            return Err(ArchiveFailure::BombSuspected);
        }
        if let Some(err) = loop_err {
            return Err(err);
        }
        // Consume gzip trailer/CRC; only bounded zero tar padding may follow the end marker.
        let max_end = required_end.saturating_add(MAX_TAR_TRAILING_ZEROS);
        let mut buf = [0u8; 65536];
        loop {
            let n = match remainder.read(&mut buf) {
                Ok(n) => n,
                Err(_) if remainder.bomb => return Err(ArchiveFailure::BombSuspected),
                Err(err) => return Err(invalid(err)),
            };
            if n == 0 {
                break;
            }
            if buf[..n].iter().any(|b| *b != 0) {
                return Err(FsErrorKind::Verification.into());
            }
            if remainder.count > max_end {
                return Err(limit());
            }
        }
        if remainder.inner.limit() == 0 {
            return Err(limit());
        }
        if remainder.count < required_end || remainder.count % 512 != 0 {
            return Err(FsErrorKind::Verification.into());
        }
    } else {
        return Err(FsErrorKind::Verification.into());
    }
    if platform.inspect(path).map_err(io_fail)? != *metadata {
        return Err(FsErrorKind::SourceChanged.into());
    }
    Ok(())
}

/// Compress one file or directory (including its basename). Target is a complete absent leaf
/// with existing parents. Read back every entry and SHA256 before atomic no-replace publication.
/// Sources remain untouched even on success; conflict policy belongs to the future Executor.
pub fn compress(
    platform: &dyn FsPlatform,
    source: &Path,
    target: &Path,
    format: ArchiveFormat,
    control: &mut dyn OperationControl,
) -> std::result::Result<(), FsError> {
    let expected = snapshot(platform, source).map_err(|k| archive_error(k, false))?;
    compress_verified(platform, source, target, format, &expected, control)
}

pub fn compress_verified(
    platform: &dyn FsPlatform,
    source: &Path,
    target: &Path,
    format: ArchiveFormat,
    expected: &Manifest,
    control: &mut dyn OperationControl,
) -> std::result::Result<(), FsError> {
    let mut owned = OwnedArtifacts::new(platform);
    let result = (|| -> Result<()> {
        checked_paths(platform, source, target)?;
        let original = expected.clone();
        if snapshot(platform, source)? != original {
            return Err(FsErrorKind::SourceChanged.into());
        }
        let expected = expected_contents(source, &original)?;
        let temp = temporary(target)?;
        let mut file = owned.create_file(&temp).map_err(io_fail)?;
        encode(
            platform, source, &temp, &mut file, format, &original, control,
        )?;
        file.sync_all().map_err(io_fail)?;
        drop(file);
        control.checkpoint(Checkpoint::BeforeVerify, source, &temp)?;
        let published = archive_manifest(platform, &temp)?;
        let metadata = &published.entries[Path::new("")].metadata;
        let mut header = [0u8; 6];
        platform
            .open_read(&temp, metadata)
            .map_err(io_fail)?
            .read_exact(&mut header)
            .map_err(invalid)?;
        let correct_format = match format {
            ArchiveFormat::Zip => header.starts_with(b"PK\x03\x04"),
            ArchiveFormat::SevenZip => header == *b"7z\xbc\xaf\x27\x1c",
            ArchiveFormat::TarGz => header.starts_with(b"\x1f\x8b"),
        };
        if !correct_format {
            return Err(FsErrorKind::Verification.into());
        }
        let mut actual = Contents::new();
        let mut names = Names::default();
        decode(
            platform,
            &temp,
            metadata,
            false,
            |raw, dir, size, reader, _| {
                let n = names.add(raw, dir, size)?;
                let hash = stream(reader, &mut io::sink(), size, None, control, source, &temp)?;
                actual.insert(
                    n,
                    Content {
                        dir,
                        size,
                        hash: if dir { None } else { Some(hash) },
                    },
                );
                Ok(())
            },
        )?;
        if actual != expected {
            return Err(FsErrorKind::Verification.into());
        }
        if snapshot(platform, source)? != original {
            return Err(FsErrorKind::SourceChanged.into());
        }
        control.checkpoint(Checkpoint::BeforePublish, source, &temp)?;
        owned.publish(&temp, target, &published).map_err(io_fail)
    })();
    result.map_err(|failure| {
        let mut e = archive_error(failure, false);
        e.cleanup_failures = owned.cleanup();
        e
    })
}
fn archive_manifest(platform: &dyn FsPlatform, path: &Path) -> Result<Manifest> {
    let metadata = platform.inspect(path).map_err(io_fail)?;
    if metadata.identity.is_empty()
        || metadata.kind != NodeKind::File
        || metadata.size > MAX_ARCHIVE
    {
        return Err(limit());
    }
    let mut reader = platform.open_read(path, &metadata).map_err(io_fail)?;
    let mut digest = Sha256::new();
    let mut count = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        let n = reader.read(&mut buf).map_err(io_fail)?;
        if n == 0 {
            break;
        }
        count = count
            .checked_add(n as u64)
            .filter(|v| *v <= metadata.size)
            .ok_or(FsErrorKind::Verification)?;
        digest.update(&buf[..n]);
    }
    if count != metadata.size {
        return Err(FsErrorKind::Verification.into());
    }
    if platform.inspect(path).map_err(io_fail)? != metadata {
        return Err(FsErrorKind::SourceChanged.into());
    }
    Ok(Manifest {
        entries: BTreeMap::from([(
            PathBuf::new(),
            Entry {
                metadata,
                sha256: Some(digest.finalize().into()),
            },
        )]),
    })
}

/// Detect ZIP/7z/gzip by signature, extract into an exclusive sibling directory and publish
/// only a complete verified owned manifest. Never merges into an existing destination.
/// Filesystem authority may fail closed with Unsupported; no production adapter is supplied.
pub fn extract(
    platform: &dyn FsPlatform,
    source: &Path,
    target: &Path,
    control: &mut dyn OperationControl,
) -> std::result::Result<(), FsError> {
    let expected = archive_manifest(platform, source).map_err(|k| archive_error(k, false))?;
    extract_verified(platform, source, target, &expected, control)
}

pub fn extract_verified(
    platform: &dyn FsPlatform,
    source: &Path,
    target: &Path,
    expected: &Manifest,
    control: &mut dyn OperationControl,
) -> std::result::Result<(), FsError> {
    let mut owned = OwnedArtifacts::new(platform);
    let result = (|| -> Result<()> {
        checked_paths(platform, source, target)?;
        if archive_manifest(platform, source)? != *expected {
            return Err(FsErrorKind::SourceChanged.into());
        }
        let metadata = expected
            .entries
            .get(Path::new(""))
            .ok_or(FsErrorKind::Verification)?
            .metadata
            .clone();
        let temp = temporary(target)?;
        owned.create_dir(&temp).map_err(io_fail)?;
        let mut names = Names::default();
        let mut contents = Contents::new();
        let mut directories = std::collections::BTreeSet::new();
        decode(
            platform,
            source,
            &metadata,
            true,
            |raw, dir, size, reader, guard| {
                let n = names.add(raw, dir, size)?;
                let parts: Vec<_> = n.split('/').collect();
                for i in 1..=parts.len() {
                    if i != parts.len() || dir {
                        let parent = parts[..i].join("/");
                        if directories.insert(parent.clone()) {
                            owned.create_dir(&temp.join(&parent)).map_err(io_fail)?;
                        }
                    }
                }
                let path = temp.join(&n);
                let hash = if dir {
                    stream(reader, &mut io::sink(), size, guard, control, source, &temp)?
                } else {
                    let mut out = owned.create_file(&path).map_err(io_fail)?;
                    let hash = stream(reader, &mut out, size, guard, control, source, &temp)?;
                    out.sync_all().map_err(io_fail)?;
                    hash
                };
                contents.insert(
                    n,
                    Content {
                        dir,
                        size,
                        hash: if dir { None } else { Some(hash) },
                    },
                );
                Ok(())
            },
        )?;
        control.checkpoint(Checkpoint::BeforeVerify, source, &temp)?;
        let manifest = snapshot(platform, &temp)?;
        if manifest.entries.len() != names.nodes.len() + 1 {
            return Err(FsErrorKind::Verification.into());
        }
        for (n, (_, dir, _)) in &names.nodes {
            let original = &names.nodes[n].0;
            let e = manifest
                .entries
                .get(Path::new(original))
                .ok_or(FsErrorKind::Verification)?;
            if (e.metadata.kind == NodeKind::Directory) != *dir {
                return Err(FsErrorKind::Verification.into());
            }
            if let Some(content) = contents.get(original) {
                if e.sha256 != content.hash || (!dir && e.metadata.size != content.size) {
                    return Err(FsErrorKind::Verification.into());
                }
            }
        }
        control.checkpoint(Checkpoint::BeforePublish, source, &temp)?;
        if archive_manifest(platform, source)? != *expected {
            return Err(FsErrorKind::SourceChanged.into());
        }
        owned.publish(&temp, target, &manifest).map_err(io_fail)
    })();
    result.map_err(|failure| {
        let mut e = archive_error(failure, false);
        e.cleanup_failures = owned.cleanup();
        e
    })
}

/// Fully decode and validate untrusted archive names/content before preview approval.
/// Does not create outputs; execution revalidates the frozen source manifest.
pub fn preview_extract(
    platform: &dyn FsPlatform,
    source: &Path,
) -> std::result::Result<(), FsError> {
    let result = (|| -> Result<()> {
        let m = platform.inspect(source).map_err(io_fail)?;
        let mut names = Names::default();
        decode(
            platform,
            source,
            &m,
            true,
            |raw, dir, size, reader, guard| {
                names.add(raw, dir, size)?;
                stream(
                    reader,
                    &mut io::sink(),
                    size,
                    guard,
                    &mut NoCancellation,
                    source,
                    source,
                )?;
                Ok(())
            },
        )
    })();
    result.map_err(|failure| archive_error(failure, false))
}
