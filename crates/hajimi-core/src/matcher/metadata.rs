//! On-demand, read-only file observations. No IO occurs until an accessor is called.
use super::{
    basic::{config_error, BasicCondition},
    extractors::{
        self, MetadataExtractor, Mp3Id3Extractor, OfficeTextExtractor, PdfTextExtractor,
        MAX_EXTRACTED_TEXT_BYTES,
    },
    Candidate,
};
use crate::{
    fs_ops::{BoundFile, FsPlatform, NodeKind, NodeMetadata},
    AudioTagField, Condition, CoreError, FilterMode, Rule, TargetKind,
};
use sha2::{Digest, Sha256};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, HashSet},
    fs::{File, Metadata},
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

const EXIF_LIMIT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_HASH_BYTES: u64 = 512 * 1024 * 1024;
const JPEG_APP1_MAX_BYTES: usize = 64 * 1024;
const JPEG_MAX_MARKERS: usize = 128;
const JPEG_MAX_HEADER_SCAN_BYTES: u64 = 1024 * 1024;
const JPEG_MAX_FILL_BYTES: usize = 64;
const MAX_TIFF_IFDS: usize = 16;
const MAX_TIFF_ENTRIES: usize = 4096;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_GPS_IFD: u16 = 0x8825;
const TAG_INTEROP_IFD: u16 = 0xa005;

/// Explicit source observations for virtual planning; None is unavailable, never a disk fallback.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileObservations {
    pub sha256: Option<String>,
    pub text: Option<String>,
    pub exif: std::collections::BTreeMap<String, String>,
    pub audio_tags: std::collections::BTreeMap<AudioTagField, String>,
}

/// One candidate, one lifetime of observations; successes AND failures are cached separately.
/// Recreate the context to observe changes. Construction does no IO; directories never read.
/// Text is whole-file UTF-8 with no controls except tab/CR/LF, limited by caller bytes
/// (not characters). Oversized/invalid/binary data is unavailable, never a prefix match.
/// EXIF accepts JPEG/TIFF magic only: JPEG stream-scans only the APP1 Exif header (<= 64 KiB),
/// TIFF is bounded to 16 MiB, and TIFF IFD tables are pre-validated before parsing.
/// Reads check regular-file size and same-handle size/mtime before and after; growth is
/// bounded during IO too. SHA streams at most the initial file length + one probe byte.
/// This is NOT an atomic snapshot: same-size writes with unchanged/coarse mtime, symlinks,
/// path replacement and changes between independent caches are not excluded. The caller
/// binds the candidate path and must revalidate before execution; no OS locking is used.
pub struct LazyFileContext<'a> {
    candidate: Candidate<'a>,
    observations: Option<&'a FileObservations>,
    platform: Option<&'a dyn FsPlatform>,
    text_limit_bytes: u64,
    hash: OnceCell<Option<String>>,
    text: OnceCell<Option<String>>,
    exif: OnceCell<Option<exif::Exif>>,
    audio_tags: OnceCell<Option<BTreeMap<AudioTagField, String>>>,
}

enum OpenedFile {
    Platform { file: BoundFile, meta: NodeMetadata },
    Std { file: File, meta: Metadata },
}

impl OpenedFile {
    fn len(&self) -> u64 {
        match self {
            Self::Platform { meta, .. } => meta.size,
            Self::Std { meta, .. } => meta.len(),
        }
    }

    fn is_unchanged(&self, platform: Option<&dyn FsPlatform>, path: &Path) -> bool {
        match self {
            Self::Platform { meta, .. } => platform
                .and_then(|p| p.inspect(path).ok())
                .is_some_and(|after| after == *meta),
            Self::Std { file, meta } => file
                .metadata()
                .ok()
                .is_some_and(|after| unchanged(meta, &after)),
        }
    }
}

impl Read for OpenedFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Platform { file, .. } => file.read(buf),
            Self::Std { file, .. } => file.read(buf),
        }
    }
}

impl Seek for OpenedFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Platform { file, .. } => file.seek(pos),
            Self::Std { file, .. } => file.seek(pos),
        }
    }
}

impl<'a> LazyFileContext<'a> {
    pub fn new(candidate: Candidate<'a>, text_limit_bytes: u64) -> Self {
        Self {
            candidate,
            observations: None,
            platform: None,
            text_limit_bytes,
            hash: OnceCell::new(),
            text: OnceCell::new(),
            exif: OnceCell::new(),
            audio_tags: OnceCell::new(),
        }
    }

