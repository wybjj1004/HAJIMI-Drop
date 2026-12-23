import { translator, type Locale } from "../i18n";
import {
  historyFilter,
  type HistoryStatusGroup,
  operations as api,
  type Row,
  undoHint,
  type UndoOutcome,
} from "../api/operations";
import { badge, banner, button, field, group, icon, message, node, pathFlow } from "./panel";
import { formatLocalizedMessage, statusTone, undoStatusCapsule } from "./viewFormat";

const root = document.querySelector<HTMLElement>("#history")!;
const STATUS_GROUPS: readonly HistoryStatusGroup[] = ["all", "executed", "unmatched_ignored", "failed"];
let locale: Locale;
let rows: Row[] = [];
let run: number | null = null;
const fields = ["", "", "", ""];
// 修改点(Step 5 历史记录补全): 新增状态分组筛选，支持一键切换「全部 / 已执行 / 未匹配与忽略 / 失败」。
let statusGroup: HistoryStatusGroup = "all";
let dateRangeOpen = false;
let offset = 0;
let confirmed: { run: number; id: number | null; anchor: number } | undefined;
let report: UndoOutcome | undefined;
let busy = false;
let failure: unknown;
let loaded = false;

function formatRuleLabel(t: ReturnType<typeof translator>, row: Row): string {
  switch (row.rule) {
    case "_unmatched":
      return t("journal.rule_unmatched");
    case "_ignored":
      return t("journal.rule_ignored");
    case "_rejected":
      return t("journal.rule_rejected");
    default:
      return `${row.profile_id} / ${row.rule}`;
  }
}

async function query(next = 0, undo = false) {
  if (busy) return;
  busy = true;
  failure = undefined;
  report = undefined;
  const request = confirmed;
  confirmed = undefined;
  // 修改点：查询会替换整个 fieldset，键盘切换后只在用户未移往其他控件时恢复焦点。
  const restoreStatus = root.querySelector(".history-status-filter:focus-within") !== null;
  rows = [];
  draw();
  try {
    const filter = historyFilter(fields[0], fields[1], fields[2], fields[3], run, next, statusGroup);
    if (undo && request) report = await api.undo(request.run, request.id);
    rows = await api.history(filter);
    offset = next;
  } catch (error) {
    failure = undo ? { key: "undo.recovery_required" } : error;
  } finally {
    busy = false;
    draw();
    if (restoreStatus && document.activeElement === document.body) {
      root.querySelector<HTMLButtonElement>('.history-status-filter [aria-checked="true"]')?.focus({ preventScroll: true });
    }
  }
}

