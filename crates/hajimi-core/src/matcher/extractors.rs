//! Lazy, bounded, read-only metadata extractors (Office OOXML, PDF, MP3 ID3).
//! All extractors operate strictly on caller-opened `Read + Seek` handles so
//! `FsPlatform` reparse-point and cloud-placeholder protections are never bypassed.

use crate::AudioTagField;
use flate2::read::ZlibDecoder;
use quick_xml::{events::Event, Reader as XmlReader};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::{Read, Seek, SeekFrom},
};
use zip::ZipArchive;

/// Maximum UTF-8 bytes returned by any structured text extractor (1 MiB).
pub const MAX_EXTRACTED_TEXT_BYTES: u64 = 1024 * 1024;

// Office (OOXML) hard security bounds.
const OFFICE_MAX_ARCHIVE_BYTES: u64 = 32 * 1024 * 1024;
const OFFICE_MAX_XML_ENTRY_BYTES: u64 = 8 * 1024 * 1024;
const OFFICE_MAX_TOTAL_XML_BYTES: u64 = 32 * 1024 * 1024;
const OFFICE_MAX_EXPANSION_RATIO: u64 = 100;
const OFFICE_MAX_ARCHIVE_ENTRIES: usize = 4096;
const OFFICE_MAX_XML_ENTRIES: usize = 1024;
const OFFICE_MAX_CD_BYTES: u64 = 8 * 1024 * 1024;
const OFFICE_MAX_XML_DEPTH: usize = 256;

// PDF hard security bounds.
const PDF_MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
const PDF_MAX_STREAM_DECODED_BYTES: usize = 4 * 1024 * 1024;
const PDF_MAX_TOTAL_DECODED_BYTES: usize = 16 * 1024 * 1024;
const PDF_MAX_EXPANSION_RATIO: u64 = 100;
const PDF_MAX_OBJECTS: usize = 8192;
const PDF_MAX_STREAMS: usize = 2048;
const PDF_MAX_NESTING_DEPTH: usize = 16;
const PDF_MAX_OPERANDS: usize = 256;
const PDF_MAX_CMAP_RANGE: u32 = 4096;
const PDF_MAX_CMAP_ENTRIES: usize = 65_536;
const PDF_MAX_CMAP_TARGET_BYTES: usize = 32;
const PDF_MAX_CMAP_TOTAL_BYTES: usize = 1024 * 1024;

// Audio ID3 hard security bounds.
const ID3V2_MAX_TAG_BYTES: usize = 256 * 1024;
const ID3V2_MAX_FRAMES: usize = 1024;
const MAX_AUDIO_TAG_VALUE_BYTES: usize = 8192;

/// Bounded, read-only metadata extractor operating strictly on a caller-opened
/// stream (never opening filesystem paths directly).
pub trait MetadataExtractor {
    /// Returns whether this extractor handles files with the given lowercase
    /// extension (without leading dot, e.g. `"docx"`, `"pdf"`, `"mp3"`).
    fn supports_extension(&self, ext_lower: &str) -> bool;

    /// Extract sanitized UTF-8 body text up to `max_text_bytes`.
    /// Returns `None` if unsupported, malformed, encrypted, or exceeding security caps.
    fn extract_text<R: Read + Seek>(
        &self,
        _reader: &mut R,
        _file_len: u64,
        _ext_lower: &str,
        _max_text_bytes: usize,
    ) -> Option<String> {
        None
    }

    /// Extract structured audio metadata tags from an opened stream.
    /// Returns `None` if unsupported, malformed, or no tags are present.
    fn extract_audio_tags<R: Read + Seek>(
        &self,
        _reader: &mut R,
        _file_len: u64,
        _ext_lower: &str,
    ) -> Option<BTreeMap<AudioTagField, String>> {
        None
    }
}

/// Extract lowercase lexical extension using the matcher's canonical dot rule
/// (`README`, `.gitignore`, and `name.` have no extension; `.config.json` -> `json`).
pub(crate) fn extension_lower(path: &str) -> Option<String> {
    let normalized = path.replace('\\', "/");
    let leaf = normalized
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    let (_, ext) = leaf
        .rsplit_once('.')
        .filter(|(stem, ext)| !stem.is_empty() && !ext.is_empty())?;
    Some(ext.to_ascii_lowercase())
}

fn push_sanitized_text(out: &mut String, text: &str, max_bytes: usize) -> bool {
    for ch in text.chars() {
        if !push_sanitized_char(out, ch, max_bytes) {
            return false;
        }
    }
    true
}

fn push_sanitized_char(out: &mut String, ch: char, max_bytes: usize) -> bool {
    let mapped = match ch {
        '\r' => '\n',
        '\t' | '\n' => ch,
        c if c.is_control() => return true,
        c => c,
    };
    if out.len().saturating_add(mapped.len_utf8()) > max_bytes {
        return false;
    }
    out.push(mapped);
    true
}

fn push_separator(out: &mut String, sep: char, max_bytes: usize) -> bool {
    if out.is_empty() || out.ends_with(sep) || (sep == ' ' && out.ends_with('\n')) {
        return true;
    }
    if out.len().saturating_add(sep.len_utf8()) > max_bytes {
        return false;
    }
    out.push(sep);
    true
}

// ---------------------------------------------------------------------------
// Office Document Text Extractor (.docx / .xlsx / .pptx)
// ---------------------------------------------------------------------------

/// Bounded OOXML document text extractor for `.docx`, `.xlsx`, and `.pptx`.
pub struct OfficeTextExtractor;

#[derive(Clone, Copy, PartialEq, Eq)]
enum OfficeXmlKind {
    DocxDocument,
    XlsxSharedStrings,
    XlsxWorksheet,
    PptxSlide,
}

impl MetadataExtractor for OfficeTextExtractor {
    fn supports_extension(&self, ext_lower: &str) -> bool {
        matches!(ext_lower, "docx" | "xlsx" | "pptx")
    }

    fn extract_text<R: Read + Seek>(
        &self,
        reader: &mut R,
        file_len: u64,
        ext_lower: &str,
        max_text_bytes: usize,
    ) -> Option<String> {
        if !self.supports_extension(ext_lower)
            || !(22..=OFFICE_MAX_ARCHIVE_BYTES).contains(&file_len)
        {
            return None;
        }
        let max_text = max_text_bytes.min(MAX_EXTRACTED_TEXT_BYTES as usize);

        reader.seek(SeekFrom::Start(0)).ok()?;
        let mut magic = [0u8; 4];
        reader.read_exact(&mut magic).ok()?;
        if magic != *b"PK\x03\x04" {
            return None;
        }

        // Pre-validate EOCD bounds before handing the stream to ZipArchive.
        validate_office_eocd(reader, file_len)?;
        reader.seek(SeekFrom::Start(0)).ok()?;

        let mut archive = ZipArchive::new(reader).ok()?;
        if archive.len() > OFFICE_MAX_ARCHIVE_ENTRIES {
            return None;
        }

        let mut targets: Vec<(usize, String, OfficeXmlKind)> = Vec::new();
        for (index, name_result) in archive.file_names().enumerate() {
            let name = name_result.ok()?;
            let kind = match ext_lower {
                "docx" if name == "word/document.xml" => OfficeXmlKind::DocxDocument,
                "xlsx" if name == "xl/sharedStrings.xml" => OfficeXmlKind::XlsxSharedStrings,
                "xlsx" if is_xlsx_sheet_path(&name) => OfficeXmlKind::XlsxWorksheet,
                "pptx" if is_pptx_slide_path(&name) => OfficeXmlKind::PptxSlide,
                _ => continue,
            };
            targets.push((index, name.into_owned(), kind));
            if targets.len() > OFFICE_MAX_XML_ENTRIES {
                return None;
            }
        }
        if targets.is_empty() {
            return None;
        }

        targets.sort_by(|(_, a_name, a_kind), (_, b_name, b_kind)| {
            office_entry_sort_key(a_name, *a_kind).cmp(&office_entry_sort_key(b_name, *b_kind))
        });

        let mut remaining_xml_budget =
            OFFICE_MAX_TOTAL_XML_BYTES.min(file_len.saturating_mul(OFFICE_MAX_EXPANSION_RATIO));
        let mut out = String::new();

        for (index, _, kind) in targets {
            let xml_bytes =
                read_zip_entry_bounded(&mut archive, index, file_len, &mut remaining_xml_budget)?;
            let xml_string = String::from_utf8(xml_bytes).ok()?;
            let xml = xml_string.strip_prefix('\u{feff}').unwrap_or(&xml_string);
            if !out.is_empty() && !push_separator(&mut out, '\n', max_text) {
                return None;
            }
            parse_office_xml(xml, kind, &mut out, max_text)?;
        }

        while out.ends_with('\n') {
            out.pop();
        }
        Some(out)
    }
}

