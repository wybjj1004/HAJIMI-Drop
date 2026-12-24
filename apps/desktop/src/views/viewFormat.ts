import type { Folder, Row } from "../api/operations.ts";
import type { Item, Rule } from "../api/profiles.ts";
export { formatLocalizedMessage, type MessageInput } from "../api/profileText.ts";

export type Tone = "neutral" | "accent" | "ok" | "error" | "caution";
export type TranslateFn = (key: string, params?: Record<string, unknown>) => string;
export const WATCH_MODES = ["auto", "review", "paused"] as const;
export type WatchMode = (typeof WATCH_MODES)[number];

export type IgnoreDrawerState = {
  open: boolean;
  loaded: boolean;
  loading: boolean;
  before: string | null;
  text: string;
  error?: unknown;
};

export function hasUnsavedIgnoreEdits(drawers: Iterable<IgnoreDrawerState>): boolean {
  return [...drawers].some((drawer) =>
    drawer.loaded && drawer.text !== (drawer.before ?? ""),
  );
}

export function shouldReloadWatches(hasDraft: boolean, drawers: Iterable<IgnoreDrawerState>): boolean {
  return !hasDraft && !hasUnsavedIgnoreEdits(drawers);
}

export type UndoCapsule = {
  key: string;
  tone: Tone;
  canUndo: boolean;
  needsRecovery: boolean;
};

const COMPARISON_OPS: Record<string, string> = {
  equal: "=",
  not_equal: "≠",
  less: "<",
  less_or_equal: "≤",
  greater: ">",
  greater_or_equal: "≥",
};

export function statusTone(status: string): Tone {
  switch (status) {
    case "succeeded":
    case "success":
      return "ok";
    case "stale":
    case "conflict":
    case "failed":
    case "rejected":
      return "error";
    case "uncertain":
    case "started":
      return "caution";
    case "planned":
      return "accent";
    default:
      return "neutral";
  }
}

export function watchModeTone(mode: "auto" | "review" | "paused"): Tone {
  if (mode === "auto") return "ok";
  if (mode === "review") return "accent";
  return "caution";
}

export function splitPath(fullPath: string): { name: string; dir: string } {
  const trimmed = fullPath.replace(/[\\/]+$/, "");
  if (!trimmed) return { name: fullPath, dir: "" };
  const slash = Math.max(trimmed.lastIndexOf("\\"), trimmed.lastIndexOf("/"));
  if (slash < 0) return { name: trimmed, dir: "" };
  return {
    name: trimmed.slice(slash + 1) || trimmed,
    dir: trimmed.slice(0, slash + 1),
  };
}

function compactText(raw: string, max = 28): string {
  const single = raw.replace(/\s+/g, " ").trim();
  return single.length > max ? `${single.slice(0, max - 1)}…` : single;
}

