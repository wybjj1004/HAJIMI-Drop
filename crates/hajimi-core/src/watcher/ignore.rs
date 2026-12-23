use crate::matcher::GlobPattern;
use std::borrow::Cow;
use std::fs::File;
use std::io::Read;
use std::path::Path;

pub const DROPITIGNORE_FILENAME: &str = ".dropitignore";
const MAX_IGNORE_FILE_BYTES: u64 = 64 * 1024;
const MAX_IGNORE_RULES: usize = 1024;
const MAX_IGNORE_PATTERN_BYTES: usize = 512;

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
    pattern: GlobPattern,
    match_full_path: bool,
    dir_only: bool,
}

// 修改点(Step 5): 区分系统临时内置忽略（不写历史防刷屏）与用户 .dropitignore 忽略（写入观测历史）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoreReason {
    Builtin,
    DropitIgnore,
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
        Self::parse_lines(content, true, true)
    }

    /// Parses `.dropitignore` content (glob syntax; blank lines and `#` comments ignored).
    pub fn from_dropitignore_str(content: &str) -> Self {
        match Self::parse_lines(content, false, false) {
            Ok(filter) => filter,
            Err(_) => Self::builtin_only(),
        }
    }

    fn parse_lines(content: &str, strict: bool, enforce_limits: bool) -> std::io::Result<Self> {
        if (strict || enforce_limits) && content.len() as u64 > MAX_IGNORE_FILE_BYTES {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        if strict && content.contains('\0') {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let content = content.trim_start_matches('\u{feff}');
        let mut rules = Vec::new();
        let mut consumed = 0usize;
        for raw_line in content.lines() {
            consumed = consumed.saturating_add(raw_line.len() + 1);
            if !enforce_limits && consumed as u64 > MAX_IGNORE_FILE_BYTES {
                break;
            }
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.len() > MAX_IGNORE_PATTERN_BYTES {
                if strict || enforce_limits {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                continue;
            }
            if rules.len() >= MAX_IGNORE_RULES {
                if strict || enforce_limits {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                break;
            }
            let normalized = trimmed.replace('\\', "/");
            let dir_only = normalized.ends_with('/');
            let cleaned = normalized.trim_matches('/');
            if cleaned.is_empty() {
                if strict {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                continue;
            }
            let match_full_path = cleaned.contains('/');
            match GlobPattern::compile(&fold_ignore(cleaned), false) {
                Ok(pattern) => rules.push(IgnoreRule {
                    pattern,
                    match_full_path,
                    dir_only,
                }),
                Err(()) if strict => return Err(std::io::ErrorKind::InvalidData.into()),
                Err(()) => {}
            }
        }
        Ok(Self { rules })
    }

    /// Loads `.dropitignore` from `dir` if present; falls back to built-in rules when absent.
    /// Rejects symlinks, non-regular files, and files exceeding 64 KiB.
    pub fn from_dir(dir: &Path) -> std::io::Result<Self> {
        let ignore_file = dir.join(DROPITIGNORE_FILENAME);
        let link_meta = match std::fs::symlink_metadata(&ignore_file) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::builtin_only());
            }
            Err(err) => return Err(err),
        };
        if link_meta.file_type().is_symlink()
            || !link_meta.is_file()
            || link_meta.len() > MAX_IGNORE_FILE_BYTES
        {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let file = File::open(&ignore_file)?;
        if file.metadata()?.len() > MAX_IGNORE_FILE_BYTES {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Self::read_bounded_ignore(file)
    }

    /// Loads `.dropitignore` from `dir` through `FsPlatform` (preserving
    /// `FILE_FLAG_OPEN_REPARSE_POINT`, no cloud placeholder hydration, and byte caps).
    pub fn from_dir_with_platform(
        dir: &Path,
        platform: &dyn crate::fs_ops::FsPlatform,
    ) -> std::io::Result<Self> {
        let ignore_file = dir.join(DROPITIGNORE_FILENAME);
        let meta = match platform.inspect(&ignore_file) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::builtin_only());
            }
            Err(err) => return Err(err),
        };
        if meta.kind != crate::fs_ops::NodeKind::File || meta.size > MAX_IGNORE_FILE_BYTES {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let file = platform.open_read(&ignore_file, &meta)?;
        Self::read_bounded_ignore(file)
    }

    fn read_bounded_ignore(reader: impl Read) -> std::io::Result<Self> {
        let mut bytes = Vec::new();
        reader
            .take(MAX_IGNORE_FILE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_IGNORE_FILE_BYTES {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let content = String::from_utf8(bytes)
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
        Self::parse_lines(&content, false, true)
    }

    /// Returns `true` if `path` (relative to watch root or absolute) should be ignored as a file.
    pub fn is_ignored(&self, path: &Path) -> bool {
        self.ignore_reason(path).is_some()
    }

    /// Returns `true` if directory `path` (relative to watch root or absolute) should be ignored.
    // 修改点(P1 .dropitignore 仅目录规则): 提供显式目录判定入口，配合 dir_only 规则避免误伤同名普通文件。
    pub fn is_ignored_dir(&self, path: &Path) -> bool {
        self.ignore_reason_for(path, true).is_some()
    }

    /// Returns the specific ignore reason (`Builtin` temp/system file vs `.dropitignore` user rule).
    pub fn ignore_reason(&self, path: &Path) -> Option<IgnoreReason> {
        self.ignore_reason_for(path, false)
    }

    /// Returns the specific ignore reason while honoring trailing-`/` directory-only rules.
    pub fn ignore_reason_for(&self, path: &Path, is_dir: bool) -> Option<IgnoreReason> {
        if is_builtin_ignored(path) {
            return Some(IgnoreReason::Builtin);
        }
        if self.rules.is_empty() {
            return None;
        }

        let normalized_raw = path.to_string_lossy().replace('\\', "/");
        let normalized_path = fold_ignore(&normalized_raw);
        let segments: Vec<&str> = normalized_path
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        // 修改点(P1 .dropitignore 仅目录规则): 普通文件自身的末尾段不是目录，仅允许其祖先段参与 dir_only 规则匹配。
        let dir_segments: &[&str] = if is_dir {
            &segments[..]
        } else if segments.len() > 1 {
            &segments[..segments.len() - 1]
        } else {
            &[]
        };

        for rule in &self.rules {
            if rule.dir_only {
                let matched = if rule.match_full_path {
                    (1..=dir_segments.len()).any(|len| {
                        let prefix = dir_segments[..len].join("/");
                        rule.pattern.is_match(&prefix)
                    })
                } else {
                    dir_segments.iter().any(|seg| rule.pattern.is_match(seg))
                };
                if matched {
                    return Some(IgnoreReason::DropitIgnore);
                }
                continue;
            }

            if rule.match_full_path {
                if rule.pattern.is_match(&normalized_path) {
                    return Some(IgnoreReason::DropitIgnore);
                }
            } else if let Some(file_name) = path.file_name().and_then(|n| n.to_str()) {
                let folded_name = fold_ignore(file_name);
                if rule.pattern.is_match(&folded_name) {
                    return Some(IgnoreReason::DropitIgnore);
                }
                // Also match any ancestor segment (e.g. `node_modules` ignoring `node_modules/a.js`).
                if segments.iter().any(|seg| rule.pattern.is_match(seg)) {
                    return Some(IgnoreReason::DropitIgnore);
                }
            }
        }

        None
    }
}

fn fold_ignore(value: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        Cow::Owned(value.to_lowercase())
    } else {
        Cow::Borrowed(value)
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