fn validate_office_eocd<R: Read + Seek>(reader: &mut R, file_len: u64) -> Option<()> {
    let tail_len = file_len.min(65_557) as usize;
    let tail_start = file_len.checked_sub(tail_len as u64)?;
    reader.seek(SeekFrom::Start(tail_start)).ok()?;
    let mut tail = vec![0u8; tail_len];
    reader.read_exact(&mut tail).ok()?;

    let mut eocd_rel = None;
    for i in (0..=tail_len.saturating_sub(22)).rev() {
        if tail.get(i..i + 4) == Some(b"PK\x05\x06") {
            let comment_len = u16::from_le_bytes([*tail.get(i + 20)?, *tail.get(i + 21)?]) as usize;
            if i + 22 + comment_len == tail_len {
                eocd_rel = Some(i);
                break;
            }
        }
    }
    let rel = eocd_rel?;
    let e = tail.get(rel..rel + 22)?;
    let disk_no = u16::from_le_bytes([e[4], e[5]]);
    let cd_disk = u16::from_le_bytes([e[6], e[7]]);
    let disk_count = u16::from_le_bytes([e[8], e[9]]);
    let total_count = u16::from_le_bytes([e[10], e[11]]);
    let cd_size = u32::from_le_bytes([e[12], e[13], e[14], e[15]]);
    let cd_offset = u32::from_le_bytes([e[16], e[17], e[18], e[19]]);

    if disk_no != 0
        || cd_disk != 0
        || disk_count == u16::MAX
        || total_count == u16::MAX
        || cd_size == u32::MAX
        || cd_offset == u32::MAX
    {
        return None;
    }
    if usize::from(total_count.max(disk_count)) > OFFICE_MAX_ARCHIVE_ENTRIES
        || u64::from(cd_size) > OFFICE_MAX_CD_BYTES
    {
        return None;
    }
    let cd_end = u64::from(cd_offset).checked_add(u64::from(cd_size))?;
    if cd_end > file_len {
        return None;
    }
    Some(())
}

fn is_xlsx_sheet_path(name: &str) -> bool {
    name.strip_prefix("xl/worksheets/sheet")
        .and_then(|rest| rest.strip_suffix(".xml"))
        .is_some_and(|mid| !mid.contains('/'))
}

fn is_pptx_slide_path(name: &str) -> bool {
    name.strip_prefix("ppt/slides/slide")
        .and_then(|rest| rest.strip_suffix(".xml"))
        .is_some_and(|mid| !mid.contains('/'))
}

fn office_entry_sort_key(name: &str, kind: OfficeXmlKind) -> (u8, u64, &str) {
    let group = match kind {
        OfficeXmlKind::DocxDocument | OfficeXmlKind::XlsxSharedStrings => 0,
        OfficeXmlKind::XlsxWorksheet | OfficeXmlKind::PptxSlide => 1,
    };
    let num = name
        .strip_prefix("xl/worksheets/sheet")
        .or_else(|| name.strip_prefix("ppt/slides/slide"))
        .and_then(|rest| rest.strip_suffix(".xml"))
        .and_then(|digits| digits.parse::<u64>().ok())
        .unwrap_or(u64::MAX);
    (group, num, name)
}

fn read_zip_entry_bounded<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    index: usize,
    file_len: u64,
    remaining_xml_budget: &mut u64,
) -> Option<Vec<u8>> {
    let mut entry = archive.by_index(index).ok()?;
    if entry.encrypted() {
        return None;
    }
    let declared_uncompressed = entry.size();
    let declared_compressed = entry.compressed_size();
    if declared_compressed > file_len {
        return None;
    }
    let max_by_ratio = declared_compressed.saturating_mul(OFFICE_MAX_EXPANSION_RATIO);
    if declared_uncompressed > OFFICE_MAX_XML_ENTRY_BYTES
        || declared_uncompressed > *remaining_xml_budget
        || declared_uncompressed > max_by_ratio
    {
        return None;
    }

    // Stream with a strict take cap so forged headers cannot cause OOM.
    let stream_cap = OFFICE_MAX_XML_ENTRY_BYTES
        .min(*remaining_xml_budget)
        .min(max_by_ratio);
    let mut xml_bytes = Vec::new();
    let mut buf = [0u8; 8192];
    let mut limited = (&mut entry).take(stream_cap.saturating_add(1));
    loop {
        let n = limited.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        if (xml_bytes.len() as u64).saturating_add(n as u64) > stream_cap {
            return None;
        }
        xml_bytes.extend_from_slice(&buf[..n]);
    }
    if xml_bytes.len() as u64 != declared_uncompressed {
        return None;
    }
    *remaining_xml_budget = remaining_xml_budget.saturating_sub(xml_bytes.len() as u64);
    Some(xml_bytes)
}

fn parse_office_xml(
    xml: &str,
    kind: OfficeXmlKind,
    out: &mut String,
    max_text_bytes: usize,
) -> Option<()> {
    let mut reader = XmlReader::from_str(xml);
    let mut depth = 0usize;
    let mut capture_depth = 0usize;
    let mut skip_phonetic_depth = 0usize;
    let mut in_shared_string_cell = false;
    let mut cell_has_text = false;
    let mut para_has_text = false;

    loop {
        match reader.read_event().ok()? {
            Event::DocType(_) => return None,
            Event::Start(e) => {
                depth = depth.checked_add(1)?;
                if depth > OFFICE_MAX_XML_DEPTH {
                    return None;
                }
                let qname = e.name().0;
                let local_name = e.local_name();
                let local = local_name.as_ref();
                match kind {
                    OfficeXmlKind::DocxDocument => {
                        if local == "t" {
                            capture_depth += 1;
                        } else if local == "tab" {
                            if !push_sanitized_char(out, '\t', max_text_bytes) {
                                return None;
                            }
                            para_has_text = true;
                        } else if matches!(local, "br" | "cr") {
                            if !push_sanitized_char(out, '\n', max_text_bytes) {
                                return None;
                            }
                            para_has_text = false;
                        } else if local == "p" {
                            para_has_text = false;
                        }
                    }
                    OfficeXmlKind::XlsxSharedStrings => {
                        if local == "rPh" {
                            skip_phonetic_depth += 1;
                        } else if local == "t" && skip_phonetic_depth == 0 {
                            capture_depth += 1;
                        } else if local == "si" {
                            para_has_text = false;
                        }
                    }
                    OfficeXmlKind::XlsxWorksheet => {
                        if local == "rPh" {
                            skip_phonetic_depth += 1;
                        } else if local == "c" {
                            in_shared_string_cell = false;
                            cell_has_text = false;
                            for attr in e.attributes() {
                                let attr = attr.ok()?;
                                if attr.key.0 == "t" && attr.value.as_ref() == "s" {
                                    in_shared_string_cell = true;
                                }
                            }
                        } else if skip_phonetic_depth == 0
                            && (local == "t" || (local == "v" && !in_shared_string_cell))
                        {
                            capture_depth += 1;
                        }
                    }
                    OfficeXmlKind::PptxSlide => {
                        if qname == "a:t" || qname == "t" {
                            capture_depth += 1;
                        } else if qname == "a:br" || local == "br" {
                            if !push_sanitized_char(out, '\n', max_text_bytes) {
                                return None;
                            }
                            para_has_text = false;
                        } else if qname == "a:p" || local == "p" {
                            para_has_text = false;
                        }
                    }
                }
            }
            Event::Empty(e) => {
                let qname = e.name().0;
                let local_name = e.local_name();
                let local = local_name.as_ref();
                match kind {
                    OfficeXmlKind::DocxDocument => {
                        if local == "tab" {
                            if !push_sanitized_char(out, '\t', max_text_bytes) {
                                return None;
                            }
                            para_has_text = true;
                        } else if matches!(local, "br" | "cr") {
                            if !push_sanitized_char(out, '\n', max_text_bytes) {
                                return None;
                            }
                            para_has_text = false;
                        }
                    }
                    OfficeXmlKind::PptxSlide if qname == "a:br" || local == "br" => {
                        if !push_sanitized_char(out, '\n', max_text_bytes) {
                            return None;
                        }
                        para_has_text = false;
                    }
                    _ => {}
                }
            }
            Event::End(e) => {
                depth = depth.saturating_sub(1);
                let qname = e.name().0;
                let local_name = e.local_name();
                let local = local_name.as_ref();
                match kind {
                    OfficeXmlKind::DocxDocument => {
                        if local == "t" {
                            capture_depth = capture_depth.saturating_sub(1);
                        } else if local == "p" && para_has_text {
                            if !push_separator(out, '\n', max_text_bytes) {
                                return None;
                            }
                            para_has_text = false;
                        }
                    }
                    OfficeXmlKind::XlsxSharedStrings => {
                        if local == "rPh" {
                            skip_phonetic_depth = skip_phonetic_depth.saturating_sub(1);
                        } else if local == "t" && skip_phonetic_depth == 0 {
                            capture_depth = capture_depth.saturating_sub(1);
                        } else if local == "si" && para_has_text {
                            if !push_separator(out, '\n', max_text_bytes) {
                                return None;
                            }
                            para_has_text = false;
                        }
                    }
                    OfficeXmlKind::XlsxWorksheet => {
                        if local == "rPh" {
                            skip_phonetic_depth = skip_phonetic_depth.saturating_sub(1);
                        } else if skip_phonetic_depth == 0
                            && (local == "t" || (local == "v" && !in_shared_string_cell))
                        {
                            capture_depth = capture_depth.saturating_sub(1);
                        } else if local == "c" {
                            in_shared_string_cell = false;
                            if cell_has_text && !push_separator(out, ' ', max_text_bytes) {
                                return None;
                            }
                            cell_has_text = false;
                        } else if local == "row" && para_has_text {
                            if out.ends_with(' ') {
                                out.pop();
                            }
                            if !push_separator(out, '\n', max_text_bytes) {
                                return None;
                            }
                            para_has_text = false;
                        }
                    }
                    OfficeXmlKind::PptxSlide => {
                        if qname == "a:t" || qname == "t" {
                            capture_depth = capture_depth.saturating_sub(1);
                        } else if (qname == "a:p" || local == "p") && para_has_text {
                            if !push_separator(out, '\n', max_text_bytes) {
                                return None;
                            }
                            para_has_text = false;
                        }
                    }
                }
            }
            Event::Text(t) => {
                if capture_depth > 0 {
                    let content = t.xml10_content();
                    if !content.is_empty() {
                        if !push_sanitized_text(out, &content, max_text_bytes) {
                            return None;
                        }
                        cell_has_text = true;
                        para_has_text = true;
                    }
                }
            }
            Event::CData(c) => {
                if capture_depth > 0 {
                    let content = c.xml10_content();
                    if !content.is_empty() {
                        if !push_sanitized_text(out, &content, max_text_bytes) {
                            return None;
                        }
                        cell_has_text = true;
                        para_has_text = true;
                    }
                }
            }
            Event::GeneralRef(r) => {
                // Decode built-in XML entities and character references only; reject any custom entity.
                let resolved_char = if r.is_char_ref() {
                    r.resolve_char_ref().ok()?
                } else {
                    match r.as_ref() {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        _ => return None,
                    }
                };
                if capture_depth > 0 {
                    if let Some(ch) = resolved_char {
                        if !push_sanitized_char(out, ch, max_text_bytes) {
                            return None;
                        }
                        cell_has_text = true;
                        para_has_text = true;
                    }
                }
            }
            Event::Eof => break,
            Event::Comment(_) | Event::Decl(_) | Event::PI(_) => {}
        }
    }
    Some(())
}

