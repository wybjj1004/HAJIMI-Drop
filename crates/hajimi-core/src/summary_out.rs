//! Atomic summary output writers (`CreateList`, `CreatePlaylist`, `CreateGallery`)
//! routed strictly through `FsPlatform`. Zero external URLs, zero `<script>`, zero event
//! handlers, strict CSV formula neutralization, and HTML/Markdown/attribute escaping.
pub use crate::crypto::PublishMode;
use crate::{
    crypto::{
        custom_error, hash_file_entry, single_file_manifest, validate_absolute_file_path,
        validate_target_availability, OwnedTemps,
    },
    fs_ops::{
        error as fs_error, io_kind, Checkpoint, CleanupFailure, FsError, FsErrorKind, FsPlatform,
        OperationControl,
    },
    ListFormat, PlaylistFormat,
};
use chrono::{DateTime, SecondsFormat, Utc};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Maximum rendered summary payload size (64 MiB) to guard against unbounded memory growth.
pub const MAX_SUMMARY_BYTES: usize = 64 * 1024 * 1024;

/// Structured source record supplied to `CreateList`, `CreatePlaylist`, and `CreateGallery`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SummaryItem {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub modified_unix_seconds: Option<i64>,
    pub is_dir: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
}

/// Verified outcome returned after atomically committing a summary output file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryOutcome {
    pub bytes_written: u64,
    pub item_count: usize,
    pub sha256: [u8; 32],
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

fn temp_summary_path(target: &Path) -> Result<PathBuf, FsErrorKind> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = target.parent().ok_or(FsErrorKind::InvalidPath)?;
    Ok(parent.join(format!(
        ".hajimi-summary-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )))
}

fn strip_line_breaks(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !matches!(c, '\r' | '\n' | '\0'))
        .collect()
}

fn format_modified_utc(seconds: Option<i64>) -> String {
    seconds
        .and_then(|s| DateTime::<Utc>::from_timestamp(s, 0))
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_default()
}

/// Escapes a CSV cell per RFC 4180 and neutralizes spreadsheet formula injection.
/// Any cell whose first character is `=`, `+`, `-`, `@`, a control character, or UTF-8 BOM
/// (`\u{FEFF}`), or whose first non-whitespace, non-control, non-BOM character is `=`, `+`, `-`,
/// or `@`, is prefixed with a leading single quote (`'`) before RFC 4180 quoting.
pub fn escape_csv_cell(raw: &str) -> String {
    let clean = raw.replace('\0', "");
    let first = clean.chars().next();
    let first_significant = clean
        .chars()
        .find(|&c| !c.is_whitespace() && !c.is_control() && c != '\u{FEFF}');
    let needs_formula_guard = first
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@') || c.is_control() || c == '\u{FEFF}')
        || matches!(first_significant, Some('=' | '+' | '-' | '@'));
    let guarded = if needs_formula_guard {
        format!("'{clean}")
    } else {
        clean
    };
    if guarded.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", guarded.replace('"', "\"\""))
    } else {
        guarded
    }
}

/// Escapes text for safe inclusion in HTML text nodes and double-/single-quoted attributes.
pub fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            '\0' => {}
            _ => out.push(ch),
        }
    }
    out
}

fn escape_markdown_cell(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\|"),
            '[' => out.push_str("\\["),
            ']' => out.push_str("\\]"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '`' => out.push_str("\\`"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' | '\n' => out.push(' '),
            '\0' => {}
            _ => out.push(ch),
        }
    }
    out
}

