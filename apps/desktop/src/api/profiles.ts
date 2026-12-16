import { invoke } from "@tauri-apps/api/core";
import type { LocalizedMessage } from "./index";

export type Item = { type: string; [key: string]: unknown };
export type Rule = {
  id: string;
  name: string;
  enabled: boolean;
  target_kind: string;
  filter_mode: string;
  conditions: Item[];
  actions: Item[];
  continue_matching: boolean;
};
export type Profile = { schema_version: number; id: string; name: string; rules: Rule[] };
export type State = { profiles: [string, string][]; path: string | null; json: string | null };
type Warning = { entry_index: number | null; message: LocalizedMessage };
type Preview = { json: string; warnings: Warning[] };

// Rust serializes signed/unsigned 64-bit values as JSON numbers, including inside
// opaque actions. Older WebViews must refuse unsafe round trips rather than round.
export function parse(json: string): Profile {
  return JSON.parse(json, (_, value, context?: { source: string }) => {
    if (typeof value !== "number" || Number.isSafeInteger(value)) return value;
    if (!context?.source) throw "rules.precision";
    return /^-?\d+$/.test(context.source) ? BigInt(context.source) : value;
  });
}

export function stringify(value: unknown) {
  return JSON.stringify(value ?? null, (_, field) => {
    if (typeof field !== "bigint") return field;
    const raw = (JSON as JSON & { rawJSON?: (n: string) => unknown }).rawJSON;
    if (!raw) throw "rules.precision";
    return raw(String(field));
  });
}

function normalizeRuleIntegers(rule: Rule) {
  for (const c of rule.conditions) {
    const key = c.type === "size" ? "bytes" : c.type === "date" ? "unix_seconds" : null;
    if (key && typeof c[key] === "string") {
      if (!/^-?\d+$/.test(c[key])) throw "rules.integer";
      const n = BigInt(c[key]);
      if (key === "bytes" ? BigInt.asUintN(64, n) !== n : BigInt.asIntN(64, n) !== n) throw "rules.integer";
      c[key] = Number.isSafeInteger(Number(n)) ? Number(n) : n;
    }
  }
}

export function encode(profile: Profile) {
  const copy = structuredClone(profile);
  for (const rule of copy.rules) normalizeRuleIntegers(rule);
  return stringify(copy);
}

export function encodeRule(rule: Rule) {
  const copy = structuredClone(rule);
  normalizeRuleIntegers(copy);
  return stringify(copy);
}

export function decodeFile(bytes: Uint8Array) {
  const encoding = bytes[0] === 255 && bytes[1] === 254
    ? "utf-16le"
    : bytes[0] === 254 && bytes[1] === 255
    ? "utf-16be"
    : "utf-8";
  return new TextDecoder(encoding, { fatal: true }).decode(bytes);
}

export const getProfiles = () => invoke<State>("get_profiles");
export const copyRuleToProfile = (targetProfileId: string, rule: Rule) =>
  invoke<string>("copy_rule_to_profile", { targetProfileId, ruleJson: encodeRule(rule) });

export function move<T>(items: T[], from: number, to: number) {
  if (from >= 0 && from < items.length && to >= 0 && to < items.length) {
    items.splice(to, 0, items.splice(from, 1)[0]);
  }
}

export const actions = ["rename", "move", "copy", "compress", "extract", "delete", "ignore"];
export function action(type: string): Item {
  const item: Item = { type, on_error: "stop" };
  if (type === "ignore") return item;
  if (type === "delete") return { ...item, permanent: false };
  item.conflict_policy = "rename_new";
  if (type === "rename") return { ...item, template: "{counter}-{filename}" };
  item.destination = "";
  if (type === "copy") item.continue_with = "original";
  if (type === "compress") item.format = "zip";
  return item;
}

export const conditions = [
  "name_glob",
  "name_regex",
  "extension",
  "path_glob",
  "size",
  "date",
  "attribute",
  "hash_sha256",
  "text_contains",
  "exif",
];
export function condition(type: string): Item {
  switch (type) {
    case "size":
      return { type, comparison: "greater", bytes: 0 };
    case "date":
      return { type, field: "modified", comparison: "greater", unix_seconds: 0 };
    case "attribute":
      return { type, attribute: "read_only", value: true };
    case "hash_sha256":
      return { type, value: "" };
    case "exif":
      return { type, tag: "Make", value: "" };
    case "text_contains":
      return { type, value: "", case_sensitive: false };
    case "extension":
      return { type, values: ["txt"], case_sensitive: false };
    default:
      return { type, pattern: type === "name_regex" ? ".*" : "*", case_sensitive: false };
  }
}

function unique(prefix: string, ids: string[]) {
  let i = 1;
  while (ids.includes(`${prefix}-${i}`)) i++;
  return `${prefix}-${i}`;
}

export function newRule(profile: Profile, name: string): Rule {
  return {
    id: unique("rule", profile.rules.map((r) => r.id)),
    name,
    enabled: true,
    target_kind: "file",
    filter_mode: "all",
    conditions: [condition("name_glob")],
    actions: [action("ignore")],
    continue_matching: false,
  };
}

export const PROFILE_DRAFT_KEY = "hajimi.profile-draft.v1";

export type DraftStorage = Pick<Storage, "getItem" | "setItem" | "removeItem">;

export function clearProfileDraft(storage: DraftStorage): boolean {
  try {
    storage.removeItem(PROFILE_DRAFT_KEY);
    return true;
  } catch {
    return false;
  }
}

export function writeProfileDraft(storage: DraftStorage, backup: string | null): boolean {
  try {
    if (backup) storage.setItem(PROFILE_DRAFT_KEY, backup);
    else storage.removeItem(PROFILE_DRAFT_KEY);
    return true;
  } catch {
    return false;
  }
}

