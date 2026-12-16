use hajimi_core::{
    matcher::{Candidate, LazyFileContext, MetadataMatcher},
    Condition, FilterMode, Rule, TargetKind, Template, TemplateContext, TemplateMode,
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;
const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);
impl Fixture {
    fn new(bytes: &[u8]) -> Result<Self, std::io::Error> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/s1-05-tests")
            .join(format!(
                "{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&root)?;
        let fixture = Self(root.join("input"));
        fs::write(&fixture.0, bytes)?;
        Ok(fixture)
    }
    fn path(&self) -> Result<&str, Box<dyn std::error::Error>> {
        self.0
            .to_str()
            .ok_or_else(|| "test path must be UTF-8".into())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(parent) = self.0.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }
}
fn candidate(path: &str) -> Candidate<'_> {
    Candidate {
        path,
        is_dir: false,
        size_bytes: 3,
        created: None,
        modified: None,
        accessed: None,
        read_only: None,
        hidden: None,
    }
}
fn rule(mode: FilterMode, conditions: Vec<Condition>) -> Rule {
    Rule {
        id: "r".into(),
        name: "r".into(),
        enabled: true,
        target_kind: TargetKind::Both,
        filter_mode: mode,
        conditions,
        actions: vec![],
        continue_matching: false,
    }
}
fn text(value: &str, case_sensitive: bool) -> Condition {
    Condition::TextContains {
        value: value.into(),
        case_sensitive,
    }
}
fn hash(value: &str) -> Condition {
    Condition::HashSha256 {
        value: value.into(),
    }
}
fn exif(tag: &str, value: &str) -> Condition {
    Condition::Exif {
        tag: tag.into(),
        value: value.into(),
    }
}
fn name(pattern: &str) -> Condition {
    Condition::NameGlob {
        pattern: pattern.into(),
        case_sensitive: true,
    }
}
fn matches(
    mode: FilterMode,
    conditions: Vec<Condition>,
    context: &LazyFileContext<'_>,
) -> Result<bool, hajimi_core::CoreError> {
    Ok(MetadataMatcher::compile(&rule(mode, conditions))?.matches(context))
}
// One primary IFD, Make ASCII at offset 26: hand-built TIFF, no image library/writer.
fn tiff() -> Vec<u8> {
    let mut bytes = b"II\x2a\0\x08\0\0\0\x01\0\x0f\x01\x02\0\x06\0\0\0\x1a\0\0\0\0\0\0\0".to_vec();
    bytes.extend_from_slice(b"Canon\0");
    bytes
}
fn jpeg() -> Vec<u8> {
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xe1];
    bytes.extend_from_slice(&((tiff().len() + 8) as u16).to_be_bytes());
    bytes.extend_from_slice(b"Exif\0\0");
    bytes.extend(tiff());
    bytes.extend([0xff, 0xd9]);
    bytes
}

// Catches eager IO/caching by creating content only after basic/short-circuited matching.
#[test]
fn basic_and_short_circuited_rules_leave_hash_and_exif_unread() -> TestResult {
    for (mode, conditions, expected) in [
        (FilterMode::All, vec![name("input")], true),
        (
            FilterMode::Any,
            vec![name("input"), hash(ABC), exif("Make", "Canon")],
            true,
        ),
        (FilterMode::None, vec![name("input"), hash(ABC)], false),
        (
            FilterMode::All,
            vec![name("never"), exif("Make", "Canon"), hash(ABC)],
            false,
        ),
    ] {
        let fixture = Fixture::new(b"")?;
        fs::remove_file(&fixture.0)?;
        let context = LazyFileContext::new(candidate(fixture.path()?), 32);
        assert_eq!(matches(mode, conditions, &context)?, expected);
        fs::write(&fixture.0, b"abc")?;
        assert_eq!(context.sha256(), Some(ABC));
        fs::write(&fixture.0, jpeg())?;
        assert_eq!(context.exif_value("Make").as_deref(), Some("Canon"));
    }
    Ok(())
}