// ---------------------------------------------------------------------------
// Pure-Rust Bounded PDF Text Extractor (.pdf)
// ---------------------------------------------------------------------------

/// Pure-Rust bounded PDF body text extractor supporting uncompressed streams,
/// `FlateDecode`, UTF-16BE BOM strings, and `ToUnicode` CMaps.
pub struct PdfTextExtractor;

impl MetadataExtractor for PdfTextExtractor {
    fn supports_extension(&self, ext_lower: &str) -> bool {
        ext_lower == "pdf"
    }

    fn extract_text<R: Read + Seek>(
        &self,
        reader: &mut R,
        file_len: u64,
        ext_lower: &str,
        max_text_bytes: usize,
    ) -> Option<String> {
        if !self.supports_extension(ext_lower) || !(12..=PDF_MAX_FILE_BYTES).contains(&file_len) {
            return None;
        }
        let max_text = max_text_bytes.min(MAX_EXTRACTED_TEXT_BYTES as usize);

        reader.seek(SeekFrom::Start(0)).ok()?;
        let mut magic = [0u8; 5];
        reader.read_exact(&mut magic).ok()?;
        if &magic != b"%PDF-" {
            return None;
        }

        let mut bytes = Vec::with_capacity(file_len as usize);
        bytes.extend_from_slice(&magic);
        let rest_limit = PDF_MAX_FILE_BYTES - 5;
        reader
            .take(rest_limit.saturating_add(1))
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 != file_len {
            return None;
        }

        // Validate PDF version digit and trailing %%EOF marker (rejects truncated files).
        if !bytes.get(5).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        let tail_start = bytes.len().saturating_sub(1024);
        if !contains_subslice(&bytes[tail_start..], b"%%EOF") {
            return None;
        }

        extract_pdf_bytes(&bytes, max_text)
    }
}

#[derive(Default)]
struct CMapBudget {
    entries: usize,
    bytes: usize,
}

impl CMapBudget {
    fn account_insert(&mut self, prev: Option<usize>, added_bytes: usize) -> Option<()> {
        if let Some(old_bytes) = prev {
            self.bytes = self.bytes.saturating_sub(old_bytes);
        } else {
            let next_entries = self.entries.checked_add(1)?;
            if next_entries > PDF_MAX_CMAP_ENTRIES {
                return None;
            }
            self.entries = next_entries;
        }
        let next_bytes = self.bytes.checked_add(added_bytes)?;
        if next_bytes > PDF_MAX_CMAP_TOTAL_BYTES {
            return None;
        }
        self.bytes = next_bytes;
        Some(())
    }
}

#[derive(Default)]
struct ToUnicodeCMap {
    one_byte: HashMap<u8, String>,
    two_byte: HashMap<u16, String>,
}

impl ToUnicodeCMap {
    fn is_empty(&self) -> bool {
        self.one_byte.is_empty() && self.two_byte.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PdfFilter {
    None,
    FlateDecode,
    Other,
}

#[derive(Default)]
struct PdfDictInfo {
    has_encrypt: bool,
    length: Option<usize>,
    filter: Option<PdfFilter>,
    skip_stream: bool,
    to_unicode_ref: Option<u32>,
    font_refs: Vec<(String, u32)>,
    font_dict_ref: Option<u32>,
    direct_name_refs: Vec<(String, u32)>,
}

fn extract_pdf_bytes(data: &[u8], max_text_bytes: usize) -> Option<String> {
    let mut cursor = PdfCursor::new(data);
    let mut object_count = 0usize;
    let mut stream_count = 0usize;
    let mut remaining_decoded_budget = PDF_MAX_TOTAL_DECODED_BYTES;

    let mut cmaps: HashMap<u32, ToUnicodeCMap> = HashMap::new();
    let mut cmap_budget = CMapBudget::default();
    let mut font_obj_to_cmap: HashMap<u32, u32> = HashMap::new();
    let mut font_name_to_obj: HashMap<String, u32> = HashMap::new();
    let mut font_dict_obj_refs: HashSet<u32> = HashSet::new();
    let mut object_direct_refs: HashMap<u32, Vec<(String, u32)>> = HashMap::new();
    let mut content_streams: Vec<Vec<u8>> = Vec::new();

    while let Some(pos) = cursor.skip_ws_and_comments() {
        cursor.pos = pos;
        if cursor.starts_with(b"trailer") && cursor.is_word_boundary(pos + 7) {
            cursor.pos += 7;
            cursor.skip_ws_and_comments();
            if cursor.starts_with(b"<<") {
                let info = parse_pdf_dict(&mut cursor, 0)?;
                if info.has_encrypt {
                    return None;
                }
            }
            continue;
        }
        if cursor.starts_with(b"xref") && cursor.is_word_boundary(pos + 4) {
            cursor.pos += 4;
            continue;
        }
        if cursor.starts_with(b"startxref") && cursor.is_word_boundary(pos + 9) {
            cursor.pos += 9;
            continue;
        }

        // Attempt to match `<obj_num> <gen_num> obj`.
        let saved = cursor.pos;
        if let Some(obj_num) = try_parse_indirect_obj_header(&mut cursor) {
            object_count += 1;
            if object_count > PDF_MAX_OBJECTS {
                return None;
            }
            cursor.skip_ws_and_comments();
            let mut dict_info = None;
            if cursor.starts_with(b"<<") {
                let info = parse_pdf_dict(&mut cursor, 0)?;
                if info.has_encrypt {
                    return None;
                }
                if let Some(cmap_obj) = info.to_unicode_ref {
                    font_obj_to_cmap.insert(obj_num, cmap_obj);
                }
                for (name, target) in &info.font_refs {
                    font_name_to_obj.insert(name.clone(), *target);
                }
                if let Some(fref) = info.font_dict_ref {
                    font_dict_obj_refs.insert(fref);
                }
                if !info.direct_name_refs.is_empty() {
                    object_direct_refs.insert(obj_num, info.direct_name_refs.clone());
                }
                dict_info = Some(info);
            }

            cursor.skip_ws_and_comments();
            if cursor.starts_with(b"stream") && cursor.is_word_boundary(cursor.pos + 6) {
                stream_count += 1;
                if stream_count > PDF_MAX_STREAMS {
                    return None;
                }
                cursor.pos += 6;
                // Consume single EOL after `stream` keyword.
                if cursor.starts_with(b"\r\n") {
                    cursor.pos += 2;
                } else if cursor.peek() == Some(b'\n') || cursor.peek() == Some(b'\r') {
                    cursor.pos += 1;
                } else {
                    return None;
                }
                let stream_start = cursor.pos;
                let info = dict_info.as_ref()?;
                let (raw_stream, after_endstream) =
                    locate_stream_end(data, stream_start, info.length)?;
                cursor.pos = after_endstream;
                cursor.skip_ws_and_comments();
                if !cursor.starts_with(b"endobj") || !cursor.is_word_boundary(cursor.pos + 6) {
                    return None;
                }
                cursor.pos += 6;

                if !info.skip_stream {
                    let decoded = match info.filter.as_ref().unwrap_or(&PdfFilter::None) {
                        PdfFilter::None => {
                            if raw_stream.len() > PDF_MAX_STREAM_DECODED_BYTES
                                || raw_stream.len() > remaining_decoded_budget
                            {
                                return None;
                            }
                            remaining_decoded_budget =
                                remaining_decoded_budget.saturating_sub(raw_stream.len());
                            raw_stream.to_vec()
                        }
                        PdfFilter::FlateDecode => decompress_flate_bounded(
                            raw_stream,
                            PDF_MAX_STREAM_DECODED_BYTES,
                            &mut remaining_decoded_budget,
                        )?,
                        PdfFilter::Other => continue,
                    };
                    if contains_subslice(&decoded, b"beginbfchar")
                        || contains_subslice(&decoded, b"beginbfrange")
                    {
                        let cmap = parse_tounicode_cmap(&decoded, &mut cmap_budget)?;
                        if !cmap.is_empty() {
                            cmaps.insert(obj_num, cmap);
                        }
                    } else if contains_subslice(&decoded, b"BT") {
                        content_streams.push(decoded);
                    }
                }
                continue;
            }

            // Non-stream object: scan cleanly to matching `endobj`.
            skip_until_endobj(&mut cursor)?;
            continue;
        }

        // Advance past non-object token (numbers, comments, etc.).
        cursor.pos = saved;
        cursor.skip_one_token(0)?;
    }

    if object_count == 0 {
        return None;
    }

    for font_dict_obj in font_dict_obj_refs {
        if let Some(entries) = object_direct_refs.get(&font_dict_obj) {
            for (name, target) in entries {
                font_name_to_obj.insert(name.clone(), *target);
            }
        }
    }

    let mut font_name_to_cmap: HashMap<String, &ToUnicodeCMap> = HashMap::new();
    for (font_name, font_obj) in &font_name_to_obj {
        if let Some(cmap_obj) = font_obj_to_cmap.get(font_obj) {
            if let Some(cmap) = cmaps.get(cmap_obj) {
                font_name_to_cmap.insert(font_name.clone(), cmap);
            }
        }
    }
    let fallback_cmap = (cmaps.len() == 1).then(|| cmaps.values().next()).flatten();

    let mut out = String::new();
    for stream in &content_streams {
        extract_pdf_content_stream(
            stream,
            &font_name_to_cmap,
            fallback_cmap,
            &mut out,
            max_text_bytes,
        )?;
    }
    while out.ends_with('\n') {
        out.pop();
    }
    Some(out)
}

fn locate_stream_end(
    data: &[u8],
    stream_start: usize,
    declared_len: Option<usize>,
) -> Option<(&[u8], usize)> {
    if let Some(len) = declared_len {
        if let Some(end) = stream_start.checked_add(len) {
            if end <= data.len() {
                let mut probe = end;
                if data.get(probe..probe + 2) == Some(b"\r\n") {
                    probe += 2;
                } else if matches!(data.get(probe), Some(b'\n' | b'\r')) {
                    probe += 1;
                }
                while data.get(probe).is_some_and(|b| is_pdf_ws(*b)) {
                    probe += 1;
                }
                if data.get(probe..probe + 9) == Some(b"endstream")
                    && is_boundary_at(data, probe + 9)
                {
                    return Some((&data[stream_start..end], probe + 9));
                }
            }
        }
    }

    let rel = find_subslice(&data[stream_start..], b"endstream")?;
    let endstream_pos = stream_start + rel;
    if !is_boundary_at(data, endstream_pos + 9) {
        return None;
    }
    let mut end = endstream_pos;
    if end >= stream_start + 2 && &data[end - 2..end] == b"\r\n" {
        end -= 2;
    } else if end > stream_start && matches!(data[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    Some((&data[stream_start..end], endstream_pos + 9))
}

fn decompress_flate_bounded(
    compressed: &[u8],
    max_stream_bytes: usize,
    remaining_total_bytes: &mut usize,
) -> Option<Vec<u8>> {
    if compressed.is_empty() {
        return None;
    }
    let max_by_ratio = (compressed.len() as u64).saturating_mul(PDF_MAX_EXPANSION_RATIO);
    let effective_limit = (max_stream_bytes as u64)
        .min(*remaining_total_bytes as u64)
        .min(max_by_ratio) as usize;
    let mut decoder = ZlibDecoder::new(compressed);
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    let mut limited = (&mut decoder).take((effective_limit as u64).saturating_add(1));
    loop {
        let n = limited.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        if out.len().saturating_add(n) > effective_limit {
            return None;
        }
        out.extend_from_slice(&buf[..n]);
    }
    *remaining_total_bytes = remaining_total_bytes.saturating_sub(out.len());
    Some(out)
}

struct PdfCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> PdfCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    fn starts_with(&self, needle: &[u8]) -> bool {
        self.data
            .get(self.pos..self.pos.saturating_add(needle.len()))
            == Some(needle)
    }

    fn is_word_boundary(&self, index: usize) -> bool {
        is_boundary_at(self.data, index)
    }

    fn skip_ws_and_comments(&mut self) -> Option<usize> {
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if is_pdf_ws(b) {
                self.pos += 1;
            } else if b == b'%' {
                self.pos += 1;
                while self.pos < self.data.len() && !matches!(self.data[self.pos], b'\n' | b'\r') {
                    self.pos += 1;
                }
            } else {
                return Some(self.pos);
            }
        }
        None
    }

    fn read_word(&mut self) -> Option<&'a [u8]> {
        self.skip_ws_and_comments()?;
        let start = self.pos;
        while self.pos < self.data.len() && !is_pdf_delim_or_ws(self.data[self.pos]) {
            self.pos += 1;
        }
        (self.pos > start).then_some(&self.data[start..self.pos])
    }

    fn read_name(&mut self) -> Option<String> {
        self.skip_ws_and_comments()?;
        if self.peek() != Some(b'/') {
            return None;
        }
        self.pos += 1;
        let start = self.pos;
        while self.pos < self.data.len() && !is_pdf_delim_or_ws(self.data[self.pos]) {
            self.pos += 1;
        }
        let raw = &self.data[start..self.pos];
        // Decode #XX escapes in PDF names.
        let mut out = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            if raw[i] == b'#' && i + 2 < raw.len() {
                if let (Some(h), Some(l)) = (hex_nibble(raw[i + 1]), hex_nibble(raw[i + 2])) {
                    out.push((h << 4) | l);
                    i += 3;
                    continue;
                }
            }
            out.push(raw[i]);
            i += 1;
        }
        String::from_utf8(out).ok()
    }

