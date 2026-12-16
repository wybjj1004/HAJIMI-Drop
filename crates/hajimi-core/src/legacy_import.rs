//! Bounded, conservative association-section INI migration, not a general INI parser.
//! Official guide documents user semantics, not all wire variants: all imports are disabled
//! pending review. Numeric actions, additional filters/settings and unsupported patterns are
//! never guessed. No IO, environment expansion, command execution or implicit authorization.
use crate::{
    convert_legacy_template, matcher::BasicMatcher, ActionSpec, ArchiveFormat, Condition,
    ConflictPolicy, ContinueWith, CoreError, FilterMode, LocalizedMessage, OnError, Profile, Rule,
    TargetKind,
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
        let downgrade_to_unknown =
            |warnings: &mut Vec<ImportWarning>| -> Result<ActionSpec, CoreError> {
                warning(warnings, Some(index), "unsafe_unknown_or_incomplete_action");
                Ok(serde_json::from_value(serde_json::json!({
                    "type": "legacy_unapproved",
                    "legacy_action": raw_action,
                    "destination": destination
                }))?)
            };
        // Unmigrated constraint fields (e.g. Filters=, Overwrite=) or missing/invalid rules for
        // mutating actions must never emit an executable action that could misfire if re-enabled.
        let action =
            if has_unsupported_field || (rule.conditions.is_empty() && normalized != "ignore") {
                downgrade_to_unknown(&mut result.warnings)?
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
                    // All old Delete modes remain opaque, including missing/unknown recycle settings.
                    // This cannot become permanent-delete or external-script authority on re-enable.
                    _ => downgrade_to_unknown(&mut result.warnings)?,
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
