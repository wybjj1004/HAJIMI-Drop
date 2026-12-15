import type { LocalizedMessage } from "./index";
import type { translator } from "../i18n/index";
import { type Item, stringify } from "./profiles.ts";

export const choices: Record<string, string[]> = {
  comparison: ["equal", "not_equal", "less", "less_or_equal", "greater", "greater_or_equal"],
  field: ["created", "modified", "accessed"],
  attribute: ["read_only", "hidden"],
  on_error: ["stop", "skip"],
  continue_with: ["original", "copy"],
  format: ["zip", "seven_zip", "tar_gz"],
  conflict_policy: ["rename_new", "skip", "overwrite", "trash_existing"],
};

export function profileText(t: ReturnType<typeof translator>) {
  function message({ key, params: original }: LocalizedMessage) {
    const params = { ...original };
    if (typeof params.reason === "string") {
      const group = key.startsWith("legacy_") ? "import" : "validation";
      params.reason = t(`rules.${group}.${params.reason}`);
      if (key === "legacy_import.review_required") return String(params.reason);
    }
    if (typeof params.category === "string") params.category = t(`rules.validation.${params.category}`);
    if (typeof params.condition_type === "string") {
      params.condition_type = t(`rules.condition.${params.condition_type}`);
    }
    for (const index of ["rule_index", "condition_index"]) {
      if (typeof params[index] === "number") params[index]++;
    }
    if (typeof params.error_key === "string") params.error_key = t(params.error_key, params);
    return t(key, params);
  }

  function fields(item: Item) {
    return Object.entries(item).filter(([key]) => key !== "type").map(([key, value]) => {
      let display = String(value);
      if (typeof value === "boolean") display = t(`rules.${value ? "enabled" : "disabled"}`);
      else if (choices[key]) display = t(`rules.enum.${value}`);
      else if (Array.isArray(value)) display = stringify(value);
      return `${t(`rules.action_fields.${key}`)} · ${display}`;
    }).join("\n");
  }
  return { message, fields };
}
