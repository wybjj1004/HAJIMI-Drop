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

export function summarizeActions(
  rule: Rule,
  actionName: (kind: string, permanent?: boolean) => string,
): { label: string; destination?: string; permanentDelete: boolean } {
  const label = rule.actions.map((a) => actionName(a.type, a.permanent === true)).join(" → ");
  let destination: string | undefined;
  for (let i = rule.actions.length - 1; i >= 0; i--) {
    const a = rule.actions[i];
    const target = typeof a.destination === "string"
      ? a.destination.trim()
      : typeof a.template === "string"
      ? a.template.trim()
      : "";
    if (target) {
      destination = target;
      break;
    }
  }
  const permanentDelete = rule.actions.some((a) => a.type === "delete" && a.permanent === true);
  return { label, destination, permanentDelete };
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
 * Classifies a history row into a semantic undo-status capsule.
 * Mirrors `undoHint` strictly so unsupported or unverified rows never look undoable.
 */
export function undoStatusCapsule(
  row: Pick<Row, "action" | "phase" | "status" | "committed" | "uncertain" | "claimed">,
): UndoCapsule {
  if (row.uncertain) {
    return { key: "journal.undo_capsule_recovery", tone: "error", canUndo: false, needsRecovery: true };
  }
  if (row.phase === "undo") {
    return { key: "journal.undo_capsule_undo_entry", tone: "accent", canUndo: false, needsRecovery: false };
  }
  if (row.phase !== "execution" || row.status !== "succeeded" || !row.committed) {
    return { key: "journal.undo_capsule_ineligible", tone: "neutral", canUndo: false, needsRecovery: false };
  }
  if (row.claimed) {
    return { key: "journal.undo_capsule_undone", tone: "neutral", canUndo: false, needsRecovery: false };
  }
  if (row.action === "action.delete_trash") {
    return { key: "journal.undo_capsule_trash", tone: "caution", canUndo: false, needsRecovery: false };
  }
  if (["action.copy", "action.move", "action.rename"].includes(row.action)) {
    return { key: "journal.undo_capsule_reversible", tone: "ok", canUndo: true, needsRecovery: false };
  }
  return { key: "journal.undo_capsule_unsupported", tone: "neutral", canUndo: false, needsRecovery: false };
}
