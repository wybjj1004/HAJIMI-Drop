// 修改点(S7-01): 精确去重清理器视图（严格 CSP：纯 DOM 构造，默认保护每组至少 1 份原件，清理走二次确认 + 回收站）
import type { LocalizedMessage } from "../api";
import {
  createDefaultDedupSelection,
  dedupApi,
  summarizeDedupSelection,
  toggleDedupSelection,
  type DedupReport,
  type DedupTrashSummary,
} from "../api/dedup";
import { pickFolder } from "../api/dialogs";
import { type Locale, translator } from "../i18n";
import { badge, banner, button, group, node, pathLabel } from "./panel";
import { formatByteSize, formatLocalTimestamp, formatLocalizedMessage } from "./viewFormat";

let activeLocale: Locale | undefined;
let onOpenHistory: ((run?: number) => void) | undefined;
let roots: string[] = [];
let recursive = true;
let minBytes = 1;
let scanning = false;
let trashing = false;
let confirmTrash = false;
let report: DedupReport | null = null;
let selected = new Set<string>();
let notice: { tone: "ok" | "caution" | "error" | "accent"; text: string; runId?: number } | null = null;
let scanSeq = 0;

function formatError(error: unknown, fallbackKey: string): string {
  if (!activeLocale) return fallbackKey;
  if (error && typeof error === "object" && "key" in error) {
    return formatLocalizedMessage(activeLocale, error as LocalizedMessage);
  }
  return translator(activeLocale)(fallbackKey);
}

async function addFolder() {
  if (scanning || trashing) return;
  try {
    const picked = await pickFolder(roots[roots.length - 1] ?? null);
    if (!picked) return;
    const normalized = picked.trim();
    if (normalized && !roots.some((r) => r.toLowerCase() === normalized.toLowerCase())) {
      roots = [...roots, normalized];
      notice = null;
      render();
    }
  } catch (error) {
    notice = { tone: "error", text: formatError(error, "settings.dialog_unavailable") };
    render();
  }
}

async function runScan() {
  if (scanning || trashing || !activeLocale) return;
  const t = translator(activeLocale);
  if (roots.length === 0) {
    notice = { tone: "caution", text: t("dedup.roots_required") };
    render();
    return;
  }
  const seq = ++scanSeq;
  scanning = true;
  confirmTrash = false;
  notice = null;
  render();
  try {
    const result = await dedupApi.scan(roots, recursive, minBytes);
    if (seq !== scanSeq) return;
    report = result;
    selected = createDefaultDedupSelection(result);
  } catch (error) {
    if (seq !== scanSeq) return;
    notice = { tone: "error", text: formatError(error, "dedup.scan_failed") };
  } finally {
    if (seq === scanSeq) {
      scanning = false;
      render();
    }
  }
}

async function runTrash() {
  if (!report || scanning || trashing || !activeLocale) return;
  const t = translator(activeLocale);
  const summary = summarizeDedupSelection(report, selected);
  if (summary.paths.length === 0) {
    notice = { tone: "caution", text: t("dedup.selection_empty") };
    confirmTrash = false;
    render();
    return;
  }
  trashing = true;
  confirmTrash = false;
  notice = null;
  render();
  try {
    const outcome: DedupTrashSummary = await dedupApi.trash(summary.paths);
    const sizeText = formatByteSize(outcome.reclaimed_bytes);
    if (outcome.failed === 0 && outcome.skipped === 0) {
      notice = {
        tone: "ok",
        text: t("dedup.trash_done", { trashed: outcome.trashed, size: sizeText }),
        runId: outcome.run_id,
      };
    } else {
      notice = {
        tone: "caution",
        text: t("dedup.trash_partial", {
          trashed: outcome.trashed,
          skipped: outcome.skipped,
          failed: outcome.failed,
          size: sizeText,
        }),
        runId: outcome.run_id,
      };
    }
    // 清理后从当前结果中移除已提交的副本并清空过期勾选，引导用户按需重新扫描
    const removedSet = new Set(summary.paths);
    const remainingGroups = report.groups
      .map((g) => {
        const files = g.files.filter((f) => !removedSet.has(f.path));
        return {
          ...g,
          files,
          reclaimable_bytes: g.size * Math.max(0, files.length - 1),
        };
      })
      .filter((g) => g.files.length >= 2);
    report = {
      ...report,
      groups: remainingGroups,
      total_duplicate_files: remainingGroups.reduce((acc, g) => acc + g.files.length - 1, 0),
      total_reclaimable_bytes: remainingGroups.reduce((acc, g) => acc + g.reclaimable_bytes, 0),
    };
    selected = createDefaultDedupSelection(report);
  } catch (error) {
    notice = { tone: "error", text: formatError(error, "dedup.invalid_target") };
  } finally {
    trashing = false;
    render();
  }
}

