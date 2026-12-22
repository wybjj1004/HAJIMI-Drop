//! Bounded, conservative association-section INI migration, not a general INI parser.
//! Official guide documents user semantics, not all wire variants: all imports are disabled
//! pending review. Numeric actions, additional filters/settings and unsupported patterns are
//! never guessed. No IO, environment expansion, command execution or implicit authorization.
use crate::{
    convert_legacy_template, matcher::BasicMatcher, ActionSpec, ArchiveFormat, ClipboardMode,
    Condition, ConflictPolicy, ContinueWith, CoreError, FilterMode, ListFormat, LocalizedMessage,
    OnError, PlaylistFormat, Profile, Rule, TargetKind,
};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Debug, Clone, PartialEq)]
pub struct ImportWarning {
    pub entry_index: Option<usize>,
    pub message: LocalizedMessage,
}
#[derive(Debug, Clone, PartialEq)]
pub struct LegacyImport {
    pub profile: Profile,
    pub warnings: Vec<ImportWarning>,
}
fn diagnostic(key: &str, reason: &str) -> LocalizedMessage {
    let mut m = LocalizedMessage::new(key);
    m.params.insert("reason".into(), serde_json::json!(reason));
    m
}
fn invalid(reason: &str) -> CoreError {
    diagnostic("legacy_import.invalid", reason).into()
}
fn warning(warnings: &mut Vec<ImportWarning>, entry_index: Option<usize>, reason: &str) {
    warnings.push(ImportWarning {
        entry_index,
        message: diagnostic("legacy_import.review_required", reason),
    });
}
pub fn import_legacy_dropit_ini(input: &str) -> Result<LegacyImport, CoreError> {
    if input.len() > 1_048_576 {
        return Err(invalid("input_limit"));
    }
    if input
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
    {
        return Err(invalid("control_character"));
    }
    let mut sections: Vec<(String, BTreeMap<String, String>)> = Vec::new();
    let mut names = BTreeSet::new();
    let mut count = 0;
    for raw in input.trim_start_matches('\u{feff}').lines() {
        if raw.len() > 8192 {
            return Err(invalid("line_limit"));
        }
        let line = raw.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            let name = line
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .ok_or_else(|| invalid("section_syntax"))?;
            if name.is_empty() || name.contains(['[', ']']) || !names.insert(name.to_lowercase()) {
                return Err(invalid("section_duplicate_or_invalid"));
            }
            if sections.len() >= 1024 {
                return Err(invalid("entry_limit"));
            }
            sections.push((name.into(), BTreeMap::new()));
        } else {
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| invalid("field_syntax"))?;
            let key = key.trim().to_ascii_lowercase();
            if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                return Err(invalid("field_name"));
            }
            let (_, fields) = sections
                .last_mut()
                .ok_or_else(|| invalid("field_outside_section"))?;
            count += 1;
            if count > 16384 || fields.insert(key, value.trim().into()).is_some() {
                return Err(invalid("field_duplicate_or_limit"));
            }
        }
    }
    if sections.is_empty() {
        return Err(invalid("no_associations"));
    }
    let mut result = LegacyImport {
        profile: Profile::new("legacy-import", "legacy-import"),
        warnings: vec![],
    };
    warning(
        &mut result.warnings,
        None,
        "wire_variant_and_priority_require_review",
    );
    for (index, (name, fields)) in sections.into_iter().enumerate() {
        let metadata = name
            .strip_prefix("Target-")
            .or_else(|| name.strip_prefix("General-"))
            .is_some_and(|suffix| {
                suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
            });
        if metadata {
            warning(
                &mut result.warnings,
                Some(index),
                "profile_metadata_not_imported",
            );
            continue;
        }
        let mut rule = Rule {
            id: format!("legacy-{index}"),
            name,
            enabled: false,
            target_kind: TargetKind::File,
            filter_mode: FilterMode::Any,
            conditions: vec![],
            actions: vec![],
            continue_matching: false,
        };
        let mut has_unsupported_field = false;
        for field in fields.keys() {
            if !matches!(field.as_str(), "rules" | "action" | "destination" | "state") {
                has_unsupported_field = true;
                warning(&mut result.warnings, Some(index), "unsupported_field");
            }
        }
        if fields
            .get("state")
            .is_some_and(|s| !matches!(s.as_str(), "Enabled" | "Disabled"))
        {
            warning(&mut result.warnings, Some(index), "unknown_state");
        }
        let patterns = fields.get("rules").map(String::as_str).unwrap_or_default();
        if let Some((kind, conditions)) = patterns_to_conditions(patterns) {
            rule.target_kind = kind;
            rule.conditions = conditions;
            if BasicMatcher::compile(&rule).is_err() {
                rule.conditions.clear();
                warning(&mut result.warnings, Some(index), "unsupported_rules");
            }
        } else {
            warning(
                &mut result.warnings,
                Some(index),
                "unsupported_or_missing_rules",
            );
        }
        // Empty Any is never a catch-all if an invalid entry is manually enabled later.
        let raw_action = fields.get("action").map(String::as_str).unwrap_or_default();
        let destination = fields
            .get("destination")
            .map(String::as_str)
            .unwrap_or_default();
        let converted = convert_legacy_template(destination);
        for message in converted.warnings {
            result.warnings.push(ImportWarning {
                entry_index: Some(index),
                message,
            });
        }
        let policy = ConflictPolicy::RenameNew;
        // Only IDs corroborated by the public profile examples are mapped. Never infer
        // the remaining numeric table from ordering or guess a Delete mode.
        let normalized = raw_action.to_ascii_lowercase();
        let normalized = match normalized.as_str() {
            "$0" => "move",
            "$2" => "ignore",
            "$4" => "extract",
            "$7" => "rename",
            other => other,
        };
        let downgrade_to_unknown = |warnings: &mut Vec<ImportWarning>,
                                    action_type: &str,
                                    reason: &str|
         -> Result<ActionSpec, CoreError> {
            warning(warnings, Some(index), reason);
            Ok(serde_json::from_value(serde_json::json!({
                "type": action_type,
                "legacy_action": raw_action,
                "destination": destination
            }))?)
        };
        // Legacy DropIt Encrypt/Decrypt used broken RC4/.fcrt and must never migrate to modern AEAD.
        let action = if matches!(normalized, "encrypt" | "decrypt") {
            downgrade_to_unknown(
                &mut result.warnings,
                "legacy_rc4_rejected",
                "legacy_rc4_crypto_unsupported",
            )?
        } else if has_unsupported_field || (rule.conditions.is_empty() && normalized != "ignore") {
            // Unmigrated constraint fields (e.g. Filters=, Overwrite=) or missing/invalid rules for
            // mutating actions must never emit an executable action that could misfire if re-enabled.
            downgrade_to_unknown(
                &mut result.warnings,
                "legacy_unapproved",
                "unsafe_unknown_or_incomplete_action",
            )?
        } else {
            match normalized {
                "move" if !destination.is_empty() => ActionSpec::Move {
                    destination: format!(
                        "{}/{filename}",
                        converted.value.trim_end_matches(['/', '\\']),
                        filename = "{filename}"
                    ),
                    conflict_policy: policy,
                    on_error: OnError::Stop,
                },
                "copy" if !destination.is_empty() => ActionSpec::Copy {
                    destination: format!(
                        "{}/{filename}",
                        converted.value.trim_end_matches(['/', '\\']),
                        filename = "{filename}"
                    ),
                    conflict_policy: policy,
                    continue_with: ContinueWith::Original,
                    on_error: OnError::Stop,
                },
                "rename" if !destination.is_empty() => ActionSpec::Rename {
                    template: converted.value,
                    conflict_policy: policy,
                    on_error: OnError::Stop,
                },
                "compress" if destination.to_ascii_lowercase().ends_with(".zip") => {
                    ActionSpec::Compress {
                        destination: converted.value,
                        format: ArchiveFormat::Zip,
                        conflict_policy: policy,
                        on_error: OnError::Stop,
                    }
                }
                "compress" if destination.to_ascii_lowercase().ends_with(".7z") => {
                    ActionSpec::Compress {
                        destination: converted.value,
                        format: ArchiveFormat::SevenZip,
                        conflict_policy: policy,
                        on_error: OnError::Stop,
                    }
                }
                "extract" if !destination.is_empty() => ActionSpec::Extract {
                    destination: converted.value,
                    conflict_policy: policy,
                    on_error: OnError::Stop,
                },
                "ignore" => ActionSpec::Ignore {
                    on_error: OnError::Stop,
                },
                "join" if !destination.is_empty() => ActionSpec::Join {
                    destination: converted.value,
                    delete_parts: false,
                    conflict_policy: policy,
                    on_error: OnError::Stop,
                },
                "create shortcut" if !destination.is_empty() => ActionSpec::CreateShortcut {
                    destination: if destination.to_ascii_lowercase().ends_with(".lnk") {
                        converted.value
                    } else {
                        format!(
                            "{}/{{name}}.lnk",
                            converted.value.trim_end_matches(['/', '\\'])
                        )
                    },
                    arguments: String::new(),
                    description: String::new(),
                    conflict_policy: policy,
                    on_error: OnError::Stop,
                },
                "copy to clipboard" => match parse_clipboard_mode(destination) {
                    Some(mode) => ActionSpec::CopyToClipboard {
                        mode,
                        on_error: OnError::Stop,
                    },
                    None => downgrade_to_unknown(
                        &mut result.warnings,
                        "legacy_unapproved",
                        "unsafe_unknown_or_incomplete_action",
                    )?,
                },
                "create list" if !destination.is_empty() => match parse_list_format(destination) {
                    Some(format) => ActionSpec::CreateList {
                        destination: converted.value,
                        format,
                        conflict_policy: policy,
                        on_error: OnError::Stop,
                    },
                    None => downgrade_to_unknown(
                        &mut result.warnings,
                        "legacy_unapproved",
                        "unsafe_unknown_or_incomplete_action",
                    )?,
                },
                "create playlist" if !destination.is_empty() => {
                    match parse_playlist_format(destination) {
                        Some(format) => ActionSpec::CreatePlaylist {
                            destination: converted.value,
                            format,
                            conflict_policy: policy,
                            on_error: OnError::Stop,
                        },
                        None => downgrade_to_unknown(
                            &mut result.warnings,
                            "legacy_unapproved",
                            "unsafe_unknown_or_incomplete_action",
                        )?,
                    }
                }
                "create gallery"
                    if destination.to_ascii_lowercase().ends_with(".html")
                        || destination.to_ascii_lowercase().ends_with(".htm") =>
                {
                    ActionSpec::CreateGallery {
                        destination: converted.value,
                        title: String::new(),
                        conflict_policy: policy,
                        on_error: OnError::Stop,
                    }
                }
                "print" => {
                    warning(
                        &mut result.warnings,
                        Some(index),
                        "high_risk_action_requires_review",
                    );
                    ActionSpec::Print {
                        on_error: OnError::Stop,
                    }
                }
                "open with" => match parse_safe_open_with(destination) {
                    Some((executable, arguments)) => {
                        warning(
                            &mut result.warnings,
                            Some(index),
                            "high_risk_action_requires_review",
                        );
                        ActionSpec::OpenWith {
                            executable,
                            arguments,
                            on_error: OnError::Stop,
                        }
                    }
                    None => downgrade_to_unknown(
                        &mut result.warnings,
                        "legacy_unapproved",
                        "unsafe_unknown_or_incomplete_action",
                    )?,
                },
                // 修改点(S6-01): 旧版 DropIt Upload / Send by Mail 含明文或 RC4 凭据与不确定加密模式，
                // 一律 fail-closed 降级为不透明未审批动作并提示用户手工配置加密通道与 secret_ref，绝不自动外联。
                "upload" | "send by mail" => downgrade_to_unknown(
                    &mut result.warnings,
                    "legacy_network_rejected",
                    "legacy_network_action_requires_manual_setup",
                )?,
                // All old Delete modes remain opaque, including missing/unknown recycle settings.
                // This cannot become permanent-delete or external-script authority on re-enable.
                _ => downgrade_to_unknown(
                    &mut result.warnings,
                    "legacy_unapproved",
                    "unsafe_unknown_or_incomplete_action",
                )?,
            }
        };
        rule.actions.push(action);
        warning(
            &mut result.warnings,
            Some(index),
            "import_disabled_pending_review",
        );
        result.profile.rules.push(rule);
    }
    Ok(result)
}
fn patterns_to_conditions(input: &str) -> Option<(TargetKind, Vec<Condition>)> {
    if input.is_empty() || input.contains(['/', '\\', '%', '#', ':', '[', ']', '{', '}']) {
        return None;
    }
    let mut conditions = Vec::new();
    let mut target = None;
    for raw in input.split([';', '|']) {
        let raw = raw.trim();
        if raw.is_empty() {
            return None;
        }
        // DropIt ** is folder wildcard, NOT recursive glob. Only unambiguous folder-only
        // boundary patterns (**, **name, name**, **name**) are migrated; embedded ** (e.g. a**b)
        // and mixed file/folder alternatives cannot use one TargetKind.
        let directory = raw.contains("**");
        let pattern = if directory {
            if raw.contains("***") {
                return None;
            }
            let mut rest = raw;
            let leading = if let Some(stripped) = rest.strip_prefix("**") {
                rest = stripped;
                true
            } else {
                false
            };
            let trailing = if let Some(stripped) = rest.strip_suffix("**") {
                rest = stripped;
                true
            } else {
                false
            };
            if (!leading && !trailing) || rest.contains('*') {
                return None;
            }
            if rest.is_empty() {
                "*".into()
            } else {
                format!(
                    "{}{}{}",
                    if leading { "*" } else { "" },
                    rest,
                    if trailing { "*" } else { "" }
                )
            }
        } else {
            raw.into()
        };
        let kind = if directory {
            TargetKind::Directory
        } else {
            TargetKind::File
        };
        if target.is_some_and(|t| t != kind) {
            return None;
        }
        target = Some(kind);
        conditions.push(Condition::NameGlob {
            pattern,
            case_sensitive: false,
        });
    }
    Some((target?, conditions))
}

