import { translator, type Locale } from "../i18n";
import {
  historyFilter,
  type HistoryStatusGroup,
  operations as api,
  type Row,
  undoHint,
  type UndoOutcome,
} from "../api/operations";
import { badge, banner, button, icon, message, node } from "./panel";
import {
  formatHistoryTimestamp,
  formatLocalizedMessage,
  formatLocalTimestamp,
  historyDisplayStatus,
  splitPath,
  statusTone,
  undoStatusCapsule,
} from "./viewFormat";

const root = document.querySelector<HTMLElement>("#history")!;
const STATUS_GROUPS: readonly HistoryStatusGroup[] = ["all", "executed", "unmatched_ignored", "failed"];
const SEARCH_DEBOUNCE_MS = 220;

// 修改点(历史页移植): 尚未补入 locales/*.json 的新增历史页词条的临时双语兜底；
// 一旦 locales 补齐对应 key，tx() 会优先读取 locales 翻译，零裸 key 外泄。
const FALLBACK_COPY: Record<string, readonly [zh: string, en: string]> = {
  "journal.search_placeholder": ["搜索文件、规则或路径", "Search files, rules or paths"],
  "journal.dates": ["日期", "Dates"],
  "journal.date_from": ["开始日期", "From"],
  "journal.date_to": ["结束日期", "To"],
  "journal.today": ["今天", "Today"],
  "journal.details": ["详情", "Details"],
  "journal.details_hide": ["收起", "Hide"],
  "journal.source_label": ["来源", "From"],
  "journal.target_label": ["目标", "To"],
  "journal.record_id": ["记录 #{id}", "Record #{id}"],
  "journal.paired_intent": ["开始意图：{time}（已与最终结果配对）", "Start intent: {time} (paired with outcome)"],
  "journal.status_unconfirmed": ["结果待核验", "Unconfirmed"],
  "journal.status_undo_unconfirmed": ["撤销待核验", "Undo unconfirmed"],
  "journal.started_note": [
    "仅记录了操作开始意图，未确认最终结果。请核验文件，勿重复操作。",
    "Only the pre-execution start intent was logged. Check the files before retrying.",
  ],
  "journal.undo_started_note": [
    "仅记录了撤销开始意图，未收到最终撤销结果。请核验文件，勿重复操作。",
    "Only the undo start intent was logged with no confirmed outcome. Check the files and do not retry.",
  ],
  "journal.started_detail": [
    "“已开始”仅表示执行前已写入账本意图，不代表仍在运行；请核验实际文件，切勿盲目重试。",
    "“Started” only records intent written before execution, not live progress. Inspect the files manually instead of retrying.",
  ],
  "journal.confirm_one_title": ["撤销这一条", "Undo item"],
  "journal.confirm_run_title": ["撤销整批 #{run}", "Undo run #{run}"],
  "journal.dismiss_report": ["关闭", "Dismiss"],
  "journal.empty_filtered": ["没有符合条件的记录，请调整或清除筛选。", "No matching records. Adjust or clear filters."],
};

let locale: Locale | undefined;
let rows: Row[] = [];
let run: number | null = null;
let searchQuery = "";
let fromDate = "";
let toDate = "";
let statusGroup: HistoryStatusGroup = "all";
let dateRangeOpen = false;
let offset = 0;
let loading = false;
let undoBusy = false;
let querySeq = 0;
let searchTimer: ReturnType<typeof setTimeout> | undefined;
let composing = false;
let failure: unknown;
let report: UndoOutcome | undefined;
let loaded = false;
const expandedIds = new Set<number>();

type ConfirmRequest = {
  run: number;
  id: number | null;
  row: Row;
  trigger: HTMLElement | null;
};
let confirmed: ConfirmRequest | undefined;

type Shell = {
  shell: HTMLElement;
  searchInput: HTMLInputElement;
  dateToggle: HTMLButtonElement;
  dateToggleText: HTMLSpanElement;
  clearBtn: HTMLButtonElement;
  runBadgeSlot: HTMLElement;
  dateRow: HTMLElement;
  fromLabelText: HTMLSpanElement;
  fromInput: HTMLInputElement;
  toLabelText: HTMLSpanElement;
  toInput: HTMLInputElement;
  statusBar: HTMLElement;
  statusButtons: Map<HistoryStatusGroup, HTMLButtonElement>;
  liveRegion: HTMLElement;
  listRegion: HTMLElement;
  pagerRegion: HTMLElement;
  dialog: HTMLDialogElement;
  dialogTitle: HTMLHeadingElement;
  dialogBody: HTMLElement;
  dialogCancelBtn: HTMLButtonElement;
  dialogConfirmBtn: HTMLButtonElement;
};
let shell: Shell | undefined;