export function summarizeCondition(item: Item, t: TranslateFn): string {
  const label = t(`rules.condition.${item.type}`);
  switch (item.type) {
    case "name_glob":
    case "path_glob":
    case "name_regex": {
      const pattern = typeof item.pattern === "string" ? compactText(item.pattern) : "";
      return pattern || label;
    }
    case "extension": {
      const values = Array.isArray(item.values)
        ? item.values.map((v) => String(v).trim()).filter(Boolean)
        : [];
      if (!values.length) return label;
      const shown = values.slice(0, 3).map((v) => (v.startsWith(".") ? v : `.${v}`));
      const more = values.length > 3 ? ` ${t("rules.more_items", { count: values.length - 3 })}` : "";
      return shown.join(", ") + more;
    }
    case "size": {
      const op = COMPARISON_OPS[String(item.comparison)] ?? String(item.comparison ?? "");
      return `${label} ${op} ${String(item.bytes ?? 0)}`;
    }
    case "date": {
      const field = t(`rules.enum.${String(item.field ?? "modified")}`);
      const op = COMPARISON_OPS[String(item.comparison)] ?? String(item.comparison ?? "");
      return `${field} ${op} ${String(item.unix_seconds ?? 0)}`;
    }
    case "attribute": {
      const attr = t(`rules.enum.${String(item.attribute ?? "read_only")}`);
      const state = t(`rules.${item.value ? "enabled" : "disabled"}`);
      return `${attr}: ${state}`;
    }
    case "text_contains": {
      const val = typeof item.value === "string" ? compactText(item.value, 20) : "";
      return val ? `${label}: ${val}` : label;
    }
    case "hash_sha256": {
      const val = typeof item.value === "string" ? item.value.trim() : "";
      return val ? `${label}: ${val.slice(0, 8)}…` : label;
    }
    case "exif": {
      const tag = typeof item.tag === "string" ? item.tag.trim() : "";
      const val = typeof item.value === "string" ? compactText(item.value, 18) : "";
      return tag ? (val ? `${tag}: ${val}` : tag) : label;
    }
    case "audio_tag": {
      const tagKey = typeof item.tag === "string" ? item.tag.trim() : "";
      const tagLabel = tagKey ? t(`rules.enum.${tagKey}`) : label;
      const val = typeof item.value === "string" ? compactText(item.value, 18) : "";
      return val ? `${tagLabel}: ${val}` : tagLabel;
    }
    default:
      return label;
  }
}

export function summarizeConditions(rule: Rule, t: TranslateFn): { modeTag: string; detail: string } {
  const modeKey = rule.filter_mode === "any" || rule.filter_mode === "none" ? rule.filter_mode : "all";
  const count = rule.conditions.length;
  const modeTag = `${t(`rules.badge_${modeKey}`)} · ${count}`;
  if (!count) return { modeTag, detail: t("rules.no_conditions") };
  const parts = rule.conditions.slice(0, 2).map((item) => summarizeCondition(item, t));
  if (count > 2) parts.push(t("rules.more_items", { count: count - 2 }));
  return { modeTag, detail: parts.join(" · ") };
}

export function isHighRiskAction(a: Item): boolean {
  return (
    (a.type === "delete" && a.permanent === true)
    || a.type === "open_with"
    || a.type === "print"
    || ((a.type === "encrypt" || a.type === "decrypt" || a.type === "split") && a.delete_source === true)
    || (a.type === "join" && a.delete_parts === true)
    // 修改点(S6-04): 远程上传与加密发信均视为高危动作，需人工二次确认
    || a.type === "upload"
    || a.type === "send_mail"
  );
}

export function summarizeActions(
  rule: Rule,
  actionName: (kind: string, permanent?: boolean) => string,
): { label: string; destination?: string; permanentDelete: boolean; highRisk: boolean } {
  const label = rule.actions.map((a) => actionName(a.type, a.permanent === true)).join(" → ");
  let destination: string | undefined;
  for (let i = rule.actions.length - 1; i >= 0; i--) {
    const a = rule.actions[i];
    const target = a.type === "upload"
      ? (() => {
        const remote = typeof a.remote_path === "string" ? a.remote_path.trim() : "";
        if (typeof a.host === "string" && a.host.trim()) {
          // 修改点(A-P1-5): 兼容 ~/... 主目录相对路径摘要展示，确保 host 与路径间始终有 '/' 分隔
          const suffix = !remote ? "" : remote.startsWith("/") ? remote : `/${remote}`;
          return `${String(a.protocol ?? "sftp")}://${a.host.trim()}${suffix}`;
        }
        return remote;
      })()
      : a.type === "send_mail"
      ? (Array.isArray(a.to) && a.to.length > 0
        ? `${String(a.to[0])}${a.to.length > 1 ? ` (+${a.to.length - 1})` : ""}`
        : typeof a.host === "string"
        ? a.host.trim()
        : "")
      : typeof a.destination === "string"
      ? a.destination.trim()
      : typeof a.destination_dir === "string"
      ? a.destination_dir.trim()
      : typeof a.template === "string"
      ? a.template.trim()
      : typeof a.executable === "string"
      ? a.executable.trim()
      : "";
    if (target) {
      destination = target;
      break;
    }
  }
  const permanentDelete = rule.actions.some((a) => a.type === "delete" && a.permanent === true);
  const highRisk = rule.actions.some(isHighRiskAction);
  return { label, destination, permanentDelete, highRisk };
}