fn parse_clipboard_mode(destination: &str) -> Option<ClipboardMode> {
    match destination.trim().to_ascii_lowercase().as_str() {
        "" | "-" | "paths" | "file paths" | "full path" | "full paths" => {
            Some(ClipboardMode::Paths)
        }
        "names" | "file names" | "filenames" => Some(ClipboardMode::Names),
        "files" => Some(ClipboardMode::Files),
        _ => None,
    }
}

fn parse_list_format(destination: &str) -> Option<ListFormat> {
    let lower = destination.to_ascii_lowercase();
    if lower.ends_with(".txt") {
        Some(ListFormat::Txt)
    } else if lower.ends_with(".csv") {
        Some(ListFormat::Csv)
    } else if lower.ends_with(".json") {
        Some(ListFormat::Json)
    } else if lower.ends_with(".md") || lower.ends_with(".markdown") {
        Some(ListFormat::Markdown)
    } else if lower.ends_with(".html") || lower.ends_with(".htm") {
        Some(ListFormat::Html)
    } else {
        None
    }
}

fn parse_playlist_format(destination: &str) -> Option<PlaylistFormat> {
    let lower = destination.to_ascii_lowercase();
    if lower.ends_with(".m3u8") || lower.ends_with(".m3u") {
        Some(PlaylistFormat::M3u8)
    } else if lower.ends_with(".pls") {
        Some(PlaylistFormat::Pls)
    } else {
        None
    }
}