export function loadProfileEditorWithDraft(
  state: State,
  storage: DraftStorage,
  options: { discardDraft?: boolean } = {},
): { editor: ProfileEditor; restored: boolean; storageFailed: boolean; healedCorruptDraft: boolean } {
  if (options.discardDraft) {
    const cleared = clearProfileDraft(storage);
    return {
      editor: new ProfileEditor(state, null),
      restored: false,
      storageFailed: !cleared,
      healedCorruptDraft: false,
    };
  }
  let backup: string | null = null;
  let storageFailed = false;
  try {
    backup = storage.getItem(PROFILE_DRAFT_KEY);
  } catch {
    storageFailed = true;
  }
  if (!backup) {
    return {
      editor: new ProfileEditor(state, null),
      restored: false,
      storageFailed,
      healedCorruptDraft: false,
    };
  }
  try {
    const editor = new ProfileEditor(state, backup);
    return { editor, restored: true, storageFailed, healedCorruptDraft: false };
  } catch (error) {
    if (error === "rules.precision") throw error;
    clearProfileDraft(storage);
    return {
      editor: new ProfileEditor(state, null),
      restored: false,
      storageFailed,
      healedCorruptDraft: true,
    };
  }
}

export class ProfileEditor {
  state: State;
  draft?: Profile;
  creating = false;
  importing?: { warnings: Warning[]; legacy: boolean };
  private base: string;
  conflict = false;

  constructor(state: State, backup?: string | null) {
    this.state = state;
    this.draft = state.json ? parse(state.json) : undefined;
    this.base = stringify(this.draft);
    if (backup) {
      const restored = JSON.parse(backup);
      if (!restored || typeof restored !== "object" || typeof restored.draft !== "string") {
        throw new Error("corrupt_draft");
      }
      if (
        restored.importing !== undefined
        && (
          !restored.importing
          || typeof restored.importing !== "object"
          || !Array.isArray(restored.importing.warnings)
          || typeof restored.importing.legacy !== "boolean"
        )
      ) {
        throw new Error("corrupt_draft");
      }
      const parsedDraft = parse(restored.draft);
      if (
        !parsedDraft
        || typeof parsedDraft !== "object"
        || typeof parsedDraft.id !== "string"
        || typeof parsedDraft.name !== "string"
        || !Array.isArray(parsedDraft.rules)
      ) {
        throw new Error("corrupt_draft");
      }
      this.draft = parsedDraft;
      this.creating = restored.creating === true;
      this.conflict = restored.conflict === true;
      this.importing = restored.importing;
      if (restored.expected !== state.json) {
        this.conflict = true;
        this.creating = true;
        this.draft.id = unique(this.draft.id, state.profiles.map(([id]) => id));
      }
    }
  }

  get dirty() {
    return this.conflict || this.creating || this.base !== stringify(this.draft);
  }
  backup() {
    if (!this.dirty || !this.draft) return null;
    return JSON.stringify({
      expected: this.state.json,
      creating: this.creating,
      conflict: this.conflict,
      importing: this.importing,
      draft: stringify(this.draft),
    });
  }
  private clean() {
    if (this.dirty) throw "rules.dirty";
  }
  private accept(state: State) {
    const draft = state.json ? parse(state.json) : undefined;
    this.base = stringify(draft);
    this.state = state;
    this.draft = draft;
    this.creating = false;
    this.conflict = false;
    this.importing = undefined;
  }
  discard() {
    this.accept(this.state);
  }
  create(name: string) {
    this.clean();
    this.draft = {
      schema_version: 1,
      id: unique("profile", this.state.profiles.map(([id]) => id)),
      name,
      rules: [],
    };
    this.creating = true;
  }
  async select(id: string) {
    this.clean();
    let state: State;
    try {
      state = await invoke<State>("select_profile", { id, expected: this.state.json });
    } catch (error) {
      await this.captureConflict(error);
      throw error;
    }
    this.clean();
    this.accept(state);
  }
  async preview(text: string, legacy: boolean) {
    if (this.conflict) throw "rules.conflict";
    this.clean();
    const result = await invoke<Preview>("preview_profile_import", { text, legacy });
    this.clean();
    const draft = parse(result.json);
    const ids = this.state.profiles.map(([id]) => id);
    if (ids.includes(draft.id)) draft.id = unique(draft.id, ids);
    this.draft = draft;
    this.creating = true;
    this.importing = { warnings: result.warnings, legacy };
  }
  async save() {
    if (this.conflict) throw "rules.conflict";
    if (!this.draft) throw "drop.profile_unavailable";
    const json = encode(this.draft);
    let state: State;
    try {
      state = await invoke<State>("save_profile", { json, create: this.creating, expected: this.state.json });
    } catch (error) {
      await this.captureConflict(error);
      throw error;
    }
    if (encode(this.draft) !== json) throw "rules.changed";
    this.accept(state);
  }
  async export() {
    this.clean();
    if (!this.state.json) throw "drop.profile_unavailable";
    return invoke<string>("export_profile", { expected: this.state.json });
  }

  private async captureConflict(error: unknown) {
    if ((error as { key?: string } | null)?.key !== "rules.changed") return;
    this.conflict = true;
    try {
      this.state = await getProfiles();
    } catch { /* Keep the original expected snapshot; a later explicit retry will recheck it. */ }
  }

  forkDraft() {
    if (!this.conflict || !this.draft) throw "rules.conflict";
    const ids = this.state.profiles.map(([id]) => id);
    if (ids.includes(this.draft.id)) this.draft.id = unique(this.draft.id, ids);
    this.creating = true;
    this.conflict = false;
  }
}