    fn read_literal_string(&mut self, depth: usize) -> Option<Vec<u8>> {
        if depth >= PDF_MAX_NESTING_DEPTH || self.peek() != Some(b'(') {
            return None;
        }
        self.pos += 1;
        let mut paren_depth = 1usize;
        let mut out = Vec::new();
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            match b {
                b'\\' => {
                    let next = *self.data.get(self.pos)?;
                    self.pos += 1;
                    match next {
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'(' => out.push(b'('),
                        b')' => out.push(b')'),
                        b'\\' => out.push(b'\\'),
                        b'\r' => {
                            if self.peek() == Some(b'\n') {
                                self.pos += 1;
                            }
                        }
                        b'\n' => {}
                        b'0'..=b'7' => {
                            let mut val = u32::from(next - b'0');
                            for _ in 0..2 {
                                if let Some(d) = self.peek().filter(|c| (b'0'..=b'7').contains(c)) {
                                    self.pos += 1;
                                    val = (val << 3) | u32::from(d - b'0');
                                } else {
                                    break;
                                }
                            }
                            out.push((val & 0xFF) as u8);
                        }
                        other => out.push(other),
                    }
                }
                b'(' => {
                    paren_depth += 1;
                    if depth + paren_depth > PDF_MAX_NESTING_DEPTH {
                        return None;
                    }
                    out.push(b'(');
                }
                b')' => {
                    paren_depth -= 1;
                    if paren_depth == 0 {
                        return Some(out);
                    }
                    out.push(b')');
                }
                b'\r' => {
                    if self.peek() == Some(b'\n') {
                        self.pos += 1;
                    }
                    out.push(b'\n');
                }
                other => out.push(other),
            }
        }
        None
    }

    fn read_hex_string(&mut self) -> Option<Vec<u8>> {
        if self.peek() != Some(b'<') || self.starts_with(b"<<") {
            return None;
        }
        self.pos += 1;
        let mut out = Vec::new();
        let mut high: Option<u8> = None;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            self.pos += 1;
            if b == b'>' {
                if let Some(h) = high {
                    out.push(h << 4);
                }
                return Some(out);
            }
            if is_pdf_ws(b) {
                continue;
            }
            let nibble = hex_nibble(b)?;
            if let Some(h) = high.take() {
                out.push((h << 4) | nibble);
            } else {
                high = Some(nibble);
            }
        }
        None
    }

    fn skip_one_token(&mut self, depth: usize) -> Option<()> {
        if depth > PDF_MAX_NESTING_DEPTH {
            return None;
        }
        self.skip_ws_and_comments()?;
        if self.starts_with(b"<<") {
            self.pos += 2;
            loop {
                self.skip_ws_and_comments()?;
                if self.starts_with(b">>") {
                    self.pos += 2;
                    return Some(());
                }
                self.skip_one_token(depth + 1)?;
            }
        }
        match self.peek()? {
            b'(' => {
                let _ = self.read_literal_string(depth)?;
                Some(())
            }
            b'<' => {
                let _ = self.read_hex_string()?;
                Some(())
            }
            b'[' => {
                self.pos += 1;
                loop {
                    self.skip_ws_and_comments()?;
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        return Some(());
                    }
                    self.skip_one_token(depth + 1)?;
                }
            }
            b'/' => {
                let _ = self.read_name()?;
                Some(())
            }
            b']' | b'>' | b')' => {
                self.pos += 1;
                Some(())
            }
            _ => {
                let _ = self.read_word()?;
                Some(())
            }
        }
    }
}

fn try_parse_indirect_obj_header(cursor: &mut PdfCursor<'_>) -> Option<u32> {
    let saved = cursor.pos;
    let parsed = (|| -> Option<u32> {
        let obj_word = cursor.read_word()?;
        let obj_num = std::str::from_utf8(obj_word).ok()?.parse::<u32>().ok()?;
        let gen_word = cursor.read_word()?;
        let _gen_num = std::str::from_utf8(gen_word).ok()?.parse::<u16>().ok()?;
        let kw = cursor.read_word()?;
        (kw == b"obj").then_some(obj_num)
    })();
    if parsed.is_none() {
        cursor.pos = saved;
    }
    parsed
}

fn try_parse_indirect_ref(cursor: &mut PdfCursor<'_>) -> Option<u32> {
    let saved = cursor.pos;
    let parsed = (|| -> Option<u32> {
        let obj_word = cursor.read_word()?;
        let obj_num = std::str::from_utf8(obj_word).ok()?.parse::<u32>().ok()?;
        let gen_word = cursor.read_word()?;
        let _gen_num = std::str::from_utf8(gen_word).ok()?.parse::<u16>().ok()?;
        let kw = cursor.read_word()?;
        (kw == b"R").then_some(obj_num)
    })();
    if parsed.is_none() {
        cursor.pos = saved;
    }
    parsed
}