function isEnglishLocale(active: Locale): boolean {
  const code = active.meta?.code;
  if (code) return code.toLowerCase().startsWith("en");
  const sample = active.messages["journal.clear"] ?? "";
  return /^clear\b/i.test(sample);
}

function tx(active: Locale, key: string, params: Record<string, unknown> = {}, fallbackKey?: string): string {
  const t = translator(active);
  if (Object.hasOwn(active.messages, key)) return t(key, params);
  if (fallbackKey && Object.hasOwn(active.messages, fallbackKey)) return t(fallbackKey, params);
  const pair = FALLBACK_COPY[key];
  if (pair) {
    const raw = isEnglishLocale(active) ? pair[1] : pair[0];
    return raw.replace(/\{(\w+)\}/g, (token, name: string) =>
      Object.hasOwn(params, name) ? String(params[name]) : token,
    );
  }
  return t(key, params);
}

function formatRuleLabel(active: Locale, row: Row): string {
  switch (row.rule) {
    case "_unmatched":
      return tx(active, "journal.rule_unmatched");
    case "_ignored":
      return tx(active, "journal.rule_ignored");
    case "_rejected":
      return tx(active, "journal.rule_rejected");
    default:
      return `${row.profile_id} / ${row.rule}`;
  }
}

function hasActiveFilters(): boolean {
  return Boolean(searchQuery.trim() || fromDate || toDate || run !== null || statusGroup !== "all");
}

function syncDisabled() {
  if (!shell) return;
  const locked = undoBusy;
  shell.searchInput.disabled = locked;
  shell.dateToggle.disabled = locked;
  shell.clearBtn.disabled = locked;
  shell.fromInput.disabled = locked;
  shell.toInput.disabled = locked;
  for (const btn of shell.statusButtons.values()) {
    btn.disabled = locked;
  }
  shell.dialogCancelBtn.disabled = locked;
  shell.dialogConfirmBtn.disabled = locked;
}

function syncControls() {
  if (!shell || !locale) return;
  const active = locale;

  const placeholder = tx(active, "journal.search_placeholder", {}, "journal.filename");
  shell.searchInput.placeholder = placeholder;
  shell.searchInput.setAttribute("aria-label", placeholder);
  if (shell.searchInput.value !== searchQuery) shell.searchInput.value = searchQuery;

  shell.dateToggleText.textContent = tx(active, "journal.dates", {}, "journal.date_range");
  shell.dateToggle.setAttribute("aria-expanded", String(dateRangeOpen));
  shell.dateToggle.classList.toggle("active", Boolean(fromDate || toDate));

  shell.clearBtn.textContent = tx(active, "journal.clear");

  shell.runBadgeSlot.replaceChildren();
  if (run !== null) {
    shell.runBadgeSlot.append(badge(tx(active, "journal.run", { run }), "accent", "mono-badge history-run-badge"));
  }
  shell.runBadgeSlot.hidden = run === null;

  shell.dateRow.hidden = !dateRangeOpen;
  shell.fromLabelText.textContent = tx(active, "journal.date_from", {}, "journal.from");
  shell.toLabelText.textContent = tx(active, "journal.date_to", {}, "journal.to");
  if (shell.fromInput.value !== fromDate) shell.fromInput.value = fromDate;
  if (shell.toInput.value !== toDate) shell.toInput.value = toDate;

  shell.statusBar.setAttribute("aria-label", tx(active, "journal.filter_status"));
  for (const grp of STATUS_GROUPS) {
    const btn = shell.statusButtons.get(grp)!;
    btn.textContent = tx(active, `journal.filter_${grp}`);
    const checked = statusGroup === grp;
    btn.setAttribute("aria-checked", String(checked));
    btn.tabIndex = checked ? 0 : -1;
  }
  syncDisabled();
}