// Catches wrong digest/case, whole-file buffering assumption and recomputing a cached value.
#[test]
fn sha256_known_vectors_cache_and_template_consumption() -> TestResult {
    for (bytes, expected) in [(b"abc".as_slice(), ABC), (b"".as_slice(), EMPTY)] {
        let fixture = Fixture::new(bytes)?;
        let context = LazyFileContext::new(candidate(fixture.path()?), 4);
        assert_eq!(context.sha256(), Some(expected));
        assert!(matches(
            FilterMode::All,
            vec![hash(&expected.to_uppercase())],
            &context
        )?);
        fs::remove_file(&fixture.0)?;
        assert_eq!(context.sha256(), Some(expected));
        let expansion = Template::parse("{hash}.txt")?.expand(
            &TemplateContext {
                filename: "input",
                hash: context.sha256(),
                ..Default::default()
            },
            TemplateMode::Rename,
        )?;
        assert_eq!(expansion.value, format!("{expected}.txt"));
    }
    let fixture = Fixture::new(&vec![b'a'; 100_000])?;
    let context = LazyFileContext::new(candidate(fixture.path()?), 8);
    assert_eq!(
        context.sha256(),
        Some("6d1cf22d7cc09b085dfc25ee1a1f3ae0265804c607bc2074ad253bcc82fd81ee")
    );
    Ok(())
}

// Catches retrying failed reads after the context's first observation.
#[test]
fn unavailable_results_are_cached_independently() -> TestResult {
    let fixture = Fixture::new(b"abc")?;
    fs::remove_file(&fixture.0)?;
    let context = LazyFileContext::new(candidate(fixture.path()?), 32);
    assert_eq!(context.sha256(), None);
    assert_eq!(context.text(), None);
    assert_eq!(context.exif_value("Make"), None);
    fs::write(&fixture.0, jpeg())?;
    assert_eq!(context.sha256(), None);
    assert_eq!(context.text(), None);
    assert_eq!(context.exif_value("Make"), None);
    let fresh = LazyFileContext::new(candidate(fixture.path()?), 32);
    assert_eq!(fresh.exif_value("Make").as_deref(), Some("Canon"));
    Ok(())
}

// Catches prefix matching, invalid UTF-8 replacement and treating binary control bytes as text.
#[test]
fn text_is_whole_bounded_strict_utf8_and_cached() -> TestResult {
    for (bytes, limit, expected) in [
        (b"abc".as_slice(), 3, Some("abc")),
        (b"abc".as_slice(), 2, None),
        (b"".as_slice(), 0, Some("")),
        (b"a".as_slice(), 0, None),
        (b"\xffabc".as_slice(), 32, None),
        (b"abc\0".as_slice(), 32, None),
        (b"abc\x01".as_slice(), 32, None),
        (b"a\t\r\n".as_slice(), 4, Some("a\t\r\n")),
        ("中文".as_bytes(), 5, None),
        ("中文".as_bytes(), 6, Some("中文")),
    ] {
        let fixture = Fixture::new(bytes)?;
        let context = LazyFileContext::new(candidate(fixture.path()?), limit);
        assert_eq!(context.text(), expected);
        fs::write(&fixture.0, b"changed")?;
        assert_eq!(context.text(), expected);
    }
    Ok(())
}

// Catches trusting candidate.size_bytes or the constructor's file size for the text limit.
#[test]
fn text_limit_checks_growth_after_context_creation() -> TestResult {
    let fixture = Fixture::new(b"abc")?;
    let context = LazyFileContext::new(candidate(fixture.path()?), 3);
    fs::write(&fixture.0, b"abc more")?;
    assert_eq!(context.text(), None);
    assert!(!matches(
        FilterMode::All,
        vec![text("abc", true)],
        &context
    )?);
    Ok(())
}

// Catches case flag being ignored, prefix-only search and empty string mishandling.
#[test]
fn text_substrings_use_documented_unicode_lowercase() -> TestResult {
    let fixture = Fixture::new("head É文 Straße tail".as_bytes())?;
    let context = LazyFileContext::new(candidate(fixture.path()?), 64);
    for (needle, sensitive, expected) in [
        ("é文", false, true),
        ("é文", true, false),
        ("tail", true, true),
        ("STRASSE", false, false),
        ("", true, true),
    ] {
        assert_eq!(
            matches(FilterMode::All, vec![text(needle, sensitive)], &context)?,
            expected
        );
    }
    Ok(())
}