    /// Construct a context that routes all file reads through `FsPlatform` (preserving
    /// reparse-point refusal, no cloud placeholder hydration, and ancestor binding).
    pub fn with_platform(
        candidate: Candidate<'a>,
        text_limit_bytes: u64,
        platform: &'a dyn FsPlatform,
    ) -> Self {
        Self {
            candidate,
            observations: None,
            platform: Some(platform),
            text_limit_bytes,
            hash: OnceCell::new(),
            text: OnceCell::new(),
            exif: OnceCell::new(),
            audio_tags: OnceCell::new(),
        }
    }

    /// Pre-populate an already-verified single-file SHA-256 hex digest to avoid redundant hashing.
    pub fn with_prefilled_sha256(self, sha256: Option<String>) -> Self {
        if let Some(hex) = sha256 {
            let _ = self.hash.set(Some(hex));
        }
        self
    }

    /// No IO, including when an observation is missing. The path is only for matching.
    pub fn from_observations(candidate: Candidate<'a>, observations: &'a FileObservations) -> Self {
        let mut context = Self::new(candidate, 0);
        context.observations = Some(observations);
        context
    }

    pub(crate) fn cached_sha256(&self) -> Option<&str> {
        self.hash.get().and_then(|v| v.as_deref())
    }

    pub(crate) fn cached_text(&self) -> Option<&str> {
        self.text.get().and_then(|v| v.as_deref())
    }

    pub(crate) fn has_cached_exif(&self) -> bool {
        self.exif.get().is_some_and(Option::is_some)
    }

    pub(crate) fn cached_audio_tags(&self) -> Option<&BTreeMap<AudioTagField, String>> {
        self.audio_tags.get().and_then(Option::as_ref)
    }

    /// Lazily extract and cache all audio ID3 tags for supported audio files (`.mp3`).
    pub fn audio_tags(&self) -> Option<&BTreeMap<AudioTagField, String>> {
        if self.candidate.is_dir {
            return None;
        }
        if let Some(observations) = self.observations {
            return (!observations.audio_tags.is_empty()).then_some(&observations.audio_tags);
        }
        self.audio_tags
            .get_or_init(|| {
                let ext = extractors::extension_lower(self.candidate.path)?;
                let extractor = Mp3Id3Extractor;
                if !extractor.supports_extension(&ext) {
                    return None;
                }
                let mut file = self.open()?;
                let file_len = file.len();
                let tags = extractor.extract_audio_tags(&mut file, file_len, &ext)?;
                if !file.is_unchanged(self.platform, Path::new(self.candidate.path)) {
                    return None;
                }
                Some(tags)
            })
            .as_ref()
    }

    pub fn audio_tag(&self, tag: AudioTagField) -> Option<String> {
        self.audio_tags()?.get(&tag).cloned()
    }

    /// Lowercase 64-digit SHA-256, suitable for TemplateContext.hash. Fixed 64 KiB buffer.
    pub fn sha256(&self) -> Option<&str> {
        if let Some(observations) = self.observations {
            return (!self.candidate.is_dir)
                .then_some(observations.sha256.as_deref())
                .flatten();
        }
        self.hash
            .get_or_init(|| {
                let mut file = self.open()?;
                let total = file.len();
                if total > MAX_HASH_BYTES {
                    return None;
                }
                let mut remaining = total;
                let mut digest = Sha256::new();
                let mut buffer = [0; 64 * 1024];
                while remaining > 0 {
                    let count = remaining.min(buffer.len() as u64) as usize;
                    file.read_exact(&mut buffer[..count]).ok()?;
                    digest.update(&buffer[..count]);
                    remaining -= count as u64;
                }
                if file.read(&mut buffer[..1]).ok()? != 0
                    || !file.is_unchanged(self.platform, Path::new(self.candidate.path))
                {
                    return None;
                }
                Some(format!("{:x}", digest.finalize()))
            })
            .as_deref()
    }