function buildShell(): Shell {
  const container = node("div", "", "history-shell");

  // 修改点(历史页移植): 固定筛选控件 DOM 结构，避免查询重绘破坏输入框光标、中文输入法与分段焦点。
  const toolbar = node("section", "", "history-toolbar");
  const filterBar = node("div", "", "history-filter-bar");

  const searchInput = node("input", "", "history-filter-input");
  searchInput.id = "history-query";
  searchInput.type = "search";
  searchInput.addEventListener("compositionstart", () => {
    composing = true;
    clearTimeout(searchTimer);
  });
  searchInput.addEventListener("compositionend", () => {
    composing = false;
    searchQuery = searchInput.value;
    scheduleSearch();
  });
  searchInput.addEventListener("input", () => {
    searchQuery = searchInput.value;
    if (!composing) scheduleSearch();
  });
  searchInput.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      clearTimeout(searchTimer);
      searchQuery = searchInput.value;
      void query(0, { preserveReport: false });
    }
  });

  const dateToggle = node("button", "", "secondary history-date-toggle");
  dateToggle.type = "button";
  const dateToggleText = node("span");
  dateToggle.append(icon("calendar"), dateToggleText);
  dateToggle.onclick = () => {
    dateRangeOpen = !dateRangeOpen;
    syncControls();
    if (dateRangeOpen) shell?.fromInput.focus({ preventScroll: true });
  };

  const clearBtn = button("", () => {
    clearTimeout(searchTimer);
    searchQuery = "";
    fromDate = "";
    toDate = "";
    run = null;
    statusGroup = "all";
    dateRangeOpen = false;
    report = undefined;
    syncControls();
    void query(0, { preserveReport: false });
    shell?.searchInput.focus({ preventScroll: true });
  }, false, "history-clear-btn");

  const runBadgeSlot = node("div", "", "history-run-slot");
  runBadgeSlot.hidden = true;

  filterBar.append(searchInput, dateToggle, clearBtn, runBadgeSlot);

  const dateRow = node("div", "", "history-date-row");
  dateRow.hidden = true;
  const fromInput = node("input");
  fromInput.id = "history-from";
  fromInput.type = "date";
  fromInput.addEventListener("change", () => {
    fromDate = fromInput.value;
    syncControls();
    void query(0, { preserveReport: false });
  });
  const toInput = node("input");
  toInput.id = "history-to";
  toInput.type = "date";
  toInput.addEventListener("change", () => {
    toDate = toInput.value;
    syncControls();
    void query(0, { preserveReport: false });
  });
  const fromLabel = node("label", "", "rule-field history-date-field");
  const fromLabelText = node("span");
  fromLabel.append(fromLabelText, fromInput);
  const toLabel = node("label", "", "rule-field history-date-field");
  const toLabelText = node("span");
  toLabel.append(toLabelText, toInput);
  dateRow.append(fromLabel, toLabel);

  // 修改点(历史页移植): 保持 radiogroup 单一 Tab 停靠点与方向键循环切换，DOM 稳定不丢焦点。
  const statusBar = node("div", "", "segmented-radio-group history-status-filter");
  statusBar.setAttribute("role", "radiogroup");
  const statusButtons = new Map<HistoryStatusGroup, HTMLButtonElement>();
  for (const grp of STATUS_GROUPS) {
    const btn = node("button", "", "segmented-radio-btn");
    btn.type = "button";
    btn.dataset.statusGroup = grp;
    btn.setAttribute("role", "radio");
    btn.setAttribute("aria-checked", String(grp === statusGroup));
    btn.tabIndex = grp === statusGroup ? 0 : -1;
    btn.onclick = () => {
      if (statusGroup === grp || undoBusy) return;
      statusGroup = grp;
      syncControls();
      void query(0, { preserveReport: false });
    };
    statusButtons.set(grp, btn);
    statusBar.append(btn);
  }
  statusBar.addEventListener("keydown", (event) => {
    if (undoBusy) return;
    const previous = event.key === "ArrowLeft" || event.key === "ArrowUp";
    if (!previous && event.key !== "ArrowRight" && event.key !== "ArrowDown") return;
    event.preventDefault();
    const index = STATUS_GROUPS.indexOf(statusGroup) + (previous ? -1 : 1);
    const next = STATUS_GROUPS[(index + STATUS_GROUPS.length) % STATUS_GROUPS.length];
    statusGroup = next;
    syncControls();
    statusButtons.get(next)?.focus({ preventScroll: true });
    void query(0, { preserveReport: false });
  });

  toolbar.append(filterBar, dateRow, statusBar);

  const liveRegion = node("div", "", "view-live-status");
  liveRegion.setAttribute("role", "status");

  const listRegion = node("div", "", "history-list-region");
  listRegion.setAttribute("aria-live", "polite");

  const pagerRegion = node("div", "", "pagination-row");
  pagerRegion.hidden = true;

  // 修改点(历史页移植): 原生模态确认框承载单条与整批撤销确认，支持 Esc 取消并归还触发焦点。
  const dialog = node("dialog", "", "history-confirm-dialog");
  dialog.setAttribute("aria-labelledby", "history-confirm-title");
  const dialogTitle = node("h3", "", "history-confirm-title");
  dialogTitle.id = "history-confirm-title";
  const dialogBody = node("div", "", "history-confirm-body");
  const dialogCancelBtn = node("button", "", "secondary");
  dialogCancelBtn.type = "button";
  dialogCancelBtn.dataset.cancelUndo = "";
  const dialogConfirmBtn = node("button", "", "danger-primary");
  dialogConfirmBtn.type = "button";
  dialogConfirmBtn.dataset.confirmUndo = "";
  const dialogActions = node("div", "", "history-confirm-actions");
  dialogActions.append(dialogCancelBtn, dialogConfirmBtn);
  const dialogBox = node("div", "", "confirm-box history-confirm-inner");
  dialogBox.append(dialogTitle, dialogBody, dialogActions);
  dialog.append(dialogBox);

  const closeWithoutUndo = () => {
    const returnFocus = confirmed?.trigger;
    confirmed = undefined;
    if (dialog.open) dialog.close();
    if (returnFocus?.isConnected) returnFocus.focus({ preventScroll: true });
  };
  dialogCancelBtn.onclick = closeWithoutUndo;
  dialog.addEventListener("cancel", (event) => {
    event.preventDefault();
    if (!undoBusy) closeWithoutUndo();
  });
  dialogConfirmBtn.onclick = () => {
    if (!confirmed || undoBusy) return;
    void executeUndo(confirmed);
  };

  container.append(toolbar, liveRegion, listRegion, pagerRegion, dialog);
  root.replaceChildren(container);

  return {
    shell: container,
    searchInput,
    dateToggle,
    dateToggleText,
    clearBtn,
    runBadgeSlot,
    dateRow,
    fromLabelText,
    fromInput,
    toLabelText,
    toInput,
    statusBar,
    statusButtons,
    liveRegion,
    listRegion,
    pagerRegion,
    dialog,
    dialogTitle,
    dialogBody,
    dialogCancelBtn,
    dialogConfirmBtn,
  };
}

