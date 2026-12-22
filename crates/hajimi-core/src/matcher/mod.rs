//! Candidate matching. BasicMatcher is pure; MetadataMatcher opts into lazy, read-only IO.
//! See LazyFileContext for byte limits and file-consistency boundaries.
//!
//! Paths are lexical UTF-8: both `/` and `\` are separators on every host. Only
//! separators are normalized; no canonicalization, dot resolution, duplicate-slash
//! collapse or filesystem case rules. Name conditions use the final component after
//! trimming trailing separators; PathGlob sees the complete normalized path, including
//! trailing separators. A Directory candidate is matched by its own name/metadata.
//!
//! Globs match the whole name/path using `*`, `?`, `[...]`, `[!...]` and component-only
//! `**`. Ordinary wildcards cannot cross separators; `**` can. Braces are literal,
//! backslash is not an escape, and dot names are not excluded. To match a literal
//! metacharacter use a character class (e.g. `[*]`). Empty glob matches empty text.
//! Case-insensitive glob/extension matching lowercases both sides using Unicode
//! `to_lowercase` before matching, without locale, normalization or full casefolding;
//! wildcard characters/ranges apply to the resulting scalars (lowercasing can expand).
//!
//! Regex uses Unicode search semantics, not implicit full-match anchors. The
//! case_sensitive field sets the initial Unicode simple-fold flag; explicit inline
//! regex flags can override it. Neither regex nor glob syntax is translated to the
//! other. Invalid syntax and regex resource-limit failures are structured errors.
//!
//! Extension is text after the last dot unless that dot is the first character.
//! README, `.gitignore`, and `name.` have an empty extension; `.config.json` has `json`.
//! Each configured value loses at most one leading dot; an empty values list never
//! matches. Values are literal extensions, not glob patterns, and are not trimmed.

mod basic;
mod evaluator;
mod extractors;
mod metadata;

pub use basic::BasicMatcher;
pub(crate) use basic::{BasicCondition, GlobPattern};
pub use evaluator::{Evaluation, Evaluator, RuleMatch};
pub use extractors::{
    MetadataExtractor, Mp3Id3Extractor, OfficeTextExtractor, PdfTextExtractor,
    MAX_EXTRACTED_TEXT_BYTES,
};
pub use metadata::{FileObservations, LazyFileContext, MetadataMatcher};

// Keep unknown metadata unknown through negation, including mixed basic/content rules.
fn combine(mode: crate::FilterMode, values: impl Iterator<Item = Option<bool>>) -> bool {
    use crate::FilterMode;
    let mut unknown = false;
    for value in values {
        match value {
            None => unknown = true,
            Some(false) if mode == FilterMode::All => return false,
            Some(true) if mode != FilterMode::All => return mode == FilterMode::Any,
            _ => {}
        }
    }
    !unknown && mode != FilterMode::Any
}

/// Caller-supplied UTF-8 lexical path and metadata for exactly one file or directory.
/// Times are signed Unix seconds (no local-time conversion). None means unavailable,
/// never false or zero. Size is the supplied byte count, also for directories; no sum
/// of children is inferred. Hidden is supplied, never derived from a dot name.
/// Paths ending only in separators (or empty paths) have an empty leaf name.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    pub path: &'a str,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub created: Option<i64>,
    pub modified: Option<i64>,
    pub accessed: Option<i64>,
    pub read_only: Option<bool>,
    pub hidden: Option<bool>,
}