fn parse_pdf_dict(cursor: &mut PdfCursor<'_>, depth: usize) -> Option<PdfDictInfo> {
    if depth >= PDF_MAX_NESTING_DEPTH || !cursor.starts_with(b"<<") {
        return None;
    }
    cursor.pos += 2;
    let mut info = PdfDictInfo::default();
    loop {
        cursor.skip_ws_and_comments()?;
        if cursor.starts_with(b">>") {
            cursor.pos += 2;
            return Some(info);
        }
        let key = cursor.read_name()?;
        cursor.skip_ws_and_comments()?;
        match key.as_str() {
            "Encrypt" => {
                info.has_encrypt = true;
                return Some(info);
            }
            "Length" => {
                if try_parse_indirect_ref(cursor).is_none() {
                    let saved = cursor.pos;
                    if let Some(word) = cursor.read_word() {
                        if let Ok(len) = std::str::from_utf8(word)
                            .ok()
                            .unwrap_or("")
                            .parse::<usize>()
                        {
                            info.length = Some(len);
                        } else {
                            cursor.pos = saved;
                            cursor.skip_one_token(depth + 1)?;
                        }
                    } else {
                        cursor.pos = saved;
                        cursor.skip_one_token(depth + 1)?;
                    }
                }
            }
            "Filter" => {
                if cursor.peek() == Some(b'/') {
                    let name = cursor.read_name()?;
                    info.filter = Some(if name == "FlateDecode" || name == "Fl" {
                        PdfFilter::FlateDecode
                    } else {
                        PdfFilter::Other
                    });
                } else if cursor.peek() == Some(b'[') {
                    cursor.pos += 1;
                    let mut names = Vec::new();
                    loop {
                        cursor.skip_ws_and_comments()?;
                        if cursor.peek() == Some(b']') {
                            cursor.pos += 1;
                            break;
                        }
                        if cursor.peek() == Some(b'/') {
                            names.push(cursor.read_name()?);
                        } else {
                            cursor.skip_one_token(depth + 1)?;
                        }
                    }
                    info.filter = Some(match names.as_slice() {
                        [] => PdfFilter::None,
                        [single] if single == "FlateDecode" || single == "Fl" => {
                            PdfFilter::FlateDecode
                        }
                        _ => PdfFilter::Other,
                    });
                } else {
                    cursor.skip_one_token(depth + 1)?;
                }
            }
            "Subtype" => {
                if cursor.peek() == Some(b'/') {
                    let sub = cursor.read_name()?;
                    if sub == "Image" {
                        info.skip_stream = true;
                    }
                } else {
                    cursor.skip_one_token(depth + 1)?;
                }
            }
            "Type" => {
                if cursor.peek() == Some(b'/') {
                    let ty = cursor.read_name()?;
                    if matches!(ty.as_str(), "XRef" | "ObjStm" | "Metadata") {
                        info.skip_stream = true;
                    }
                } else {
                    cursor.skip_one_token(depth + 1)?;
                }
            }
            "DecodeParms" => {
                if cursor.starts_with(b"<<") {
                    let parms = parse_pdf_dict(cursor, depth + 1)?;
                    if parms.skip_stream {
                        info.skip_stream = true;
                    }
                } else {
                    cursor.skip_one_token(depth + 1)?;
                }
            }
            "Predictor" => {
                let saved = cursor.pos;
                if let Some(word) = cursor.read_word() {
                    if let Ok(pred) = std::str::from_utf8(word).ok().unwrap_or("").parse::<u32>() {
                        if pred > 1 {
                            info.skip_stream = true;
                        }
                    } else {
                        cursor.pos = saved;
                        cursor.skip_one_token(depth + 1)?;
                    }
                } else {
                    cursor.pos = saved;
                    cursor.skip_one_token(depth + 1)?;
                }
            }
            "ToUnicode" => {
                if let Some(target) = try_parse_indirect_ref(cursor) {
                    info.to_unicode_ref = Some(target);
                } else {
                    cursor.skip_one_token(depth + 1)?;
                }
            }
            "Font" => {
                if cursor.starts_with(b"<<") {
                    let sub = parse_pdf_dict(cursor, depth + 1)?;
                    if sub.has_encrypt {
                        info.has_encrypt = true;
                        return Some(info);
                    }
                    info.font_refs.extend(sub.direct_name_refs);
                } else if let Some(target) = try_parse_indirect_ref(cursor) {
                    info.font_dict_ref = Some(target);
                } else {
                    cursor.skip_one_token(depth + 1)?;
                }
            }
            "Resources" => {
                if cursor.starts_with(b"<<") {
                    let sub = parse_pdf_dict(cursor, depth + 1)?;
                    if sub.has_encrypt {
                        info.has_encrypt = true;
                        return Some(info);
                    }
                    info.font_refs.extend(sub.font_refs);
                    if sub.font_dict_ref.is_some() {
                        info.font_dict_ref = sub.font_dict_ref;
                    }
                } else if try_parse_indirect_ref(cursor).is_none() {
                    cursor.skip_one_token(depth + 1)?;
                }
            }
            _ => {
                if let Some(target) = try_parse_indirect_ref(cursor) {
                    info.direct_name_refs.push((key, target));
                } else {
                    cursor.skip_one_token(depth + 1)?;
                }
            }
        }
    }
}

fn skip_until_endobj(cursor: &mut PdfCursor<'_>) -> Option<()> {
    loop {
        cursor.skip_ws_and_comments()?;
        if cursor.starts_with(b"endobj") && cursor.is_word_boundary(cursor.pos + 6) {
            cursor.pos += 6;
            return Some(());
        }
        cursor.skip_one_token(0)?;
    }
}

fn parse_tounicode_cmap(data: &[u8], budget: &mut CMapBudget) -> Option<ToUnicodeCMap> {
    let mut cursor = PdfCursor::new(data);
    let mut cmap = ToUnicodeCMap::default();
    while let Some(pos) = cursor.skip_ws_and_comments() {
        cursor.pos = pos;
        if cursor.starts_with(b"beginbfchar") && cursor.is_word_boundary(pos + 11) {
            cursor.pos += 11;
            loop {
                let next = cursor.skip_ws_and_comments()?;
                cursor.pos = next;
                if cursor.starts_with(b"endbfchar") && cursor.is_word_boundary(next + 9) {
                    cursor.pos += 9;
                    break;
                }
                let src = cursor.read_hex_string()?;
                cursor.skip_ws_and_comments()?;
                let dst = cursor.read_hex_string()?;
                if dst.len() > PDF_MAX_CMAP_TARGET_BYTES {
                    return None;
                }
                if let Some(decoded) = decode_cmap_target(&dst) {
                    insert_cmap_entry(&mut cmap, &src, decoded, budget)?;
                }
            }
        } else if cursor.starts_with(b"beginbfrange") && cursor.is_word_boundary(pos + 12) {
            cursor.pos += 12;
            loop {
                let next = cursor.skip_ws_and_comments()?;
                cursor.pos = next;
                if cursor.starts_with(b"endbfrange") && cursor.is_word_boundary(next + 10) {
                    cursor.pos += 10;
                    break;
                }
                let start_bytes = cursor.read_hex_string()?;
                cursor.skip_ws_and_comments()?;
                let end_bytes = cursor.read_hex_string()?;
                cursor.skip_ws_and_comments()?;
                if start_bytes.len() != end_bytes.len() || !matches!(start_bytes.len(), 1 | 2) {
                    return None;
                }
                let start_code = bytes_to_code(&start_bytes)?;
                let end_code = bytes_to_code(&end_bytes)?;
                if end_code < start_code || end_code - start_code > PDF_MAX_CMAP_RANGE {
                    return None;
                }
                if cursor.peek() == Some(b'[') {
                    cursor.pos += 1;
                    let mut code = start_code;
                    loop {
                        cursor.skip_ws_and_comments()?;
                        if cursor.peek() == Some(b']') {
                            cursor.pos += 1;
                            break;
                        }
                        let dst = cursor.read_hex_string()?;
                        if dst.len() > PDF_MAX_CMAP_TARGET_BYTES {
                            return None;
                        }
                        if code <= end_code {
                            if let Some(decoded) = decode_cmap_target(&dst) {
                                insert_cmap_code(
                                    &mut cmap,
                                    start_bytes.len(),
                                    code,
                                    decoded,
                                    budget,
                                )?;
                            }
                            code = code.saturating_add(1);
                        }
                    }
                } else {
                    let mut dst = cursor.read_hex_string()?;
                    if dst.len() > PDF_MAX_CMAP_TARGET_BYTES {
                        return None;
                    }
                    if dst.len() == 1 {
                        dst.insert(0, 0);
                    }
                    if dst.len() < 2 || dst.len() % 2 != 0 {
                        return None;
                    }
                    let tail_idx = dst.len() - 2;
                    let base_last = u16::from_be_bytes([dst[tail_idx], dst[tail_idx + 1]]);
                    for offset in 0..=(end_code - start_code) {
                        let next_last = base_last.checked_add(offset as u16)?;
                        let mut current = dst.clone();
                        let be = next_last.to_be_bytes();
                        current[tail_idx] = be[0];
                        current[tail_idx + 1] = be[1];
                        if let Some(decoded) = decode_utf16be_bytes(&current) {
                            insert_cmap_code(
                                &mut cmap,
                                start_bytes.len(),
                                start_code + offset,
                                decoded,
                                budget,
                            )?;
                        }
                    }
                }
            }
        } else {
            cursor.skip_one_token(0)?;
        }
    }
    Some(cmap)
}

fn bytes_to_code(bytes: &[u8]) -> Option<u32> {
    match bytes {
        [b] => Some(u32::from(*b)),
        [hi, lo] => Some(u32::from(u16::from_be_bytes([*hi, *lo]))),
        _ => None,
    }
}