fn percent_encode_uri_segment(segment: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(segment.len());
    for &b in segment.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Computes a safe offline `src` URL for `item_path` relative to `gallery_target`.
/// Returns either a strictly percent-encoded relative path (when both share a drive/root)
/// or a strictly percent-encoded `file:///` URI. Never emits `http://`, `https://`,
/// `javascript:`, or `data:` schemes.
pub fn safe_gallery_src(gallery_target: &Path, item_path: &str) -> Option<String> {
    let clean_item = strip_line_breaks(item_path);
    if clean_item.is_empty() {
        return None;
    }
    let item_norm = clean_item.replace('\\', "/");
    let gallery_norm = gallery_target.to_string_lossy().replace('\\', "/");
    let gallery_dir = match gallery_norm.rsplit_once('/') {
        Some(("", _)) => "/",
        Some((d, _))
            if d.len() == 2 && d.as_bytes()[0].is_ascii_alphabetic() && d.as_bytes()[1] == b':' =>
        {
            &gallery_norm[..3]
        }
        Some((d, _)) => d,
        None => "",
    };

    fn split_root(p: &str) -> Option<(String, Vec<&str>)> {
        let b = p.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && &b[1..3] == b":/" {
            let root = format!("{}:", (b[0] as char).to_ascii_uppercase());
            let parts = p[3..].split('/').filter(|s| !s.is_empty()).collect();
            Some((root, parts))
        } else if let Some(rest) = p.strip_prefix('/') {
            if rest.starts_with('/') {
                return None;
            }
            let parts = rest.split('/').filter(|s| !s.is_empty()).collect();
            Some(("/".to_owned(), parts))
        } else {
            None
        }
    }

    let (item_root, item_parts) = split_root(&item_norm)?;
    if item_parts.iter().any(|&p| p == "." || p == "..") {
        return None;
    }

    if let Some((gal_root, gal_parts)) = split_root(gallery_dir) {
        if gal_root == item_root && !gal_parts.iter().any(|&p| p == "." || p == "..") {
            let mut common = 0usize;
            while common < gal_parts.len()
                && common < item_parts.len()
                && gal_parts[common].eq_ignore_ascii_case(item_parts[common])
            {
                common += 1;
            }
            // Prefer relative path when the image is inside the gallery directory or a sibling
            // sharing at least one non-root ancestor; otherwise fall back to `file:///`.
            let share_ancestor = gal_parts.is_empty() || common > 0;
            if share_ancestor {
                let mut rel = Vec::new();
                for _ in common..gal_parts.len() {
                    rel.push("..".to_owned());
                }
                for seg in &item_parts[common..] {
                    rel.push(percent_encode_uri_segment(seg));
                }
                if !rel.is_empty() {
                    return Some(rel.join("/"));
                }
            }
        }
    }

    let mut uri = String::from("file:///");
    if item_root != "/" {
        uri.push_str(&item_root);
        uri.push('/');
    }
    let encoded: Vec<String> = item_parts
        .iter()
        .map(|seg| percent_encode_uri_segment(seg))
        .collect();
    uri.push_str(&encoded.join("/"));
    Some(uri)
}

fn size_limit_exceeded() -> FsError {
    custom_error(
        FsErrorKind::Unsupported,
        "summary_out.size_limit_exceeded",
        false,
    )
}

fn push_bounded(out: &mut String, chunk: &str, limit: Option<usize>) -> Result<(), FsError> {
    if let Some(max_bytes) = limit {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(size_limit_exceeded());
        }
    }
    out.push_str(chunk);
    Ok(())
}

