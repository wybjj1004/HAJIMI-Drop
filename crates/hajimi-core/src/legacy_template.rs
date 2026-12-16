//! Conservative migration of documented DropIt abbreviations (see docs/handoffs/S1-03.md).
//! Unknown semantics stay literal; output is a new Template source, not a resolved path.
use crate::LocalizedMessage;
use serde_json::json;

const MAX_DATE_MODIFIERS: usize = 8;
const MAX_DATE_REPLACEMENT_LEN: usize = 4;
const MAX_DATE_FORMAT_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub struct LegacyTemplateConversion {
    pub value: String,
    /// Input order, UTF-8 byte positions. Callers must surface these before using migrated rules.
    pub warnings: Vec<LocalizedMessage>,
}

/// Case-insensitive ASCII tag names; no clock, environment lookup or filesystem access.
/// All legacy literal braces (including preserved tokens) are escaped for `Template::parse`.
/// `%%` has no verified legacy escape meaning: retain both characters and warn.
pub fn convert_legacy_template(input: &str) -> LegacyTemplateConversion {
    let mut result = LegacyTemplateConversion {
        value: String::new(),
        warnings: Vec::new(),
    };
    let mut position = 0;
    while let Some(offset) = input[position..].find('%') {
        let start = position + offset;
        push_literal(&mut result.value, &input[position..start]);
        let Some(offset) = input[start + 1..].find('%') else {
            push_literal(&mut result.value, &input[start..]);
            result
                .warnings
                .push(warning("legacy_template.unclosed_placeholder", start));
            return result;
        };
        let end = start + 1 + offset;
        let token = &input[start + 1..end];
        if token.is_empty() {
            result.value.push_str("%%");
            result
                .warnings
                .push(warning("legacy_template.percent_escape_unverified", start));
        } else if let Some(mapped) = convert_token(token, start, &mut result.warnings) {
            result.value.push_str(&mapped);
        } else {
            push_literal(&mut result.value, &input[start..=end]);
        }
        position = end + 1;
    }
    push_literal(&mut result.value, &input[position..]);
    result
}

fn push_literal(output: &mut String, literal: &str) {
    for ch in literal.chars() {
        output.push(ch);
        if matches!(ch, '{' | '}') {
            output.push(ch);
        }
    }
}

fn warning(key: &str, position: usize) -> LocalizedMessage {
    let mut message = LocalizedMessage::new(key);
    message.params.insert("position".into(), json!(position));
    message
}

fn convert_token(
    token: &str,
    position: usize,
    warnings: &mut Vec<LocalizedMessage>,
) -> Option<String> {
    let mut pieces = token.split('#');
    let tag = pieces.next().unwrap_or_default();
    let normalized = tag.to_ascii_lowercase();
    let date = date_mapping(&normalized);
    let field = match normalized.as_str() {
        "filename" => Some("name"),
        "filenameext" => Some("filename"),
        "fileext" => Some("ext"),
        "parentdirname" => Some("parent"),
        _ => None,
    };
    if field.is_none() && date.is_none() {
        let reason = match normalized.as_str() {
            "parentdir" => "parent_path_unavailable",
            "counter" => "counter_format_unavailable",
            _ => "unmapped",
        };
        let mut message = warning("legacy_template.placeholder_unsupported", position);
        message.params.insert("placeholder".into(), json!(tag));
        message.params.insert("reason".into(), json!(reason));
        warnings.push(message);
        return None;
    }
    let mut format = date.map(|(_, format)| format.to_owned());
    let mut unsupported = false;
    for (modifier_count, modifier) in pieces.enumerate() {
        if modifier_count >= MAX_DATE_MODIFIERS {
            let mut message = warning("legacy_template.modifier_unsupported", position);
            message.params.insert("placeholder".into(), json!(tag));
            message.params.insert("modifier".into(), json!(modifier));
            warnings.push(message);
            unsupported = true;
            break;
        }
        if let Some(replaced) = format
            .as_deref()
            .and_then(|format| replace_date_separator(format, modifier))
        {
            format = Some(replaced);
        } else {
            let mut message = warning("legacy_template.modifier_unsupported", position);
            message.params.insert("placeholder".into(), json!(tag));
            message.params.insert("modifier".into(), json!(modifier));
            warnings.push(message);
            unsupported = true;
        }
    }
    if unsupported {
        return None;
    }
    match (field, date, format) {
        (Some(field), _, _) => Some(format!("{{{field}}}")),
        (_, Some((field, _)), Some(format)) => Some(format!("{{{field}:{format}}}")),
        _ => None,
    }
}

fn date_mapping(tag: &str) -> Option<(&'static str, &'static str)> {
    let (part, field) = if let Some(part) = tag.strip_prefix("current") {
        (part, "date")
    } else if let Some(part) = tag.strip_suffix("created") {
        (part, "created")
    } else {
        (tag.strip_suffix("modified")?, "modified")
    };
    let format = match part {
        "date" => "YYYY-MM-DD",
        "year" => "YYYY",
        "month" => "MM",
        "day" => "DD",
        "time" => "HH.mm",
        "hour" => "HH",
        "minute" => "mm",
        "second" => "ss",
        _ => return None,
    };
    Some((field, format))
}

fn replace_date_separator(format: &str, modifier: &str) -> Option<String> {
    let (from, to) = modifier
        .strip_prefix("r(")?
        .strip_suffix(')')?
        .split_once(',')?;
    // Only separators commute with date rendering; digits or date letters would change meaning.
    let separators_only = |text: &str| text.chars().all(|ch| "-_. ".contains(ch));
    if from.is_empty()
        || to.len() > MAX_DATE_REPLACEMENT_LEN
        || !separators_only(from)
        || !separators_only(to)
    {
        return None;
    }
    let matches = format.matches(from).count();
    let new_len = format
        .len()
        .checked_sub(matches.checked_mul(from.len())?)?
        .checked_add(matches.checked_mul(to.len())?)?;
    if new_len > MAX_DATE_FORMAT_LEN {
        return None;
    }
    Some(format.replace(from, to))
}