fn insert_cmap_entry(
    cmap: &mut ToUnicodeCMap,
    src: &[u8],
    value: String,
    budget: &mut CMapBudget,
) -> Option<()> {
    let added = value.len();
    match src {
        [b] => {
            let prev = cmap.one_byte.get(b).map(String::len);
            budget.account_insert(prev, added)?;
            cmap.one_byte.insert(*b, value);
        }
        [hi, lo] => {
            let code = u16::from_be_bytes([*hi, *lo]);
            let prev = cmap.two_byte.get(&code).map(String::len);
            budget.account_insert(prev, added)?;
            cmap.two_byte.insert(code, value);
        }
        _ => {}
    }
    Some(())
}

fn insert_cmap_code(
    cmap: &mut ToUnicodeCMap,
    width: usize,
    code: u32,
    value: String,
    budget: &mut CMapBudget,
) -> Option<()> {
    let added = value.len();
    match width {
        1 => {
            let key = code as u8;
            let prev = cmap.one_byte.get(&key).map(String::len);
            budget.account_insert(prev, added)?;
            cmap.one_byte.insert(key, value);
        }
        2 => {
            let key = code as u16;
            let prev = cmap.two_byte.get(&key).map(String::len);
            budget.account_insert(prev, added)?;
            cmap.two_byte.insert(key, value);
        }
        _ => {}
    }
    Some(())
}

fn decode_cmap_target(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.len() > PDF_MAX_CMAP_TARGET_BYTES {
        return None;
    }
    if bytes.len() == 1 {
        return decode_utf16be_bytes(&[0, bytes[0]]);
    }
    decode_utf16be_bytes(bytes)
}

enum PdfOperand {
    Str(Vec<u8>),
    Name(String),
    Number(f64),
    Array(Vec<PdfArrayElem>),
}

enum PdfArrayElem {
    Str(Vec<u8>),
    Number(f64),
}

fn extract_pdf_content_stream(
    stream: &[u8],
    font_cmaps: &HashMap<String, &ToUnicodeCMap>,
    fallback_cmap: Option<&ToUnicodeCMap>,
    out: &mut String,
    max_text_bytes: usize,
) -> Option<()> {
    let mut cursor = PdfCursor::new(stream);
    let mut operands: Vec<PdfOperand> = Vec::new();
    let mut in_text = false;
    let mut text_block_emitted = false;
    let mut current_font: Option<String> = None;

    while let Some(pos) = cursor.skip_ws_and_comments() {
        cursor.pos = pos;
        if cursor.starts_with(b"<<") {
            cursor.skip_one_token(0)?;
            continue;
        }
        match cursor.peek()? {
            b'(' => {
                let bytes = cursor.read_literal_string(0)?;
                if in_text && operands.len() < PDF_MAX_OPERANDS {
                    operands.push(PdfOperand::Str(bytes));
                }
            }
            b'<' => {
                let bytes = cursor.read_hex_string()?;
                if in_text && operands.len() < PDF_MAX_OPERANDS {
                    operands.push(PdfOperand::Str(bytes));
                }
            }
            b'[' => {
                let elems = parse_pdf_array(&mut cursor, 0)?;
                if in_text && operands.len() < PDF_MAX_OPERANDS {
                    operands.push(PdfOperand::Array(elems));
                }
            }
            b'/' => {
                let name = cursor.read_name()?;
                if in_text && operands.len() < PDF_MAX_OPERANDS {
                    operands.push(PdfOperand::Name(name));
                }
            }
            b']' | b'>' | b')' => {
                cursor.pos += 1;
            }
            _ => {
                let word = cursor.read_word()?;
                if let Ok(text) = std::str::from_utf8(word) {
                    if let Ok(num) = text.parse::<f64>() {
                        if in_text && operands.len() < PDF_MAX_OPERANDS {
                            operands.push(PdfOperand::Number(num));
                        }
                        continue;
                    }
                    match text {
                        "BT" => {
                            in_text = true;
                            text_block_emitted = false;
                            operands.clear();
                        }
                        "ET" => {
                            if in_text
                                && text_block_emitted
                                && !push_separator(out, '\n', max_text_bytes)
                            {
                                return None;
                            }
                            in_text = false;
                            text_block_emitted = false;
                            operands.clear();
                        }
                        "Tf" if in_text => {
                            let font = operands.iter().rev().find_map(|op| match op {
                                PdfOperand::Name(name) => Some(name.clone()),
                                _ => None,
                            });
                            if font.is_some() {
                                current_font = font;
                            }
                            operands.clear();
                        }
                        "Tj" if in_text => {
                            let cmap =
                                active_cmap(current_font.as_deref(), font_cmaps, fallback_cmap);
                            if let Some(PdfOperand::Str(bytes)) = operands.pop() {
                                let remaining = max_text_bytes.saturating_sub(out.len());
                                let decoded = decode_pdf_string(&bytes, cmap, remaining)?;
                                if !decoded.is_empty() {
                                    if !push_sanitized_text(out, &decoded, max_text_bytes) {
                                        return None;
                                    }
                                    text_block_emitted = true;
                                }
                            }
                            operands.clear();
                        }
                        "'" | "\"" if in_text => {
                            let cmap =
                                active_cmap(current_font.as_deref(), font_cmaps, fallback_cmap);
                            if text_block_emitted && !push_separator(out, '\n', max_text_bytes) {
                                return None;
                            }
                            if let Some(PdfOperand::Str(bytes)) = operands.pop() {
                                let remaining = max_text_bytes.saturating_sub(out.len());
                                let decoded = decode_pdf_string(&bytes, cmap, remaining)?;
                                if !decoded.is_empty() {
                                    if !push_sanitized_text(out, &decoded, max_text_bytes) {
                                        return None;
                                    }
                                    text_block_emitted = true;
                                }
                            }
                            operands.clear();
                        }
                        "TJ" if in_text => {
                            let cmap =
                                active_cmap(current_font.as_deref(), font_cmaps, fallback_cmap);
                            if let Some(PdfOperand::Array(elems)) = operands.pop() {
                                for elem in elems {
                                    match elem {
                                        PdfArrayElem::Str(bytes) => {
                                            let remaining =
                                                max_text_bytes.saturating_sub(out.len());
                                            let decoded =
                                                decode_pdf_string(&bytes, cmap, remaining)?;
                                            if !decoded.is_empty() {
                                                if !push_sanitized_text(
                                                    out,
                                                    &decoded,
                                                    max_text_bytes,
                                                ) {
                                                    return None;
                                                }
                                                text_block_emitted = true;
                                            }
                                        }
                                        PdfArrayElem::Number(adjust) => {
                                            // Negative TJ displacement >= ~0.12 em marks a word space.
                                            if adjust <= -120.0
                                                && text_block_emitted
                                                && !push_separator(out, ' ', max_text_bytes)
                                            {
                                                return None;
                                            }
                                        }
                                    }
                                }
                            }
                            operands.clear();
                        }
                        "T*" if in_text => {
                            if text_block_emitted && !push_separator(out, '\n', max_text_bytes) {
                                return None;
                            }
                            operands.clear();
                        }
                        "Td" | "TD" if in_text => {
                            if let Some(PdfOperand::Number(ty)) = operands.last() {
                                if ty.abs() > 0.01
                                    && text_block_emitted
                                    && !push_separator(out, '\n', max_text_bytes)
                                {
                                    return None;
                                }
                            }
                            operands.clear();
                        }
                        _ => {
                            operands.clear();
                        }
                    }
                } else {
                    operands.clear();
                }
            }
        }
    }
    Some(())
}

fn parse_pdf_array(cursor: &mut PdfCursor<'_>, depth: usize) -> Option<Vec<PdfArrayElem>> {
    if depth >= PDF_MAX_NESTING_DEPTH || cursor.peek() != Some(b'[') {
        return None;
    }
    cursor.pos += 1;
    let mut elems = Vec::new();
    loop {
        cursor.skip_ws_and_comments()?;
        if cursor.peek() == Some(b']') {
            cursor.pos += 1;
            return Some(elems);
        }
        match cursor.peek()? {
            b'(' => {
                let bytes = cursor.read_literal_string(depth + 1)?;
                elems.push(PdfArrayElem::Str(bytes));
            }
            b'<' if !cursor.starts_with(b"<<") => {
                let bytes = cursor.read_hex_string()?;
                elems.push(PdfArrayElem::Str(bytes));
            }
            b'[' => {
                // Nested arrays are bounded by recursion depth and skipped cleanly.
                let _ = parse_pdf_array(cursor, depth + 1)?;
            }
            _ => {
                let saved = cursor.pos;
                if let Some(word) = cursor.read_word() {
                    if let Ok(num) = std::str::from_utf8(word).ok().unwrap_or("").parse::<f64>() {
                        elems.push(PdfArrayElem::Number(num));
                        continue;
                    }
                }
                cursor.pos = saved;
                cursor.skip_one_token(depth + 1)?;
            }
        }
    }
}

fn active_cmap<'a>(
    font_name: Option<&str>,
    font_cmaps: &HashMap<String, &'a ToUnicodeCMap>,
    fallback: Option<&'a ToUnicodeCMap>,
) -> Option<&'a ToUnicodeCMap> {
    if let Some(name) = font_name {
        if let Some(cmap) = font_cmaps.get(name) {
            return Some(*cmap);
        }
    }
    fallback
}

