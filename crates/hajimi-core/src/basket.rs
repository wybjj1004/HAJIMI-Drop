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
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BasketAddReport {
    pub added: usize,
    pub duplicates: usize,
    pub skipped: usize,
    pub truncated: bool,
}

fn normalized_key(path: &str) -> String {
    path.replace('\\', "/").to_lowercase()
}

#[derive(Debug, Default)]
pub struct StagingBasket {
    collecting: bool,
    items: Vec<BasketItem>,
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
        let mut report = BasketAddReport::default();
        for path in paths {
            if self.items.len() >= MAX_BASKET_ITEMS {
                report.truncated = true;
                break;
            }
            let Some(path_str) = path.to_str().map(str::trim).filter(|s| !s.is_empty()) else {
                report.skipped += 1;
                continue;
            };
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
                NodeKind::File => false,
                NodeKind::Directory => true,
                NodeKind::Unsupported => {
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
        report
    }

    pub fn remove_path(&mut self, target: &str) -> bool {
        let key = normalized_key(target.trim());
        let before = self.items.len();
        self.items.retain(|item| normalized_key(&item.path) != key);
        self.items.len() != before
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.items.iter().map(|i| PathBuf::from(&i.path)).collect()
    }

    pub fn snapshot(&self) -> BasketSnapshot {
        BasketSnapshot {
            collecting: self.collecting,
            items: self.items.clone(),
            max_items: MAX_BASKET_ITEMS,
        }
    }
}