function ensureShell(): Shell {
  if (!shell || !shell.shell.isConnected) {
    shell = buildShell();
  }
  return shell;
}

function scheduleSearch() {
  clearTimeout(searchTimer);
  searchTimer = setTimeout(() => {
    void query(0, { preserveReport: false });
  }, SEARCH_DEBOUNCE_MS);
}

function openConfirm(row: Row, id: number | null, trigger: HTMLElement | null) {
  if (!locale || undoBusy) return;
  const s = ensureShell();
  confirmed = { run: row.run_id, id, row, trigger };
  renderConfirmDialog();
  if (!s.dialog.open) s.dialog.showModal();
  s.dialogCancelBtn.focus({ preventScroll: true });
}

function renderConfirmDialog() {
  if (!shell || !locale || !confirmed) return;
  const active = locale;
  const isBatch = confirmed.id === null;
  shell.dialogTitle.textContent = isBatch
    ? tx(active, "journal.confirm_run_title", { run: confirmed.run }, "journal.batch")
    : tx(active, "journal.confirm_one_title", {}, "journal.one");
  shell.dialogBody.replaceChildren();
  shell.dialogBody.append(
    node(
      "p",
      tx(active, isBatch ? "journal.confirmRun" : "journal.confirmOne", { run: confirmed.run }),
      "risk",
    ),
  );
  const { name } = splitPath(confirmed.row.source);
  const itemMeta = node("div", "", "history-confirm-item");
  itemMeta.append(
    node("strong", name),
    node("code", confirmed.row.source, "history-path-code"),
  );
  if (confirmed.row.target) {
    itemMeta.append(node("code", confirmed.row.target, "history-path-code"));
  }
  shell.dialogBody.append(itemMeta);
  shell.dialogCancelBtn.textContent = tx(active, "rules.cancel");
  shell.dialogConfirmBtn.textContent = tx(active, "journal.confirm");
  syncDisabled();
}

