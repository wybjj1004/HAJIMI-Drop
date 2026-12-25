//! 修改点(S7-01): 精确去重扫描器与安全回收站清理计划构造器。
//! 全程通过 `FsPlatform` 权威接口访问文件系统，拒绝重解析点/符号链接/硬链接自重复，
//! 清理统一走 `ActionSpec::Delete { permanent: false }` 经 `Planner::build_verified` 生成确定性计划。

use crate::{
    fs_ops::{BoundFile, Checkpoint, FsPlatform, NodeKind, NodeMetadata, OperationControl},
    planner::{ExecutionPlan, PlanInput, PlanSource, Planner, SourceSnapshot},
    ActionSpec, CoreError, FilterMode, LocalizedMessage, OnError, Profile, Rule, TargetKind,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// 单次去重扫描最大处理文件数上限（防止超深/超大目录树耗尽内存）。
pub const MAX_DEDUP_SCAN_FILES: usize = 50_000;
/// 递归遍历最大目录深度。
pub const MAX_DEDUP_DEPTH: usize = 64;
/// 阶段 2 首尾抽样读取字节数（4 KiB 头 + 4 KiB 尾）。
const SAMPLE_BYTES: usize = 4096;
/// 阶段 3 全量 SHA-256 流式分块大小（64 KiB）。
const STREAM_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DedupScanOptions {
    pub recursive: bool,
    pub min_bytes: u64,
    pub max_files: usize,
}

impl Default for DedupScanOptions {
    fn default() -> Self {
        Self {
            recursive: true,
            min_bytes: 1,
            max_files: MAX_DEDUP_SCAN_FILES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupFile {
    pub path: String,
    pub size: u64,
    pub modified_ms: i64,
    pub recommended_keep: bool,
    #[serde(skip)]
    scanned: NodeMetadata,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupGroup {
    pub sha256: String,
    pub size: u64,
    pub reclaimable_bytes: u64,
    pub files: Vec<DedupFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DedupReport {
    pub scanned_files: usize,
    pub skipped_entries: usize,
    pub truncated: bool,
    pub total_duplicate_files: usize,
    pub total_reclaimable_bytes: u64,
    pub groups: Vec<DedupGroup>,
}

struct CandidateFile {
    path: PathBuf,
    display_path: String,
    meta: NodeMetadata,
}

fn system_time_to_ms(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => -i64::try_from(e.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

fn system_time_to_nanos(time: SystemTime) -> i128 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(d) => i128::try_from(d.as_nanos()).unwrap_or(i128::MAX),
        Err(e) => -i128::try_from(e.duration().as_nanos()).unwrap_or(i128::MAX),
    }
}

fn format_sha256_hex(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn check_cancelled(control: &mut dyn OperationControl, path: &Path) -> Result<(), CoreError> {
    control
        .checkpoint(Checkpoint::ManifestChunk, path, path)
        .map_err(|_| CoreError::from(LocalizedMessage::new("dedup.cancelled")))
}

fn hash_head_tail(
    platform: &dyn FsPlatform,
    candidate: &CandidateFile,
) -> Result<[u8; 32], std::io::Error> {
    let mut file = platform.open_read(&candidate.path, &candidate.meta)?;
    let mut hasher = Sha256::new();
    let mut head = [0u8; SAMPLE_BYTES];
    file.read_exact(&mut head)?;
    hasher.update(head);

    let tail_offset = candidate.meta.size.saturating_sub(SAMPLE_BYTES as u64);
    file.seek(SeekFrom::Start(tail_offset))?;
    let mut tail = [0u8; SAMPLE_BYTES];
    file.read_exact(&mut tail)?;
    hasher.update(tail);

    Ok(hasher.finalize().into())
}

fn hash_full(
    platform: &dyn FsPlatform,
    candidate: &CandidateFile,
    control: &mut dyn OperationControl,
) -> Result<Result<[u8; 32], std::io::Error>, CoreError> {
    let mut file = match platform.open_read(&candidate.path, &candidate.meta) {
        Ok(f) => f,
        Err(err) => return Ok(Err(err)),
    };
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
    let mut total: u64 = 0;
    loop {
        check_cancelled(control, &candidate.path)?;
        let n = match file.read(&mut buf) {
            Ok(n) => n,
            Err(err) => return Ok(Err(err)),
        };
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        hasher.update(&buf[..n]);
    }
    if total != candidate.meta.size {
        return Ok(Err(std::io::Error::other(
            "source size drifted during hash",
        )));
    }
    Ok(Ok(hasher.finalize().into()))
}

/// 精确扫描一个或多个本地目录中的完全一致重复文件：
/// 1) 经 `FsPlatform` 收集普通文件（自动跳过重解析点、符号链接、云占位符与硬链接同体）；
/// 2) 按文件大小分桶；
/// 3) 大于 8 KiB 的候选先做首尾 4 KiB + 4 KiB 抽样哈希剪枝；
/// 4) 碰撞候选执行全量流式 SHA-256 精确核对。
pub fn scan_duplicates(
    platform: &dyn FsPlatform,
    roots: &[PathBuf],
    options: &DedupScanOptions,
    control: &mut dyn OperationControl,
) -> Result<DedupReport, CoreError> {
    if roots.is_empty() {
        return Err(LocalizedMessage::new("dedup.roots_required").into());
    }
    let max_files = options.max_files.clamp(1, MAX_DEDUP_SCAN_FILES);
    let mut seen_dirs: HashSet<Vec<u8>> = HashSet::new();
    let mut seen_files: HashSet<Vec<u8>> = HashSet::new();
    let mut queue: Vec<(PathBuf, usize)> = Vec::new();

    for root in roots {
        let meta = platform
            .inspect(root)
            .map_err(|_| CoreError::from(LocalizedMessage::new("dedup.invalid_root")))?;
        if meta.kind != NodeKind::Directory {
            return Err(LocalizedMessage::new("dedup.invalid_root").into());
        }
        if seen_dirs.insert(meta.identity) {
            queue.push((root.clone(), 0));
        }
    }

    let mut size_buckets: BTreeMap<u64, Vec<CandidateFile>> = BTreeMap::new();
    let mut scanned_files: usize = 0;
    let mut skipped_entries: usize = 0;
    let mut truncated = false;

    while let Some((dir, depth)) = queue.pop() {
        check_cancelled(control, &dir)?;
        let mut children = match platform.children(&dir) {
            Ok(children) => children,
            Err(_) => {
                skipped_entries = skipped_entries.saturating_add(1);
                continue;
            }
        };
        children.sort();
        for child in children {
            check_cancelled(control, &child)?;
            let meta = match platform.inspect(&child) {
                Ok(meta) => meta,
                Err(_) => {
                    skipped_entries = skipped_entries.saturating_add(1);
                    continue;
                }
            };
            match meta.kind {
                NodeKind::Directory => {
                    if options.recursive && depth < MAX_DEDUP_DEPTH {
                        if seen_dirs.insert(meta.identity) {
                            queue.push((child, depth + 1));
                        }
                    } else if options.recursive {
                        skipped_entries = skipped_entries.saturating_add(1);
                    }
                }
                NodeKind::File => {
                    if meta.size < options.min_bytes {
                        continue;
                    }
                    // 同一物理文件（硬链接或重叠扫描根）只记录一次，绝不当作可删除副本
                    if !seen_files.insert(meta.identity.clone()) {
                        continue;
                    }
                    let Some(display_path) = child.to_str().map(str::to_owned) else {
                        skipped_entries = skipped_entries.saturating_add(1);
                        continue;
                    };
                    if scanned_files >= max_files {
                        truncated = true;
                        break;
                    }
                    scanned_files += 1;
                    size_buckets
                        .entry(meta.size)
                        .or_default()
                        .push(CandidateFile {
                            path: child,
                            display_path,
                            meta,
                        });
                }
                NodeKind::Unsupported => {
                    skipped_entries = skipped_entries.saturating_add(1);
                }
            }
        }
        if truncated {
            break;
        }
    }

    let mut groups: Vec<DedupGroup> = Vec::new();
    for (size, candidates) in size_buckets {
        if candidates.len() < 2 {
            continue;
        }
        // 阶段 2：大于 8 KiB 的文件先做首尾抽样哈希快速剪枝
        let stage2_buckets: Vec<Vec<CandidateFile>> = if size > (SAMPLE_BYTES * 2) as u64 {
            let mut by_sample: BTreeMap<[u8; 32], Vec<CandidateFile>> = BTreeMap::new();
            for candidate in candidates {
                check_cancelled(control, &candidate.path)?;
                match hash_head_tail(platform, &candidate) {
                    Ok(digest) => by_sample.entry(digest).or_default().push(candidate),
                    Err(_) => skipped_entries = skipped_entries.saturating_add(1),
                }
            }
            by_sample
                .into_values()
                .filter(|bucket| bucket.len() >= 2)
                .collect()
        } else {
            vec![candidates]
        };

        // 阶段 3：全量流式 SHA-256 精确核验
        for bucket in stage2_buckets {
            let mut by_full: BTreeMap<[u8; 32], Vec<CandidateFile>> = BTreeMap::new();
            for candidate in bucket {
                match hash_full(platform, &candidate, control)? {
                    Ok(digest) => by_full.entry(digest).or_default().push(candidate),
                    Err(_) => skipped_entries = skipped_entries.saturating_add(1),
                }
            }
            for (digest, mut dupes) in by_full {
                if dupes.len() < 2 {
                    continue;
                }
                dupes.sort_by(|a, b| {
                    a.meta
                        .modified
                        .cmp(&b.meta.modified)
                        .then_with(|| a.display_path.cmp(&b.display_path))
                });
                let files: Vec<DedupFile> = dupes
                    .into_iter()
                    .enumerate()
                    .map(|(index, item)| DedupFile {
                        path: item.display_path,
                        size: item.meta.size,
                        modified_ms: system_time_to_ms(item.meta.modified),
                        recommended_keep: index == 0,
                        scanned: item.meta,
                    })
                    .collect();
                let extra_count = files.len().saturating_sub(1) as u64;
                let reclaimable_bytes = size.saturating_mul(extra_count);
                groups.push(DedupGroup {
                    sha256: format_sha256_hex(&digest),
                    size,
                    reclaimable_bytes,
                    files,
                });
            }
        }
    }

    groups.sort_by(|a, b| {
        b.reclaimable_bytes
            .cmp(&a.reclaimable_bytes)
            .then_with(|| b.size.cmp(&a.size))
            .then_with(|| a.sha256.cmp(&b.sha256))
    });

    let total_duplicate_files = groups.iter().map(|g| g.files.len().saturating_sub(1)).sum();
    let total_reclaimable_bytes = groups
        .iter()
        .fold(0u64, |acc, g| acc.saturating_add(g.reclaimable_bytes));

    Ok(DedupReport {
        scanned_files,
        skipped_entries,
        truncated,
        total_duplicate_files,
        total_reclaimable_bytes,
        groups,
    })
}

/// WindowsFs read handles deny writes and deletion. Keep them alive throughout execution.
pub struct DedupTrashPlan {
    plan: ExecutionPlan,
    _keepers: Vec<BoundFile>,
}

impl DedupTrashPlan {
    pub fn plan(&self) -> &ExecutionPlan {
        &self.plan
    }
}

fn stale() -> CoreError {
    LocalizedMessage::new("dedup.scan_stale").into()
}

/// Only paths from the host's original scan are eligible. Revalidate every touched group
/// before any side effects; the planner seals the selected files for the executor.
pub fn build_dedup_trash_plan(
    platform: &dyn FsPlatform,
    report: &DedupReport,
    selected_paths: &[PathBuf],
) -> Result<DedupTrashPlan, CoreError> {
    if selected_paths.is_empty() {
        return Err(LocalizedMessage::new("dedup.selection_empty").into());
    }
    let selected: HashSet<_> = selected_paths.iter().map(|p| p.as_os_str()).collect();
    let mut sources = Vec::with_capacity(selected.len());
    let mut expected = BTreeMap::new();
    let mut keepers = Vec::new();
    for group in &report.groups {
        let chosen = |file: &DedupFile| selected.contains(Path::new(&file.path).as_os_str());
        if !group.files.iter().any(chosen) {
            continue;
        }
        if group.files.iter().all(chosen) {
            return Err(LocalizedMessage::new("dedup.last_keep_protected").into());
        }
        for keeper in group.files.iter().filter(|f| !chosen(f)) {
            let mut handle = platform
                .open_read(Path::new(&keeper.path), &keeper.scanned)
                .map_err(|_| stale())?;
            let mut hash = Sha256::new();
            if std::io::copy(&mut handle, &mut hash).map_err(|_| stale())? != group.size
                || format_sha256_hex(&hash.finalize().into()) != group.sha256
            {
                return Err(stale());
            }
            keepers.push(handle);
        }
        for file in group.files.iter().filter(|f| chosen(f)) {
            let meta = &file.scanned;
            let path = file.path.replace('\\', "/");
            if platform.inspect(Path::new(&path)).map_err(|_| stale())? != *meta {
                return Err(stale());
            }
            expected.insert(path.clone(), meta);
            let mut source = PlanSource {
                snapshot: SourceSnapshot {
                    path,
                    size: meta.size,
                    mtime_nanos: system_time_to_nanos(meta.modified),
                    is_dir: false,
                },
                hidden: meta.hidden,
                ..PlanSource::default()
            };
            source.content.sha256 = Some(group.sha256.clone());
            sources.push(source);
        }
    }
    if expected.len() != selected.len() {
        return Err(LocalizedMessage::new("dedup.invalid_target").into());
    }

    let mut profile = Profile::new("_dedup_trash", "Duplicate Cleaner");
    profile.rules.push(Rule {
        id: "dedup-trash".to_owned(),
        name: "Move duplicate files to Recycle Bin".to_owned(),
        enabled: true,
        target_kind: TargetKind::File,
        filter_mode: FilterMode::All,
        conditions: Vec::new(),
        actions: vec![ActionSpec::Delete {
            permanent: false,
            on_error: OnError::Skip,
        }],
        continue_matching: false,
    });

    let input = PlanInput {
        profile,
        sources,
        existing: Vec::new(),
    };
    let plan = Planner::build_verified(&input, platform).map_err(|_| stale())?;
    let frozen = plan.frozen.as_ref().ok_or_else(stale)?;
    for (chain, manifest) in plan.chains.iter().zip(&frozen.sources) {
        let scanned = expected.remove(&chain.source.path).ok_or_else(stale)?;
        if manifest.entries.get(Path::new("")).map(|e| &e.metadata) != Some(scanned) {
            return Err(stale());
        }
    }
    if !expected.is_empty() {
        return Err(stale());
    }
    Ok(DedupTrashPlan {
        plan,
        _keepers: keepers,
    })
}
