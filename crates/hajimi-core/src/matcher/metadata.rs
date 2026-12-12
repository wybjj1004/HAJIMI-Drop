//! On-demand, read-only file observations. No IO occurs until an accessor is called.
use super::{
    basic::{config_error, BasicCondition},
    Candidate,
};
use crate::{Condition, CoreError, FilterMode, Rule, TargetKind};
use sha2::{Digest, Sha256};
use std::{
    cell::OnceCell,
    fs::{File, Metadata},
    io::{self, Cursor, Read},
};

const EXIF_LIMIT_BYTES: u64 = 16 * 1024 * 1024;

/// Explicit source observations for virtual planning; None is unavailable, never a disk fallback.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FileObservations {
    pub sha256: Option<String>,
    pub text: Option<String>,
    pub exif: std::collections::BTreeMap<String, String>,
}

/// One candidate, one lifetime of observations; successes AND failures are cached separately.
/// Recreate the context to observe changes. Construction does no IO; directories never read.
/// Text is whole-file UTF-8 with no controls except tab/CR/LF, limited by caller bytes
/// (not characters). Oversized/invalid/binary data is unavailable, never a prefix match.
/// EXIF accepts JPEG/TIFF magic only, bounded to 16 MiB of container bytes.
/// Reads check regular-file size and same-handle size/mtime before and after; growth is
/// bounded during IO too. SHA streams at most the initial file length + one probe byte.
/// This is NOT an atomic snapshot: same-size writes with unchanged/coarse mtime, symlinks,
/// path replacement and changes between independent caches are not excluded. The caller
/// binds the candidate path and must revalidate before execution; no OS locking is used.
pub struct LazyFileContext<'a> {
    candidate: Candidate<'a>,
    observations: Option<&'a FileObservations>,
    text_limit_bytes: u64,
    hash: OnceCell<Option<String>>,
    text: OnceCell<Option<String>>,
    exif: OnceCell<Option<exif::Exif>>,
}

impl<'a> LazyFileContext<'a> {
    pub fn new(candidate: Candidate<'a>, text_limit_bytes: u64) -> Self {
        Self {
            candidate,
            observations: None,
            text_limit_bytes,
            hash: OnceCell::new(),
            text: OnceCell::new(),
            exif: OnceCell::new(),
        }
    }

    /// No IO, including when an observation is missing. The path is only for matching.
    pub fn from_observations(candidate: Candidate<'a>, observations: &'a FileObservations) -> Self {
        let mut context = Self::new(candidate, 0);
        context.observations = Some(observations);
        context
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
                let (mut file, before) = self.open()?;
                let mut remaining = before.len();
                let mut digest = Sha256::new();
                let mut buffer = [0; 64 * 1024];
                while remaining > 0 {
                    let count = remaining.min(buffer.len() as u64) as usize;
                    file.read_exact(&mut buffer[..count]).ok()?;
                    digest.update(&buffer[..count]);
                    remaining -= count as u64;
                }
                if file.read(&mut buffer[..1]).ok()? != 0
                    || !unchanged(&before, &file.metadata().ok()?)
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
                let bytes = self.read_bytes(EXIF_LIMIT_BYTES)?;
                if !(bytes.starts_with(b"II\x2a\0")
                    || bytes.starts_with(b"MM\0\x2a")
                    || bytes.starts_with(&[0xff, 0xd8]))
                {
                    return None;
                }
                exif::Reader::new()
                    .read_from_container(&mut Cursor::new(bytes))
                    .ok()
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

    fn open(&self) -> Option<(File, Metadata)> {
        if self.candidate.is_dir {
            return None;
        }
        let file = File::open(self.candidate.path).ok()?;
        let metadata = file.metadata().ok()?;
        metadata.is_file().then_some((file, metadata))
    }

    fn read_bytes(&self, limit: u64) -> Option<Vec<u8>> {
        let (mut file, before) = self.open()?;
        if before.len() > limit {
            return None;
        }
        let bytes = read_bounded(&mut file, limit).ok()??;
        if bytes.len() as u64 != before.len() || !unchanged(&before, &file.metadata().ok()?) {
            return None;
        }
        Some(bytes)
    }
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
    Text { value: String, sensitive: bool },
    Exif { tag: String, value: String },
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
