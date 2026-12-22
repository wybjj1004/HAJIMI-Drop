import type { LocalizedMessage } from "./index.ts";
import { type Locale, translator } from "../i18n/index.ts";
import { type Item, stringify } from "./profiles.ts";

export type MessageInput = Pick<LocalizedMessage, "key"> & {
  params?: Record<string, unknown>;
};

export const choices: Record<string, string[]> = {
  comparison: ["equal", "not_equal", "less", "less_or_equal", "greater", "greater_or_equal"],
  field: ["created", "modified", "accessed"],
  attribute: ["read_only", "hidden"],
  on_error: ["stop", "skip"],
  continue_with: ["original", "copy"],
  format: ["zip", "seven_zip", "tar_gz"],
  conflict_policy: ["rename_new", "skip", "overwrite", "trash_existing"],
  mode: ["paths", "names", "files"],
  audio_tag: ["title", "artist", "album", "year", "genre", "track"],
  // 修改点(S6-04): 强制加密传输协议选项（无明文 FTP / 无明文 SMTP）
  protocol: ["sftp", "ftps_explicit", "ftps_implicit"],
  security: ["smtps", "starttls"],
};

export const listFormats = ["txt", "csv", "json", "markdown", "html"] as const;
export const playlistFormats = ["m3u8", "pls"] as const;
export const splitConflictPolicies = ["skip", "overwrite", "trash_existing"] as const;

export function fieldChoices(item: Item, key: string): readonly string[] | undefined {
  if (key === "format") {
    if (item.type === "create_list") return listFormats;
    if (item.type === "create_playlist") return playlistFormats;
    return choices.format;
  }
  if (key === "conflict_policy" && item.type === "split") {
    return splitConflictPolicies;
  }
  if (key === "tag" && item.type === "audio_tag") {
    return choices.audio_tag;
  }
  return choices[key];
}

function resolveReasonKey(
  messageKey: string,
  reason: string,
  hasKey?: (key: string) => boolean,
): string | null {
  const candidates: string[] = [];
  if (messageKey.startsWith("legacy_")) {
    candidates.push(`rules.import.${reason}`);
  } else if (messageKey.startsWith("template.")) {
    candidates.push(`rules.validation.${reason}`);
  } else if (messageKey.startsWith("planner.")) {
    candidates.push(`planner.reasons.${reason}`, `rules.validation.${reason}`);
  } else if (messageKey.startsWith("fs.")) {
    candidates.push(`fs.reasons.${reason}`, `rules.validation.${reason}`);
  } else if (messageKey.startsWith("executor.")) {
    candidates.push(`executor.reasons.${reason}`, `status.${reason}`);
  } else if (messageKey.startsWith("ledger.")) {
    candidates.push(`ledger.reasons.${reason}`);
  } else if (messageKey.startsWith("platform.")) {
    candidates.push(`platform.reasons.${reason}`);
  } else {
    candidates.push(`rules.validation.${reason}`);
  }
  candidates.push(reason);
  if (!hasKey) return candidates[0];
  return candidates.find((candidate) => hasKey(candidate)) ?? null;
}

function formatMessageWith(
  t: ReturnType<typeof translator>,
  { key, params: original }: MessageInput,
  hasKey?: (candidate: string) => boolean,
): string {
  const params: Record<string, unknown> = original ? { ...original } : {};
  const translateKnown = (candidate: string, nested?: Record<string, unknown>): string | null => {
    if (hasKey && !hasKey(candidate)) return null;
    return t(candidate, nested);
  };

  for (const index of ["rule_index", "condition_index"]) {
    if (typeof params[index] === "number") params[index]++;
  }

  if (typeof params.reason === "string") {
    const resolved = resolveReasonKey(key, params.reason, hasKey);
    if (resolved) {
      params.reason = t(resolved);
      if (key === "legacy_import.review_required") return String(params.reason);
    }
  }
  if (typeof params.category === "string") {
    const translated = translateKnown(`rules.validation.${params.category}`);
    if (translated !== null) params.category = translated;
  }
  if (typeof params.condition_type === "string") {
    const translated = translateKnown(`rules.condition.${params.condition_type}`);
    if (translated !== null) params.condition_type = translated;
  }
  if (hasKey) {
    if (typeof params.field === "string") {
      const translated = translateKnown(`rules.${params.field}`);
      if (translated !== null) params.field = translated;
    }
    if (typeof params.operation === "string") {
      const translated = translateKnown(`platform.operations.${params.operation}`);
      if (translated !== null) params.operation = translated;
    }
    for (const [paramKey, value] of Object.entries(params)) {
      if (typeof value === "boolean" || (paramKey === "committed" && (value === "true" || value === "false"))) {
        const truthy = value === true || value === "true";
        const translated = translateKnown(truthy ? "common.yes" : "common.no");
        if (translated !== null) params[paramKey] = translated;
      }
    }
  }
  if (typeof params.error_key === "string") {
    const translated = translateKnown(params.error_key, params);
    if (translated !== null) params.error_key = translated;
  }
  return t(key, params);
}

export function formatLocalizedMessage(locale: Locale, message: MessageInput): string {
  const t = translator(locale);
  const hasKey = (candidate: string) => Object.hasOwn(locale.messages, candidate);
  return formatMessageWith(t, message, hasKey);
}

export function profileText(t: ReturnType<typeof translator>) {
  function message(msg: MessageInput) {
    return formatMessageWith(t, msg);
  }

  function fields(item: Item) {
    return Object.entries(item).filter(([key]) => key !== "type").map(([key, value]) => {
      let display = value === null ? t("rules.enum.unchanged") : String(value);
      if (typeof value === "boolean") display = t(`rules.${value ? "enabled" : "disabled"}`);
      else if (value !== null && fieldChoices(item, key)) display = t(`rules.enum.${value}`);
      else if (Array.isArray(value)) display = stringify(value);
      return `${t(`rules.action_fields.${key}`)} · ${display}`;
    }).join("\n");
  }
  return { message, fields };
}