// Catches ignoring JPEG APP1, extension guessing, EXIF value quotes and cache misses.
#[test]
fn jpeg_and_tiff_primary_ascii_exif_match_and_cache() -> TestResult {
    for bytes in [tiff(), jpeg()] {
        let fixture = Fixture::new(&bytes)?;
        let context = LazyFileContext::new(candidate(fixture.path()?), 64);
        assert!(matches(
            FilterMode::All,
            vec![exif("Make", "Canon")],
            &context
        )?);
        assert!(!matches(
            FilterMode::All,
            vec![exif("Make", "canon")],
            &context
        )?);
        assert_eq!(context.exif_value("Model"), None);
        fs::remove_file(&fixture.0)?;
        assert_eq!(context.exif_value("Make").as_deref(), Some("Canon"));
    }
    Ok(())
}

// Catches promoting malformed/unsupported/oversized images to matches or parser panics.
#[test]
fn damaged_or_oversized_exif_is_unknown_even_for_none() -> TestResult {
    for bytes in [
        b"not an image".to_vec(),
        b"II\x2a\0".to_vec(),
        vec![0xff, 0xd8, 0xff, 0xe1, 0, 30],
        vec![0; 16 * 1024 * 1024 + 1],
    ] {
        let fixture = Fixture::new(&bytes)?;
        let context = LazyFileContext::new(candidate(fixture.path()?), 64);
        assert_eq!(context.exif_value("Make"), None);
        for mode in [FilterMode::All, FilterMode::Any, FilterMode::None] {
            assert!(!matches(mode, vec![exif("Make", "Canon")], &context)?);
        }
    }
    Ok(())
}

// Catches bool-only negation of unavailable metadata; exercises mixed basic/content source order.
#[test]
fn all_any_none_combine_unknown_metadata_safely() -> TestResult {
    let fixture = Fixture::new(b"abc")?;
    let context = LazyFileContext::new(candidate(fixture.path()?), 1);
    for unknown in [
        text("abc", true),
        exif("Make", "Canon"),
        Condition::Attribute {
            attribute: hajimi_core::FileAttribute::Hidden,
            value: false,
        },
    ] {
        for (mode, tail, expected) in [
            (FilterMode::All, "input", false),
            (FilterMode::Any, "input", true),
            (FilterMode::None, "never", false),
            (FilterMode::None, "input", false),
            (FilterMode::Any, "never", false),
            (FilterMode::All, "never", false),
        ] {
            assert_eq!(
                matches(mode, vec![unknown.clone(), name(tail)], &context)?,
                expected
            );
        }
    }
    for (mode, expected) in [
        (FilterMode::All, true),
        (FilterMode::Any, false),
        (FilterMode::None, true),
    ] {
        assert_eq!(matches(mode, vec![], &context)?, expected);
    }
    assert!(matches(
        FilterMode::All,
        vec![name("input"), hash(ABC)],
        &context
    )?);
    assert!(matches(FilterMode::None, vec![hash(EMPTY)], &context)?);
    Ok(())
}

// Catches reading directories as files and target checks occurring after content access.
#[test]
fn directories_and_target_mismatch_do_not_read_content() -> TestResult {
    let fixture = Fixture::new(b"abc")?;
    let mut snapshot = candidate(fixture.path()?);
    snapshot.is_dir = true;
    let context = LazyFileContext::new(snapshot, 32);
    assert_eq!(context.sha256(), None);
    assert_eq!(context.text(), None);
    assert_eq!(context.exif_value("Make"), None);
    assert!(!matches(FilterMode::None, vec![hash(ABC)], &context)?);
    let context = LazyFileContext::new(candidate(fixture.path()?), 32);
    let mut r = rule(FilterMode::All, vec![hash(ABC)]);
    r.target_kind = TargetKind::Directory;
    assert!(!MetadataMatcher::compile(&r)?.matches(&context));
    fs::write(&fixture.0, b"")?;
    assert_eq!(context.sha256(), Some(EMPTY));
    Ok(())
}

