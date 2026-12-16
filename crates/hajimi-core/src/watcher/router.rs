use crate::model::MonitorMode;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf, Prefix};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatchFolder {
    pub id: String,
    pub path: PathBuf,
    pub profile_id: String,
    pub mode: MonitorMode,
    #[serde(default = "recursive_by_default")]
    pub recursive: bool,
}

fn recursive_by_default() -> bool {
    false
}

#[derive(Debug, Clone)]
struct RouterEntry {
    folder: WatchFolder,
    normalized_components: Vec<String>,
}

/// Routes filesystem paths to the most specific matching `WatchFolder` using
/// normalized path components (preventing sibling prefix collisions such as
/// `C:\Inbox` vs `C:\Inbox-old`).
#[derive(Debug, Clone, Default)]
pub struct WatchRouter {
    entries: Vec<RouterEntry>,
}

impl WatchRouter {
    pub fn new(folders: Vec<WatchFolder>) -> Self {
        let mut entries: Vec<RouterEntry> = folders
            .into_iter()
            .map(|folder| {
                let normalized_components = normalize_components(&folder.path);
                RouterEntry {
                    folder,
                    normalized_components,
                }
            })
            .collect();

        // Most specific path (greatest component count) wins first.
        entries.sort_by(|a, b| {
            b.normalized_components
                .len()
                .cmp(&a.normalized_components.len())
        });

        Self { entries }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn folders(&self) -> impl Iterator<Item = &WatchFolder> {
        self.entries.iter().map(|entry| &entry.folder)
    }

    /// Returns the most specific `WatchFolder` that owns `path`, or `None` if
    /// `path` is outside all watched folders (or is a watch root itself, or lies
    /// below a more-specific non-recursive / `Paused` boundary).
    pub fn route(&self, path: &Path) -> Option<&WatchFolder> {
        let target = normalize_components(path);
        for entry in &self.entries {
            let root = &entry.normalized_components;
            if root.is_empty() || target.len() <= root.len() {
                continue;
            }
            if target[..root.len()] != root[..] {
                continue;
            }
            let depth = target.len() - root.len();
            if entry.folder.recursive || depth == 1 {
                return Some(&entry.folder);
            }
            // A more specific watch folder acts as a hard boundary; do not fall
            // through to an outer recursive Auto/Review parent folder.
            return None;
        }
        None
    }

    /// Returns `true` if `dir` is itself the root of another configured watch folder
    /// (such as a nested `Paused` child), preventing a parent recursive scan from
    /// descending across that boundary.
    pub(crate) fn is_nested_watch_root(&self, dir: &Path, owner_folder_id: &str) -> bool {
        let target = normalize_components(dir);
        self.entries.iter().any(|entry| {
            entry.folder.id != owner_folder_id
                && !entry.normalized_components.is_empty()
                && entry.normalized_components == target
        })
    }
}

/// Lexically normalizes a path into comparable component segments without
/// touching the filesystem. Normalizes separators, `.` / `..`, Windows
/// verbatim prefixes (`\\?\`), and applies case-folding on Windows.
pub fn normalize_components(path: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut prefix_len = 0usize;

    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                out.push(normalize_prefix(prefix.kind()));
                prefix_len = out.len();
            }
            Component::RootDir => {
                out.push("/".to_owned());
                prefix_len = out.len();
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if out.len() > prefix_len && out.last().is_some_and(|s| s != "..") {
                    out.pop();
                } else if prefix_len == 0 {
                    out.push("..".to_owned());
                }
            }
            Component::Normal(segment) => {
                out.push(normalize_segment(&segment.to_string_lossy()));
            }
        }
    }

    out
}

fn normalize_prefix(kind: Prefix<'_>) -> String {
    match kind {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
            format!("{}:", (drive as char).to_ascii_lowercase())
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            format!(
                "\\\\{}\\{}",
                normalize_segment(&server.to_string_lossy()),
                normalize_segment(&share.to_string_lossy())
            )
        }
        Prefix::DeviceNS(device) => {
            format!("\\\\.\\{}", normalize_segment(&device.to_string_lossy()))
        }
        Prefix::Verbatim(raw) => normalize_segment(&raw.to_string_lossy()),
    }
}

fn normalize_segment(segment: &str) -> String {
    if cfg!(windows) {
        segment.to_lowercase()
    } else {
        segment.to_owned()
    }
}
