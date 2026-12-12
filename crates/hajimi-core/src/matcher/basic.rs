use super::Candidate;
use crate::{
    Comparison, Condition, CoreError, DateField, FileAttribute, FilterMode, LocalizedMessage, Rule,
    TargetKind,
};
use glob::{MatchOptions, Pattern};
use regex::{Regex, RegexBuilder};
use serde_json::json;

/// Validated basic conditions for repeated, deterministic matching of supplied snapshots.
/// Does not inspect enabled/actions/continue_matching (the rule evaluator owns those).
#[derive(Debug)]
pub struct BasicMatcher {
    target_kind: TargetKind,
    filter_mode: FilterMode,
    conditions: Vec<BasicCondition>,
}

#[derive(Debug)]
enum BasicCondition {
    Glob {
        pattern: Pattern,
        sensitive: bool,
        path: bool,
    },
    Regex(Regex),
    Extension {
        values: Vec<String>,
        sensitive: bool,
    },
    Size(Comparison, u64),
    Date(DateField, Comparison, i64),
    Attribute(FileAttribute, bool),
}

impl BasicMatcher {
    /// Validate every condition in source order before any target/mode short circuit.
    /// First invalid glob/regex or unsupported condition returns only a localized key,
    /// zero-based condition_index and stable condition_type; no dependency diagnostics.
    pub fn compile(rule: &Rule) -> Result<Self, CoreError> {
        let conditions = rule
            .conditions
            .iter()
            .enumerate()
            .map(|(index, condition)| BasicCondition::compile(condition, index))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            target_kind: rule.target_kind,
            filter_mode: rule.filter_mode,
            conditions,
        })
    }

    /// Match exactly this candidate, never its children. All/Any/None use three-valued
    /// logic: unavailable metadata stays unknown, and a final unknown is not a match.
    /// Evaluation is ordered and stops on a decisive false (All) or true (Any/None).
    /// Empty All/None match; empty Any does not. Target mismatch always returns false.
    pub fn matches(&self, candidate: &Candidate<'_>) -> bool {
        let target = match self.target_kind {
            TargetKind::File => !candidate.is_dir,
            TargetKind::Directory => candidate.is_dir,
            TargetKind::Both => true,
        };
        if !target {
            return false;
        }
        let path = candidate.path.replace('\\', "/");
        let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        let mut unknown = false;
        for condition in &self.conditions {
            match condition.matches(candidate, &path, name) {
                None => unknown = true,
                Some(false) if self.filter_mode == FilterMode::All => return false,
                Some(true) if self.filter_mode != FilterMode::All => {
                    return self.filter_mode == FilterMode::Any;
                }
                _ => {}
            }
        }
        !unknown && self.filter_mode != FilterMode::Any
    }
}

impl BasicCondition {
    fn compile(condition: &Condition, index: usize) -> Result<Self, CoreError> {
        Ok(match condition {
            Condition::NameGlob {
                pattern,
                case_sensitive,
            } => Self::Glob {
                pattern: compile_glob(pattern, *case_sensitive, index, "name_glob")?,
                sensitive: *case_sensitive,
                path: false,
            },
            Condition::PathGlob {
                pattern,
                case_sensitive,
            } => Self::Glob {
                pattern: compile_glob(pattern, *case_sensitive, index, "path_glob")?,
                sensitive: *case_sensitive,
                path: true,
            },
            Condition::NameRegex {
                pattern,
                case_sensitive,
            } => Self::Regex(
                RegexBuilder::new(pattern)
                    .case_insensitive(!case_sensitive)
                    .build()
                    .map_err(|_| config_error("matcher.regex_invalid", index, "name_regex"))?,
            ),
            Condition::Extension {
                values,
                case_sensitive,
            } => Self::Extension {
                values: values
                    .iter()
                    .map(|value| fold(value.strip_prefix('.').unwrap_or(value), *case_sensitive))
                    .collect(),
                sensitive: *case_sensitive,
            },
            Condition::Size { comparison, bytes } => Self::Size(*comparison, *bytes),
            Condition::Date {
                field,
                comparison,
                unix_seconds,
            } => Self::Date(*field, *comparison, *unix_seconds),
            Condition::Attribute { attribute, value } => Self::Attribute(*attribute, *value),
            Condition::HashSha256 { .. } => {
                return Err(config_error(
                    "matcher.condition_unsupported",
                    index,
                    "hash_sha256",
                ))
            }
            Condition::TextContains { .. } => {
                return Err(config_error(
                    "matcher.condition_unsupported",
                    index,
                    "text_contains",
                ))
            }
            Condition::Exif { .. } => {
                return Err(config_error("matcher.condition_unsupported", index, "exif"))
            }
        })
    }

    fn matches(&self, candidate: &Candidate<'_>, path: &str, name: &str) -> Option<bool> {
        Some(match self {
            Self::Glob {
                pattern,
                sensitive,
                path: use_path,
            } => pattern.matches_with(
                &fold(if *use_path { path } else { name }, *sensitive),
                MatchOptions {
                    case_sensitive: true,
                    require_literal_separator: true,
                    require_literal_leading_dot: false,
                },
            ),
            Self::Regex(regex) => regex.is_match(name),
            Self::Extension { values, sensitive } => {
                let extension = match name.rsplit_once('.') {
                    Some((stem, extension)) if !stem.is_empty() => extension,
                    _ => "",
                };
                values.contains(&fold(extension, *sensitive))
            }
            Self::Size(comparison, bytes) => compare(candidate.size_bytes, *comparison, *bytes),
            Self::Date(field, comparison, seconds) => {
                let actual = match field {
                    DateField::Created => candidate.created,
                    DateField::Modified => candidate.modified,
                    DateField::Accessed => candidate.accessed,
                }?;
                compare(actual, *comparison, *seconds)
            }
            Self::Attribute(attribute, expected) => {
                let actual = match attribute {
                    FileAttribute::ReadOnly => candidate.read_only,
                    FileAttribute::Hidden => candidate.hidden,
                }?;
                actual == *expected
            }
        })
    }
}

fn compile_glob(
    pattern: &str,
    sensitive: bool,
    index: usize,
    kind: &str,
) -> Result<Pattern, CoreError> {
    Pattern::new(&fold(&pattern.replace('\\', "/"), sensitive))
        .map_err(|_| config_error("matcher.glob_invalid", index, kind))
}

fn fold(value: &str, sensitive: bool) -> String {
    if sensitive {
        value.to_owned()
    } else {
        value.to_lowercase()
    }
}

fn compare<T: Ord>(actual: T, comparison: Comparison, expected: T) -> bool {
    match comparison {
        Comparison::Equal => actual == expected,
        Comparison::NotEqual => actual != expected,
        Comparison::Less => actual < expected,
        Comparison::LessOrEqual => actual <= expected,
        Comparison::Greater => actual > expected,
        Comparison::GreaterOrEqual => actual >= expected,
    }
}

fn config_error(key: &str, index: usize, kind: &str) -> CoreError {
    let mut message = LocalizedMessage::new(key);
    message
        .params
        .insert("condition_index".into(), json!(index));
    message.params.insert("condition_type".into(), json!(kind));
    message.into()
}