    pub fn text(&self) -> Option<&str> {
        if let Some(observations) = self.observations {
            return (!self.candidate.is_dir)
                .then_some(observations.text.as_deref())
                .flatten();
        }
        self.text
            .get_or_init(|| {
                if self.candidate.is_dir {
                    return None;
                }
                if let Some(ext) = extractors::extension_lower(self.candidate.path) {
                    let max_text = self.text_limit_bytes.min(MAX_EXTRACTED_TEXT_BYTES) as usize;
                    let office = OfficeTextExtractor;
                    if office.supports_extension(&ext) {
                        let mut file = self.open()?;
                        let file_len = file.len();
                        let extracted = office.extract_text(&mut file, file_len, &ext, max_text)?;
                        if !file.is_unchanged(self.platform, Path::new(self.candidate.path)) {
                            return None;
                        }
                        return Some(extracted);
                    }
                    let pdf = PdfTextExtractor;
                    if pdf.supports_extension(&ext) {
                        let mut file = self.open()?;
                        let file_len = file.len();
                        let extracted = pdf.extract_text(&mut file, file_len, &ext, max_text)?;
                        if !file.is_unchanged(self.platform, Path::new(self.candidate.path)) {
                            return None;
                        }
                        return Some(extracted);
                    }
                }
                let bytes = self.read_bytes(self.text_limit_bytes)?;
                let text = String::from_utf8(bytes).ok()?;
                if text
                    .chars()
                    .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\r' | '\n'))
                {
                    return None;
                }
                Some(text)
            })
            .as_deref()
    }

    /// Primary IFD only, exact case-sensitive canonical tag name. Unsupported/missing tag
    /// returns None here; MetadataMatcher::compile rejects unsupported configuration.
    /// Single ASCII values are strict UTF-8, without NUL terminator or display quotes;
    /// other values use kamadak-exif's display_value(), without appended units.
    pub fn exif_value(&self, tag: &str) -> Option<String> {
        if let Some(observations) = self.observations {
            return (!self.candidate.is_dir)
                .then(|| observations.exif.get(tag).cloned())
                .flatten();
        }
        let tag = exif_tag(tag)?;
        let parsed = self
            .exif
            .get_or_init(|| {
                let tiff = self.read_exif_tiff_bytes()?;
                if !validate_tiff_ifds(&tiff) {
                    return None;
                }
                exif::Reader::new().read_raw(tiff).ok()
            })
            .as_ref()?;
        let field = parsed.get_field(tag, exif::In::PRIMARY)?;
        match &field.value {
            exif::Value::Ascii(values) => {
                let [value] = values.as_slice() else {
                    return None;
                };
                Some(std::str::from_utf8(value).ok()?.to_owned())
            }
            _ => Some(field.display_value().to_string()),
        }
    }

    fn open(&self) -> Option<OpenedFile> {
        if self.candidate.is_dir {
            return None;
        }
        let path = Path::new(self.candidate.path);
        if let Some(platform) = self.platform {
            let meta = platform.inspect(path).ok()?;
            if meta.kind != NodeKind::File {
                return None;
            }
            let file = platform.open_read(path, &meta).ok()?;
            return Some(OpenedFile::Platform { file, meta });
        }
        let link_meta = std::fs::symlink_metadata(path).ok()?;
        if link_meta.file_type().is_symlink() || !link_meta.is_file() {
            return None;
        }
        let file = File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        meta.is_file().then_some(OpenedFile::Std { file, meta })
    }

    fn read_bytes(&self, limit: u64) -> Option<Vec<u8>> {
        let mut file = self.open()?;
        let expected_len = file.len();
        if expected_len > limit {
            return None;
        }
        let bytes = read_bounded(&mut file, limit).ok()??;
        if bytes.len() as u64 != expected_len
            || !file.is_unchanged(self.platform, Path::new(self.candidate.path))
        {
            return None;
        }
        Some(bytes)
    }

    fn read_exif_tiff_bytes(&self) -> Option<Vec<u8>> {
        let mut file = self.open()?;
        let expected_len = file.len();
        let mut magic2 = [0u8; 2];
        file.read_exact(&mut magic2).ok()?;
        if magic2 == [0xff, 0xd8] {
            let tiff = extract_jpeg_app1_tiff(&mut file, expected_len)?;
            if !file.is_unchanged(self.platform, Path::new(self.candidate.path)) {
                return None;
            }
            return Some(tiff);
        }
        let mut magic_rest = [0u8; 2];
        file.read_exact(&mut magic_rest).ok()?;
        let magic4 = [magic2[0], magic2[1], magic_rest[0], magic_rest[1]];
        if &magic4 != b"II\x2a\0" && &magic4 != b"MM\0\x2a" {
            return None;
        }
        if expected_len > EXIF_LIMIT_BYTES {
            return None;
        }
        let rest = read_bounded(&mut file, EXIF_LIMIT_BYTES - 4).ok()??;
        let mut bytes = Vec::with_capacity(4 + rest.len());
        bytes.extend_from_slice(&magic4);
        bytes.extend_from_slice(&rest);
        if bytes.len() as u64 != expected_len
            || !file.is_unchanged(self.platform, Path::new(self.candidate.path))
        {
            return None;
        }
        Some(bytes)
    }
}

