//! Deterministic templates: `{{` / `}}` escape braces; backslashes are path separators.
//! Dates accept YYYY, MM, DD, HH, mm, ss and `-_. `, not strftime.
use crate::{AudioTagField, CoreError, LocalizedMessage};
use chrono::NaiveDateTime;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Rename produces exactly one portable component. Destination preserves trusted path structure.
/// Text expands plain-text templates (e.g. email subject/body) without path-component restrictions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateMode {
    Rename,
    Destination,
    // 修改点(S6-01): 支持纯文本模板展开（用于 SendMail 主题与正文，保留空格/标点/换行，不按路径校验）
    Text,
}

/// All values are caller-supplied. No clock, filesystem, hash calculation or counter mutation.
/// `filename` and `parent` are leaf names, not paths. Dates have caller-defined timezone semantics.
#[derive(Debug, Default, Clone)]
pub struct TemplateContext<'a> {
    pub filename: &'a str,
    pub parent: Option<&'a str>,
    pub date: Option<NaiveDateTime>,
    pub created: Option<NaiveDateTime>,
    pub modified: Option<NaiveDateTime>,
    pub counter: Option<u64>,
    pub hash: Option<&'a str>,
    pub id3: Option<&'a BTreeMap<AudioTagField, String>>,
    pub exif: Option<&'a BTreeMap<String, String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TemplateExpansion {
    pub value: String,
    /// One warning per changed interpolation, in template order; no raw values are disclosed.
    pub warnings: Vec<LocalizedMessage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExifTemplateField {
    Make,
    Model,
    Date,
}

impl ExifTemplateField {
    const fn template_key(self) -> &'static str {
        match self {
            Self::Make => "exif:make",
            Self::Model => "exif:model",
            Self::Date => "exif:date",
        }
    }
}

// 修改点(Phase B4): 模板字段常用大小写修饰符（lower / upper）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextTransform {
    Lower,
    Upper,
}

#[derive(Debug, Clone)]
enum Part {
    Literal(String),
    Field(String, Option<TextTransform>),
    Counter(Option<usize>),
    Date { field: String, format: String },
    Id3(AudioTagField),
    Exif(ExifTemplateField),
}

/// Parsed once, reusable with different contexts and action modes.
#[derive(Debug, Clone)]
pub struct Template {
    parts: Vec<Part>,
}

impl Template {
    /// Returns `true` if the parsed template AST contains a `{hash}` placeholder
    /// (escaped literals like `{{hash}}` return `false`).
    pub fn uses_hash(&self) -> bool {
        self.parts
            .iter()
            .any(|part| matches!(part, Part::Field(field, _) if field == "hash"))
    }

    /// Returns `true` if the parsed template AST contains any `{id3:*}` placeholder
    /// (escaped literals like `{{id3:artist}}` return `false`).
    pub fn uses_id3(&self) -> bool {
        self.parts.iter().any(|part| matches!(part, Part::Id3(_)))
    }

    /// Returns `true` if the parsed template AST contains any `{exif:*}` placeholder
    /// (escaped literals like `{{exif:make}}` return `false`).
    pub fn uses_exif(&self) -> bool {
        self.parts.iter().any(|part| matches!(part, Part::Exif(_)))
    }