// Catches unvalidated configurations hidden by target/Any short circuits or raw error leakage.
#[test]
fn invalid_hash_and_exif_are_structured_before_matching() -> TestResult {
    for (condition, key, kind) in [
        (hash(""), "hash_invalid", "hash_sha256"),
        (hash(&"g".repeat(64)), "hash_invalid", "hash_sha256"),
        (hash(&"0".repeat(63)), "hash_invalid", "hash_sha256"),
        (hash(&format!("{} ", ABC)), "hash_invalid", "hash_sha256"),
        (exif("", "Canon"), "exif_tag_invalid", "exif"),
        (
            exif("SecretUnknownTag", "Canon"),
            "exif_tag_invalid",
            "exif",
        ),
        (exif("make", "Canon"), "exif_tag_invalid", "exif"),
    ] {
        let r = rule(FilterMode::Any, vec![name("*"), condition]);
        let error = MetadataMatcher::compile(&r)
            .err()
            .ok_or("invalid config accepted")?;
        assert_eq!(error.message.key, format!("matcher.{key}"));
        assert_eq!(
            error.message.params,
            std::collections::BTreeMap::from([
                ("condition_index".into(), serde_json::json!(1)),
                ("condition_type".into(), serde_json::json!(kind)),
            ])
        );
        assert!(!error.to_string().contains("SecretUnknownTag"));
    }
    let r = rule(
        FilterMode::Any,
        vec![
            hash(ABC),
            Condition::NameRegex {
                pattern: "(".into(),
                case_sensitive: false,
            },
        ],
    );
    let error = MetadataMatcher::compile(&r)
        .err()
        .ok_or("invalid regex accepted")?;
    assert_eq!(error.message.key, "matcher.regex_invalid");
    assert_eq!(error.message.params["condition_index"], 1);
    Ok(())
}

// Catches locale drift for new structured configuration failures.
#[test]
fn metadata_errors_have_bilingual_keys_and_matching_placeholders() -> TestResult {
    for source in [
        include_str!("../../../locales/en-US.json"),
        include_str!("../../../locales/zh-CN.json"),
    ] {
        let locale: serde_json::Value = serde_json::from_str(source)?;
        for key in ["hash_invalid", "exif_tag_invalid"] {
            let value = locale["matcher"][key]
                .as_str()
                .ok_or("missing locale key")?;
            let placeholders: std::collections::BTreeSet<_> = value
                .split('{')
                .skip(1)
                .filter_map(|s| s.split_once('}').map(|(key, _)| key))
                .collect();
            assert_eq!(
                placeholders,
                std::collections::BTreeSet::from(["condition_index", "condition_type"])
            );
        }
    }
    Ok(())
}

// Characterization of parser integration: catches endian guessing, numeric display drift,
// ASCII replacement, thumbnail fallback and non-JPEG/TIFF container acceptance.
#[test]
fn exif_numeric_endianness_primary_ifd_and_container_boundaries() -> TestResult {
    let little = b"II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x01\0\0\0\0\0\0\0";
    let big = b"MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x01\0\0\0\0\0\0";
    for bytes in [little.as_slice(), big.as_slice()] {
        let fixture = Fixture::new(bytes)?;
        let context = LazyFileContext::new(candidate(fixture.path()?), 64);
        assert_eq!(
            context.exif_value("Orientation").as_deref(),
            Some("row 0 at top and column 0 at left")
        );
        assert!(matches(
            FilterMode::All,
            vec![exif("Orientation", "row 0 at top and column 0 at left")],
            &context
        )?);
    }
    let mut bad_ascii = tiff();
    bad_ascii[26] = 0xff;
    let mut thumbnail_only = b"II\x2a\0\x08\0\0\0\0\0\x0e\0\0\0".to_vec();
    thumbnail_only.extend_from_slice(&tiff()[8..]);
    // The copied Make offset shifts by six bytes from IFD0 to IFD1.
    thumbnail_only[24..28].copy_from_slice(&32u32.to_le_bytes());
    let mut webp = b"RIFF\0\0\0\0WEBP".to_vec();
    webp.extend_from_slice(b"EXIF\x20\0\0\0");
    webp.extend(tiff());
    for bytes in [bad_ascii, thumbnail_only, webp] {
        let fixture = Fixture::new(&bytes)?;
        let context = LazyFileContext::new(candidate(fixture.path()?), 64);
        assert_eq!(context.exif_value("Make"), None);
        assert!(!matches(
            FilterMode::None,
            vec![exif("Make", "Canon")],
            &context
        )?);
    }
    Ok(())
}

