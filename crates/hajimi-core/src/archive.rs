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
type Result<T> = std::result::Result<T, FsErrorKind>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Content {
    dir: bool,
    size: u64,
    hash: Option<[u8; 32]>,
}
type Contents = BTreeMap<String, Content>;

fn invalid<T>(_: T) -> FsErrorKind {
    FsErrorKind::Verification
}
fn limit() -> FsErrorKind {
    FsErrorKind::Unsupported
}

// Validate original text before host-specific Path normalization; never repair an unsafe name.
fn name(raw: &str, dir: bool) -> Result<String> {
    let raw = if dir {
        raw.strip_suffix('/').unwrap_or(raw)
    } else {
        raw
    };
    if raw.is_empty() || raw.len() > 1024 || raw.contains('\\') || raw.split('/').count() > 32 {
        return Err(FsErrorKind::InvalidPath);
    }
    for part in raw.split('/') {
        let stem = part.split('.').next().unwrap_or("").to_uppercase();
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with(['.', ' '])
            || part
                .chars()
                .any(|c| c.is_control() || matches!(c, ':' | '<' | '>' | '"' | '|' | '?' | '*'))
            || matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || ["COM", "LPT"].iter().any(|p| {
                stem.strip_prefix(p).is_some_and(|s| {
                    matches!(
                        s,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
            })
        {
            return Err(FsErrorKind::InvalidPath);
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
                        return Err(FsErrorKind::Conflict);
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
        output.write_all(&buffer[..n]).map_err(io_kind)?;
        digest.update(&buffer[..n]);
        control.checkpoint(Checkpoint::CopyChunk, source, target)?;
    }
    if count != expected {
        return Err(FsErrorKind::Verification);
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
        let metadata = p.inspect(path).map_err(io_kind)?;
        if metadata.identity.is_empty() || metadata.kind == NodeKind::Unsupported {
            return Err(limit());
        }
        let sha256 = if metadata.kind == NodeKind::File {
            *total = total
                .checked_add(metadata.size)
                .filter(|v| *v <= MAX_TOTAL)
                .ok_or_else(limit)?;
            let hash = stream(
                &mut p.open_read(path, &metadata).map_err(io_kind)?,
                &mut io::sink(),
                metadata.size,
                &mut NoCancellation,
                path,
                path,
            )?;
            if p.inspect(path).map_err(io_kind)? != metadata {
                return Err(FsErrorKind::SourceChanged);
            }
            Some(hash)
        } else {
            None
        };
        let dir = metadata.kind == NodeKind::Directory;
        entries.insert(rel.to_owned(), Entry { metadata, sha256 });
        if dir {
            let mut children = p.children(path).map_err(io_kind)?;
            if children.len() > MAX_ENTRIES {
                return Err(limit());
            }
            children.sort();
            for child in children {
                if child.parent() != Some(path) {
                    return Err(FsErrorKind::InvalidPath);
                }
                let leaf = child
                    .file_name()
                    .and_then(|s| s.to_str())
                    .ok_or(FsErrorKind::InvalidPath)?;
                name(leaf, false)?;
                let next = rel.join(leaf);
                if entries.contains_key(&next) {
                    return Err(FsErrorKind::Conflict);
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
        .map(|c| c.as_os_str().to_str().ok_or(FsErrorKind::InvalidPath))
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
                            .map_err(io_kind)?,
                        &mut writer,
                        content.size,
                        control,
                        source,
                        temp,
                    )?;
                    if Some(hash) != content.hash {
                        return Err(FsErrorKind::SourceChanged);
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
                            .map_err(io_kind)?
                            .take(content.size + 1),
                        control,
                        source,
                        temp,
                        failure: None,
                    };
                    let result = writer.append(&header, &mut reader);
                    if let Some(kind) = reader.failure {
                        return Err(kind);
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
                            .map_err(io_kind)?
                            .take(content.size + 1),
                        control,
                        source,
                        temp,
                        failure: None,
                    };
                    let result = writer.push_archive_entry(e, Some(&mut reader));
                    if let Some(kind) = reader.failure {
                        return Err(kind);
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

// The public indexed ZIP reader allocates from EOCD counts before exposing len().
// Bound every candidate (including fallback candidates) before invoking it. ZIP64 is
// deliberately unsupported until a bounded public metadata iterator is available.
fn zip_preflight(file: &mut BoundFile) -> Result<()> {
    let mut window = [0u8; 65536 + 21];
    let mut carry = 0;
    loop {
        let n = file.read(&mut window[carry..]).map_err(io_kind)?;
        let len = carry + n;
        for i in 0..len.saturating_sub(3) {
            if window[i..i + 4] == *b"PK\x06\x06" || window[i..i + 4] == *b"PK\x06\x07" {
                return Err(limit());
            }
            if window[i..i + 4] == *b"PK\x05\x06" && i + 22 <= len {
                let e = &window[i..i + 22];
                let count = u16::from_le_bytes([e[10], e[11]]) as usize;
                let disk_count = u16::from_le_bytes([e[8], e[9]]) as usize;
                let size = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as u64;
                if count.max(disk_count) > MAX_ENTRIES || size > 8 * 1024 * 1024 {
                    return Err(limit());
                }
            }
        }
        if n == 0 {
            break;
        }
        carry = len.min(21);
        window.copy_within(len - carry..len, 0);
    }
    file.seek(SeekFrom::Start(0)).map_err(io_kind)?;
    Ok(())
}

struct Counted<R> {
    inner: R,
    count: u64,
}
impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count += n as u64;
        Ok(n)
    }
}

fn seven_error(e: sevenz_rust2::Error) -> FsErrorKind {
    match e {
        sevenz_rust2::Error::MaxMemLimited { .. }
        | sevenz_rust2::Error::Unsupported(_)
        | sevenz_rust2::Error::UnsupportedCompressionMethod(_)
        | sevenz_rust2::Error::PasswordRequired => limit(),
        _ => FsErrorKind::Verification,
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
    mut visit: impl FnMut(&str, bool, u64, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    if metadata.kind != NodeKind::File || metadata.size > MAX_ARCHIVE {
        return Err(limit());
    }
    let mut file = platform.open_read(path, metadata).map_err(io_kind)?;
    let mut magic = [0u8; 6];
    file.read_exact(&mut magic).map_err(invalid)?;
    file.seek(SeekFrom::Start(0)).map_err(io_kind)?;
    if magic.starts_with(b"PK") {
        zip_preflight(&mut file)?;
        let mut zip = zip::ZipArchive::new(file).map_err(invalid)?;
        if zip.metadata().has_duplicate_names() {
            return Err(FsErrorKind::Conflict);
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
            visit(&name, dir, size, &mut entry)?;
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
                if let Err(kind) = visit(&entry.name, entry.is_directory, entry.size, reader) {
                    failure = Some(kind);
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
        });
        let mut required_end = 1024u64;
        for entry in tar.entries().map_err(invalid)?.raw(true) {
            let mut entry = entry.map_err(invalid)?;
            let kind = entry.header().entry_type();
            if !kind.is_file() && !kind.is_dir() {
                return Err(limit());
            }
            if entry.header().link_name_bytes().is_some() {
                return Err(limit());
            }
            let path = entry.path_bytes();
            let name = std::str::from_utf8(&path)
                .map_err(|_| FsErrorKind::InvalidPath)?
                .to_owned();
            let size = entry.size();
            required_end = entry
                .raw_file_position()
                .checked_add(size.div_ceil(512) * 512)
                .and_then(|v| v.checked_add(1024))
                .ok_or_else(limit)?;
            visit(&name, kind.is_dir(), size, &mut entry)?;
        }
        // Consume gzip trailer/CRC; only zero tar padding may follow the end marker.
        let mut remainder = tar.into_inner();
        let mut buf = [0u8; 65536];
        loop {
            let n = remainder.read(&mut buf).map_err(invalid)?;
            if n == 0 {
                break;
            }
            if buf[..n].iter().any(|b| *b != 0) {
                return Err(FsErrorKind::Verification);
            }
        }
        if remainder.inner.limit() == 0 {
            return Err(limit());
        }
        if remainder.count < required_end || remainder.count % 512 != 0 {
            return Err(FsErrorKind::Verification);
        }
    } else {
        return Err(FsErrorKind::Verification);
    }
    if platform.inspect(path).map_err(io_kind)? != *metadata {
        return Err(FsErrorKind::SourceChanged);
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
    let expected = snapshot(platform, source).map_err(|k| error(k, false))?;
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
    let result = (|| {
        checked_paths(platform, source, target)?;
        let original = expected.clone();
        if snapshot(platform, source)? != original {
            return Err(FsErrorKind::SourceChanged);
        }
        let expected = expected_contents(source, &original)?;
        let temp = temporary(target)?;
        let mut file = owned.create_file(&temp).map_err(io_kind)?;
        encode(
            platform, source, &temp, &mut file, format, &original, control,
        )?;
        file.sync_all().map_err(io_kind)?;
        drop(file);
        control.checkpoint(Checkpoint::BeforeVerify, source, &temp)?;
        let published = archive_manifest(platform, &temp)?;
        let metadata = &published.entries[Path::new("")].metadata;
        let mut header = [0u8; 6];
        platform
            .open_read(&temp, metadata)
            .map_err(io_kind)?
            .read_exact(&mut header)
            .map_err(invalid)?;
        let correct_format = match format {
            ArchiveFormat::Zip => header.starts_with(b"PK\x03\x04"),
            ArchiveFormat::SevenZip => header == *b"7z\xbc\xaf\x27\x1c",
            ArchiveFormat::TarGz => header.starts_with(b"\x1f\x8b"),
        };
        if !correct_format {
            return Err(FsErrorKind::Verification);
        }
        let mut actual = Contents::new();
        let mut names = Names::default();
        decode(platform, &temp, metadata, |raw, dir, size, reader| {
            let n = names.add(raw, dir, size)?;
            let hash = stream(reader, &mut io::sink(), size, control, source, &temp)?;
            actual.insert(
                n,
                Content {
                    dir,
                    size,
                    hash: if dir { None } else { Some(hash) },
                },
            );
            Ok(())
        })?;
        if actual != expected {
            return Err(FsErrorKind::Verification);
        }
        if snapshot(platform, source)? != original {
            return Err(FsErrorKind::SourceChanged);
        }
        control.checkpoint(Checkpoint::BeforePublish, source, &temp)?;
        owned.publish(&temp, target, &published).map_err(io_kind)
    })();
    result.map_err(|kind| {
        let mut e = error(kind, false);
        e.cleanup_failures = owned.cleanup();
        e
    })
}
fn archive_manifest(platform: &dyn FsPlatform, path: &Path) -> Result<Manifest> {
    let metadata = platform.inspect(path).map_err(io_kind)?;
    if metadata.kind != NodeKind::File || metadata.size > MAX_ARCHIVE {
        return Err(limit());
    }
    let mut reader = platform.open_read(path, &metadata).map_err(io_kind)?;
    let mut digest = Sha256::new();
    let mut count = 0u64;
    let mut buf = [0u8; 65536];
    loop {
        let n = reader.read(&mut buf).map_err(io_kind)?;
        if n == 0 {
            break;
        }
        count = count
            .checked_add(n as u64)
            .filter(|v| *v <= metadata.size)
            .ok_or(FsErrorKind::Verification)?;
        digest.update(&buf[..n]);
    }
    if count != metadata.size || platform.inspect(path).map_err(io_kind)? != metadata {
        return Err(FsErrorKind::Verification);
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
    let expected = snapshot(platform, source).map_err(|k| error(k, false))?;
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
    let result = (|| {
        checked_paths(platform, source, target)?;
        if snapshot(platform, source)? != *expected {
            return Err(FsErrorKind::SourceChanged);
        }
        let metadata = expected
            .entries
            .get(Path::new(""))
            .ok_or(FsErrorKind::Verification)?
            .metadata
            .clone();
        let temp = temporary(target)?;
        owned.create_dir(&temp).map_err(io_kind)?;
        let mut names = Names::default();
        let mut contents = Contents::new();
        let mut directories = std::collections::BTreeSet::new();
        decode(platform, source, &metadata, |raw, dir, size, reader| {
            let n = names.add(raw, dir, size)?;
            let parts: Vec<_> = n.split('/').collect();
            for i in 1..=parts.len() {
                if i != parts.len() || dir {
                    let parent = parts[..i].join("/");
                    if directories.insert(parent.clone()) {
                        owned.create_dir(&temp.join(&parent)).map_err(io_kind)?;
                    }
                }
            }
            let path = temp.join(&n);
            let hash = if dir {
                stream(reader, &mut io::sink(), size, control, source, &temp)?
            } else {
                let mut out = owned.create_file(&path).map_err(io_kind)?;
                let hash = stream(reader, &mut out, size, control, source, &temp)?;
                out.sync_all().map_err(io_kind)?;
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
        })?;
        control.checkpoint(Checkpoint::BeforeVerify, source, &temp)?;
        let manifest = snapshot(platform, &temp)?;
        if manifest.entries.len() != names.nodes.len() + 1 {
            return Err(FsErrorKind::Verification);
        }
        for (n, (_, dir, _)) in &names.nodes {
            let original = &names.nodes[n].0;
            let e = manifest
                .entries
                .get(Path::new(original))
                .ok_or(FsErrorKind::Verification)?;
            if (e.metadata.kind == NodeKind::Directory) != *dir {
                return Err(FsErrorKind::Verification);
            }
            if let Some(content) = contents.get(original) {
                if e.sha256 != content.hash || (!dir && e.metadata.size != content.size) {
                    return Err(FsErrorKind::Verification);
                }
            }
        }
        control.checkpoint(Checkpoint::BeforePublish, source, &temp)?;
        if snapshot(platform, source)? != *expected {
            return Err(FsErrorKind::SourceChanged);
        }
        owned.publish(&temp, target, &manifest).map_err(io_kind)
    })();
    result.map_err(|kind| {
        let mut e = error(kind, false);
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
    let result = (|| {
        let m = platform.inspect(source).map_err(io_kind)?;
        let mut names = Names::default();
        decode(platform, source, &m, |raw, dir, size, reader| {
            names.add(raw, dir, size)?;
            stream(
                reader,
                &mut io::sink(),
                size,
                &mut NoCancellation,
                source,
                source,
            )?;
            Ok(())
        })
    })();
    result.map_err(|kind| error(kind, false))
}