    /// Syntax errors report UTF-8 byte offsets. Path validation happens in `expand`.
    pub fn parse(input: &str) -> Result<Self, CoreError> {
        let mut parts = Vec::new();
        let mut literal = String::new();
        let mut chars = input.char_indices().peekable();
        while let Some((position, ch)) = chars.next() {
            if matches!(ch, '{' | '}') && chars.peek().map(|(_, c)| *c) == Some(ch) {
                chars.next();
                literal.push(ch);
            } else if ch == '{' {
                if !literal.is_empty() {
                    parts.push(Part::Literal(std::mem::take(&mut literal)));
                }
                let mut end = None;
                for (offset, next) in chars.by_ref() {
                    if next == '{' {
                        return Err(message(
                            "template.nested_placeholder",
                            "position",
                            json!(offset),
                        )
                        .into());
                    }
                    if next == '}' {
                        end = Some(offset);
                        break;
                    }
                }
                let end = end.ok_or_else(|| {
                    CoreError::from(message(
                        "template.unclosed_placeholder",
                        "position",
                        json!(position),
                    ))
                })?;
                let field = &input[position + 1..end];
                let (kind, format) = field.split_once(':').unwrap_or((field, ""));
                if matches!(kind, "date" | "created" | "modified") {
                    parts.push(Part::Date {
                        field: kind.into(),
                        format: date_format(kind, format)?,
                    });
                } else if kind == "id3" {
                    let tag = match format {
                        "title" => AudioTagField::Title,
                        "artist" => AudioTagField::Artist,
                        "album" => AudioTagField::Album,
                        "year" => AudioTagField::Year,
                        "genre" => AudioTagField::Genre,
                        "track" => AudioTagField::Track,
                        _ => {
                            let mut error = message(
                                "template.placeholder_unknown",
                                "position",
                                json!(position),
                            );
                            error.params.insert("placeholder".into(), json!(field));
                            return Err(error.into());
                        }
                    };
                    parts.push(Part::Id3(tag));
                } else if kind == "exif" {
                    let exif_field = match format {
                        "make" => ExifTemplateField::Make,
                        "model" => ExifTemplateField::Model,
                        "date" => ExifTemplateField::Date,
                        _ => {
                            let mut error = message(
                                "template.placeholder_unknown",
                                "position",
                                json!(position),
                            );
                            error.params.insert("placeholder".into(), json!(field));
                            return Err(error.into());
                        }
                    };
                    parts.push(Part::Exif(exif_field));
                } else if field == "counter" {
                    parts.push(Part::Counter(None));
                } else if kind == "counter" && !format.is_empty() {
                    // 修改点(Phase B4 + A-P1-6): 支持 {counter:0N} 零填充宽度（1..=12，例如 {counter:04} -> 0001），拒绝多余前导零如 {counter:004}
                    let width = format
                        .strip_prefix('0')
                        .filter(|s| {
                            !s.is_empty()
                                && !s.starts_with('0')
                                && s.bytes().all(|b| b.is_ascii_digit())
                        })
                        .and_then(|s| s.parse::<usize>().ok())
                        .filter(|w| (1..=12).contains(w));
                    if let Some(width) = width {
                        parts.push(Part::Counter(Some(width)));
                    } else {
                        let mut error =
                            message("template.placeholder_unknown", "position", json!(position));
                        error.params.insert("placeholder".into(), json!(field));
                        return Err(error.into());
                    }
                } else if matches!(field, "name" | "ext" | "filename" | "parent" | "hash") {
                    parts.push(Part::Field(field.into(), None));
                } else if matches!(kind, "name" | "ext" | "filename" | "parent")
                    && matches!(format, "lower" | "upper")
                {
                    // 修改点(Phase B4): 支持 {name:lower} / {name:upper} / {ext:lower} 等大小写修饰符
                    let transform = if format == "lower" {
                        TextTransform::Lower
                    } else {
                        TextTransform::Upper
                    };
                    parts.push(Part::Field(kind.into(), Some(transform)));
                } else {
                    let mut error =
                        message("template.placeholder_unknown", "position", json!(position));
                    error.params.insert("placeholder".into(), json!(field));
                    return Err(error.into());
                }
            } else if ch == '}' {
                return Err(message(
                    "template.unexpected_closing_brace",
                    "position",
                    json!(position),
                )
                .into());
            } else {
                literal.push(ch);
            }
        }
        if !literal.is_empty() {
            parts.push(Part::Literal(literal));
        }
        Ok(Self { parts })
    }