// Characterization: confirms hash IO failures are unknown in each mixed-mode branch,
// and a basic-only rule has not preloaded text from disk.
#[test]
fn missing_hash_composition_and_lazy_text() -> TestResult {
    let fixture = Fixture::new(b"abc")?;
    fs::remove_file(&fixture.0)?;
    let context = LazyFileContext::new(candidate(fixture.path()?), 32);
    assert!(matches(FilterMode::All, vec![name("input")], &context)?);
    fs::write(&fixture.0, b"fresh text")?;
    assert_eq!(context.text(), Some("fresh text"));
    fs::remove_file(&fixture.0)?;
    for (mode, tail, expected) in [
        (FilterMode::All, "input", false),
        (FilterMode::Any, "input", true),
        (FilterMode::None, "never", false),
        (FilterMode::Any, "never", false),
    ] {
        assert_eq!(
            matches(mode, vec![hash(ABC), name(tail)], &context)?,
            expected
        );
    }
    Ok(())
}

// Builds a crafted TIFF DAG bomb where each IFD level has two sub-IFD pointers to the next level.
fn tiff_sub_ifd_dag_bomb(levels: usize) -> Vec<u8> {
    let mut bytes = b"II\x2a\0".to_vec();
    bytes.extend_from_slice(&8u32.to_le_bytes());
    let stride = 2 + 2 * 12 + 4;
    for level in 0..levels {
        let next_offset = (8 + (level + 1) * stride) as u32;
        bytes.extend_from_slice(&2u16.to_le_bytes());
        for tag in [0x8769u16, 0xa005u16] {
            bytes.extend_from_slice(&tag.to_le_bytes());
            bytes.extend_from_slice(&4u16.to_le_bytes());
            bytes.extend_from_slice(&1u32.to_le_bytes());
            bytes.extend_from_slice(&next_offset.to_le_bytes());
        }
        bytes.extend_from_slice(&0u32.to_le_bytes());
    }
    // Leaf IFD with 0 entries.
    bytes.extend_from_slice(&0u16.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes
}

fn wrap_jpeg_app1(tiff_bytes: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0xff, 0xd8, 0xff, 0xe1];
    bytes.extend_from_slice(&((tiff_bytes.len() + 8) as u16).to_be_bytes());
    bytes.extend_from_slice(b"Exif\0\0");
    bytes.extend_from_slice(tiff_bytes);
    bytes.extend_from_slice(&[0xff, 0xd9]);
    bytes
}