fn decode_pdf_string(
    bytes: &[u8],
    cmap: Option<&ToUnicodeCMap>,
    remaining_budget: usize,
) -> Option<String> {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return decode_utf16be_bytes_bounded(&bytes[2..], remaining_budget);
    }
    if let Some(cmap) = cmap {
        if !cmap.two_byte.is_empty() && bytes.len().is_multiple_of(2) {
            let mut mapped = String::new();
            let mut matched_any = false;
            for &[hi, lo] in bytes.as_chunks::<2>().0 {
                let code = u16::from_be_bytes([hi, lo]);
                if let Some(text) = cmap.two_byte.get(&code) {
                    if !push_sanitized_text(&mut mapped, text, remaining_budget) {
                        return None;
                    }
                    matched_any = true;
                } else if hi == 0
                    && (0x20..=0x7E).contains(&lo)
                    && !push_sanitized_char(&mut mapped, char::from(lo), remaining_budget)
                {
                    return None;
                }
            }
            if matched_any {
                return Some(mapped);
            }
        }
        if !cmap.one_byte.is_empty() {
            let mut mapped = String::new();
            let mut matched_any = false;
            for &b in bytes {
                if let Some(text) = cmap.one_byte.get(&b) {
                    if !push_sanitized_text(&mut mapped, text, remaining_budget) {
                        return None;
                    }
                    matched_any = true;
                } else if (0x20..=0x7E).contains(&b)
                    && !push_sanitized_char(&mut mapped, char::from(b), remaining_budget)
                {
                    return None;
                }
            }
            if matched_any {
                return Some(mapped);
            }
        }
    }
    if bytes.iter().any(|&b| b >= 0x80) {
        if let Ok(utf8) = std::str::from_utf8(bytes) {
            let mut mapped = String::new();
            if !push_sanitized_text(&mut mapped, utf8, remaining_budget) {
                return None;
            }
            return Some(mapped);
        }
    }
    let mut mapped = String::new();
    for &b in bytes {
        if !push_sanitized_char(&mut mapped, char::from(b), remaining_budget) {
            return None;
        }
    }
    Some(mapped)
}

fn decode_utf16be_bytes(bytes: &[u8]) -> Option<String> {
    decode_utf16be_bytes_bounded(bytes, usize::MAX)
}

fn decode_utf16be_bytes_bounded(bytes: &[u8], max_bytes: usize) -> Option<String> {
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let units = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_be_bytes(pair));
    let mut out = String::with_capacity(bytes.len().min(max_bytes));
    for res in char::decode_utf16(units) {
        let ch = res.ok()?;
        if max_bytes == usize::MAX {
            out.push(ch);
        } else if !push_sanitized_char(&mut out, ch, max_bytes) {
            return None;
        }
    }
    Some(out)
}

fn is_pdf_ws(b: u8) -> bool {
    matches!(b, 0x00 | b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

fn is_pdf_delim_or_ws(b: u8) -> bool {
    is_pdf_ws(b)
        || matches!(
            b,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

fn is_boundary_at(data: &[u8], index: usize) -> bool {
    data.get(index).is_none_or(|b| is_pdf_delim_or_ws(*b))
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    find_subslice(haystack, needle).is_some()
}

// ---------------------------------------------------------------------------
// Pure-Rust Bounded Audio ID3 Tag Extractor (.mp3)
// ---------------------------------------------------------------------------

/// Pure-Rust zero-dependency bounded ID3v2.2 / v2.3 / v2.4 + ID3v1 extractor.
pub struct Mp3Id3Extractor;

impl MetadataExtractor for Mp3Id3Extractor {
    fn supports_extension(&self, ext_lower: &str) -> bool {
        ext_lower == "mp3"
    }

    fn extract_audio_tags<R: Read + Seek>(
        &self,
        reader: &mut R,
        file_len: u64,
        ext_lower: &str,
    ) -> Option<BTreeMap<AudioTagField, String>> {
        if !self.supports_extension(ext_lower) || file_len == 0 {
            return None;
        }
        let mut tags = BTreeMap::new();

        if file_len >= 10 {
            reader.seek(SeekFrom::Start(0)).ok()?;
            let mut header = [0u8; 10];
            reader.read_exact(&mut header).ok()?;
            if &header[0..3] == b"ID3" {
                parse_id3v2(reader, file_len, header, &mut tags)?;
            }
        }

        // Fall back to trailing 128-byte ID3v1/v1.1 only for missing fields, never reading audio payload.
        if tags.len() < 6 && file_len >= 128 {
            reader.seek(SeekFrom::End(-128)).ok()?;
            let mut tail = [0u8; 128];
            reader.read_exact(&mut tail).ok()?;
            if &tail[0..3] == b"TAG" {
                parse_id3v1(&tail, &mut tags);
            }
        }

        (!tags.is_empty()).then_some(tags)
    }
}

fn decode_synchsafe_u32(bytes: [u8; 4]) -> Option<u32> {
    if bytes.iter().any(|b| b & 0x80 != 0) {
        return None;
    }
    Some(
        (u32::from(bytes[0]) << 21)
            | (u32::from(bytes[1]) << 14)
            | (u32::from(bytes[2]) << 7)
            | u32::from(bytes[3]),
    )
}

fn undo_unsync(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        out.push(input[i]);
        if input[i] == 0xFF && input.get(i + 1) == Some(&0x00) {
            i += 2;
        } else {
            i += 1;
        }
    }
    out
}

fn parse_id3v2<R: Read + Seek>(
    reader: &mut R,
    file_len: u64,
    header: [u8; 10],
    tags: &mut BTreeMap<AudioTagField, String>,
) -> Option<()> {
    let major = header[3];
    let minor = header[4];
    let flags = header[5];
    if !matches!(major, 2..=4) || minor == 0xFF {
        return None;
    }
    let tag_size = decode_synchsafe_u32([header[6], header[7], header[8], header[9]])? as usize;
    if tag_size > ID3V2_MAX_TAG_BYTES || 10u64.checked_add(tag_size as u64)? > file_len {
        return None;
    }
    let mut raw_body = vec![0u8; tag_size];
    reader.read_exact(&mut raw_body).ok()?;

    let header_unsync = flags & 0x80 != 0;
    let body = if header_unsync && major < 4 {
        undo_unsync(&raw_body)
    } else {
        raw_body
    };

    let mut pos = 0usize;
    if flags & 0x40 != 0 {
        match major {
            2 => return None, // ID3v2.2 compression flag is unsupported.
            3 => {
                let ext_size = u32::from_be_bytes([
                    *body.first()?,
                    *body.get(1)?,
                    *body.get(2)?,
                    *body.get(3)?,
                ]) as usize;
                let total_ext = 4usize.checked_add(ext_size)?;
                if total_ext > body.len() {
                    return None;
                }
                pos = total_ext;
            }
            4 => {
                let ext_size = decode_synchsafe_u32([
                    *body.first()?,
                    *body.get(1)?,
                    *body.get(2)?,
                    *body.get(3)?,
                ])? as usize;
                if ext_size < 6 || ext_size > body.len() {
                    return None;
                }
                pos = ext_size;
            }
            _ => return None,
        }
    }

    let frame_header_len = if major == 2 { 6 } else { 10 };
    for _ in 0..ID3V2_MAX_FRAMES {
        if pos + frame_header_len > body.len() || body[pos] == 0 {
            break;
        }
        let (frame_id, frame_size, frame_flags) = if major == 2 {
            let id = &body[pos..pos + 3];
            if !id
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                break;
            }
            let size = (usize::from(body[pos + 3]) << 16)
                | (usize::from(body[pos + 4]) << 8)
                | usize::from(body[pos + 5]);
            (id, size, 0u16)
        } else {
            let id = &body[pos..pos + 4];
            if !id
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                break;
            }
            let size_bytes = [body[pos + 4], body[pos + 5], body[pos + 6], body[pos + 7]];
            let size = if major == 4 {
                decode_synchsafe_u32(size_bytes)? as usize
            } else {
                u32::from_be_bytes(size_bytes) as usize
            };
            let f_flags = u16::from_be_bytes([body[pos + 8], body[pos + 9]]);
            (id, size, f_flags)
        };
        pos += frame_header_len;
        if frame_size == 0 {
            break;
        }
        let frame_end = pos.checked_add(frame_size)?;
        if frame_end > body.len() {
            return None;
        }
        let raw_payload = &body[pos..frame_end];
        pos = frame_end;

        let Some(field) = map_id3_frame_id(frame_id) else {
            continue;
        };

        // Respect compression/encryption/grouping/unsync frame flags.
        let owned_payload: Vec<u8>;
        let payload = match major {
            3 => {
                if frame_flags & 0x00C0 != 0 {
                    continue; // Compressed or encrypted frame.
                }
                if frame_flags & 0x0020 != 0 {
                    raw_payload.get(1..)?
                } else {
                    raw_payload
                }
            }
            4 => {
                if frame_flags & 0x000C != 0 {
                    continue; // Compressed or encrypted frame.
                }
                let slice = if header_unsync || (frame_flags & 0x0002 != 0) {
                    owned_payload = undo_unsync(raw_payload);
                    &owned_payload
                } else {
                    raw_payload
                };
                let mut skip = 0usize;
                if frame_flags & 0x0040 != 0 {
                    skip += 1;
                }
                if frame_flags & 0x0001 != 0 {
                    skip += 4;
                }
                slice.get(skip..)?
            }
            _ => raw_payload,
        };

        if let Some(decoded) = decode_id3_text_frame(payload) {
            let normalized = normalize_id3_field(field, &decoded);
            if !normalized.is_empty() && normalized.len() <= MAX_AUDIO_TAG_VALUE_BYTES {
                // Prefer TDRC over legacy TYER if both appear, otherwise keep first seen.
                if frame_id == b"TDRC" {
                    tags.insert(field, normalized);
                } else {
                    tags.entry(field).or_insert(normalized);
                }
            }
        }
    }
    Some(())
}

fn map_id3_frame_id(id: &[u8]) -> Option<AudioTagField> {
    match id {
        b"TIT2" | b"TT2" => Some(AudioTagField::Title),
        b"TPE1" | b"TP1" => Some(AudioTagField::Artist),
        b"TALB" | b"TAL" => Some(AudioTagField::Album),
        b"TDRC" | b"TYER" | b"TYE" => Some(AudioTagField::Year),
        b"TCON" | b"TCO" => Some(AudioTagField::Genre),
        b"TRCK" | b"TRK" => Some(AudioTagField::Track),
        _ => None,
    }
}

fn sanitize_id3_tag(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !c.is_control() && !crate::template::is_bidi_control(c))
        .collect::<String>()
        .trim()
        .to_owned()
}