fn extract_jpeg_app1_tiff(file: &mut (impl Read + Seek), file_len: u64) -> Option<Vec<u8>> {
    let mut pos = 2u64;
    for _ in 0..JPEG_MAX_MARKERS {
        if pos > JPEG_MAX_HEADER_SCAN_BYTES || pos >= file_len {
            return None;
        }
        let mut byte = [0u8; 1];
        file.read_exact(&mut byte).ok()?;
        pos = pos.checked_add(1)?;
        if byte[0] != 0xff {
            return None;
        }
        let mut marker = 0xffu8;
        let mut fills = 0usize;
        while marker == 0xff {
            if fills >= JPEG_MAX_FILL_BYTES {
                return None;
            }
            file.read_exact(&mut byte).ok()?;
            pos = pos.checked_add(1)?;
            marker = byte[0];
            fills += 1;
        }
        // Stop at entropy-coded scan data (SOS), EOI, or invalid stuffed byte.
        if matches!(marker, 0x00 | 0xd9 | 0xda) {
            return None;
        }
        if matches!(marker, 0x01 | 0xd0..=0xd8) {
            continue;
        }
        let mut len_bytes = [0u8; 2];
        file.read_exact(&mut len_bytes).ok()?;
        pos = pos.checked_add(2)?;
        let seg_len = u16::from_be_bytes(len_bytes);
        if seg_len < 2 {
            return None;
        }
        let payload_len = usize::from(seg_len) - 2;
        let payload_end = pos.checked_add(payload_len as u64)?;
        if payload_end > file_len {
            return None;
        }
        if marker == 0xe1 && (6..=JPEG_APP1_MAX_BYTES).contains(&payload_len) {
            let mut prefix = [0u8; 6];
            file.read_exact(&mut prefix).ok()?;
            if &prefix == b"Exif\0\0" {
                let mut tiff = vec![0u8; payload_len - 6];
                file.read_exact(&mut tiff).ok()?;
                return Some(tiff);
            }
            let skip = (payload_len - 6) as i64;
            file.seek(SeekFrom::Current(skip)).ok()?;
            pos = payload_end;
        } else {
            file.seek(SeekFrom::Current(payload_len as i64)).ok()?;
            pos = payload_end;
        }
    }
    None
}

fn read_u16(bytes: &[u8], offset: usize, little: bool) -> Option<u16> {
    let slice = bytes.get(offset..offset.checked_add(2)?)?;
    let arr: [u8; 2] = slice.try_into().ok()?;
    Some(if little {
        u16::from_le_bytes(arr)
    } else {
        u16::from_be_bytes(arr)
    })
}

fn read_u32(bytes: &[u8], offset: usize, little: bool) -> Option<u32> {
    let slice = bytes.get(offset..offset.checked_add(4)?)?;
    let arr: [u8; 4] = slice.try_into().ok()?;
    Some(if little {
        u32::from_le_bytes(arr)
    } else {
        u32::from_be_bytes(arr)
    })
}

