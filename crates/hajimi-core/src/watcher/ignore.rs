use glob::{MatchOptions, Pattern};
use std::fs;
use std::path::Path;

pub const DROPITIGNORE_FILENAME: &str = ".dropitignore";

const BUILTIN_EXACT_NAMES: &[&str] = &[
    "thumbs.db",
    "ehthumbs.db",
    "desktop.ini",
    ".ds_store",
    DROPITIGNORE_FILENAME,
];

const BUILTIN_SUFFIXES: &[&str] = &[
    ".crdownload",
    ".part",
    ".tmp",
    ".temp",
    ".download",
    ".opdownload",
];

#[derive(Debug, Clone)]
struct IgnoreRule {
    pattern: Pattern,
    match_full_path: bool,
    dir_only: bool,
}

/// Filters out OS metadata, browser incomplete downloads, Office lock files,
/// and user-defined `.dropitignore` glob patterns.
#[derive(Debug, Clone, Default)]
pub struct IgnoreFilter {
    rules: Vec<IgnoreRule>,
}

impl IgnoreFilter {
    pub fn builtin_only() -> Self {
        Self { rules: Vec::new() }
    }

    pub fn checked(content: &str) -> std::io::Result<Self> {
        let content = content.trim_start_matches('\u{feff}');
        let filter = Self::from_dropitignore_str(content);
        if content.contains('\0')
            || filter.rules.len()
                != content
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.starts_with('#'))
                    .count()
        {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok(filter)
    }

    /// Parses `.dropitignore` content (glob syntax; blank lines and `#` comments ignored).
    pub fn from_dropitignore_str(content: &str) -> Self {
        let mut rules = Vec::new();
        for raw_line in content.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let normalized = trimmed.replace('\\', "/");
            let dir_only = normalized.ends_with('/');
            let cleaned = normalized.trim_matches('/');
            if cleaned.is_empty() {
                continue;
            }
            let match_full_path = cleaned.contains('/');
            if let Ok(pattern) = Pattern::new(cleaned) {
                rules.push(IgnoreRule {
                    pattern,
                    match_full_path,
                    dir_only,
                });
            }
        }
        Self { rules }
    }

    /// Loads `.dropitignore` from `dir` if present; falls back to built-in rules when absent.
    pub fn from_dir(dir: &Path) -> std::io::Result<Self> {
        let ignore_file = dir.join(DROPITIGNORE_FILENAME);
        match fs::read_to_string(&ignore_file) {
            Ok(content) => Ok(Self::from_dropitignore_str(&content)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::builtin_only()),
            Err(err) => Err(err),
        }
    }

    /// Returns `true` if `path` (relative to watch root or absolute) should be ignored.
    pub fn is_ignored(&self, path: &Path) -> bool {
        if is_builtin_ignored(path) {
            return true;
        }
        if self.rules.is_empty() {
            return false;
        }

        let options = MatchOptions {
            case_sensitive: !cfg!(windows),
            require_literal_separator: false,
            require_literal_leading_dot: false,
        };

        let normalized_path = path.to_string_lossy().replace('\\', "/");
        let segments: Vec<&str> = normalized_path
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();

        for rule in &self.rules {
            if rule.dir_only {
                let matched = if rule.match_full_path {
                    (1..=segments.len()).any(|len| {
                        let prefix = segments[..len].join("/");
                        rule.pattern.matches_with(&prefix, options)
                    })
                } else {
                    segments
                        .iter()
                        .any(|seg| rule.pattern.matches_with(seg, options))
                };
                if matched {
                    return true;
                }
                continue;
            }

            if rule.match_full_path {
                if rule.pattern.matches_with(&normalized_path, options) {
                    return true;
                }
            } else if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
                if rule.pattern.matches_with(file_name, options) {
                    return true;
                }
                // Also match any ancestor segment (e.g. `node_modules` ignoring `node_modules/a.js`).
                if segments
                    .iter()
                    .any(|seg| rule.pattern.matches_with(seg, options))
                {
                    return true;
                }
            }
        }

        false
    }
}

fn is_builtin_ignored(path: &Path) -> bool {
    let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = file_name.to_lowercase();

    if BUILTIN_EXACT_NAMES.contains(&lower.as_str()) {
        return true;
    }
    if BUILTIN_SUFFIXES
        .iter()
        .any(|suffix| lower.ends_with(suffix))
    {
        return true;
    }
    // Office temporary lock files (e.g. `~$Report.docx`, `~$Budget.xlsx`).
    if lower.starts_with("~$") {
        return true;
    }

    false
}
