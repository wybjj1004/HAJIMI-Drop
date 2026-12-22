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
        Self::named("input", bytes)
    }
    fn named(filename: &str, bytes: &[u8]) -> Result<Self, std::io::Error> {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/s1-05-tests")
            .join(format!(
                "{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        fs::create_dir_all(&root)?;
        let fixture = Self(root.join(filename));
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

// ---------------------------------------------------------------------------
// S5-02: Office (.docx/.xlsx/.pptx), PDF (.pdf), and Audio ID3 (.mp3) tests
// ---------------------------------------------------------------------------

fn build_zip(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    use std::io::{Cursor, Write};
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            writer.start_file(*name, options)?;
            writer.write_all(data)?;
        }
        writer.finish()?;
    }
    Ok(cursor.into_inner())
}

fn zlib_compress(data: &[u8]) -> Result<Vec<u8>, std::io::Error> {
    use std::io::Write;
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(data)?;
    encoder.finish()
}

fn build_pdf(objects: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut pdf = b"%PDF-1.4\n".to_vec();
    for (num, body) in objects {
        pdf.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
        pdf.extend_from_slice(body);
        pdf.extend_from_slice(b"\nendobj\n");
    }
    pdf.extend_from_slice(b"trailer\n<< /Size 10 >>\n%%EOF\n");
    pdf
}

fn pdf_stream_obj(dict_extra: &str, payload: &[u8]) -> Vec<u8> {
    let mut obj = format!("<< /Length {} {} >>\nstream\n", payload.len(), dict_extra).into_bytes();
    obj.extend_from_slice(payload);
    obj.extend_from_slice(b"\nendstream");
    obj
}

fn encode_synchsafe(val: u32) -> [u8; 4] {
    [
        ((val >> 21) & 0x7F) as u8,
        ((val >> 14) & 0x7F) as u8,
        ((val >> 7) & 0x7F) as u8,
        (val & 0x7F) as u8,
    ]
}

fn build_id3v1(
    title: &str,
    artist: &str,
    album: &str,
    year: &str,
    track: Option<u8>,
    genre: u8,
) -> [u8; 128] {
    let mut tag = [0u8; 128];
    tag[0..3].copy_from_slice(b"TAG");
    let put = |dst: &mut [u8], text: &str| {
        let bytes = text.as_bytes();
        let n = bytes.len().min(dst.len());
        dst[..n].copy_from_slice(&bytes[..n]);
    };
    put(&mut tag[3..33], title);
    put(&mut tag[33..63], artist);
    put(&mut tag[63..93], album);
    put(&mut tag[93..97], year);
    if let Some(tr) = track {
        tag[125] = 0;
        tag[126] = tr;
    }
    tag[127] = genre;
    tag
}

fn id3v23_frame(id: &[u8; 4], encoding: u8, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(id);
    out.extend_from_slice(&((1 + data.len()) as u32).to_be_bytes());
    out.extend_from_slice(&[0, 0]);
    out.push(encoding);
    out.extend_from_slice(data);
    out
}

fn id3v24_frame(id: &[u8; 4], encoding: u8, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(id);
    out.extend_from_slice(&encode_synchsafe((1 + data.len()) as u32));
    out.extend_from_slice(&[0, 0]);
    out.push(encoding);
    out.extend_from_slice(data);
    out
}

fn id3v22_frame(id: &[u8; 3], encoding: u8, data: &[u8]) -> Vec<u8> {
    let size = (1 + data.len()) as u32;
    let mut out = Vec::new();
    out.extend_from_slice(id);
    out.push(((size >> 16) & 0xFF) as u8);
    out.push(((size >> 8) & 0xFF) as u8);
    out.push((size & 0xFF) as u8);
    out.push(encoding);
    out.extend_from_slice(data);
    out
}

fn encode_utf16_le_bom(text: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    for u in text.encode_utf16() {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out.extend_from_slice(&[0, 0]);
    out
}

fn encode_utf16_be_bom(text: &str) -> Vec<u8> {
    let mut out = vec![0xFE, 0xFF];
    for u in text.encode_utf16() {
        out.extend_from_slice(&u.to_be_bytes());
    }
    out.extend_from_slice(&[0, 0]);
    out
}

fn wrap_id3v2(major: u8, flags: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![b'I', b'D', b'3', major, 0, flags];
    out.extend_from_slice(&encode_synchsafe(body.len() as u32));
    out.extend_from_slice(body);
    out
}

#[test]
fn office_docx_xlsx_pptx_extract_body_text_and_match_text_contains() -> TestResult {
    // 1) DOCX: split runs, entities, tab/br, and decoy media/macros ignored.
    let docx_bytes = build_zip(&[
        (
            "word/document.xml",
            br#"<?xml version="1.0" encoding="UTF-8"?>
            <w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
              <w:body>
                <w:p>
                  <w:r><w:t>Quar</w:t></w:r>
                  <w:r><w:t>terly Report &amp; Summary &#x4E2D;&#x6587;</w:t></w:r>
                </w:p>
                <w:p>
                  <w:r><w:t>Alpha</w:t><w:tab/><w:t>Beta</w:t><w:br/><w:t>Gamma</w:t></w:r>
                </w:p>
              </w:body>
            </w:document>"#,
        ),
        ("word/media/ignored.txt", b"SECRET_MEDIA_SHOULD_NOT_APPEAR"),
        ("word/vbaProject.bin", b"SECRET_MACRO_SHOULD_NOT_APPEAR"),
    ])?;
    let docx = Fixture::named("report.DOCX", &docx_bytes)?;
    let ctx = LazyFileContext::new(candidate(docx.path()?), 1024 * 1024);
    let extracted = ctx.text().ok_or("docx text missing")?;
    assert!(extracted.contains("Quarterly Report & Summary 中文"));
    assert!(extracted.contains("Alpha\tBeta\nGamma"));
    assert!(!extracted.contains("SECRET_MEDIA"));
    assert!(!extracted.contains("SECRET_MACRO"));
    assert!(matches(
        FilterMode::All,
        vec![text("Quarterly Report & Summary", true)],
        &ctx
    )?);
    assert!(matches(
        FilterMode::All,
        vec![text("quarterly report & summary", false)],
        &ctx
    )?);
    assert!(!matches(
        FilterMode::All,
        vec![text("quarterly report & summary", true)],
        &ctx
    )?);
    // Cached after file deletion.
    fs::remove_file(&docx.0)?;
    assert_eq!(ctx.text(), Some(extracted));

    // Caller text_limit_bytes still caps extracted Office text without unsound prefix matching.
    let docx_small = Fixture::named("small.docx", &docx_bytes)?;
    let ctx_tiny = LazyFileContext::new(candidate(docx_small.path()?), 8);
    assert_eq!(ctx_tiny.text(), None);

    // 2) XLSX: sharedStrings (skipping rPh phonetic ruby) + worksheets (inlineStr + numeric + skipping t="s" indices) + natural sheet sort.
    let xlsx_bytes = build_zip(&[
        (
            "xl/sharedStrings.xml",
            br#"<?xml version="1.0" encoding="UTF-8"?>
            <sst>
              <si><t>Budget 2026</t><rPh sb="0" eb="1"><t>RUBY_SKIP</t></rPh></si>
              <si><r><t>Net </t></r><r><t>Revenue</t></r></si>
            </sst>"#,
        ),
        (
            "xl/worksheets/sheet10.xml",
            br#"<worksheet><sheetData><row><c r="A1" t="inlineStr"><is><t>SheetTenMarker</t></is></c></row></sheetData></worksheet>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            br#"<worksheet><sheetData>
              <row>
                <c r="A1" t="s"><v>0</v></c>
                <c r="B1"><v>98765</v></c>
                <c r="C1" t="inlineStr"><is><r><t>Appr</t></r><r><t>oved</t></r></is></c>
              </row>
            </sheetData></worksheet>"#,
        ),
        (
            "xl/worksheets/sheet2.xml",
            br#"<worksheet><sheetData><row><c r="A1" t="inlineStr"><is><t>SheetTwoMarker</t></is></c></row></sheetData></worksheet>"#,
        ),
    ])?;
    let xlsx = Fixture::named("finance.xlsx", &xlsx_bytes)?;
    let ctx = LazyFileContext::new(candidate(xlsx.path()?), 1024 * 1024);
    let extracted = ctx.text().ok_or("xlsx text missing")?;
    assert!(extracted.contains("Budget 2026"));
    assert!(extracted.contains("Net Revenue"));
    assert!(extracted.contains("98765"));
    assert!(extracted.contains("Approved"));
    assert!(!extracted.contains("RUBY_SKIP"));
    let pos2 = extracted.find("SheetTwoMarker").ok_or("sheet2 missing")?;
    let pos10 = extracted.find("SheetTenMarker").ok_or("sheet10 missing")?;
    assert!(pos2 < pos10, "sheet2 must precede sheet10");
    assert!(matches(
        FilterMode::All,
        vec![text("budget 2026", false), text("Approved", true)],
        &ctx
    )?);

    // 3) PPTX: slides sorted naturally, extracting <a:t>.
    let pptx_bytes = build_zip(&[
        (
            "ppt/slides/slide2.xml",
            br#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
              <p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Conclusion Slide</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld>
            </p:sld>"#,
        ),
        (
            "ppt/slides/slide1.xml",
            br#"<p:sld xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
              <p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Roadmap Q4</a:t></a:r><a:br/><a:r><a:t>Milestone &lt;M2&gt;</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld>
            </p:sld>"#,
        ),
    ])?;
    let pptx = Fixture::named("deck.Pptx", &pptx_bytes)?;
    let ctx = LazyFileContext::new(candidate(pptx.path()?), 1024 * 1024);
    let extracted = ctx.text().ok_or("pptx text missing")?;
    let p1 = extracted.find("Roadmap Q4").ok_or("slide1 missing")?;
    let p2 = extracted.find("Conclusion Slide").ok_or("slide2 missing")?;
    assert!(p1 < p2);
    assert!(extracted.contains("Milestone <M2>"));
    assert!(matches(
        FilterMode::All,
        vec![text("conclusion slide", false)],
        &ctx
    )?);
    Ok(())
}

#[test]
fn pdf_uncompressed_flatedecode_utf16be_and_tounicode_cmap_extract_text() -> TestResult {
    // 1) Uncompressed PDF with Tj, TJ, ', ", literal escapes, nested parens, octal, hex.
    let content = concat!(
        "BT\n",
        "/F1 12 Tf\n",
        "(Hello \\(World\\) \\101 (nest) \\\\slash) Tj\n",
        "[(Auto) -10 (mate) -250 (Files)] TJ\n",
        "(LineQuote) '\n",
        "0 0 (DoubleQuote) \"\n",
        "<504446> Tj\n",
        "ET\n"
    );
    let plain_pdf = build_pdf(&[(1, pdf_stream_obj("", content.as_bytes()))]);
    let f_plain = Fixture::named("plain.pdf", &plain_pdf)?;
    let ctx = LazyFileContext::new(candidate(f_plain.path()?), 1024 * 1024);
    let extracted = ctx.text().ok_or("plain pdf text missing")?;
    assert!(extracted.contains("Hello (World) A (nest) \\slash"));
    assert!(extracted.contains("Automate Files"));
    assert!(extracted.contains("LineQuote"));
    assert!(extracted.contains("DoubleQuote"));
    assert!(extracted.contains("PDF"));
    assert!(matches(
        FilterMode::All,
        vec![text("automate files", false), text("DoubleQuote", true)],
        &ctx
    )?);

    // 2) FlateDecode PDF (both direct name and array filter) + skipped DCTDecode Image XObject.
    let flate_stream = zlib_compress(b"BT /F1 12 Tf (Compressed Invoice 2026) Tj ET")?;
    let flate_pdf = build_pdf(&[
        (1, pdf_stream_obj("/Filter /FlateDecode", &flate_stream)),
        (
            2,
            pdf_stream_obj("/Subtype /Image /Filter /DCTDecode", b"\xff\xd8\xff\xd9"),
        ),
        (
            3,
            pdf_stream_obj(
                "/Filter [/FlateDecode]",
                &zlib_compress(b"BT (Second Stream OK) Tj ET")?,
            ),
        ),
    ]);
    let f_flate = Fixture::named("invoice.PDF", &flate_pdf)?;
    let ctx = LazyFileContext::new(candidate(f_flate.path()?), 1024 * 1024);
    assert!(matches(
        FilterMode::All,
        vec![
            text("Compressed Invoice 2026", true),
            text("second stream ok", false)
        ],
        &ctx
    )?);

    // 3) UTF-16BE BOM string + ToUnicode CMap (bfchar + bfrange increment + bfrange array).
    let cmap_stream = zlib_compress(
        br#"/CIDInit /ProcSet findresource begin
        12 dict begin
        begincmap
        1 begincodespacerange
        <0000> <FFFF>
        endcodespacerange
        2 beginbfchar
        <0001> <4E2D>
        <0002> <6587>
        endbfchar
        2 beginbfrange
        <0010> <0012> <0041>
        <0020> <0021> [<6587> <6863>]
        endbfrange
        endcmap"#,
    )?;
    let unicode_content =
        b"BT /F1 12 Tf <00010002> Tj <001000110012> Tj <00200021> Tj <FEFF4F60597D> Tj ET";
    let cmap_pdf = build_pdf(&[
        (
            1,
            b"<< /Type /Page /Resources << /Font << /F1 2 0 R >> >> >>".to_vec(),
        ),
        (
            2,
            b"<< /Type /Font /Subtype /Type0 /ToUnicode 3 0 R >>".to_vec(),
        ),
        (3, pdf_stream_obj("/Filter /FlateDecode", &cmap_stream)),
        (4, pdf_stream_obj("", unicode_content)),
    ]);
    let f_cmap = Fixture::named("cjk.pdf", &cmap_pdf)?;
    let ctx = LazyFileContext::new(candidate(f_cmap.path()?), 1024 * 1024);
    let extracted = ctx.text().ok_or("cmap pdf text missing")?;
    assert!(extracted.contains("中文"), "got: {extracted:?}");
    assert!(extracted.contains("ABC"), "got: {extracted:?}");
    assert!(extracted.contains("文档"), "got: {extracted:?}");
    assert!(extracted.contains("你好"), "got: {extracted:?}");
    assert!(matches(
        FilterMode::All,
        vec![text("中文", true), text("文档", true), text("你好", true)],
        &ctx
    )?);
    Ok(())
}

#[test]
fn mp3_id3v1_v22_v23_v24_match_all_six_audio_tag_fields() -> TestResult {
    use hajimi_core::AudioTagField;
    let audio_cond = |tag: AudioTagField, value: &str, case_sensitive: bool| Condition::AudioTag {
        tag,
        value: value.into(),
        case_sensitive,
    };

    // 1) ID3v1.1 only (after 64 KiB dummy audio payload)
    let mut mp3_v1 = vec![0xAAu8; 64 * 1024];
    mp3_v1.extend_from_slice(&build_id3v1(
        "Bohemian",
        "Queen",
        "Night Opera",
        "1975",
        Some(11),
        17, // Rock
    ));
    let f1 = Fixture::named("classic.mp3", &mp3_v1)?;
    let ctx1 = LazyFileContext::new(candidate(f1.path()?), 64);
    assert!(matches(
        FilterMode::All,
        vec![
            audio_cond(AudioTagField::Title, "Bohemian", true),
            audio_cond(AudioTagField::Artist, "queen", false),
            audio_cond(AudioTagField::Album, "Night Opera", true),
            audio_cond(AudioTagField::Year, "1975", true),
            audio_cond(AudioTagField::Genre, "Rock", true),
            audio_cond(AudioTagField::Track, "11", true),
        ],
        &ctx1
    )?);

    // 2) ID3v2.2 (3-char frame IDs, ISO-8859-1)
    let mut body22 = Vec::new();
    body22.extend(id3v22_frame(b"TT2", 0, b"Aerodynamic"));
    body22.extend(id3v22_frame(b"TP1", 0, b"Daft Punk"));
    body22.extend(id3v22_frame(b"TAL", 0, b"Discovery"));
    body22.extend(id3v22_frame(b"TYE", 0, b"2001"));
    body22.extend(id3v22_frame(b"TCO", 0, b"(52)")); // Electronic
    body22.extend(id3v22_frame(b"TRK", 0, b"02/14"));
    let mut mp3_v22 = wrap_id3v2(2, 0, &body22);
    mp3_v22.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    let f22 = Fixture::named("v22.MP3", &mp3_v22)?;
    let ctx22 = LazyFileContext::new(candidate(f22.path()?), 64);
    assert_eq!(
        ctx22.audio_tag(AudioTagField::Title).as_deref(),
        Some("Aerodynamic")
    );
    assert_eq!(
        ctx22.audio_tag(AudioTagField::Artist).as_deref(),
        Some("Daft Punk")
    );
    assert_eq!(
        ctx22.audio_tag(AudioTagField::Album).as_deref(),
        Some("Discovery")
    );
    assert_eq!(
        ctx22.audio_tag(AudioTagField::Year).as_deref(),
        Some("2001")
    );
    assert_eq!(
        ctx22.audio_tag(AudioTagField::Genre).as_deref(),
        Some("Electronic")
    );
    assert_eq!(
        ctx22.audio_tag(AudioTagField::Track).as_deref(),
        Some("02/14")
    );

    // 3) ID3v2.3 with UTF-16 BOM (LE + BE), extended header, and ID3v1 fallback for missing Album/Year.
    let mut body23 = Vec::new();
    // v2.3 extended header: 4-byte size (6) + 6 bytes payload = 10 bytes total.
    body23.extend_from_slice(&6u32.to_be_bytes());
    body23.extend_from_slice(&[0u8; 6]);
    body23.extend(id3v23_frame(
        b"TIT2",
        1,
        &encode_utf16_le_bom("夜曲 Nocturne"),
    ));
    body23.extend(id3v23_frame(b"TPE1", 1, &encode_utf16_be_bom("周杰伦")));
    body23.extend(id3v23_frame(b"TCON", 0, b"(13)")); // Pop
    body23.extend(id3v23_frame(b"TRCK", 0, b"01"));
    let mut mp3_v23 = wrap_id3v2(3, 0x40, &body23);
    mp3_v23.extend_from_slice(&[0u8; 256]);
    mp3_v23.extend_from_slice(&build_id3v1(
        "IgnoredTitle",
        "IgnoredArtist",
        "November Chopin",
        "2005",
        Some(9),
        17,
    ));
    let f23 = Fixture::named("v23.mp3", &mp3_v23)?;
    let ctx23 = LazyFileContext::new(candidate(f23.path()?), 64);
    assert_eq!(
        ctx23.audio_tag(AudioTagField::Title).as_deref(),
        Some("夜曲 Nocturne")
    );
    assert_eq!(
        ctx23.audio_tag(AudioTagField::Artist).as_deref(),
        Some("周杰伦")
    );
    assert_eq!(
        ctx23.audio_tag(AudioTagField::Album).as_deref(),
        Some("November Chopin")
    );
    assert_eq!(
        ctx23.audio_tag(AudioTagField::Year).as_deref(),
        Some("2005")
    );
    assert_eq!(
        ctx23.audio_tag(AudioTagField::Genre).as_deref(),
        Some("Pop")
    );
    assert_eq!(ctx23.audio_tag(AudioTagField::Track).as_deref(), Some("01"));

    // 4) ID3v2.4 with UTF-8 encoding, synchsafe frame sizes, v2.4 extended header, and ISO timestamp TDRC.
    let mut body24 = Vec::new();
    // v2.4 extended header: synchsafe size = 6 (includes the 4 size bytes).
    body24.extend_from_slice(&encode_synchsafe(6));
    body24.extend_from_slice(&[1, 0]);
    body24.extend(id3v24_frame(b"TIT2", 3, "星辰大海\0".as_bytes()));
    body24.extend(id3v24_frame(b"TPE1", 3, "Synth Artist".as_bytes()));
    body24.extend(id3v24_frame(b"TALB", 3, "Horizon".as_bytes()));
    body24.extend(id3v24_frame(b"TDRC", 3, b"2026-05-01T10:00:00"));
    body24.extend(id3v24_frame(b"TCON", 3, b"17")); // Rock
    body24.extend(id3v24_frame(b"TRCK", 3, b"07/12"));
    let mp3_v24 = wrap_id3v2(4, 0x40, &body24);
    let f24 = Fixture::named("v24.mp3", &mp3_v24)?;
    let ctx24 = LazyFileContext::new(candidate(f24.path()?), 64);
    assert!(matches(
        FilterMode::All,
        vec![
            audio_cond(AudioTagField::Title, "星辰大海", true),
            audio_cond(AudioTagField::Artist, "synth artist", false),
            audio_cond(AudioTagField::Album, "Horizon", true),
            audio_cond(AudioTagField::Year, "2026", true),
            audio_cond(AudioTagField::Genre, "Rock", true),
            audio_cond(AudioTagField::Track, "07/12", true),
        ],
        &ctx24
    )?);
    Ok(())
}

#[test]
fn adversarial_corrupt_bombs_dtd_and_oversized_headers_fail_closed_safely() -> TestResult {
    use hajimi_core::AudioTagField;

    // 1) Corrupt / truncated / wrong-magic Office, PDF, and MP3 files fail closed (even FilterMode::None).
    let empty_zip_without_doc = build_zip(&[("other/file.txt", b"hello")])?;
    let corrupt_text_cases: [(&str, Vec<u8>); 9] = [
        ("bad.docx", b"not a zip archive".to_vec()),
        ("trunc.docx", b"PK\x03\x04truncated".to_vec()),
        ("nodoc.docx", empty_zip_without_doc),
        ("bad.xlsx", b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0".to_vec()),
        ("bad.pdf", b"not a pdf file at all".to_vec()),
        ("trunc.pdf", b"%PDF-1.4\n1 0 obj\n<< /Length 10 >>\nstream\nBT (Hi) Tj".to_vec()),
        (
            "encrypted.pdf",
            b"%PDF-1.4\n1 0 obj\n<< /Length 15 >>\nstream\nBT (Secret) Tj ET\nendstream\nendobj\ntrailer\n<< /Encrypt 2 0 R >>\n%%EOF\n".to_vec(),
        ),
        (
            "badflate.pdf",
            build_pdf(&[(1, pdf_stream_obj("/Filter /FlateDecode", b"not valid zlib"))]),
        ),
        (
            "deepnest.pdf",
            build_pdf(&[(
                1,
                pdf_stream_obj("", b"BT (((((((((((((((((((((deep))))))))))))))))))))) Tj ET"),
            )]),
        ),
    ];
    for (filename, payload) in corrupt_text_cases {
        let f = Fixture::named(filename, &payload)?;
        let ctx = LazyFileContext::new(candidate(f.path()?), 1024 * 1024);
        assert_eq!(ctx.text(), None, "{filename} must fail closed");
        assert!(!matches(
            FilterMode::None,
            vec![text("Secret", false)],
            &ctx
        )?);
    }

    // Corrupt / truncated MP3 files.
    for (filename, payload) in [
        (
            "trunc.mp3",
            b"ID3\x03\x00\x00\x00\x00\x01\x00short".to_vec(),
        ),
        (
            "badsync.mp3",
            b"ID3\x03\x00\x00\x80\x00\x00\x10payloadpayload12".to_vec(),
        ),
        ("garbage.mp3", vec![0x11u8; 200]),
    ] {
        let f = Fixture::named(filename, &payload)?;
        let ctx = LazyFileContext::new(candidate(f.path()?), 64);
        assert_eq!(
            ctx.audio_tag(AudioTagField::Title),
            None,
            "{filename} must fail closed"
        );
        assert!(!matches(
            FilterMode::None,
            vec![Condition::AudioTag {
                tag: AudioTagField::Title,
                value: "any".into(),
                case_sensitive: false,
            }],
            &ctx
        )?);
    }

    // 2) Office high expansion-ratio ZIP bomb (> 100x) rejected cleanly.
    let mut bomb_xml = String::from("<w:document><w:body><w:p><w:r><w:t>");
    bomb_xml.push_str(&" ".repeat(400 * 1024));
    bomb_xml.push_str("hidden</w:t></w:r></w:p></w:body></w:document>");
    let honest_bomb = build_zip(&[("word/document.xml", bomb_xml.as_bytes())])?;
    assert!(
        bomb_xml.len() > honest_bomb.len() * 100,
        "fixture must exceed 100x compression ratio"
    );
    let f_bomb = Fixture::named("bomb.docx", &honest_bomb)?;
    let ctx_bomb = LazyFileContext::new(candidate(f_bomb.path()?), 1024 * 1024);
    assert_eq!(ctx_bomb.text(), None);

    // Forged-header ZIP bomb: patch local header & central directory uncompressed_size to 64 bytes
    // while keeping the >100x compressed deflate stream intact.
    let mut forged = honest_bomb;
    let fake_uncomp = 64u32.to_le_bytes();
    // Local file header uncompressed_size is at offset 22..26.
    forged[22..26].copy_from_slice(&fake_uncomp);
    // Central directory header uncompressed_size is at CD_offset + 24..28.
    let cd_pos = forged
        .windows(4)
        .position(|w| w == b"PK\x01\x02")
        .ok_or("CD header missing")?;
    forged[cd_pos + 24..cd_pos + 28].copy_from_slice(&fake_uncomp);
    let f_forged = Fixture::named("forged_bomb.docx", &forged)?;
    let ctx_forged = LazyFileContext::new(candidate(f_forged.path()?), 1024 * 1024);
    assert_eq!(ctx_forged.text(), None);

    // 3) Office XML <!DOCTYPE / <!ENTITY Billion Laughs bomb rejected cleanly.
    let dtd_docx = build_zip(&[(
        "word/document.xml",
        br#"<?xml version="1.0"?>
        <!DOCTYPE lolz [
          <!ENTITY lol "lol">
          <!ENTITY lol2 "&lol;&lol;&lol;&lol;">
        ]>
        <w:document><w:body><w:p><w:r><w:t>&lol2;</w:t></w:r></w:p></w:body></w:document>"#,
    )])?;
    let f_dtd = Fixture::named("dtd.docx", &dtd_docx)?;
    assert_eq!(
        LazyFileContext::new(candidate(f_dtd.path()?), 1024 * 1024).text(),
        None
    );

    // Undeclared custom entity without DOCTYPE also rejected cleanly.
    let custom_ent_docx = build_zip(&[(
        "word/document.xml",
        br#"<w:document><w:body><w:p><w:r><w:t>&custom_entity;</w:t></w:r></w:p></w:body></w:document>"#,
    )])?;
    let f_ent = Fixture::named("custom_entity.docx", &custom_ent_docx)?;
    assert_eq!(
        LazyFileContext::new(candidate(f_ent.path()?), 1024 * 1024).text(),
        None
    );

    // 4) PDF FlateDecode expansion-ratio bomb (> 100x) rejected cleanly.
    let zero_payload = vec![b' '; 512 * 1024];
    let bomb_compressed = zlib_compress(&zero_payload)?;
    assert!(
        zero_payload.len() > bomb_compressed.len() * 100,
        "PDF bomb fixture must exceed 100x ratio"
    );
    let pdf_bomb = build_pdf(&[(1, pdf_stream_obj("/Filter /FlateDecode", &bomb_compressed))]);
    let f_pdf_bomb = Fixture::named("bomb.pdf", &pdf_bomb)?;
    let ctx_pdf_bomb = LazyFileContext::new(candidate(f_pdf_bomb.path()?), 1024 * 1024);
    assert_eq!(ctx_pdf_bomb.text(), None);

    // 5) Oversized ID3v2 header (> 256 KiB) rejected cleanly without reading whole file.
    use hajimi_core::matcher::{MetadataExtractor, Mp3Id3Extractor};
    use std::io::{Cursor, Read, Seek, SeekFrom};
    struct CountingReader<R> {
        inner: R,
        bytes_read: usize,
    }
    impl<R: Read> Read for CountingReader<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.bytes_read += n;
            Ok(n)
        }
    }
    impl<R: Seek> Seek for CountingReader<R> {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    let mut big_mp3 = vec![b'I', b'D', b'3', 4, 0, 0];
    big_mp3.extend_from_slice(&encode_synchsafe(300 * 1024));
    big_mp3.resize(400 * 1024, 0);
    let mut big_reader = CountingReader {
        inner: Cursor::new(&big_mp3),
        bytes_read: 0,
    };
    assert_eq!(
        Mp3Id3Extractor.extract_audio_tags(&mut big_reader, big_mp3.len() as u64, "mp3"),
        None
    );
    assert_eq!(
        big_reader.bytes_read, 10,
        "oversized ID3v2 header must stop immediately after 10-byte header"
    );
    let f_big_mp3 = Fixture::named("oversized_id3.mp3", &big_mp3)?;
    assert_eq!(
        LazyFileContext::new(candidate(f_big_mp3.path()?), 64).audio_tag(AudioTagField::Title),
        None
    );

    // 6) Large ID3v1-only MP3 reads only 10-byte head probe + 128-byte tail (never audio payload).
    let mut large_v1 = vec![0x55u8; 2 * 1024 * 1024];
    large_v1.extend_from_slice(&build_id3v1(
        "BigTrack",
        "BigArtist",
        "BigAlbum",
        "2026",
        Some(3),
        17,
    ));
    let mut v1_reader = CountingReader {
        inner: Cursor::new(&large_v1),
        bytes_read: 0,
    };
    let tags = Mp3Id3Extractor
        .extract_audio_tags(&mut v1_reader, large_v1.len() as u64, "mp3")
        .ok_or("large v1 tags missing")?;
    assert_eq!(
        tags.get(&AudioTagField::Title).map(String::as_str),
        Some("BigTrack")
    );
    assert_eq!(
        v1_reader.bytes_read, 138,
        "ID3v1 extraction must never read the MP3 audio payload"
    );

    // 7) ID3v2.3 unsynchronisation flag (0x80) decodes 0xFF 0x00 sequences cleanly.
    let mut unsync_raw = id3v23_frame(b"TIT2", 1, &encode_utf16_le_bom("SyncTest"));
    // Insert unsync 0x00 after the 0xFF byte of UTF-16LE BOM [0xFF, 0xFE].
    let mut unsync_body = Vec::new();
    for b in unsync_raw.drain(..) {
        unsync_body.push(b);
        if b == 0xFF {
            unsync_body.push(0x00);
        }
    }
    let unsync_mp3 = wrap_id3v2(3, 0x80, &unsync_body);
    let mut unsync_reader = Cursor::new(&unsync_mp3);
    let unsync_tags = Mp3Id3Extractor
        .extract_audio_tags(&mut unsync_reader, unsync_mp3.len() as u64, "mp3")
        .ok_or("unsync v2.3 tags missing")?;
    assert_eq!(
        unsync_tags.get(&AudioTagField::Title).map(String::as_str),
        Some("SyncTest")
    );
    Ok(())
}

#[test]
fn extractors_route_all_reads_through_fs_platform_and_cache_single_open() -> TestResult {
    use hajimi_core::{
        fs_ops::{BoundFile, Entry, FsPlatform, Manifest, NodeKind, NodeMetadata},
        AudioTagField,
    };
    use std::cell::Cell;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::time::SystemTime;

    struct AuditFs {
        open_calls: Cell<usize>,
        reject_open: bool,
    }
    impl FsPlatform for AuditFs {
        fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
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
                return Err(io::ErrorKind::PermissionDenied.into());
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

    let docx_bytes = build_zip(&[(
        "word/document.xml",
        b"<w:document><w:body><w:p><w:r><w:t>PlatformDocx</w:t></w:r></w:p></w:body></w:document>",
    )])?;
    let pdf_bytes = build_pdf(&[(1, pdf_stream_obj("", b"BT (PlatformPdf) Tj ET"))]);
    let mut body = Vec::new();
    body.extend(id3v24_frame(b"TIT2", 3, b"Song"));
    body.extend(id3v24_frame(b"TPE1", 3, b"Band"));
    let mp3_bytes = wrap_id3v2(4, 0, &body);

    let f_docx = Fixture::named("a.docx", &docx_bytes)?;
    let f_pdf = Fixture::named("b.pdf", &pdf_bytes)?;
    let f_mp3 = Fixture::named("c.mp3", &mp3_bytes)?;
    let f_txt = Fixture::named("d.txt", b"plain")?;

    // 1) Allowed FsPlatform opens each file at most once even across repeated queries.
    let fs_ok = AuditFs {
        open_calls: Cell::new(0),
        reject_open: false,
    };
    let ctx_docx = LazyFileContext::with_platform(candidate(f_docx.path()?), 1024 * 1024, &fs_ok);
    assert_eq!(ctx_docx.text(), Some("PlatformDocx"));
    assert_eq!(ctx_docx.text(), Some("PlatformDocx"));
    assert_eq!(fs_ok.open_calls.get(), 1);

    let ctx_pdf = LazyFileContext::with_platform(candidate(f_pdf.path()?), 1024 * 1024, &fs_ok);
    assert_eq!(ctx_pdf.text(), Some("PlatformPdf"));
    assert_eq!(fs_ok.open_calls.get(), 2);

    let ctx_mp3 = LazyFileContext::with_platform(candidate(f_mp3.path()?), 1024 * 1024, &fs_ok);
    assert_eq!(
        ctx_mp3.audio_tag(AudioTagField::Title).as_deref(),
        Some("Song")
    );
    assert_eq!(
        ctx_mp3.audio_tag(AudioTagField::Artist).as_deref(),
        Some("Band")
    );
    assert_eq!(ctx_mp3.audio_tag(AudioTagField::Album), None);
    assert_eq!(
        fs_ok.open_calls.get(),
        3,
        "multiple ID3 queries must open the MP3 only once"
    );

    // Non-.mp3 audio_tag query performs zero opens.
    let ctx_txt = LazyFileContext::with_platform(candidate(f_txt.path()?), 64, &fs_ok);
    assert_eq!(ctx_txt.audio_tag(AudioTagField::Artist), None);
    assert_eq!(fs_ok.open_calls.get(), 3);

    // 2) Denied FsPlatform fails closed without std::fs fallback.
    let fs_deny = AuditFs {
        open_calls: Cell::new(0),
        reject_open: true,
    };
    assert_eq!(
        LazyFileContext::with_platform(candidate(f_docx.path()?), 1024 * 1024, &fs_deny).text(),
        None
    );
    assert_eq!(
        LazyFileContext::with_platform(candidate(f_pdf.path()?), 1024 * 1024, &fs_deny).text(),
        None
    );
    assert_eq!(
        LazyFileContext::with_platform(candidate(f_mp3.path()?), 1024 * 1024, &fs_deny)
            .audio_tag(AudioTagField::Title),
        None
    );
    assert_eq!(fs_deny.open_calls.get(), 3);
    Ok(())
}

#[test]
fn pdf_cmap_amplification_and_oversized_target_fail_closed_without_oom() -> TestResult {
    // (a1) < 50 KiB PDF with beginbfrange oversized dst hex (> 32 bytes) must fail closed immediately.
    let huge_dst_hex = "4E2D".repeat(512); // 1024 UTF-16BE bytes (> 32-byte cap)
    let bfrange_cmap = format!(
        "/CIDInit /ProcSet findresource begin\n\
         begincmap\n\
         1 beginbfrange\n\
         <0000> <0FFF> <{huge_dst_hex}>\n\
         endbfrange\n\
         endcmap"
    );
    let bfrange_pdf = build_pdf(&[
        (
            1,
            b"<< /Type /Page /Resources << /Font << /F1 2 0 R >> >> >>".to_vec(),
        ),
        (
            2,
            b"<< /Type /Font /Subtype /Type0 /ToUnicode 3 0 R >>".to_vec(),
        ),
        (
            3,
            pdf_stream_obj(
                "/Filter /FlateDecode",
                &zlib_compress(bfrange_cmap.as_bytes())?,
            ),
        ),
        (4, pdf_stream_obj("", b"BT /F1 12 Tf <0000> Tj ET")),
    ]);
    assert!(bfrange_pdf.len() < 50 * 1024);
    let f_bfrange = Fixture::named("cmap_bfrange_bomb.pdf", &bfrange_pdf)?;
    let start = std::time::Instant::now();
    assert_eq!(
        LazyFileContext::new(candidate(f_bfrange.path()?), 1024 * 1024).text(),
        None
    );
    assert!(start.elapsed() < std::time::Duration::from_secs(2));

    // (a2) beginbfrange array form with oversized dst hex (> 32 bytes) also fails closed.
    let array_dst_hex = "4E2D".repeat(20); // 40 bytes (> 32-byte cap)
    let bfrange_arr_cmap = format!(
        "begincmap\n1 beginbfrange\n<0001> <0001> [<{array_dst_hex}>]\nendbfrange\nendcmap"
    );
    let bfrange_arr_pdf = build_pdf(&[
        (
            1,
            b"<< /Type /Page /Resources << /Font << /F1 2 0 R >> >> >>".to_vec(),
        ),
        (
            2,
            b"<< /Type /Font /Subtype /Type0 /ToUnicode 3 0 R >>".to_vec(),
        ),
        (3, pdf_stream_obj("", bfrange_arr_cmap.as_bytes())),
        (4, pdf_stream_obj("", b"BT /F1 12 Tf <0001> Tj ET")),
    ]);
    assert!(bfrange_arr_pdf.len() < 50 * 1024);
    let f_arr = Fixture::named("cmap_bfrange_array_oversized.pdf", &bfrange_arr_pdf)?;
    assert_eq!(
        LazyFileContext::new(candidate(f_arr.path()?), 1024 * 1024).text(),
        None
    );

    // (b1) < 50 KiB PDF with valid max-size beginbfchar target repeated in Tj exceeds text budget
    // cleanly without OOM across Tj, TJ, ', and ".
    let max_valid_dst_hex = "4E2D".repeat(16); // 32 UTF-16BE bytes -> 48 UTF-8 bytes
    let bfchar_cmap =
        format!("begincmap\n1 beginbfchar\n<01> <{max_valid_dst_hex}>\nendbfchar\nendcmap");
    let repeated_codes = vec![0x01u8; 25_000]; // 25_000 * 48 = 1.2 MiB > 1 MiB text budget
    let mut tj_stream = b"BT /F1 12 Tf (".to_vec();
    tj_stream.extend_from_slice(&repeated_codes);
    tj_stream.extend_from_slice(b") Tj ET");
    let bfchar_tj_pdf = build_pdf(&[
        (
            1,
            b"<< /Type /Page /Resources << /Font << /F1 2 0 R >> >> >>".to_vec(),
        ),
        (
            2,
            b"<< /Type /Font /Subtype /Type0 /ToUnicode 3 0 R >>".to_vec(),
        ),
        (3, pdf_stream_obj("", bfchar_cmap.as_bytes())),
        (
            4,
            pdf_stream_obj("/Filter /FlateDecode", &zlib_compress(&tj_stream)?),
        ),
    ]);
    assert!(bfchar_tj_pdf.len() < 50 * 1024);
    let f_tj = Fixture::named("cmap_bfchar_tj_bomb.pdf", &bfchar_tj_pdf)?;
    assert_eq!(
        LazyFileContext::new(candidate(f_tj.path()?), 1024 * 1024).text(),
        None
    );

    // (b2) beginbfchar with oversized dst hex (> 32 bytes) repeated in Tj fails closed immediately.
    let oversized_bfchar_cmap =
        format!("begincmap\n1 beginbfchar\n<01> <{huge_dst_hex}>\nendbfchar\nendcmap");
    let oversized_bfchar_pdf = build_pdf(&[
        (
            1,
            b"<< /Type /Page /Resources << /Font << /F1 2 0 R >> >> >>".to_vec(),
        ),
        (
            2,
            b"<< /Type /Font /Subtype /Type0 /ToUnicode 3 0 R >>".to_vec(),
        ),
        (
            3,
            pdf_stream_obj(
                "/Filter /FlateDecode",
                &zlib_compress(oversized_bfchar_cmap.as_bytes())?,
            ),
        ),
        (4, pdf_stream_obj("", b"BT /F1 12 Tf <01> Tj ET")),
    ]);
    assert!(oversized_bfchar_pdf.len() < 50 * 1024);
    let f_bfchar_big = Fixture::named("cmap_bfchar_oversized.pdf", &oversized_bfchar_pdf)?;
    assert_eq!(
        LazyFileContext::new(candidate(f_bfchar_big.path()?), 1024 * 1024).text(),
        None
    );

    // (b3) Remaining text budget enforced across TJ, ', and " operators.
    for (name, content) in [
        (
            "tj_array_budget.pdf",
            b"BT /F1 12 Tf [<01> <01>] TJ ET".as_slice(),
        ),
        (
            "quote_budget.pdf",
            b"BT /F1 12 Tf <01> ' <01> ' ET".as_slice(),
        ),
        (
            "dquote_budget.pdf",
            b"BT /F1 12 Tf 0 0 <01> \" 0 0 <01> \" ET".as_slice(),
        ),
    ] {
        let pdf = build_pdf(&[
            (
                1,
                b"<< /Type /Page /Resources << /Font << /F1 2 0 R >> >> >>".to_vec(),
            ),
            (
                2,
                b"<< /Type /Font /Subtype /Type0 /ToUnicode 3 0 R >>".to_vec(),
            ),
            (3, pdf_stream_obj("", bfchar_cmap.as_bytes())),
            (4, pdf_stream_obj("", content)),
        ]);
        let fixture = Fixture::named(name, &pdf)?;
        // First <01> maps to 48 bytes; second exceeds 64-byte text cap.
        assert_eq!(
            LazyFileContext::new(candidate(fixture.path()?), 64).text(),
            None
        );
    }

    // (c) Cumulative PDF-wide CMap byte budget (> 1 MiB across multiple CMap streams) fails closed.
    let single_cmap = format!(
        "begincmap\n1 beginbfrange\n<0000> <03FF> <{max_valid_dst_hex}>\nendbfrange\nendcmap"
    ); // 1024 entries * 48 UTF-8 bytes = 49,152 bytes per CMap stream
    let compressed_cmap = zlib_compress(single_cmap.as_bytes())?;
    let mut multi_cmap_objs: Vec<(u32, Vec<u8>)> = Vec::new();
    for obj_num in 1..=25u32 {
        // 25 * 49,152 = 1,228,800 bytes > 1 MiB PDF-wide CMap budget
        multi_cmap_objs.push((
            obj_num,
            pdf_stream_obj("/Filter /FlateDecode", &compressed_cmap),
        ));
    }
    multi_cmap_objs.push((100, pdf_stream_obj("", b"BT (Hello) Tj ET")));
    let multi_cmap_pdf = build_pdf(&multi_cmap_objs);
    assert!(multi_cmap_pdf.len() < 50 * 1024);
    let f_multi = Fixture::named("cmap_cumulative_budget.pdf", &multi_cmap_pdf)?;
    assert_eq!(
        LazyFileContext::new(candidate(f_multi.path()?), 1024 * 1024).text(),
        None
    );

    Ok(())
}

#[test]
fn mp3_id3_strips_control_and_bidi_characters_in_v2_and_v1() -> TestResult {
    use hajimi_core::AudioTagField;

    // 1) ID3v2.4 (UTF-8) + ID3v2.3 (UTF-16LE BOM & ISO-8859-1) strip ASCII controls and BiDi controls.
    let mut body24 = Vec::new();
    body24.extend(id3v24_frame(
        b"TIT2",
        3,
        "Track\r\n#EXTINF:-1,Evil\x07\x1B\x7F\u{202E}exe\u{2066}".as_bytes(),
    ));
    body24.extend(id3v24_frame(
        b"TPE1",
        1,
        &encode_utf16_le_bom("Artist\r\n#EXTM3U\u{200F}Name\x1F"),
    ));
    body24.extend(id3v24_frame(b"TALB", 0, b"Album\r\n#EXTINF:0,Bad\x01\x7F"));
    let mp3_v24 = wrap_id3v2(4, 0, &body24);
    let f24 = Fixture::named("injected_v24.mp3", &mp3_v24)?;
    let ctx24 = LazyFileContext::new(candidate(f24.path()?), 64);

    let title = ctx24
        .audio_tag(AudioTagField::Title)
        .ok_or("sanitized v24 title missing")?;
    assert_eq!(title, "Track#EXTINF:-1,Evilexe");
    assert!(!title.contains('\r') && !title.contains('\n'));
    assert!(!title
        .chars()
        .any(|c| c.is_control() || c == '\u{202E}' || c == '\u{2066}'));

    let artist = ctx24
        .audio_tag(AudioTagField::Artist)
        .ok_or("sanitized v24 artist missing")?;
    assert_eq!(artist, "Artist#EXTM3UName");

    let album = ctx24
        .audio_tag(AudioTagField::Album)
        .ok_or("sanitized v24 album missing")?;
    assert_eq!(album, "Album#EXTINF:0,Bad");

    // 2) ID3v1 fallback strips ASCII controls (\r, \n, \x07, \x7F) cleanly.
    let mut mp3_v1 = vec![0xAAu8; 256];
    mp3_v1.extend_from_slice(&build_id3v1(
        "Song\r\n#EXTINF\x07\x7F",
        "Band\nEvil\x1B",
        "Disk\r\tLine",
        "2026",
        Some(1),
        17,
    ));
    let f1 = Fixture::named("injected_v1.mp3", &mp3_v1)?;
    let ctx1 = LazyFileContext::new(candidate(f1.path()?), 64);
    assert_eq!(
        ctx1.audio_tag(AudioTagField::Title).as_deref(),
        Some("Song#EXTINF")
    );
    assert_eq!(
        ctx1.audio_tag(AudioTagField::Artist).as_deref(),
        Some("BandEvil")
    );
    assert_eq!(
        ctx1.audio_tag(AudioTagField::Album).as_deref(),
        Some("DiskLine")
    );
    Ok(())
}