function draw() {
  if (!locale || !loaded) return;
  const t = translator(locale);
  const form = node("fieldset");
  form.disabled = busy;

  // Sleek Single-Row Compact Filter Toolbar
  const filterCard = node("section", "", "fluent-card filter-card");
  const filterBar = node("div", "", "history-filter-bar");

  const makeSearchInput = (key: "filename" | "rule", index: number) => {
    const input = node("input");
    input.type = "search";
    input.className = "history-filter-input";
    input.placeholder = t(`journal.${key}`);
    input.setAttribute("aria-label", t(`journal.${key}`));
    input.value = fields[index];
    input.oninput = () => {
      fields[index] = input.value;
    };
    input.onkeydown = (e) => {
      if (e.key === "Enter") void query();
    };
    return input;
  };

  const hasDateFilter = Boolean(fields[2] || fields[3]);
  const showDates = dateRangeOpen || hasDateFilter;
  const dateToggle = button(t("journal.date_range"), () => {
    dateRangeOpen = !showDates;
    draw();
  }, false, hasDateFilter ? "history-date-toggle active" : "history-date-toggle");
  dateToggle.prepend(icon("calendar"));
  dateToggle.setAttribute("aria-expanded", String(showDates));

  const searchBtn = button(t("journal.search"), () => void query(), true);
  searchBtn.prepend(icon("filter"));
  const clearBtn = button(t("journal.clear"), () => {
    fields.fill("");
    run = null;
    statusGroup = "all";
    dateRangeOpen = false;
    void query();
  });

  filterBar.append(
    makeSearchInput("filename", 0),
    makeSearchInput("rule", 1),
    dateToggle,
    searchBtn,
    clearBtn,
  );
  if (run !== null) {
    filterBar.append(badge(t("journal.run", { run }), "accent", "mono-badge"));
  }
  filterCard.append(filterBar);

  // 修改点：整组只有一个 Tab 停靠点，方向键循环切换筛选。
  const statusBar = node("div", "", "segmented-radio-group history-status-filter");
  statusBar.setAttribute("role", "radiogroup");
  statusBar.setAttribute("aria-label", t("journal.filter_status"));
  for (const grp of STATUS_GROUPS) {
    const btn = node("button", t(`journal.filter_${grp}`), "segmented-radio-btn");
    btn.type = "button";
    btn.setAttribute("role", "radio");
    btn.setAttribute("aria-checked", String(statusGroup === grp));
    btn.tabIndex = statusGroup === grp ? 0 : -1;
    btn.onclick = () => {
      if (statusGroup === grp) return;
      statusGroup = grp;
      void query(0);
    };
    statusBar.append(btn);
  }
  statusBar.onkeydown = (event) => {
    const previous = event.key === "ArrowLeft" || event.key === "ArrowUp";
    if (!previous && event.key !== "ArrowRight" && event.key !== "ArrowDown") return;
    event.preventDefault();
    const index = STATUS_GROUPS.indexOf(statusGroup) + (previous ? -1 : 1);
    statusGroup = STATUS_GROUPS[(index + STATUS_GROUPS.length) % STATUS_GROUPS.length];
    void query(0);
  };
  filterCard.append(statusBar);

  if (showDates) {
    const dateRow = node("div", "", "history-date-row");
    (["from", "to"] as const).forEach((key, idx) => {
      const fieldIndex = idx + 2;
      const input = node("input");
      input.type = "datetime-local";
      input.value = fields[fieldIndex];
      input.oninput = () => {
        fields[fieldIndex] = input.value;
      };
      input.onkeydown = (e) => {
        if (e.key === "Enter") void query();
      };
      dateRow.append(field(t(`journal.${key}`), input));
    });
    filterCard.append(dateRow);
  }
  form.append(filterCard);

  // Live Status & Undo Report Area
  const live = node("div", "", "view-live-status");
  live.setAttribute("role", "status");
  if (failure) {
    const err = message(failure);
    live.append(banner("error", formatLocalizedMessage(locale, err), "error"));
  } else if (busy || !rows.length) {
    const empty = node("div", "", "fluent-card empty-card");
    empty.append(node("p", t(busy ? "monitor.wait" : run !== null ? "journal.noActions" : "journal.empty")));
    live.append(empty);
  }
  if (report) {
    const reportCard = node("section", "", "fluent-card undo-report");
    const reportHead = node("div", "", "undo-report-head");
    reportHead.append(icon("undo", "banner-icon"), node("h3", t("journal.undo_report")));
    reportCard.append(reportHead);
    if (report.uncertain) {
      reportCard.append(banner("warning", t("undo.recovery_required"), "error"));
    }
    if (report.cleanup_failures) {
      reportCard.append(
        banner("warning", t("settings.preview_cleanup_warning", { count: report.cleanup_failures }), "caution"),
      );
    }
    if (report.results.length) {
      const list = node("div", "", "undo-report-list");
      for (const result of report.results) {
        const line = node("div", "", "undo-report-item");
        line.append(
          badge(`#${result.execution_record_id}`, "neutral", "mono-badge"),
          badge(t(`status.${result.status}`), statusTone(result.status)),
          node("span", formatLocalizedMessage(locale, result.message), "undo-report-msg"),
        );
        list.append(line);
      }
      reportCard.append(list);
    }
    live.append(reportCard);
  }
  form.append(live);

  // Timeline History Cards
  for (const row of rows.slice(0, 50)) {
    // 修改点：观测记录不重复显示规则名，失败状态优先于撤销阶段的强调色。
    const card = node("article", "", "fluent-card history-card");
    const isObservation = row.phase === "observation";
    const phaseTone = row.phase === "undo" ? "accent" : isObservation ? "caution" : "neutral";
    const tone = statusTone(row.status);
    card.dataset.tone = tone === "error" || phaseTone === "neutral" ? tone : phaseTone;

    const head = node("div", "", "history-card-head");
    const headLeft = node("div", "", "history-head-meta");
    headLeft.append(
      badge(t("journal.run", { run: row.run_id }), "neutral", "mono-badge"),
      badge(`#${row.id}`, "neutral", "mono-badge"),
      node("span", new Date(row.time).toLocaleString(), "meta-time"),
    );
    const capsule = undoStatusCapsule(row);
    const headRight = node("div", "", "history-head-badges");
    headRight.append(
      badge(t(`journal.${row.phase}`), phaseTone),
      badge(t(`status.${row.status}`), tone),
      badge(t(capsule.key), capsule.tone, "undo-capsule"),
    );
    head.append(headLeft, headRight);

    const body = node("div", "", "history-card-body");
    const actionLine = node("div", "", "history-action-line");
    const label = formatRuleLabel(t, row);
    actionLine.append(
      node("strong", isObservation ? label : t(row.action)),
      badge(isObservation ? row.profile_id : label, "neutral", "mono-badge history-rule-badge"),
    );
    if (row.committed) actionLine.append(badge(t("settings.preview_committed"), "ok"));
    body.append(actionLine, pathFlow(row.source, row.target ?? undefined));
    if (row.message.key) body.append(node("p", formatLocalizedMessage(locale, row.message), "history-msg"));

    card.append(head, body);

    const hint = undoHint(row);
    if (hint) {
      if (hint === "undo.recovery_required") {
        card.append(banner("warning", t(hint), "error"));
      } else {
        card.append(node("p", t(hint), "history-hint"));
      }
    } else if (hint === null) {
      const choose = (id: number | null) => {
        confirmed = { id, run: row.run_id, anchor: row.id };
        draw();
      };
      const foot = node("div", "", "history-card-foot");
      if (confirmed?.anchor === row.id) {
        const confirmBox = node("div", "", "confirm-box");
        confirmBox.append(
          node("p", t(confirmed.id === null ? "journal.confirmRun" : "journal.confirmOne", { run: row.run_id }), "risk"),
          group(
            button(t("journal.confirm"), () => void query(0, true), true, "danger-primary"),
            button(t("rules.cancel"), () => {
              confirmed = undefined;
              draw();
            }),
          ),
        );
        foot.append(confirmBox);
      } else {
        const oneBtn = button(t("journal.one"), () => choose(row.id));
        oneBtn.prepend(icon("undo"));
        foot.append(group(oneBtn, button(t("journal.batch"), () => choose(null))));
      }
      card.append(foot);
    }
    form.append(card);
  }

  if (offset > 0 || rows.length > 50) {
    const pages = group();
    pages.classList.add("pagination-row");
    if (offset) pages.append(button(t("monitor.previous"), () => void query(offset - 50)));
    if (rows.length > 50) pages.append(button(t("monitor.next"), () => void query(offset + 50)));
    form.append(pages);
  }
  root.replaceChildren(form);
}

export function renderHistory(next: Locale) {
  locale = next;
  draw();
}

export function loadHistory(id?: number): Promise<void> {
  if (busy) return Promise.resolve();
  loaded = true;
  run = id ?? null;
  if (id !== undefined) {
    fields.fill("");
    statusGroup = "all";
  }
  return query();
}

// 修改点(Step 5): 供 host-state-changed("history") 在当前页自动刷新最新历史与观测记录。
export function refreshHistoryIfLoaded(): Promise<void> {
  if (!loaded || busy || confirmed) return Promise.resolve();
  return query(offset);
}