function renderLiveRegion(focusReport = false) {
  if (!shell || !locale) return;
  const active = locale;
  shell.liveRegion.replaceChildren();

  if (failure) {
    const err = message(failure);
    shell.liveRegion.append(banner("error", formatLocalizedMessage(active, err), "error"));
  }

  if (report) {
    const reportCard = node("section", "", "undo-report");
    reportCard.setAttribute("role", "status");
    reportCard.tabIndex = -1;

    const reportHead = node("div", "", "undo-report-head");
    const headLeft = node("div", "", "undo-report-title");
    headLeft.append(icon("undo", "banner-icon"), node("h3", tx(active, "journal.undo_report")));
    const closeBtn = button(tx(active, "journal.dismiss_report"), () => {
      report = undefined;
      renderLiveRegion();
    }, false, "quiet history-report-close");
    reportHead.append(headLeft, closeBtn);
    reportCard.append(reportHead);

    if (report.uncertain) {
      reportCard.append(banner("warning", tx(active, "undo.recovery_required"), "error"));
    }
    if (report.cleanup_failures) {
      reportCard.append(
        banner("warning", tx(active, "settings.preview_cleanup_warning", { count: report.cleanup_failures }), "caution"),
      );
    }
    if (report.results.length) {
      const list = node("div", "", "undo-report-list");
      for (const result of report.results) {
        const line = node("div", "", "undo-report-item");
        line.append(
          badge(`#${result.execution_record_id}`, "neutral", "mono-badge"),
          badge(tx(active, `status.${result.status}`), statusTone(result.status)),
          node("span", formatLocalizedMessage(active, result.message), "undo-report-msg"),
        );
        list.append(line);
      }
      reportCard.append(list);
    }
    shell.liveRegion.append(reportCard);
    if (focusReport) reportCard.focus({ preventScroll: true });
  }
}