export function summarizeRuleNatural(
  rule: Rule,
  t: TranslateFn,
  actionName: (kind: string, permanent?: boolean) => string,
): string {
  let matchPhrase: string;
  if (!rule.conditions.length) {
    matchPhrase = t("rules.summary_any_item");
  } else if (rule.conditions.length === 1 && rule.filter_mode === "all") {
    matchPhrase = summarizeCondition(rule.conditions[0], t);
  } else {
    const cond = summarizeConditions(rule, t);
    matchPhrase = `${cond.modeTag} · ${cond.detail}`;
  }
  const act = summarizeActions(rule, actionName);
  const actionPhrase = act.destination
    ? t("rules.summary_action_with_target", { action: act.label, target: act.destination })
    : act.label;
  return `${rule.name} · ${matchPhrase} → ${actionPhrase}`;
}

export function formatByteSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit++;
  }
  return `${value.toFixed(unit === 0 ? 1 : 2)} ${units[unit]}`;
}

export function formatLocalTimestamp(ms: number): string {
  if (!Number.isFinite(ms)) return "";
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return "";
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

// 修改点(历史页移植): 当天时间以「今天 HH:mm」紧凑展示，跨日展示「YYYY-MM-DD HH:mm」。
export function formatHistoryTimestamp(ms: number, todayLabel: string, nowMs = Date.now()): string {
  if (!Number.isFinite(ms)) return "";
  const d = new Date(ms);
  const now = new Date(nowMs);
  if (Number.isNaN(d.getTime()) || Number.isNaN(now.getTime())) return "";
  const pad = (n: number) => String(n).padStart(2, "0");
  const hhmm = `${pad(d.getHours())}:${pad(d.getMinutes())}`;
  const sameDay =
    d.getFullYear() === now.getFullYear()
    && d.getMonth() === now.getMonth()
    && d.getDate() === now.getDate();
  return sameDay
    ? `${todayLabel} ${hhmm}`
    : `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${hhmm}`;
}

export type HistoryDisplayStatus = {
  labelKey: string;
  fallbackKey: string;
  tone: Tone;
  unconfirmedIntent: "execution" | "undo" | null;
  recoveryWarning: boolean;
};

// 修改点(历史页移植): 统一归类历史紧凑行状态；未配对 Started 严格标为待核验（绝不误报正在运行），
// recoveryWarning 严格以服务端权威 undo_state 为准。
export function historyDisplayStatus(
  row: Pick<Row, "phase" | "status" | "rule" | "undo_state">,
): HistoryDisplayStatus {
  const recoveryWarning = row.undo_state === "recovery_required";
  if (row.status === "started") {
    const isUndo = row.phase === "undo";
    return {
      labelKey: isUndo ? "journal.status_undo_unconfirmed" : "journal.status_unconfirmed",
      fallbackKey: "status.uncertain",
      tone: "caution",
      unconfirmedIntent: isUndo ? "undo" : "execution",
      recoveryWarning,
    };
  }
  if (row.phase === "observation") {
    const labelKey = row.rule === "_unmatched"
      ? "journal.rule_unmatched"
      : row.rule === "_ignored"
      ? "journal.rule_ignored"
      : row.rule === "_rejected"
      ? "journal.rule_rejected"
      : "journal.observation";
    return {
      labelKey,
      fallbackKey: "journal.observation",
      tone: "neutral",
      unconfirmedIntent: null,
      recoveryWarning,
    };
  }
  if (row.phase === "undo") {
    if (row.status === "succeeded") {
      return {
        labelKey: "journal.undo_capsule_undone",
        fallbackKey: "status.succeeded",
        tone: "ok",
        unconfirmedIntent: null,
        recoveryWarning,
      };
    }
    return {
      labelKey: `status.${row.status}`,
      fallbackKey: "status.failed",
      tone: statusTone(row.status),
      unconfirmedIntent: null,
      recoveryWarning,
    };
  }
  if (row.status === "succeeded") {
    if (recoveryWarning) {
      return {
        labelKey: "journal.undo_capsule_recovery",
        fallbackKey: "status.uncertain",
        tone: "caution",
        unconfirmedIntent: null,
        recoveryWarning: true,
      };
    }
    if (row.undo_state === "already_undone") {
      return {
        labelKey: "journal.undo_capsule_undone",
        fallbackKey: "status.succeeded",
        tone: "neutral",
        unconfirmedIntent: null,
        recoveryWarning: false,
      };
    }
    return {
      labelKey: "status.succeeded",
      fallbackKey: "status.succeeded",
      tone: "ok",
      unconfirmedIntent: null,
      recoveryWarning: false,
    };
  }
  return {
    labelKey: `status.${row.status}`,
    fallbackKey: "status.failed",
    tone: statusTone(row.status),
    unconfirmedIntent: null,
    recoveryWarning,
  };
}

export function extractUnmatchedPattern(sourcePath: string): string {
  const { name } = splitPath(sourcePath);
  if (!name) return "*";
  const dot = name.lastIndexOf(".");
  if (dot > 0 && dot < name.length - 1) {
    return `*.${name.slice(dot + 1).toLowerCase()}`;
  }
  return name;
}

export function applyWatchMode(
  folders: readonly Folder[],
  folderId: string,
  nextMode: WatchMode,
): Folder[] | null {
  const index = folders.findIndex((f) => f.id === folderId);
  if (index < 0 || folders[index].mode === nextMode) return null;
  return folders.map((folder, i) => (i === index ? { ...folder, mode: nextMode } : folder));
}

export function createIgnoreDrawerState(): IgnoreDrawerState {
  return { open: false, loaded: false, loading: false, before: null, text: "" };
}

export function cancelIgnoreDrawer(state: IgnoreDrawerState): IgnoreDrawerState {
  return {
    ...state,
    open: false,
    text: state.before ?? "",
    error: undefined,
  };
}

export function pruneIgnoreDrawers(
  drawers: Map<string, IgnoreDrawerState>,
  folders: readonly Folder[],
) {
  const valid = new Set(folders.map((f) => f.id));
  for (const id of drawers.keys()) {
    if (!valid.has(id)) drawers.delete(id);
  }
}

/**
 * Classifies a history row into a semantic undo-status capsule directly from
 * the backend-authoritative `row.undo_state` (single source of truth).
 */
export function undoStatusCapsule(
  row: Pick<Row, "undo_state">,
): UndoCapsule {
  switch (row.undo_state) {
    case "recovery_required":
      return { key: "journal.undo_capsule_recovery", tone: "error", canUndo: false, needsRecovery: true };
    case "undo_entry":
      return { key: "journal.undo_capsule_undo_entry", tone: "accent", canUndo: false, needsRecovery: false };
    case "not_applied":
      return { key: "journal.undo_capsule_ineligible", tone: "neutral", canUndo: false, needsRecovery: false };
    case "already_undone":
      return { key: "journal.undo_capsule_undone", tone: "neutral", canUndo: false, needsRecovery: false };
    case "trash_recovery":
      return { key: "journal.undo_capsule_trash", tone: "caution", canUndo: false, needsRecovery: false };
    case "available":
      return { key: "journal.undo_capsule_reversible", tone: "ok", canUndo: true, needsRecovery: false };
    case "not_supported":
      return { key: "journal.undo_capsule_unsupported", tone: "neutral", canUndo: false, needsRecovery: false };
  }
}