fn decode_id3_text_frame(payload: &[u8]) -> Option<String> {
    let (&encoding, data) = payload.split_first()?;
    let decoded = match encoding {
        0 => {
            // ISO-8859-1 (Latin-1)
            let trimmed = trim_trailing_nuls(data);
            trimmed
                .split(|&b| b == 0)
                .filter(|seg| !seg.is_empty())
                .map(|seg| seg.iter().map(|&b| char::from(b)).collect::<String>())
                .collect::<Vec<_>>()
                .join(" / ")
        }
        1 => {
            // UTF-16 with BOM (LE or BE)
            decode_id3_utf16_with_bom(data)?
        }
        2 => {
            // UTF-16BE without BOM
            decode_id3_utf16_units(data, false)?
        }
        3 => {
            // UTF-8
            let trimmed = trim_trailing_nuls(data);
            let text = std::str::from_utf8(trimmed).ok()?;
            text.split('\0')
                .filter(|seg| !seg.is_empty())
                .collect::<Vec<_>>()
                .join(" / ")
        }
        _ => return None,
    };
    let clean = sanitize_id3_tag(&decoded);
    (!clean.is_empty()).then_some(clean)
}

fn trim_trailing_nuls(mut data: &[u8]) -> &[u8] {
    while let Some((&0, rest)) = data.split_last() {
        data = rest;
    }
    data
}

fn decode_id3_utf16_with_bom(data: &[u8]) -> Option<String> {
    if data.len() < 2 {
        return None;
    }
    let little_endian = match [data[0], data[1]] {
        [0xFF, 0xFE] => true,
        [0xFE, 0xFF] => false,
        _ => return None,
    };
    decode_id3_utf16_units(&data[2..], little_endian)
}

fn decode_id3_utf16_units(mut data: &[u8], little_endian: bool) -> Option<String> {
    if data.len() % 2 == 1 {
        if data.last() == Some(&0) {
            data = &data[..data.len() - 1];
        } else {
            return None;
        }
    }
    let mut units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| {
            if little_endian {
                u16::from_le_bytes(pair)
            } else {
                u16::from_be_bytes(pair)
            }
        })
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    let mut parts = Vec::new();
    for seg in units.split(|&u| u == 0) {
        if seg.is_empty() {
            continue;
        }
        // Strip repeated BOM on secondary UTF-16 segments if present.
        let slice = if seg.first() == Some(&0xFEFF) {
            &seg[1..]
        } else {
            seg
        };
        let mut s = String::new();
        for res in char::decode_utf16(slice.iter().copied()) {
            s.push(res.ok()?);
        }
        if !s.is_empty() {
            parts.push(s);
        }
    }
    Some(parts.join(" / "))
}

fn normalize_id3_field(field: AudioTagField, raw: &str) -> String {
    let trimmed = raw.trim();
    match field {
        AudioTagField::Year => {
            if trimmed.len() >= 4
                && trimmed.as_bytes()[..4].iter().all(u8::is_ascii_digit)
                && (trimmed.len() == 4
                    || matches!(trimmed.as_bytes()[4], b'-' | b'T' | b' ' | b'/'))
            {
                trimmed[..4].to_owned()
            } else {
                trimmed.to_owned()
            }
        }
        AudioTagField::Genre => resolve_id3_genre(trimmed),
        _ => trimmed.to_owned(),
    }
}

fn resolve_id3_genre(raw: &str) -> String {
    if let Ok(code) = raw.parse::<usize>() {
        if let Some(name) = ID3V1_GENRES.get(code) {
            return (*name).to_owned();
        }
    }
    if let Some(rest) = raw.strip_prefix("((") {
        return format!("({rest}");
    }
    if let Some(after_open) = raw.strip_prefix('(') {
        if let Some((code_str, tail)) = after_open.split_once(')') {
            let tail_trimmed = tail.trim();
            if !tail_trimmed.is_empty() && !tail_trimmed.starts_with('(') {
                return tail_trimmed.to_owned();
            }
            match code_str {
                "RX" => return "Remix".to_owned(),
                "CR" => return "Cover".to_owned(),
                _ => {
                    if let Ok(code) = code_str.parse::<usize>() {
                        if let Some(name) = ID3V1_GENRES.get(code) {
                            return (*name).to_owned();
                        }
                    }
                }
            }
        }
    }
    raw.to_owned()
}

fn parse_id3v1(tail: &[u8; 128], tags: &mut BTreeMap<AudioTagField, String>) {
    let mut insert_latin1 = |field: AudioTagField, slice: &[u8]| {
        if tags.contains_key(&field) {
            return;
        }
        let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        let text: String = slice[..end].iter().map(|&b| char::from(b)).collect();
        let clean = sanitize_id3_tag(text.trim_end_matches(' '));
        if !clean.is_empty() {
            tags.insert(field, clean);
        }
    };
    insert_latin1(AudioTagField::Title, &tail[3..33]);
    insert_latin1(AudioTagField::Artist, &tail[33..63]);
    insert_latin1(AudioTagField::Album, &tail[63..93]);
    insert_latin1(AudioTagField::Year, &tail[93..97]);
    // ID3v1.1 track number lives in byte 126 when byte 125 is NUL.
    if !tags.contains_key(&AudioTagField::Track) && tail[125] == 0 && tail[126] != 0 {
        tags.insert(AudioTagField::Track, tail[126].to_string());
    }
    if let std::collections::btree_map::Entry::Vacant(entry) = tags.entry(AudioTagField::Genre) {
        if let Some(genre) = ID3V1_GENRES.get(usize::from(tail[127])) {
            entry.insert((*genre).to_owned());
        }
    }
}

// Standard ID3v1 (0..79) + Winamp extension (80..147) genre lookup table.
const ID3V1_GENRES: &[&str] = &[
    "Blues",
    "Classic Rock",
    "Country",
    "Dance",
    "Disco",
    "Funk",
    "Grunge",
    "Hip-Hop",
    "Jazz",
    "Metal",
    "New Age",
    "Oldies",
    "Other",
    "Pop",
    "R&B",
    "Rap",
    "Reggae",
    "Rock",
    "Techno",
    "Industrial",
    "Alternative",
    "Ska",
    "Death Metal",
    "Pranks",
    "Soundtrack",
    "Euro-Techno",
    "Ambient",
    "Trip-Hop",
    "Vocal",
    "Jazz+Funk",
    "Fusion",
    "Trance",
    "Classical",
    "Instrumental",
    "Acid",
    "House",
    "Game",
    "Sound Clip",
    "Gospel",
    "Noise",
    "AlternRock",
    "Bass",
    "Soul",
    "Punk",
    "Space",
    "Meditative",
    "Instrumental Pop",
    "Instrumental Rock",
    "Ethnic",
    "Gothic",
    "Darkwave",
    "Techno-Industrial",
    "Electronic",
    "Pop-Folk",
    "Eurodance",
    "Dream",
    "Southern Rock",
    "Comedy",
    "Cult",
    "Gangsta",
    "Top 40",
    "Christian Rap",
    "Pop/Funk",
    "Jungle",
    "Native American",
    "Cabaret",
    "New Wave",
    "Psychedelic",
    "Rave",
    "Showtunes",
    "Trailer",
    "Lo-Fi",
    "Tribal",
    "Acid Punk",
    "Acid Jazz",
    "Polka",
    "Retro",
    "Musical",
    "Rock & Roll",
    "Hard Rock",
    "Folk",
    "Folk-Rock",
    "National Folk",
    "Swing",
    "Fast Fusion",
    "Bebob",
    "Latin",
    "Revival",
    "Celtic",
    "Bluegrass",
    "Avantgarde",
    "Gothic Rock",
    "Progressive Rock",
    "Psychedelic Rock",
    "Symphonic Rock",
    "Slow Rock",
    "Big Band",
    "Chorus",
    "Easy Listening",
    "Acoustic",
    "Humour",
    "Speech",
    "Chanson",
    "Opera",
    "Chamber Music",
    "Sonata",
    "Symphony",
    "Booty Bass",
    "Primus",
    "Porn Groove",
    "Satire",
    "Slow Jam",
    "Club",
    "Tango",
    "Samba",
    "Folklore",
    "Ballad",
    "Power Ballad",
    "Rhythmic Soul",
    "Freestyle",
    "Duet",
    "Punk Rock",
    "Drum Solo",
    "A capella",
    "Euro-House",
    "Dance Hall",
    "Goa",
    "Drum & Bass",
    "Club-House",
    "Hardcore",
    "Terror",
    "Indie",
    "BritPop",
    "Negerpunk",
    "Polsk Punk",
    "Beat",
    "Christian Gangsta Rap",
    "Heavy Metal",
    "Black Metal",
    "Crossover",
    "Contemporary Christian",
    "Christian Rock",
    "Merengue",
    "Salsa",
    "Thrash Metal",
    "Anime",
    "JPop",
    "Synthpop",
];
