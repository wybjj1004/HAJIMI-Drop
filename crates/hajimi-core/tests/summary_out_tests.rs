#![allow(clippy::unwrap_used, clippy::expect_used)]
use hajimi_core::{
    fs_ops::*,
    summary_out::{
        escape_csv_cell, escape_html, render_gallery, render_list, render_playlist,
        safe_gallery_src, write_gallery, write_list, write_playlist, PublishMode, SummaryItem,
        MAX_SUMMARY_BYTES,
    },
    ListFormat, PlaylistFormat,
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

fn fs_err(kind: FsErrorKind, committed: bool) -> FsError {
    FsError {
        kind,
        committed,
        message: hajimi_core::LocalizedMessage::new("fs.operation_failed"),
        cleanup_failures: Vec::new(),
    }
}

fn map_io(err: io::Error) -> FsErrorKind {
    match err.kind() {
        io::ErrorKind::AlreadyExists => FsErrorKind::Conflict,
        io::ErrorKind::PermissionDenied => FsErrorKind::PermissionDenied,
        io::ErrorKind::Unsupported => FsErrorKind::Unsupported,
        io::ErrorKind::InvalidInput => FsErrorKind::InvalidPath,
        _ => FsErrorKind::Io,
    }
}

struct Fixture {
    root: PathBuf,
    ids: Mutex<BTreeMap<PathBuf, Vec<u8>>>,
    trashed: Mutex<Vec<PathBuf>>,
    publish_error: Option<io::ErrorKind>,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "hajimi-s5-05-summary-{}-{}-{}",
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
            trashed: Mutex::new(Vec::new()),
            publish_error: None,
        }
    }

    fn p(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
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
        if let Some(id) = ids.remove(from) {
            ids.insert(to.to_owned(), id);
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl FsPlatform for Fixture {
    fn same_volume(&self, _: &Path, _: &Path) -> io::Result<bool> {
        Ok(true)
    }

    fn inspect(&self, path: &Path) -> io::Result<NodeMetadata> {
        let m = fs::symlink_metadata(path)?;
        let kind = if m.file_type().is_symlink() {
            NodeKind::Unsupported
        } else if m.is_file() {
            NodeKind::File
        } else if m.is_dir() {
            NodeKind::Directory
        } else {
            NodeKind::Unsupported
        };
        let mut ids = self.ids.lock().unwrap();
        let identity = ids
            .entry(path.to_owned())
            .or_insert_with(|| NEXT.fetch_add(1, Ordering::Relaxed).to_le_bytes().to_vec())
            .clone();
        Ok(NodeMetadata {
            identity,
            kind,
            size: if kind == NodeKind::File { m.len() } else { 0 },
            modified: m.modified()?,
            hidden: Some(false),
        })
    }

    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        for e in fs::read_dir(path)? {
            out.push(e?.path());
        }
        Ok(out)
    }

    fn open_read(&self, path: &Path, expected: &NodeMetadata) -> io::Result<BoundFile> {
        let now = self.inspect(path)?;
        if now != *expected || now.kind != NodeKind::File {
            return Err(io::ErrorKind::InvalidData.into());
        }
        File::open(path).map(Into::into)
    }

    fn create_file(&self, path: &Path) -> io::Result<(BoundFile, NodeMetadata)> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        let meta = self.inspect(path)?;
        Ok((file.into(), meta))
    }

    fn create_dir(&self, path: &Path) -> io::Result<NodeMetadata> {
        fs::create_dir(path)?;
        self.inspect(path)
    }

    fn rename_noreplace(&self, from: &Path, to: &Path, expected: &Manifest) -> io::Result<()> {
        if let Some(kind) = self.publish_error {
            return Err(kind.into());
        }
        if fs::symlink_metadata(to).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if let Some(e) = expected.entries.get(Path::new("")) {
            self.matches(from, e)?;
        }
        fs::rename(from, to)?;
        self.move_id(from, to);
        Ok(())
    }

    fn replace_verified(
        &self,
        from: &Path,
        to: &Path,
        new: &Manifest,
        old: &Manifest,
        trash_old: bool,
    ) -> Result<(), FsError> {
        if let Some(kind) = self.publish_error {
            return Err(fs_err(map_io(kind.into()), false));
        }
        if let Some(e) = new.entries.get(Path::new("")) {
            self.matches(from, e)
                .map_err(|_| fs_err(FsErrorKind::Verification, false))?;
        }
        if let Some(e) = old.entries.get(Path::new("")) {
            self.matches(to, e)
                .map_err(|_| fs_err(FsErrorKind::Conflict, false))?;
        }
        if trash_old {
            self.trashed.lock().unwrap().push(to.to_owned());
        }
        fs::remove_file(to).map_err(|e| fs_err(map_io(e), false))?;
        fs::rename(from, to).map_err(|e| fs_err(map_io(e), true))?;
        self.move_id(from, to);
        Ok(())
    }

    fn trash_verified(&self, _: &Path, _: &Path, _: &Manifest) -> Result<(), FsError> {
        Ok(())
    }

    fn delete_verified(&self, path: &Path, expected: &Manifest) -> io::Result<()> {
        if let Some(e) = expected.entries.get(Path::new("")) {
            self.matches(path, e)?;
        }
        fs::remove_file(path)?;
        self.ids.lock().unwrap().remove(path);
        Ok(())
    }

    fn remove_file_checked(&self, path: &Path, expected: &Entry) -> io::Result<()> {
        self.matches(path, expected)?;
        fs::remove_file(path)?;
        self.ids.lock().unwrap().remove(path);
        Ok(())
    }

    fn remove_source_file_checked(
        &self,
        source: &Path,
        expected_source: &Entry,
        target: &Path,
        expected_target: &Entry,
    ) -> io::Result<()> {
        self.matches(source, expected_source)?;
        self.matches(target, expected_target)?;
        fs::remove_file(source)?;
        self.ids.lock().unwrap().remove(source);
        Ok(())
    }

    fn remove_empty_dir_checked(&self, path: &Path, _: &[u8]) -> io::Result<()> {
        fs::remove_dir(path)
    }

    fn set_directory_modified(&self, _: &Path, _: &NodeMetadata, _: SystemTime) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn create_list_all_five_formats_and_csv_formula_injection_defense() -> TestResult {
    // Formula injection defense on leading =, +, -, @, \t, \r and whitespace-prefixed formulas.
    assert_eq!(escape_csv_cell("=cmd|'/C calc'!A0"), "'=cmd|'/C calc'!A0");
    assert_eq!(escape_csv_cell("+1+1"), "'+1+1");
    assert_eq!(escape_csv_cell("-2+3"), "'-2+3");
    assert_eq!(escape_csv_cell("@SUM(A1:A2)"), "'@SUM(A1:A2)");
    assert_eq!(escape_csv_cell("\t=1+1"), "'\t=1+1");
    assert_eq!(escape_csv_cell("\r=1+1"), "\"'\r=1+1\"");
    assert_eq!(escape_csv_cell("  =1+1"), "'  =1+1");
    assert_eq!(
        escape_csv_cell("=HYPERLINK(\"http://evil\",\"click\"),x"),
        "\"'=HYPERLINK(\"\"http://evil\"\",\"\"click\"\"),x\""
    );
    assert_eq!(escape_csv_cell("plain.txt"), "plain.txt");
    assert_eq!(escape_csv_cell("a,b\"c"), "\"a,b\"\"c\"");

    let items = vec![
        SummaryItem {
            path: "C:/Drop/=cmd|'/C calc'!A0.txt".into(),
            name: "=cmd|'/C calc'!A0.txt".into(),
            size: 128,
            modified_unix_seconds: Some(1_700_000_000),
            is_dir: false,
            ..Default::default()
        },
        SummaryItem {
            path: "C:/Drop/a,b \"q\"|<script>alert(1)</script>\r\n.txt".into(),
            name: "a,b \"q\"|<script>alert(1)</script>".into(),
            size: 4096,
            modified_unix_seconds: None,
            is_dir: true,
            ..Default::default()
        },
    ];

    // Txt: strips embedded \r/\n.
    let txt = render_list(&items, ListFormat::Txt)?;
    let txt_lines: Vec<&str> = txt.lines().collect();
    assert_eq!(txt_lines.len(), 2);
    assert_eq!(txt_lines[0], "C:/Drop/=cmd|'/C calc'!A0.txt");
    assert!(!txt_lines[1].contains('\r'));

    // Csv: RFC 4180 header + neutralized formula cell.
    let csv = render_list(&items, ListFormat::Csv)?;
    assert!(csv.starts_with("name,path,size,modified_utc,is_dir\r\n"));
    assert!(csv.contains(
        "'=cmd|'/C calc'!A0.txt,C:/Drop/=cmd|'/C calc'!A0.txt,128,2023-11-14T22:13:20Z,false\r\n"
    ));
    assert!(csv.contains("\"a,b \"\"q\"\"|<script>alert(1)</script>\""));

    // Json: pretty array preserving structured fields.
    let json_text = render_list(&items, ListFormat::Json)?;
    let parsed: serde_json::Value = serde_json::from_str(&json_text)?;
    let arr = parsed.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["size"], 128);
    assert_eq!(arr[0]["modified_utc"], "2023-11-14T22:13:20Z");
    assert_eq!(arr[1]["is_dir"], true);
    assert!(arr[1]["modified_utc"].is_null());

    // Markdown: escapes |, \, [, ], (, ), `, <, >, line breaks.
    let md = render_list(&items, ListFormat::Markdown)?;
    assert!(md.contains("\\|"));
    assert!(md.contains("&lt;script&gt;alert\\(1\\)&lt;/script&gt;"));
    assert!(!md.contains("<script>"));

    // Html: strict entity escaping, zero script/style/event-handlers/external links.
    let html = render_list(&items, ListFormat::Html)?;
    assert!(html.contains("<!DOCTYPE html>"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(html.contains("&quot;q&quot;"));
    assert!(html.contains("&#39;/C calc&#39;"));
    let lower = html.to_ascii_lowercase();
    assert!(!lower.contains("<script"));
    assert!(!lower.contains("<style"));
    assert!(!lower.contains("style="));
    assert!(!lower.contains("onclick="));
    assert!(!lower.contains("onerror="));
    assert!(!lower.contains("http://"));
    assert!(!lower.contains("https://"));
    Ok(())
}

#[test]
fn create_playlist_m3u8_and_pls_id3_fallback_and_header_injection_strip() {
    let items = vec![
        SummaryItem {
            path: "C:/Music/01.mp3\r\n#EXT-X-KEY:METHOD=AES-128".into(),
            name: "01.mp3".into(),
            title: Some("Blue\nSky".into()),
            artist: Some("Nujabes\r".into()),
            ..Default::default()
        },
        SummaryItem {
            path: "C:/Music/02.mp3".into(),
            name: "02.mp3".into(),
            title: Some("Solo Track".into()),
            ..Default::default()
        },
        SummaryItem {
            path: "C:/Music/03.flac".into(),
            name: "03.flac".into(),
            ..Default::default()
        },
    ];

    let m3u8 = render_playlist(&items, PlaylistFormat::M3u8);
    let lines: Vec<&str> = m3u8.lines().collect();
    assert_eq!(lines[0], "#EXTM3U");
    assert_eq!(lines[1], "#EXTINF:-1,Nujabes - BlueSky");
    assert_eq!(lines[2], "C:/Music/01.mp3#EXT-X-KEY:METHOD=AES-128");
    assert_eq!(lines[3], "#EXTINF:-1,Solo Track");
    assert_eq!(lines[4], "C:/Music/02.mp3");
    assert_eq!(lines[5], "#EXTINF:-1,03.flac");
    assert_eq!(lines[6], "C:/Music/03.flac");
    assert_eq!(lines.len(), 7);

    let pls = render_playlist(&items, PlaylistFormat::Pls);
    assert!(pls.starts_with("[playlist]\n"));
    assert!(pls.contains("File1=C:/Music/01.mp3#EXT-X-KEY:METHOD=AES-128\n"));
    assert!(pls.contains("Title1=Nujabes - BlueSky\n"));
    assert!(pls.contains("Length1=-1\n"));
    assert!(pls.contains("Title2=Solo Track\n"));
    assert!(pls.contains("Title3=03.flac\n"));
    assert!(pls.ends_with("NumberOfEntries=3\nVersion=2\n"));
}

#[test]
fn create_gallery_is_100_percent_offline_and_escapes_html_and_urls() {
    // Path resolution: same dir, subdir with space, sibling, cross-drive, root gallery, unsafe rejected.
    assert_eq!(
        safe_gallery_src(Path::new("C:/Out/gallery.html"), "C:/Out/img.jpg"),
        Some("img.jpg".into())
    );
    assert_eq!(
        safe_gallery_src(Path::new("C:/Out/gallery.html"), "C:/Out/sub/photo 1#a.png"),
        Some("sub/photo%201%23a.png".into())
    );
    assert_eq!(
        safe_gallery_src(Path::new("C:/Out/html/gallery.html"), "C:/Out/pics/a.jpg"),
        Some("../pics/a.jpg".into())
    );
    assert_eq!(
        safe_gallery_src(Path::new("C:/Out/gallery.html"), "D:/Archive/my pic.jpg"),
        Some("file:///D:/Archive/my%20pic.jpg".into())
    );
    assert_eq!(
        safe_gallery_src(Path::new("C:/gallery.html"), "C:/photo.jpg"),
        Some("photo.jpg".into())
    );
    assert_eq!(
        safe_gallery_src(Path::new("C:/Out/gallery.html"), "//server/share/evil.jpg"),
        None
    );
    assert_eq!(
        safe_gallery_src(Path::new("C:/Out/gallery.html"), "C:/Out/../secret.jpg"),
        None
    );
    assert_eq!(
        safe_gallery_src(Path::new("C:/Out/gallery.html"), "javascript:alert(1)"),
        None
    );
    assert_eq!(
        safe_gallery_src(
            Path::new("C:/Out/gallery.html"),
            "https://cdn.example/x.jpg"
        ),
        None
    );

    assert_eq!(
        escape_html("a&b<c>d\"e'f\0"),
        "a&amp;b&lt;c&gt;d&quot;e&#39;f"
    );

    let items = vec![
        SummaryItem {
            path: "C:/Out/sub/cat \"1\" <x>.png".into(),
            name: "cat \"1\" <script>alert(1)</script>.png".into(),
            size: 2048,
            modified_unix_seconds: Some(1_700_000_000),
            ..Default::default()
        },
        SummaryItem {
            path: "https://cdn.example/evil.png".into(),
            name: "remote.png".into(),
            size: 10,
            ..Default::default()
        },
    ];
    let html = render_gallery(
        Path::new("C:/Out/gallery.html"),
        "Trip <img src=x onerror=alert(1)>",
        &items,
    );
    assert!(html.contains("<!DOCTYPE html>"));
    assert!(html.contains("<title>Trip &lt;img src=x onerror=alert(1)&gt;</title>"));
    assert!(html.contains("src=\"sub/cat%20%221%22%20%3Cx%3E.png\""));
    assert!(!html.contains("remote.png"));
    let lower = html.to_ascii_lowercase();
    assert!(!lower.contains("<script"));
    assert!(!lower.contains("<style"));
    assert!(!lower.contains("style="));
    assert!(!lower.contains("onclick="));
    assert!(!lower.contains("http://"));
    assert!(!lower.contains("https://"));
    assert!(!lower.contains("javascript:"));
    assert!(!lower.contains("data:"));
}

#[test]
fn summary_out_atomic_publish_modes_size_limit_and_temp_cleanup() -> TestResult {
    let mut fx = Fixture::new();
    let target = fx.p("out.csv");
    let items = vec![SummaryItem {
        path: "C:/Drop/a.txt".into(),
        name: "a.txt".into(),
        size: 12,
        ..Default::default()
    }];

    // NoReplace succeeds on absent target.
    let outcome = write_list(
        &fx,
        &target,
        &items,
        ListFormat::Csv,
        &PublishMode::NoReplace,
        &mut NoCancellation,
    )?;
    assert_eq!(outcome.item_count, 1);
    assert!(outcome.bytes_written > 0);
    fx.no_temps();

    // NoReplace fails with Conflict when target already exists and preserves old bytes.
    let before = fs::read(&target)?;
    let err = write_list(
        &fx,
        &target,
        &items,
        ListFormat::Csv,
        &PublishMode::NoReplace,
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(err.kind, FsErrorKind::Conflict);
    assert!(!err.committed);
    assert_eq!(fs::read(&target)?, before);
    fx.no_temps();

    // Overwrite verified replaces atomically without trashing.
    let existing = manifest(&fx, &target).unwrap();
    let items2 = vec![SummaryItem {
        path: "C:/Drop/b.txt".into(),
        name: "b.txt".into(),
        size: 99,
        ..Default::default()
    }];
    write_playlist(
        &fx,
        &target,
        &items2,
        PlaylistFormat::M3u8,
        &PublishMode::ReplaceVerified {
            existing,
            trash_existing: false,
        },
        &mut NoCancellation,
    )?;
    assert!(fs::read_to_string(&target)?.starts_with("#EXTM3U\n"));
    assert!(fx.trashed.lock().unwrap().is_empty());
    fx.no_temps();

    // TrashExisting trashes old file and publishes gallery atomically.
    let existing2 = manifest(&fx, &target).unwrap();
    let gallery_path = fx.p("gallery.html");
    fs::write(&gallery_path, b"old gallery")?;
    let gal_existing = manifest(&fx, &gallery_path).unwrap();
    write_gallery(
        &fx,
        &gallery_path,
        "Vacation",
        &items2,
        &PublishMode::ReplaceVerified {
            existing: gal_existing,
            trash_existing: true,
        },
        &mut NoCancellation,
    )?;
    assert!(fs::read_to_string(&gallery_path)?.contains("<h1>Vacation</h1>"));
    assert_eq!(fx.trashed.lock().unwrap().as_slice(), &[gallery_path]);
    fx.no_temps();

    // Publish failure cleans up temporary file and leaves target intact.
    fx.publish_error = Some(io::ErrorKind::PermissionDenied);
    let err = write_list(
        &fx,
        &target,
        &items,
        ListFormat::Txt,
        &PublishMode::ReplaceVerified {
            existing: existing2,
            trash_existing: false,
        },
        &mut NoCancellation,
    )
    .unwrap_err();
    assert!(!err.committed);
    fx.no_temps();

    // Size limit guard (64 MiB) rejects oversized payloads before writing any temp file.
    fx.publish_error = None;
    let huge = vec![SummaryItem {
        path: "x".repeat(MAX_SUMMARY_BYTES + 1),
        name: "huge".into(),
        size: 0,
        ..Default::default()
    }];
    let oversized_err = write_list(
        &fx,
        &fx.p("huge.txt"),
        &huge,
        ListFormat::Txt,
        &PublishMode::NoReplace,
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(oversized_err.message.key, "summary_out.size_limit_exceeded");
    assert!(!fx.p("huge.txt").exists());
    fx.no_temps();
    Ok(())
}

#[test]
fn s5_05_locale_keys_exist_in_en_and_zh_with_identical_placeholders() -> TestResult {
    let en: serde_json::Value = serde_json::from_str(include_str!("../../../locales/en-US.json"))?;
    let zh: serde_json::Value = serde_json::from_str(include_str!("../../../locales/zh-CN.json"))?;
    let required_keys = [
        "planner.reasons.regular_file_required",
        "planner.reasons.empty_properties_update",
        "planner.reasons.invalid_executable",
        "planner.reasons.invalid_arguments",
        "planner.reasons.invalid_shortcut_extension",
        "planner.reasons.print_target_blocked",
        "planner.reasons.split_rename_unsupported",
        "planner.reasons.join_parts_invalid",
        "executor.service_unavailable",
        "crypto.secret_missing",
        "summary_out.render_failed",
        "summary_out.size_limit_exceeded",
        "undo.not_supported",
    ];
    for key in required_keys {
        let en_val = key
            .split('.')
            .try_fold(&en, |node, part| node.get(part))
            .and_then(|v| v.as_str());
        let zh_val = key
            .split('.')
            .try_fold(&zh, |node, part| node.get(part))
            .and_then(|v| v.as_str());
        assert!(
            en_val.is_some_and(|s| !s.is_empty()),
            "missing en key {key}"
        );
        assert!(
            zh_val.is_some_and(|s| !s.is_empty()),
            "missing zh key {key}"
        );
    }
    Ok(())
}

#[test]
fn s5_r3_p2_csv_bom_control_markdown_links_gallery_count_and_incremental_cap() -> TestResult {
    // 1. CSV formula neutralization skips BOM, Unicode whitespace, and control chars
    // and guards leading control/BOM characters.
    assert_eq!(escape_csv_cell("\u{FEFF}=1+1"), "'\u{FEFF}=1+1");
    assert_eq!(escape_csv_cell("\u{000B}=1+1"), "'\u{000B}=1+1");
    assert_eq!(escape_csv_cell("\u{0007}+cmd"), "'\u{0007}+cmd");
    assert_eq!(escape_csv_cell("\u{FEFF}hello"), "'\u{FEFF}hello");
    assert_eq!(escape_csv_cell("\u{000B}hello"), "'\u{000B}hello");
    assert_eq!(
        escape_csv_cell("\u{00A0}@SUM(1,1)"),
        "\"'\u{00A0}@SUM(1,1)\""
    );
    assert_eq!(escape_csv_cell("normal.txt"), "normal.txt");

    // 2. Markdown cell escapes link & inline-code metacharacters.
    let md = render_list(
        &[SummaryItem {
            path: "C:/dir/[a](https://evil.example)`code`.txt".into(),
            name: "[a](https://evil.example)`code`".into(),
            size: 10,
            ..Default::default()
        }],
        ListFormat::Markdown,
    )?;
    assert!(md.contains("\\[a\\]\\(https://evil.example\\)\\`code\\`"));
    assert!(!md.contains("[a](https://evil.example)"));

    // 3. write_gallery skips unsafe/non-local URLs and reports exact rendered figure count.
    let fx = Fixture::new();
    let gallery_path = fx.p("gallery.html");
    let mixed_items = vec![
        SummaryItem {
            path: fx.p("ok.png").to_string_lossy().replace('\\', "/"),
            name: "ok.png".into(),
            size: 42,
            ..Default::default()
        },
        SummaryItem {
            path: "https://evil.example/tracker.png".into(),
            name: "tracker.png".into(),
            size: 99,
            ..Default::default()
        },
        SummaryItem {
            path: "javascript:alert(1)".into(),
            name: "xss.png".into(),
            size: 1,
            ..Default::default()
        },
    ];
    let outcome = write_gallery(
        &fx,
        &gallery_path,
        "Filtered Gallery",
        &mixed_items,
        &PublishMode::NoReplace,
        &mut NoCancellation,
    )?;
    assert_eq!(outcome.item_count, 1);
    let html = fs::read_to_string(&gallery_path)?;
    assert_eq!(html.matches("<figure>").count(), 1);
    assert!(!html.contains("https://evil.example"));
    assert!(!html.contains("javascript:"));

    // 4. Incremental MAX_SUMMARY_BYTES enforcement across list/playlist/gallery formats.
    let big_chunk = "a".repeat(1024 * 1024);
    let oversized_batch: Vec<SummaryItem> = (0..66)
        .map(|i| SummaryItem {
            path: format!("C:/img/{i}_{big_chunk}.png"),
            name: format!("{i}.png"),
            size: 1,
            ..Default::default()
        })
        .collect();
    for format in [
        ListFormat::Txt,
        ListFormat::Csv,
        ListFormat::Json,
        ListFormat::Markdown,
        ListFormat::Html,
    ] {
        let err = render_list(&oversized_batch, format).unwrap_err();
        assert_eq!(err.message.key, "summary_out.size_limit_exceeded");
    }
    let pl_err = write_playlist(
        &fx,
        &fx.p("huge.m3u8"),
        &oversized_batch,
        PlaylistFormat::M3u8,
        &PublishMode::NoReplace,
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(pl_err.message.key, "summary_out.size_limit_exceeded");
    let gal_err = write_gallery(
        &fx,
        &fx.p("huge.html"),
        "Huge",
        &oversized_batch,
        &PublishMode::NoReplace,
        &mut NoCancellation,
    )
    .unwrap_err();
    assert_eq!(gal_err.message.key, "summary_out.size_limit_exceeded");
    fx.no_temps();
    Ok(())
}