function render() {
  const host = document.getElementById("dedup");
  if (!host || !activeLocale) return;
  const t = translator(activeLocale);
  host.replaceChildren();

  const intro = node("p", t("dedup.subtitle"), "field-hint");

  // 顶部控制卡片：目录列表、选项与扫描按钮
  const controlsCard = node("div", "", "op-card");
  const addBtn = button(t("dedup.add_folder"), () => void addFolder(), false);
  addBtn.disabled = scanning || trashing;
  const clearBtn = button(t("dedup.clear_folders"), () => {
    roots = [];
    report = null;
    selected = new Set();
    confirmTrash = false;
    notice = null;
    render();
  }, false);
  clearBtn.disabled = scanning || trashing || roots.length === 0;

  const recLabel = node("label", "", "check-inline");
  const recInput = document.createElement("input");
  recInput.type = "checkbox";
  recInput.checked = recursive;
  recInput.disabled = scanning || trashing;
  recInput.onchange = () => {
    recursive = recInput.checked;
  };
  recLabel.append(recInput, node("span", t("dedup.recursive")));

  const minSelect = document.createElement("select");
  minSelect.disabled = scanning || trashing;
  minSelect.setAttribute("aria-label", t("dedup.min_size"));
  for (const [val, key] of [
    [1, "dedup.min_size_1b"],
    [1024, "dedup.min_size_1k"],
    [1024 * 1024, "dedup.min_size_1m"],
  ] as const) {
    const opt = document.createElement("option");
    opt.value = String(val);
    opt.textContent = t(key);
    opt.selected = minBytes === val;
    minSelect.append(opt);
  }
  minSelect.onchange = () => {
    minBytes = Number(minSelect.value) || 1;
  };

  const scanBtn = button(t(scanning ? "dedup.scanning" : "dedup.scan"), () => void runScan(), true);
  scanBtn.disabled = scanning || trashing || roots.length === 0;

  controlsCard.append(group(addBtn, clearBtn, recLabel, minSelect, scanBtn));

  if (roots.length === 0) {
    controlsCard.append(node("p", t("dedup.no_folders"), "field-hint"));
  } else {
    const rootList = node("div", "", "op-list");
    for (const dir of roots) {
      const rowEl = node("div", "", "op-row");
      const removeBtn = button(t("dedup.remove_folder"), () => {
        roots = roots.filter((item) => item !== dir);
        render();
      });
      removeBtn.disabled = scanning || trashing;
      rowEl.append(pathLabel(dir), removeBtn);
      rootList.append(rowEl);
    }
    controlsCard.append(rootList);
  }

  host.append(intro, controlsCard);

  if (notice) {
    const bannerTone = notice.tone === "ok" ? "accent" : notice.tone;
    const glyph = notice.tone === "error" ? "error" : notice.tone === "ok" ? "ok" : "warning";
    const noticeBox = banner(glyph, notice.text, bannerTone);
    if (notice.runId !== undefined && onOpenHistory) {
      const runId = notice.runId;
      noticeBox.append(button(t("dedup.view_history"), () => onOpenHistory?.(runId)));
    }
    host.append(noticeBox);
  }

  if (!report) return;

  // 汇总条
  const summaryBar = group(
    badge(t("dedup.summary_scanned", { count: report.scanned_files }), "neutral"),
    badge(
      t("dedup.summary_groups", { count: report.groups.length }),
      report.groups.length > 0 ? "accent" : "ok",
    ),
    badge(
      t("dedup.summary_reclaimable", { size: formatByteSize(report.total_reclaimable_bytes) }),
      report.total_reclaimable_bytes > 0 ? "caution" : "neutral",
    ),
  );
  if (report.skipped_entries > 0) {
    summaryBar.append(badge(t("dedup.summary_skipped", { count: report.skipped_entries }), "neutral"));
  }
  host.append(summaryBar);

  if (report.truncated) {
    host.append(banner("warning", t("dedup.truncated_warning", { count: report.scanned_files }), "caution"));
  }

  if (report.groups.length === 0) {
    host.append(node("p", t("dedup.empty_result"), "empty-state"));
    return;
  }

  // 操作栏 + 内联二次确认
  const sel = summarizeDedupSelection(report, selected);
  const actionBar = node("div", "", "op-card");
  const trashBtn = button(
    t(trashing ? "dedup.trashing" : "dedup.trash_selected"),
    () => {
      confirmTrash = true;
      render();
    },
    true,
  );
  trashBtn.disabled = scanning || trashing || sel.count === 0;
  const rescanBtn = button(t("dedup.rescan"), () => void runScan(), false);
  rescanBtn.disabled = scanning || trashing;

  actionBar.append(
    group(
      node("strong", t("dedup.selected_summary", { count: sel.count, size: formatByteSize(sel.bytes) })),
      trashBtn,
      rescanBtn,
    ),
  );

  if (confirmTrash && sel.count > 0) {
    const confirmBox = node("div", "", "confirm-inline");
    const confirmBtn = button(t("dedup.confirm_trash_btn"), () => void runTrash(), true);
    confirmBtn.disabled = trashing;
    const cancelBtn = button(t("rules.cancel"), () => {
      confirmTrash = false;
      render();
    });
    cancelBtn.disabled = trashing;
    confirmBox.append(
      node("span", t("dedup.confirm_trash", { count: sel.count, size: formatByteSize(sel.bytes) })),
      group(confirmBtn, cancelBtn),
    );
    actionBar.append(confirmBox);
  }
  host.append(actionBar);

  // 重复文件分组列表
  for (const grp of report.groups) {
    const card = node("div", "", "op-card");
    const head = group(
      badge(grp.sha256.slice(0, 12), "neutral"),
      node(
        "strong",
        t("dedup.group_title", {
          count: grp.files.length,
          size: formatByteSize(grp.size),
          reclaimable: formatByteSize(grp.reclaimable_bytes),
        }),
      ),
    );
    card.append(head);

    const list = node("div", "", "op-list");
    const uncheckedCount = grp.files.filter((f) => !selected.has(f.path)).length;
    for (const file of grp.files) {
      const checked = selected.has(file.path);
      const isLastProtected = !checked && uncheckedCount <= 1;
      const rowEl = node("label", "", "op-row");
      const box = document.createElement("input");
      box.type = "checkbox";
      box.checked = checked;
      box.disabled = scanning || trashing || isLastProtected;
      if (isLastProtected) box.title = t("dedup.last_keep_protected");
      box.onchange = () => {
        if (!report) return;
        const res = toggleDedupSelection(report, selected, file.path);
        selected = res.next;
        confirmTrash = false;
        if (res.blockedLastKeep) {
          notice = { tone: "caution", text: t("dedup.last_keep_protected") };
        }
        render();
      };
      const tag = checked
        ? badge(t("dedup.duplicate_badge"), "caution")
        : badge(t(file.recommended_keep ? "dedup.recommended_badge" : "dedup.keep_badge"), "ok");
      const timeText = node("span", formatLocalTimestamp(file.modified_ms), "field-hint");
      rowEl.append(box, tag, pathLabel(file.path), timeText);
      list.append(rowEl);
    }
    card.append(list);
    host.append(card);
  }
}

export function renderDedup(locale: Locale, openHistory?: (run?: number) => void) {
  activeLocale = locale;
  if (openHistory) onOpenHistory = openHistory;
  render();
}