#[test]
fn crafted_sub_ifd_bomb_in_tiff_and_jpeg_returns_none_quickly() -> TestResult {
    // 1) Exponential sub-IFD DAG bomb (2^24 fanout if unguarded), in both raw TIFF and JPEG APP1.
    let dag_tiff = tiff_sub_ifd_dag_bomb(24);
    let dag_jpeg = wrap_jpeg_app1(&dag_tiff);

    // 2) Duplicate ExifIFDPointer (0x8769) within the same IFD pointing to two distinct IFDs.
    let mut dup_tag = b"II\x2a\0\x08\0\0\0".to_vec();
    dup_tag.extend_from_slice(&2u16.to_le_bytes());
    for target in [38u32, 44u32] {
        dup_tag.extend_from_slice(&0x8769u16.to_le_bytes());
        dup_tag.extend_from_slice(&4u16.to_le_bytes());
        dup_tag.extend_from_slice(&1u32.to_le_bytes());
        dup_tag.extend_from_slice(&target.to_le_bytes());
    }
    dup_tag.extend_from_slice(&0u32.to_le_bytes());
    dup_tag.extend_from_slice(&[0u8; 12]);

    // 3) Cyclic IFD0 -> IFD1 -> IFD0 chain.
    let mut cycle = b"II\x2a\0\x08\0\0\0".to_vec();
    cycle.extend_from_slice(&0u16.to_le_bytes());
    cycle.extend_from_slice(&14u32.to_le_bytes());
    cycle.extend_from_slice(&0u16.to_le_bytes());
    cycle.extend_from_slice(&8u32.to_le_bytes());

    // 4) Chain of 17 distinct IFDs (exceeds 16-IFD hard cap).
    let mut deep_chain = b"II\x2a\0\x08\0\0\0".to_vec();
    for i in 0..17u32 {
        deep_chain.extend_from_slice(&0u16.to_le_bytes());
        let next = if i + 1 < 17 { 8 + (i + 1) * 6 } else { 0 };
        deep_chain.extend_from_slice(&next.to_le_bytes());
    }

    for payload in [dag_tiff, dag_jpeg, dup_tag, cycle, deep_chain] {
        let fixture = Fixture::new(&payload)?;
        let context = LazyFileContext::new(candidate(fixture.path()?), 64);
        let start = std::time::Instant::now();
        assert_eq!(context.exif_value("Make"), None);
        assert!(
            start.elapsed() < std::time::Duration::from_millis(50),
            "sub-IFD bomb check took {:?}",
            start.elapsed()
        );
    }
    Ok(())
}

#[test]
fn valid_jpeg_over_16mib_extracts_exif_from_streaming_app1_header() -> TestResult {
    use std::io::{Seek, SeekFrom, Write};
    let fixture = Fixture::new(b"")?;
    let mut file = fs::OpenOptions::new().write(true).open(&fixture.0)?;
    // SOI + APP0 (JFIF marker to verify skipping) + APP1 (Exif) + SOS + >16 MiB body + EOI.
    let mut header = vec![0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10];
    header.extend_from_slice(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    let tiff_bytes = tiff();
    header.extend_from_slice(&[0xff, 0xe1]);
    header.extend_from_slice(&((tiff_bytes.len() + 8) as u16).to_be_bytes());
    header.extend_from_slice(b"Exif\0\0");
    header.extend_from_slice(&tiff_bytes);
    header.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f, 0x00]);
    file.write_all(&header)?;
    let total_size = 17 * 1024 * 1024u64;
    file.set_len(total_size)?;
    file.seek(SeekFrom::Start(total_size - 2))?;
    file.write_all(&[0xff, 0xd9])?;
    file.sync_all()?;
    drop(file);

    assert!(fs::metadata(&fixture.0)?.len() > 16 * 1024 * 1024);
    let context = LazyFileContext::new(candidate(fixture.path()?), 64);
    let start = std::time::Instant::now();
    assert_eq!(context.exif_value("Make").as_deref(), Some("Canon"));
    assert!(
        start.elapsed() < std::time::Duration::from_millis(200),
        "streaming APP1 EXIF parse took {:?}",
        start.elapsed()
    );
    Ok(())
}