struct BoundedJsonWriter {
    buf: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl BoundedJsonWriter {
    fn new(limit: usize) -> Self {
        Self {
            buf: Vec::new(),
            limit,
            exceeded: false,
        }
    }
}

impl Write for BoundedJsonWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buf.len().saturating_add(data.len()) > self.limit {
            self.exceeded = true;
            return Err(io::Error::other("summary size limit exceeded"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Renders a file list in the requested [`ListFormat`], enforcing [`MAX_SUMMARY_BYTES`] incrementally.
pub fn render_list(items: &[SummaryItem], format: ListFormat) -> Result<String, FsError> {
    let limit = Some(MAX_SUMMARY_BYTES);
    match format {
        ListFormat::Txt => {
            let mut out = String::new();
            for item in items {
                let line = format!("{}\n", strip_line_breaks(&item.path));
                push_bounded(&mut out, &line, limit)?;
            }
            Ok(out)
        }
        ListFormat::Csv => {
            let mut out = String::from("name,path,size,modified_utc,is_dir\r\n");
            for item in items {
                let name = escape_csv_cell(&item.name);
                let path = escape_csv_cell(&item.path);
                let modified = escape_csv_cell(&format_modified_utc(item.modified_unix_seconds));
                let line = format!("{name},{path},{},{modified},{}\r\n", item.size, item.is_dir);
                push_bounded(&mut out, &line, limit)?;
            }
            Ok(out)
        }
        ListFormat::Json => {
            #[derive(serde::Serialize)]
            struct JsonRow<'a> {
                name: &'a str,
                path: &'a str,
                size: u64,
                modified_utc: Option<String>,
                is_dir: bool,
            }
            let rows: Vec<JsonRow<'_>> = items
                .iter()
                .map(|item| {
                    let formatted = format_modified_utc(item.modified_unix_seconds);
                    JsonRow {
                        name: &item.name,
                        path: &item.path,
                        size: item.size,
                        modified_utc: (!formatted.is_empty()).then_some(formatted),
                        is_dir: item.is_dir,
                    }
                })
                .collect();
            let mut writer = BoundedJsonWriter::new(MAX_SUMMARY_BYTES.saturating_sub(1));
            if serde_json::to_writer_pretty(&mut writer, &rows).is_err() {
                if writer.exceeded {
                    return Err(size_limit_exceeded());
                }
                return Err(custom_error(
                    FsErrorKind::Verification,
                    "summary_out.render_failed",
                    false,
                ));
            }
            let mut json = String::from_utf8(writer.buf).map_err(|_| {
                custom_error(
                    FsErrorKind::Verification,
                    "summary_out.render_failed",
                    false,
                )
            })?;
            push_bounded(&mut json, "\n", limit)?;
            Ok(json)
        }
        ListFormat::Markdown => {
            let mut out = String::from(
                "| Name | Path | Size | Modified (UTC) | Directory |\n| --- | --- | ---: | --- | --- |\n",
            );
            for item in items {
                let name = escape_markdown_cell(&item.name);
                let path = escape_markdown_cell(&item.path);
                let modified =
                    escape_markdown_cell(&format_modified_utc(item.modified_unix_seconds));
                let line = format!(
                    "| {name} | {path} | {} | {modified} | {} |\n",
                    item.size, item.is_dir
                );
                push_bounded(&mut out, &line, limit)?;
            }
            Ok(out)
        }
        ListFormat::Html => {
            let mut out = String::from(
                "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src 'self' file:; style-src 'none'; script-src 'none';\">\n<title>File List</title>\n</head>\n<body>\n<h1>File List</h1>\n<table>\n<thead><tr><th>Name</th><th>Path</th><th>Size</th><th>Modified (UTC)</th><th>Directory</th></tr></thead>\n<tbody>\n",
            );
            for item in items {
                let name = escape_html(&item.name);
                let path = escape_html(&item.path);
                let modified = escape_html(&format_modified_utc(item.modified_unix_seconds));
                let line = format!(
                    "<tr><td>{name}</td><td>{path}</td><td>{}</td><td>{modified}</td><td>{}</td></tr>\n",
                    item.size, item.is_dir
                );
                push_bounded(&mut out, &line, limit)?;
            }
            push_bounded(&mut out, "</tbody>\n</table>\n</body>\n</html>\n", limit)?;
            Ok(out)
        }
    }
}

fn playlist_display_title(item: &SummaryItem) -> String {
    let title = item
        .title
        .as_deref()
        .map(strip_line_breaks)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let artist = item
        .artist
        .as_deref()
        .map(strip_line_breaks)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    match (artist, title) {
        (Some(a), Some(t)) => format!("{a} - {t}"),
        (None, Some(t)) => t,
        _ => strip_line_breaks(&item.name),
    }
}

fn render_playlist_checked(
    items: &[SummaryItem],
    format: PlaylistFormat,
    limit: Option<usize>,
) -> Result<String, FsError> {
    match format {
        PlaylistFormat::M3u8 => {
            let mut out = String::from("#EXTM3U\n");
            for item in items {
                let display = playlist_display_title(item);
                let path = strip_line_breaks(&item.path);
                let entry = format!("#EXTINF:-1,{display}\n{path}\n");
                push_bounded(&mut out, &entry, limit)?;
            }
            Ok(out)
        }
        PlaylistFormat::Pls => {
            let mut out = String::from("[playlist]\n");
            for (idx, item) in items.iter().enumerate() {
                let n = idx + 1;
                let path = strip_line_breaks(&item.path);
                let title = playlist_display_title(item);
                let entry = format!("File{n}={path}\nTitle{n}={title}\nLength{n}=-1\n");
                push_bounded(&mut out, &entry, limit)?;
            }
            let footer = format!("NumberOfEntries={}\nVersion=2\n", items.len());
            push_bounded(&mut out, &footer, limit)?;
            Ok(out)
        }
    }
}

/// Renders a playlist in the requested [`PlaylistFormat`] (`M3u8` or `Pls`).
pub fn render_playlist(items: &[SummaryItem], format: PlaylistFormat) -> String {
    render_playlist_checked(items, format, None).unwrap_or_default()
}

fn render_gallery_checked(
    gallery_target: &Path,
    title: &str,
    items: &[SummaryItem],
    limit: Option<usize>,
) -> Result<(String, usize), FsError> {
    let clean_title = strip_line_breaks(title);
    let safe_title = if clean_title.trim().is_empty() {
        "Gallery".to_owned()
    } else {
        escape_html(clean_title.trim())
    };
    let mut out = String::new();
    let header = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src 'self' file:; style-src 'none'; script-src 'none';\">\n<title>{safe_title}</title>\n</head>\n<body>\n<main>\n<h1>{safe_title}</h1>\n<section>\n"
    );
    push_bounded(&mut out, &header, limit)?;
    let mut rendered_count = 0usize;
    for item in items {
        let Some(src) = safe_gallery_src(gallery_target, &item.path) else {
            continue;
        };
        let safe_src = escape_html(&src);
        let safe_name = escape_html(&strip_line_breaks(&item.name));
        let safe_modified = escape_html(&format_modified_utc(item.modified_unix_seconds));
        let figure = format!(
            "<figure><img src=\"{safe_src}\" alt=\"{safe_name}\" loading=\"lazy\"><figcaption>{safe_name} ({} bytes{})</figcaption></figure>\n",
            item.size,
            if safe_modified.is_empty() {
                String::new()
            } else {
                format!(", {safe_modified}")
            }
        );
        push_bounded(&mut out, &figure, limit)?;
        rendered_count += 1;
    }
    push_bounded(&mut out, "</section>\n</main>\n</body>\n</html>\n", limit)?;
    Ok((out, rendered_count))
}

/// Renders a 100% offline, self-contained HTML5 static image gallery with strict HTML/attribute/URL
/// escaping, zero `<script>`, zero inline `style=`/`<style>`, zero event handlers, and zero
/// external URLs.
pub fn render_gallery(gallery_target: &Path, title: &str, items: &[SummaryItem]) -> String {
    render_gallery_checked(gallery_target, title, items, None)
        .map(|(html, _)| html)
        .unwrap_or_default()
}

fn write_atomic_bytes(
    platform: &dyn FsPlatform,
    target: &Path,
    bytes: &[u8],
    item_count: usize,
    publish_mode: &PublishMode,
    control: &mut dyn OperationControl,
) -> Result<SummaryOutcome, FsError> {
    let mut owned = OwnedTemps::new(platform);
    let mut committed = false;

    let result = (|| -> Result<SummaryOutcome, Failure> {
        if bytes.len() > MAX_SUMMARY_BYTES {
            return Err(Failure::Custom(
                FsErrorKind::Unsupported,
                "summary_out.size_limit_exceeded",
            ));
        }
        validate_absolute_file_path(platform, target)?;
        validate_target_availability(platform, target, publish_mode, &[], control)?;

        let temp = temp_summary_path(target)?;
        let (mut out_file, owned_meta) = owned.create_file(&temp).map_err(io_kind)?;
        control.checkpoint(Checkpoint::CopyChunk, target, &temp)?;
        out_file.write_all(bytes).map_err(io_kind)?;
        out_file.flush().map_err(io_kind)?;
        out_file.sync_all().map_err(io_kind)?;
        drop(out_file);

        let expected_sha: [u8; 32] = Sha256::digest(bytes).into();
        control.checkpoint(Checkpoint::BeforeVerify, target, &temp)?;
        let staged_entry = hash_file_entry(platform, &temp, control)?;
        if staged_entry.metadata.identity != owned_meta.identity
            || staged_entry.metadata.size != bytes.len() as u64
            || staged_entry.sha256 != Some(expected_sha)
        {
            return Err(FsErrorKind::Verification.into());
        }

        control.checkpoint(Checkpoint::BeforePublish, target, &temp)?;
        let staged_manifest = single_file_manifest(staged_entry);
        match publish_mode {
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

        Ok(SummaryOutcome {
            bytes_written: bytes.len() as u64,
            item_count,
            sha256: expected_sha,
        })
    })();

    result.map_err(|failure| finalize_failure(failure, committed, owned.cleanup()))
}

/// Renders and atomically writes a [`ListFormat`] summary file via `FsPlatform`.
pub fn write_list(
    platform: &dyn FsPlatform,
    target: &Path,
    items: &[SummaryItem],
    format: ListFormat,
    publish_mode: &PublishMode,
    control: &mut dyn OperationControl,
) -> Result<SummaryOutcome, FsError> {
    let rendered = render_list(items, format)?;
    write_atomic_bytes(
        platform,
        target,
        rendered.as_bytes(),
        items.len(),
        publish_mode,
        control,
    )
}

/// Renders and atomically writes a [`PlaylistFormat`] playlist file via `FsPlatform`.
pub fn write_playlist(
    platform: &dyn FsPlatform,
    target: &Path,
    items: &[SummaryItem],
    format: PlaylistFormat,
    publish_mode: &PublishMode,
    control: &mut dyn OperationControl,
) -> Result<SummaryOutcome, FsError> {
    let rendered = render_playlist_checked(items, format, Some(MAX_SUMMARY_BYTES))?;
    write_atomic_bytes(
        platform,
        target,
        rendered.as_bytes(),
        items.len(),
        publish_mode,
        control,
    )
}

/// Renders and atomically writes a 100% offline HTML5 image gallery via `FsPlatform`.
pub fn write_gallery(
    platform: &dyn FsPlatform,
    target: &Path,
    title: &str,
    items: &[SummaryItem],
    publish_mode: &PublishMode,
    control: &mut dyn OperationControl,
) -> Result<SummaryOutcome, FsError> {
    let (rendered, rendered_count) =
        render_gallery_checked(target, title, items, Some(MAX_SUMMARY_BYTES))?;
    write_atomic_bytes(
        platform,
        target,
        rendered.as_bytes(),
        rendered_count,
        publish_mode,
        control,
    )
}
