// 修改点(S7-01): 精确去重清理器 IPC 封装与“每组至少保留 1 份原件”安全勾选逻辑
import { invoke } from "@tauri-apps/api/core";

export type DedupFile = {
  path: string;
  size: number;
  modified_ms: number;
  recommended_keep: boolean;
};

export type DedupGroup = {
  sha256: string;
  size: number;
  reclaimable_bytes: number;
  files: DedupFile[];
};

export type DedupReport = {
  scan_id: string;
  scanned_files: number;
  skipped_entries: number;
  truncated: boolean;
  total_duplicate_files: number;
  total_reclaimable_bytes: number;
  groups: DedupGroup[];
};

export type DedupTrashSummary = {
  run_id: number;
  trashed: number;
  failed: number;
  skipped: number;
  reclaimed_bytes: number;
};

export const dedupApi = {
  scan: (roots: string[], recursive: boolean, minBytes: number) =>
    invoke<DedupReport>("scan_duplicates", { roots, recursive, minBytes }),
  cancelScan: () => invoke<void>("cancel_dedup_scan"),
  trash: (scanId: string, paths: string[]) => invoke<DedupTrashSummary>("trash_duplicates", { scanId, paths }),
};

/** 为扫描报告生成默认勾选集合：每组保留推荐原件，勾选其余重复副本。 */
export function createDefaultDedupSelection(report: DedupReport): Set<string> {
  const selected = new Set<string>();
  for (const group of report.groups) {
    let keptOne = false;
    for (const file of group.files) {
      if (!keptOne && file.recommended_keep) {
        keptOne = true;
        continue;
      }
      if (!keptOne) {
        keptOne = true;
        continue;
      }
      selected.add(file.path);
    }
  }
  return selected;
}

/** 校验勾选/取消勾选操作：绝不允许某一组内所有文件同时被勾选（强制至少保留 1 份）。 */
export function toggleDedupSelection(
  report: DedupReport,
  current: Set<string>,
  targetPath: string,
): { next: Set<string>; blockedLastKeep: boolean } {
  const next = new Set(current);
  if (next.has(targetPath)) {
    next.delete(targetPath);
    return { next, blockedLastKeep: false };
  }
  const group = report.groups.find((g) => g.files.some((f) => f.path === targetPath));
  if (!group) return { next, blockedLastKeep: false };
  const remainingUnchecked = group.files.filter((f) => f.path !== targetPath && !next.has(f.path)).length;
  if (remainingUnchecked < 1) {
    return { next: current, blockedLastKeep: true };
  }
  next.add(targetPath);
  return { next, blockedLastKeep: false };
}

/** 统计已选副本数量、预计释放空间及按组顺序排列的路径列表。 */
export function summarizeDedupSelection(report: DedupReport, selected: Set<string>): {
  count: number;
  bytes: number;
  paths: string[];
} {
  let count = 0;
  let bytes = 0;
  const paths: string[] = [];
  for (const group of report.groups) {
    // 兜底防御：任何情况下都禁止把整组全部文件提交清理
    const groupSelected = group.files.filter((f) => selected.has(f.path));
    if (groupSelected.length >= group.files.length) continue;
    for (const file of groupSelected) {
      count += 1;
      bytes += file.size;
      paths.push(file.path);
    }
  }
  return { count, bytes, paths };
}