// Block kamadak-exif sub-IFD DAG/cycle OOM bombs before invoking the parser.
fn validate_tiff_ifds(tiff: &[u8]) -> bool {
    if tiff.len() < 8 {
        return false;
    }
    let little = match &tiff[..4] {
        b"II\x2a\0" => true,
        b"MM\0\x2a" => false,
        _ => return false,
    };
    let Some(ifd0) = read_u32(tiff, 4, little).map(|v| v as usize) else {
        return false;
    };
    if ifd0 == 0 {
        return false;
    }
    let mut stack = vec![ifd0];
    let mut visited = HashSet::new();
    let mut total_ifds = 0usize;
    let mut total_entries = 0usize;
    while let Some(offset) = stack.pop() {
        if !visited.insert(offset) || offset < 8 {
            return false;
        }
        total_ifds += 1;
        if total_ifds > MAX_TIFF_IFDS {
            return false;
        }
        let Some(entry_count) = read_u16(tiff, offset, little).map(usize::from) else {
            return false;
        };
        total_entries = total_entries.saturating_add(entry_count);
        if total_entries > MAX_TIFF_ENTRIES {
            return false;
        }
        let Some(entries_start) = offset.checked_add(2) else {
            return false;
        };
        let Some(entries_bytes) = entry_count.checked_mul(12) else {
            return false;
        };
        let Some(entries_end) = entries_start
            .checked_add(entries_bytes)
            .filter(|end| *end <= tiff.len())
        else {
            return false;
        };
        let (mut seen_exif, mut seen_gps, mut seen_interop) = (false, false, false);
        for idx in 0..entry_count {
            let pos = entries_start + idx * 12;
            let (Some(tag), Some(field_type), Some(count), Some(value_or_offset)) = (
                read_u16(tiff, pos, little),
                read_u16(tiff, pos + 2, little),
                read_u32(tiff, pos + 4, little),
                read_u32(tiff, pos + 8, little),
            ) else {
                return false;
            };
            match tag {
                TAG_EXIF_IFD => {
                    if seen_exif || count != 1 || !matches!(field_type, 4 | 13) {
                        return false;
                    }
                    seen_exif = true;
                    stack.push(value_or_offset as usize);
                }
                TAG_GPS_IFD => {
                    if seen_gps || count != 1 || !matches!(field_type, 4 | 13) {
                        return false;
                    }
                    seen_gps = true;
                    stack.push(value_or_offset as usize);
                }
                TAG_INTEROP_IFD => {
                    if seen_interop || count != 1 || !matches!(field_type, 4 | 13) {
                        return false;
                    }
                    seen_interop = true;
                    stack.push(value_or_offset as usize);
                }
                _ => {}
            }
        }
        if let Some(next_ifd) = read_u32(tiff, entries_end, little) {
            if next_ifd != 0 {
                stack.push(next_ifd as usize);
            }
        }
    }
    true
}

fn unchanged(before: &Metadata, after: &Metadata) -> bool {
    before.len() == after.len() && before.modified().ok() == after.modified().ok()
}