#[test]
fn lazy_file_context_with_platform_routes_reads_through_fs_platform() -> TestResult {
    use hajimi_core::fs_ops::{BoundFile, Entry, FsPlatform, Manifest, NodeKind, NodeMetadata};
    use std::cell::Cell;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;

    struct CountingFs {
        inspect_calls: Cell<usize>,
        open_calls: Cell<usize>,
        reject_open: bool,
    }
    impl FsPlatform for CountingFs {
        fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
            self.inspect_calls.set(self.inspect_calls.get() + 1);
            let meta = fs::symlink_metadata(path)?;
            Ok(NodeMetadata {
                identity: path.to_string_lossy().as_bytes().to_vec(),
                kind: if meta.is_file() {
                    NodeKind::File
                } else {
                    NodeKind::Unsupported
                },
                size: meta.len(),
                modified: meta.modified()?,
                hidden: None,
            })
        }
        fn children(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn open_read(&self, path: &Path, _: &NodeMetadata) -> io::Result<BoundFile> {
            self.open_calls.set(self.open_calls.get() + 1);
            if self.reject_open {
                return Err(io::ErrorKind::Unsupported.into());
            }
            fs::File::open(path).map(Into::into)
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

    let fixture = Fixture::new(b"hello world")?;
    let fs_ok = CountingFs {
        inspect_calls: Cell::new(0),
        open_calls: Cell::new(0),
        reject_open: false,
    };
    let ctx = LazyFileContext::with_platform(candidate(fixture.path()?), 64, &fs_ok);
    assert_eq!(ctx.text(), Some("hello world"));
    assert_eq!(
        ctx.sha256(),
        Some("b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9")
    );
    assert_eq!(fs_ok.open_calls.get(), 2);
    assert!(fs_ok.inspect_calls.get() >= 4);

    // When FsPlatform refuses (e.g. reparse point / cloud placeholder), LazyFileContext returns None without falling back to std::fs.
    let fs_deny = CountingFs {
        inspect_calls: Cell::new(0),
        open_calls: Cell::new(0),
        reject_open: true,
    };
    let ctx_deny = LazyFileContext::with_platform(candidate(fixture.path()?), 64, &fs_deny);
    assert_eq!(ctx_deny.text(), None);
    assert_eq!(ctx_deny.sha256(), None);
    assert_eq!(fs_deny.open_calls.get(), 2);
    Ok(())
}

#[test]
fn audio_tag_condition_matches_case_sensitivity_and_unknown_fails_closed() -> TestResult {
    use hajimi_core::{
        matcher::{BasicMatcher, FileObservations, MetadataMatcher},
        AudioTagField, Condition, Rule, TargetKind,
    };

    let mut obs = FileObservations::default();
    obs.audio_tags
        .insert(AudioTagField::Artist, "Daft Punk".into());
    obs.audio_tags
        .insert(AudioTagField::Title, "Around the World".into());
    let ctx = LazyFileContext::from_observations(candidate("/music/track.mp3"), &obs);

    assert!(matches(
        FilterMode::All,
        vec![Condition::AudioTag {
            tag: AudioTagField::Artist,
            value: "daft".into(),
            case_sensitive: false,
        }],
        &ctx
    )?);
    assert!(!matches(
        FilterMode::All,
        vec![Condition::AudioTag {
            tag: AudioTagField::Artist,
            value: "daft".into(),
            case_sensitive: true,
        }],
        &ctx
    )?);
    // Missing tag is unknown (three-valued), so FilterMode::None must NOT match.
    assert!(!matches(
        FilterMode::None,
        vec![Condition::AudioTag {
            tag: AudioTagField::Album,
            value: "Discovery".into(),
            case_sensitive: false,
        }],
        &ctx
    )?);

    // BasicMatcher rejects AudioTag cleanly.
    let audio_rule = Rule {
        id: "r".into(),
        name: "r".into(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: vec![Condition::AudioTag {
            tag: AudioTagField::Artist,
            value: "Daft".into(),
            case_sensitive: false,
        }],
        actions: vec![],
        continue_matching: false,
    };
    let err = BasicMatcher::compile(&audio_rule)
        .err()
        .ok_or("basic matcher accepted audio_tag")?;
    assert_eq!(err.message.key, "matcher.condition_unsupported");

    // MetadataMatcher fails closed on Condition::Unknown.
    let unknown: Condition = serde_json::from_value(serde_json::json!({
        "type": "future_probe",
        "arg": 1
    }))?;
    let unknown_rule = Rule {
        conditions: vec![unknown],
        ..audio_rule
    };
    let err = MetadataMatcher::compile(&unknown_rule)
        .err()
        .ok_or("metadata matcher accepted unknown condition")?;
    assert_eq!(err.message.key, "matcher.condition_unsupported");
    assert_eq!(
        err.message.params["condition_type"],
        serde_json::json!("future_probe")
    );
    Ok(())
}