function renderList() {
  if (!shell || !locale) return;
  const active = locale;
  const s = shell;
  s.listRegion.replaceChildren();

  if (failure) {
    s.pagerRegion.hidden = true;
    s.pagerRegion.replaceChildren();
    return;
  }

  const panel = node("div", "", "history-panel");
  const visible = rows.slice(0, 50);

  if (loading && !visible.length) {
    const empty = node("div", "", "history-empty");
    empty.append(node("p", tx(active, "monitor.wait")));
    panel.append(empty);
    s.listRegion.append(panel);
    s.pagerRegion.hidden = true;
    s.pagerRegion.replaceChildren();
    return;
  }

  if (!visible.length) {
    const empty = node("div", "", "history-empty");
    const emptyKey = run !== null
      ? "journal.noActions"
      : hasActiveFilters()
      ? "journal.empty_filtered"
      : "journal.empty";
    empty.append(node("p", tx(active, emptyKey, {}, "journal.empty")));
    panel.append(empty);
    s.listRegion.append(panel);
    s.pagerRegion.hidden = true;
    s.pagerRegion.replaceChildren();
    return;
  }

  const nowMs = Date.now();
  const todayLabel = tx(active, "journal.today");

  for (const row of visible) {
    const entry = node("article", "", "history-entry");
    const display = historyDisplayStatus(row);
    const capsule = undoStatusCapsule(row);
    const hint = undoHint(row);
    const isObservation = row.phase === "observation";
    entry.dataset.tone = display.recoveryWarning ? "error" : display.tone;
    entry.dataset.recordId = String(row.id);

    const { name } = splitPath(row.source);
    const fileEl = node("strong", name || row.source, "history-file-name");
    fileEl.title = row.source;

    const statusTag = node("span", tx(active, display.labelKey, {}, display.fallbackKey), "history-tag");
    statusTag.dataset.tone = display.tone;

    const titleRow = node("div", "", "history-entry-title");
    titleRow.append(fileEl, statusTag);
    if (display.recoveryWarning && display.labelKey !== "journal.undo_capsule_recovery") {
      const recoveryTag = node("span", tx(active, "journal.undo_capsule_recovery"), "history-tag");
      recoveryTag.dataset.tone = "error";
      titleRow.append(recoveryTag);
    }

    const ruleLabel = formatRuleLabel(active, row);
    const metaParts = [
      formatHistoryTimestamp(row.time, todayLabel, nowMs),
      `#${row.run_id}`,
      isObservation ? null : tx(active, row.action),
      ruleLabel,
    ].filter(Boolean);
    const metaEl = node("div", metaParts.join("  ·  "), "history-entry-meta");

    const info = node("div", "", "history-entry-info");
    info.append(titleRow, metaEl);

    // 修改点(历史页移植): 未配对 Started 明确提示核验而非误报正在运行；recovery_required 强制在主行展示恢复警告。
    if (display.unconfirmedIntent === "undo") {
      info.append(node("p", tx(active, "journal.undo_started_note"), "history-entry-note history-note-warn"));
    } else if (display.unconfirmedIntent === "execution") {
      info.append(node("p", tx(active, "journal.started_note"), "history-entry-note history-note-warn"));
    } else if (row.status === "failed" || row.status === "conflict" || row.status === "stale" || row.status === "cancelled" || isObservation) {
      if (row.message.key) {
        info.append(node("p", formatLocalizedMessage(active, row.message), "history-entry-note"));
      }
    } else if (row.undo_state === "trash_recovery") {
      info.append(node("p", tx(active, "journal.trash"), "history-entry-note"));
    }

    if (display.recoveryWarning) {
      info.append(banner("warning", tx(active, "undo.recovery_required"), "error"));
    }

    const expanded = expandedIds.has(row.id);
    const details = node("div", "", "history-details");
    details.hidden = !expanded;

    const addDetailLine = (label: string, value: string, codeStyle = false) => {
      const line = node("div", "", "history-detail-row");
      line.append(node("span", `${label}：`, "history-detail-label"));
      line.append(node(codeStyle ? "code" : "span", value, codeStyle ? "history-path-code" : "history-detail-value"));
      details.append(line);
    };

    addDetailLine(tx(active, "journal.source_label"), row.source, true);
    if (row.target) addDetailLine(tx(active, "journal.target_label"), row.target, true);

    const detailBadges = node("div", "", "history-detail-badges");
    detailBadges.append(
      badge(tx(active, "journal.record_id", { id: row.id }), "neutral", "mono-badge"),
      badge(tx(active, `journal.${row.phase}`), row.phase === "undo" ? "accent" : "neutral"),
      badge(tx(active, capsule.key), capsule.tone, "undo-capsule"),
    );
    if (row.committed) detailBadges.append(badge(tx(active, "settings.preview_committed"), "ok"));
    details.append(detailBadges);

    if (typeof row.started_at_ms === "number" && Number.isFinite(row.started_at_ms)) {
      details.append(
        node(
          "p",
          tx(active, "journal.paired_intent", { time: formatLocalTimestamp(row.started_at_ms) }),
          "history-detail-note",
        ),
      );
    }

    if (display.unconfirmedIntent !== null) {
      details.append(node("p", tx(active, "journal.started_detail"), "history-detail-note history-note-warn"));
    }

    if (row.message.key) {
      details.append(node("p", formatLocalizedMessage(active, row.message), "history-detail-note"));
    }

    if (hint && hint !== "undo.recovery_required") {
      details.append(node("p", tx(active, hint), "history-detail-note"));
    }

    // 修改点(历史页移植): 仅按后端权威 undo_state === "available" 暴露单条撤销与整批撤销。
    const actions = node("div", "", "history-entry-actions");
    if (row.undo_state === "available") {
      const undoOneBtn = button(tx(active, "journal.one"), () => openConfirm(row, row.id, undoOneBtn));
      undoOneBtn.prepend(icon("undo"));
      undoOneBtn.dataset.undo = "";
      undoOneBtn.disabled = undoBusy;
      actions.append(undoOneBtn);

      const batchRow = node("div", "", "history-detail-actions");
      const undoBatchBtn = button(tx(active, "journal.batch"), () => openConfirm(row, null, undoBatchBtn));
      undoBatchBtn.prepend(icon("undo"));
      undoBatchBtn.dataset.batch = "";
      undoBatchBtn.disabled = undoBusy;
      batchRow.append(undoBatchBtn);
      details.append(batchRow);
    }

    const detailsBtn = button(
      tx(active, expanded ? "journal.details_hide" : "journal.details"),
      () => {
        const nextOpen = !expandedIds.has(row.id);
        if (nextOpen) expandedIds.add(row.id);
        else expandedIds.delete(row.id);
        details.hidden = !nextOpen;
        detailsBtn.setAttribute("aria-expanded", String(nextOpen));
        detailsBtn.textContent = tx(active, nextOpen ? "journal.details_hide" : "journal.details");
      },
      false,
      "quiet history-details-toggle",
    );
    detailsBtn.setAttribute("aria-expanded", String(expanded));
    actions.append(detailsBtn);

    const mainRow = node("div", "", "history-entry-main");
    mainRow.append(info, actions);
    entry.append(mainRow, details);
    panel.append(entry);
  }

  s.listRegion.append(panel);

  const hasPager = offset > 0 || rows.length > 50;
  s.pagerRegion.replaceChildren();
  s.pagerRegion.hidden = !hasPager;
  if (hasPager) {
    if (offset > 0) {
      const prevBtn = button(tx(active, "monitor.previous"), () => void query(Math.max(0, offset - 50), { preserveReport: false }));
      prevBtn.disabled = undoBusy;
      s.pagerRegion.append(prevBtn);
    }
    if (rows.length > 50) {
      const nextBtn = button(tx(active, "monitor.next"), () => void query(offset + 50, { preserveReport: false }));
      nextBtn.disabled = undoBusy;
      s.pagerRegion.append(nextBtn);
    }
  }
}