fn read_bounded(reader: &mut impl Read, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let mut bytes = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

/// All Condition variants compiled together, preserving source order and BasicMatcher's
/// three-valued/empty/target semantics. Enabled/actions/continuation belong to S1-06.
/// IO failures, invalid content, absent tags and byte-limit refusals are unknown, not false.
pub struct MetadataMatcher {
    target_kind: TargetKind,
    filter_mode: FilterMode,
    conditions: Vec<CompiledCondition>,
}

enum CompiledCondition {
    Basic(BasicCondition),
    Hash(String),
    Text {
        value: String,
        sensitive: bool,
    },
    Exif {
        tag: String,
        value: String,
    },
    AudioTag {
        tag: AudioTagField,
        value: String,
        sensitive: bool,
    },
}

impl MetadataMatcher {
    /// Validate every condition before target checks and matching short circuits.
    pub fn compile(rule: &Rule) -> Result<Self, CoreError> {
        let conditions = rule
            .conditions
            .iter()
            .enumerate()
            .map(|(index, condition)| {
                Ok(match condition {
                    Condition::HashSha256 { value } => {
                        if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
                        {
                            return Err(config_error("matcher.hash_invalid", index, "hash_sha256"));
                        }
                        CompiledCondition::Hash(value.to_ascii_lowercase())
                    }
                    Condition::TextContains {
                        value,
                        case_sensitive,
                    } => CompiledCondition::Text {
                        value: if *case_sensitive {
                            value.clone()
                        } else {
                            value.to_lowercase()
                        },
                        sensitive: *case_sensitive,
                    },
                    Condition::Exif { tag, value } => {
                        if exif_tag(tag).is_none() {
                            return Err(config_error("matcher.exif_tag_invalid", index, "exif"));
                        }
                        CompiledCondition::Exif {
                            tag: tag.clone(),
                            value: value.clone(),
                        }
                    }
                    Condition::AudioTag {
                        tag,
                        value,
                        case_sensitive,
                    } => CompiledCondition::AudioTag {
                        tag: *tag,
                        value: if *case_sensitive {
                            value.clone()
                        } else {
                            value.to_lowercase()
                        },
                        sensitive: *case_sensitive,
                    },
                    Condition::Unknown(unknown) => {
                        return Err(config_error(
                            "matcher.condition_unsupported",
                            index,
                            unknown.condition_type(),
                        ));
                    }
                    _ => CompiledCondition::Basic(BasicCondition::compile(condition, index)?),
                })
            })
            .collect::<Result<_, CoreError>>()?;
        Ok(Self {
            target_kind: rule.target_kind,
            filter_mode: rule.filter_mode,
            conditions,
        })
    }

    pub fn matches(&self, context: &LazyFileContext<'_>) -> bool {
        self.matches_observed(context, |_, _| {})
    }

    // Observe only consumed values; explanations must not replay IO or defeat short circuits.
    pub(super) fn matches_observed(
        &self,
        context: &LazyFileContext<'_>,
        mut observe: impl FnMut(usize, Option<bool>),
    ) -> bool {
        let candidate = &context.candidate;
        if !match self.target_kind {
            TargetKind::File => !candidate.is_dir,
            TargetKind::Directory => candidate.is_dir,
            TargetKind::Both => true,
        } {
            return false;
        }
        let path = candidate.path.replace('\\', "/");
        let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        super::combine(
            self.filter_mode,
            self.conditions
                .iter()
                .map(|condition| {
                    Some(match condition {
                        CompiledCondition::Basic(condition) => {
                            return condition.matches(candidate, &path, name)
                        }
                        CompiledCondition::Hash(expected) => context.sha256()? == expected,
                        CompiledCondition::Text { value, sensitive } => {
                            let text = context.text()?;
                            if *sensitive {
                                text.contains(value)
                            } else {
                                text.to_lowercase().contains(value)
                            }
                        }
                        CompiledCondition::Exif { tag, value } => {
                            context.exif_value(tag)? == *value
                        }
                        CompiledCondition::AudioTag {
                            tag,
                            value,
                            sensitive,
                        } => {
                            let actual = context.audio_tag(*tag)?;
                            if *sensitive {
                                actual.contains(value)
                            } else {
                                actual.to_lowercase().contains(value)
                            }
                        }
                    })
                })
                .enumerate()
                .inspect(|(index, value)| observe(*index, *value))
                .map(|(_, value)| value),
        )
    }
}

// Explicit names avoid ambiguous numeric namespaces and accidental acceptance of typos.
fn exif_tag(name: &str) -> Option<exif::Tag> {
    use exif::Tag;
    Some(match name {
        "Make" => Tag::Make,
        "Model" => Tag::Model,
        "DateTime" => Tag::DateTime,
        "DateTimeOriginal" => Tag::DateTimeOriginal,
        "DateTimeDigitized" => Tag::DateTimeDigitized,
        "Artist" => Tag::Artist,
        "Copyright" => Tag::Copyright,
        "ImageDescription" => Tag::ImageDescription,
        "Software" => Tag::Software,
        "Orientation" => Tag::Orientation,
        "ImageWidth" => Tag::ImageWidth,
        "ImageLength" => Tag::ImageLength,
        "XResolution" => Tag::XResolution,
        "YResolution" => Tag::YResolution,
        "ExposureTime" => Tag::ExposureTime,
        "FNumber" => Tag::FNumber,
        "PhotographicSensitivity" => Tag::PhotographicSensitivity,
        "FocalLength" => Tag::FocalLength,
        "LensMake" => Tag::LensMake,
        "LensModel" => Tag::LensModel,
        "GPSLatitude" => Tag::GPSLatitude,
        "GPSLongitude" => Tag::GPSLongitude,
        "GPSLatitudeRef" => Tag::GPSLatitudeRef,
        "GPSLongitudeRef" => Tag::GPSLongitudeRef,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::read_bounded;
    use std::io::{self, Read};

    // Catches removing the streaming guard after a metadata size precheck: this source
    // keeps producing bytes, modeling file growth without racy thread scheduling.
    #[test]
    fn growing_stream_consumes_only_limit_plus_one_probe() -> io::Result<()> {
        let mut stream = io::repeat(b'a').take(1_000);
        assert_eq!(read_bounded(&mut stream, 3)?, None);
        assert_eq!(stream.limit(), 996);
        let mut remaining = b"abc more".as_slice();
        assert_eq!(read_bounded(&mut remaining, 3)?, None);
        assert_eq!(remaining, b"more");
        let mut exact = b"abc".as_slice();
        assert_eq!(read_bounded(&mut exact, 3)?, Some(b"abc".to_vec()));
        let mut broken = Broken;
        assert!(read_bounded(&mut broken, 3).is_err());
        Ok(())
    }
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }
}