    pub fn expand(
        &self,
        context: &TemplateContext<'_>,
        mode: TemplateMode,
    ) -> Result<TemplateExpansion, CoreError> {
        let mut result = TemplateExpansion {
            value: String::new(),
            warnings: Vec::new(),
        };
        let mut component_start = 0;
        let mut component_has_field = false;
        for part in &self.parts {
            let (field, raw) = match part {
                Part::Literal(text) => {
                    for ch in text.chars() {
                        if separator(ch) {
                            if component_has_field && result.value.len() == component_start {
                                return Err(path_error("empty_interpolation_component"));
                            }
                            result.value.push(ch);
                            component_start = result.value.len();
                            component_has_field = false;
                        } else {
                            result.value.push(ch);
                        }
                    }
                    continue;
                }
                Part::Field(field, transform) => {
                    let mut value = field_value(context, field)?;
                    if let Some(t) = transform {
                        value = match t {
                            TextTransform::Lower => value.to_lowercase(),
                            TextTransform::Upper => value.to_uppercase(),
                        };
                    }
                    (field.as_str(), value)
                }
                Part::Counter(pad_width) => {
                    let counter = context.counter.ok_or_else(|| missing("counter"))?;
                    let formatted = match pad_width {
                        Some(width) => format!("{counter:0width$}"),
                        None => counter.to_string(),
                    };
                    ("counter", formatted)
                }
                Part::Date { field, format } => {
                    let date = match field.as_str() {
                        "date" => context.date,
                        "created" => context.created,
                        _ => context.modified,
                    }
                    .ok_or_else(|| missing(field))?;
                    let mut text = String::new();
                    // Never use Display::to_string on fallible date formats (it can panic).
                    date.format(format)
                        .write_to(&mut text)
                        .map_err(|_| date_error(field))?;
                    (field.as_str(), text)
                }
                Part::Id3(tag) => {
                    let key = tag.template_key();
                    let value = context
                        .id3
                        .and_then(|tags| tags.get(tag))
                        .ok_or_else(|| missing(key))?;
                    (key, value.clone())
                }
                Part::Exif(exif_field) => {
                    let key = exif_field.template_key();
                    let value =
                        exif_value(context.exif, *exif_field).ok_or_else(|| missing(key))?;
                    (key, value.to_owned())
                }
            };
            // 修改点(S6-01): TemplateMode::Text 不按文件系统路径清洗，直接剥离 NUL 控制字符保留可读文本
            if mode == TemplateMode::Text {
                let cleaned: String = raw
                    .chars()
                    .filter(|ch| !ch.is_control() || matches!(*ch, '\t' | '\n' | '\r'))
                    .filter(|ch| !is_bidi_control(*ch))
                    .collect();
                if cleaned != raw {
                    result.warnings.push(message(
                        "template.value_sanitized",
                        "field",
                        json!(field),
                    ));
                }
                result.value.push_str(&cleaned);
                continue;
            }
            component_has_field = true;
            let cleaned = sanitize(&raw, field == "ext");
            if cleaned != raw {
                result
                    .warnings
                    .push(message("template.value_sanitized", "field", json!(field)));
            }
            result.value.push_str(&cleaned);
        }
        if mode == TemplateMode::Text {
            return Ok(result);
        }
        if component_has_field && result.value.len() == component_start {
            return Err(path_error("empty_interpolation_component"));
        }
        let trusted_drive =
            matches!(self.parts.first(), Some(Part::Literal(text)) if drive_absolute(text));
        validate_path(&result.value, mode, trusted_drive)?;
        Ok(result)
    }
}

fn message(key: &str, param: &str, value: Value) -> LocalizedMessage {
    let mut message = LocalizedMessage::new(key);
    message.params.insert(param.into(), value);
    message
}

fn missing(field: &str) -> CoreError {
    message("template.metadata_missing", "field", json!(field)).into()
}

fn date_error(field: &str) -> CoreError {
    message("template.date_format_invalid", "field", json!(field)).into()
}

fn date_format(field: &str, input: &str) -> Result<String, CoreError> {
    let mut rest = input;
    let mut format = String::new();
    let mut has_token = false;
    while !rest.is_empty() {
        if let Some((token, spec)) = [
            ("YYYY", "%Y"),
            ("MM", "%m"),
            ("DD", "%d"),
            ("HH", "%H"),
            ("mm", "%M"),
            ("ss", "%S"),
        ]
        .into_iter()
        .find(|(token, _)| rest.starts_with(token))
        {
            format.push_str(spec);
            rest = &rest[token.len()..];
            has_token = true;
        } else if let Some(ch) = rest.chars().next().filter(|ch| "-_. ".contains(*ch)) {
            format.push(ch);
            rest = &rest[ch.len_utf8()..];
        } else {
            return Err(date_error(field));
        }
    }
    if !has_token {
        return Err(date_error(field));
    }
    Ok(format)
}

