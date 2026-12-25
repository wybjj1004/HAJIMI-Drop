//! 修改点(S7-02): 轻量内存暂存篮（Staging Basket），用于跨目录收集文件批次并统一送入单一 ExecutionPlan 预览。
//! 全程通过 `FsPlatform::inspect` 校验路径，绝不跟随重解析点/符号链接，严格限制容量上限以守住低内存预算。

use crate::fs_ops::{FsPlatform, NodeKind};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 暂存篮单次最多收集条目数（防误拖超大批次撑爆内存）。
pub const MAX_BASKET_ITEMS: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BasketItem {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BasketSnapshot {
    pub collecting: bool,
    pub items: Vec<BasketItem>,
    pub max_items: usize,
    pub last_add: Option<BasketAddReport>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BasketAddReport {
    pub added: usize,
    pub duplicates: usize,
    pub skipped: usize,
    pub truncated: bool,
}

fn without_trailing_separator(path: &str) -> &str {
    // Keep roots intact (in particular, C:\ must never turn into C:).
    if Path::new(path).file_name().is_some() {
        path.trim_end_matches(['\\', '/'])
    } else {
        path
    }
}

fn normalized_key(path: &str) -> String {
    without_trailing_separator(path)
        .replace('\\', "/")
        .to_lowercase()
}

#[derive(Debug, Default)]
pub struct StagingBasket {
    collecting: bool,
    items: Vec<BasketItem>,
    last_add: Option<BasketAddReport>,
}

impl StagingBasket {
    pub fn is_collecting(&self) -> bool {
        self.collecting
    }

    pub fn set_collecting(&mut self, collecting: bool) {
        self.collecting = collecting;
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 校验并加入一批本地路径：跳过非普通文件/目录、重解析点与重复项，达到上限自动截断。
    pub fn add_paths(&mut self, platform: &dyn FsPlatform, paths: &[PathBuf]) -> BasketAddReport {
        self.add_allowed_paths(platform, paths, |_| true)
    }

    /// Apply the host's protected-root policy before opening any entry.
    pub fn add_allowed_paths(
        &mut self,
        platform: &dyn FsPlatform,
        paths: &[PathBuf],
        allowed: impl Fn(&Path) -> bool,
    ) -> BasketAddReport {
        let mut report = BasketAddReport::default();
        for path in paths {
            if self.items.len() >= MAX_BASKET_ITEMS {
                report.truncated = true;
                break;
            }
            let Some(raw) = path
                .to_str()
                .filter(|s| !s.trim().is_empty() && allowed(path))
            else {
                report.skipped += 1;
                continue;
            };
            let path_str = without_trailing_separator(raw);
            let key = normalized_key(path_str);
            if self
                .items
                .iter()
                .any(|existing| normalized_key(&existing.path) == key)
            {
                report.duplicates += 1;
                continue;
            }
            let Ok(meta) = platform.inspect(Path::new(path_str)) else {
                report.skipped += 1;
                continue;
            };
            let is_dir = match meta.kind {
                NodeKind::File if raw == path_str => false,
                NodeKind::Directory => true,
                NodeKind::File | NodeKind::Unsupported => {
                    report.skipped += 1;
                    continue;
                }
            };
            self.items.push(BasketItem {
                path: path_str.to_owned(),
                is_dir,
                size: if is_dir { 0 } else { meta.size },
            });
            report.added += 1;
        }
        self.last_add = Some(report.clone());
        report
    }

    pub fn remove_path(&mut self, target: &str) -> bool {
        let key = normalized_key(target);
        let before = self.items.len();
        self.items.retain(|item| normalized_key(&item.path) != key);
        self.last_add = None;
        self.items.len() != before
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.last_add = None;
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.items.iter().map(|i| PathBuf::from(&i.path)).collect()
    }

    pub fn snapshot(&self) -> BasketSnapshot {
        BasketSnapshot {
            collecting: self.collecting,
            items: self.items.clone(),
            max_items: MAX_BASKET_ITEMS,
            last_add: self.last_add.clone(),
        }
    }
}