async function query(
  next = 0,
  opts: { preserveReport?: boolean; keepExpanded?: boolean } = {},
): Promise<void> {
  if (!locale || !loaded) return;
  ensureShell();
  const seq = ++querySeq;
  if (!opts.preserveReport) report = undefined;
  if (!opts.keepExpanded) expandedIds.clear();
  failure = undefined;

  let filter: ReturnType<typeof historyFilter>;
  try {
    filter = historyFilter("", "", fromDate, toDate, run, next, statusGroup, {
      query: searchQuery,
      collapseStarted: true,
    });
  } catch (error) {
    failure = error;
    rows = [];
    loading = false;
    renderLiveRegion();
    renderList();
    return;
  }

  loading = true;
  renderLiveRegion();
  renderList();

  try {
    const result = await api.history(filter);
    if (seq !== querySeq) return;
    rows = result;
    offset = next;
  } catch (error) {
    if (seq !== querySeq) return;
    failure = error;
    rows = [];
  } finally {
    if (seq === querySeq) {
      loading = false;
      renderLiveRegion();
      renderList();
    }
  }
}

async function executeUndo(request: ConfirmRequest): Promise<void> {
  if (!locale || undoBusy) return;
  undoBusy = true;
  confirmed = undefined;
  if (shell?.dialog.open) shell.dialog.close();
  failure = undefined;
  syncDisabled();
  renderList();

  try {
    report = await api.undo(request.run, request.id);
  } catch {
    // 修改点(历史页移植): 撤销请求结果不明或异常时保留恢复提示，绝不诱导自动重试。
    failure = { key: "undo.recovery_required" };
    undoBusy = false;
    syncDisabled();
    renderLiveRegion();
    renderList();
    return;
  }

  try {
    const filter = historyFilter("", "", fromDate, toDate, run, offset, statusGroup, {
      query: searchQuery,
      collapseStarted: true,
    });
    const seq = ++querySeq;
    const refreshed = await api.history(filter);
    if (seq === querySeq) rows = refreshed;
  } catch (error) {
    failure = error;
  } finally {
    undoBusy = false;
    syncDisabled();
    renderLiveRegion(Boolean(report));
    renderList();
  }
}

export function renderHistory(next: Locale) {
  locale = next;
  if (!loaded) return;
  ensureShell();
  syncControls();
  if (querySeq === 0 && !loading) {
    void query(0, { preserveReport: true });
    return;
  }
  renderLiveRegion();
  renderList();
  if (confirmed) renderConfirmDialog();
}

export function loadHistory(id?: number): Promise<void> {
  if (undoBusy) return Promise.resolve();
  loaded = true;
  run = id ?? null;
  if (id !== undefined) {
    clearTimeout(searchTimer);
    searchQuery = "";
    fromDate = "";
    toDate = "";
    statusGroup = "all";
    dateRangeOpen = false;
    report = undefined;
  }
  if (locale) {
    ensureShell();
    syncControls();
  }
  return query(0, { preserveReport: id === undefined });
}

// 修改点(Step 5 + 历史页移植): 后台历史变更自动刷新时保留当前撤销结果卡片与已展开详情，
// 且在撤销或确认弹窗打开期间不打断用户。
export function refreshHistoryIfLoaded(): Promise<void> {
  if (!loaded || undoBusy || confirmed) return Promise.resolve();
  return query(offset, { preserveReport: true, keepExpanded: true });
}