fn exif_value(exif: Option<&BTreeMap<String, String>>, field: ExifTemplateField) -> Option<&str> {
    let map = exif?;
    let keys: &[&str] = match field {
        ExifTemplateField::Make => &["Make", "make"],
        ExifTemplateField::Model => &["Model", "model"],
        ExifTemplateField::Date => &["DateTimeOriginal", "DateTimeDigitized", "DateTime", "date"],
    };
    keys.iter()
        .find_map(|key| map.get(*key).map(String::as_str))
}

fn field_value(context: &TemplateContext<'_>, field: &str) -> Result<String, CoreError> {
    let value = match field {
        "name" | "ext" | "filename" => {
            if context.filename.is_empty() {
                return Err(missing("filename"));
            }
            let split = context
                .filename
                .rsplit_once('.')
                .filter(|(stem, _)| !stem.is_empty());
            match field {
                "name" => split.map_or(context.filename, |(stem, _)| stem),
                "ext" => split.map_or("", |(_, ext)| ext),
                _ => context.filename,
            }
        }
        "parent" => context.parent.ok_or_else(|| missing(field))?,
        "hash" => context.hash.ok_or_else(|| missing(field))?,
        "counter" => {
            return context
                .counter
                .map(|counter| counter.to_string())
                .ok_or_else(|| missing(field))
        }
        _ => return Err(missing(field)),
    };
    Ok(value.to_owned())
}

pub(crate) fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Canonical Windows reserved device-name check shared across template, archive, and platform layers.
pub fn is_windows_reserved_name(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or(component)
        .trim_end_matches(' ');
    if stem.eq_ignore_ascii_case("CON")
        || stem.eq_ignore_ascii_case("PRN")
        || stem.eq_ignore_ascii_case("AUX")
        || stem.eq_ignore_ascii_case("NUL")
        || stem.eq_ignore_ascii_case("CONIN$")
        || stem.eq_ignore_ascii_case("CONOUT$")
        || stem.eq_ignore_ascii_case("CLOCK$")
    {
        return true;
    }
    if stem.len() > 3 && stem.is_char_boundary(3) {
        let (prefix, suffix) = stem.split_at(3);
        if prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT") {
            return matches!(
                suffix,
                "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            );
        }
    }
    false
}

fn illegal(ch: char) -> bool {
    ch.is_control() || is_bidi_control(ch) || "<>:\"/\\|?*".contains(ch)
}

fn sanitize(raw: &str, allow_empty: bool) -> String {
    if raw.is_empty() && allow_empty {
        return String::new();
    }
    let replaced: String = raw
        .chars()
        .map(|ch| if illegal(ch) { '_' } else { ch })
        .collect();
    let trimmed = replaced.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return "_".into();
    }
    if is_windows_reserved_name(trimmed) {
        return format!("_{trimmed}");
    }
    trimmed.to_owned()
}

fn separator(ch: char) -> bool {
    matches!(ch, '/' | '\\')
}

fn drive_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

fn path_error(reason: &str) -> CoreError {
    message("template.path_invalid", "reason", json!(reason)).into()
}

fn validate_component(component: &str) -> Result<(), CoreError> {
    if matches!(component, "." | "..") {
        return Err(path_error("traversal"));
    }
    if component.is_empty() {
        return Err(path_error("empty"));
    }
    if component.chars().any(illegal) {
        return Err(path_error("illegal_character"));
    }
    if component.ends_with(['.', ' ']) {
        return Err(path_error("trailing_dot_or_space"));
    }
    if is_windows_reserved_name(component) {
        return Err(path_error("reserved_name"));
    }
    Ok(())
}

fn validate_path(path: &str, mode: TemplateMode, trusted_drive: bool) -> Result<(), CoreError> {
    if path.is_empty() {
        return Err(path_error("empty"));
    }
    if mode == TemplateMode::Rename {
        return validate_component(path);
    }
    let rest = if drive_absolute(path) {
        if !trusted_drive {
            return Err(path_error("untrusted_drive"));
        }
        &path[3..]
    } else {
        path
    };
    let components: Vec<_> = rest.split(separator).filter(|s| !s.is_empty()).collect();
    if path.starts_with("\\\\") || path.starts_with("//") {
        if components.len() < 2 {
            return Err(path_error("unc_incomplete"));
        }
        if matches!(components[0], "." | "?") {
            return Err(path_error("device_path"));
        }
    }
    for component in components {
        validate_component(component)?;
    }
    Ok(())
}