/// Accepts only an explicit local drive-absolute `.exe` (optionally quoted, with literal trailing
/// args) and rejects shell/script interpreters, UNC paths, traversal, and legacy `%...%` macros.
fn parse_safe_open_with(destination: &str) -> Option<(String, Vec<String>)> {
    let trimmed = destination.trim();
    if trimmed.is_empty()
        || trimmed.contains('%')
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || crate::template::is_bidi_control(ch))
    {
        return None;
    }
    let (exe, rest) = if let Some(after_quote) = trimmed.strip_prefix('"') {
        let end = after_quote.find('"')?;
        (&after_quote[..end], after_quote[end + 1..].trim())
    } else {
        (trimmed, "")
    };
    let bytes = exe.as_bytes();
    let drive_abs = bytes.len() >= 7
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if !drive_abs || !exe.to_ascii_lowercase().ends_with(".exe") {
        return None;
    }
    let components: Vec<&str> = exe[3..].split(['\\', '/']).collect();
    if components
        .iter()
        .any(|c| c.is_empty() || matches!(*c, "." | ".."))
    {
        return None;
    }
    let leaf = components.last()?;
    if crate::planner::BLOCKED_OPEN_WITH_EXECUTABLES
        .iter()
        .any(|blocked| leaf.eq_ignore_ascii_case(blocked))
    {
        return None;
    }
    let arguments = if rest.is_empty() {
        Vec::new()
    } else {
        rest.split_whitespace().map(str::to_owned).collect()
    };
    Some((exe.to_owned(), arguments))
}
