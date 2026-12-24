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

function parseBoundedInteger(raw: string, signed: boolean): number | bigint {
  const trimmed = raw.trim();
  if (!/^-?\d+$/.test(trimmed)) throw "rules.integer";
  const n = BigInt(trimmed);
  if (signed ? BigInt.asIntN(64, n) !== n : BigInt.asUintN(64, n) !== n) throw "rules.integer";
  return Number.isSafeInteger(Number(n)) ? Number(n) : n;
}

function normalizeRuleIntegers(rule: Rule) {
  for (const c of rule.conditions) {
    const key = c.type === "size" ? "bytes" : c.type === "date" ? "unix_seconds" : null;
    if (key && typeof c[key] === "string") {
      c[key] = parseBoundedInteger(c[key], key !== "bytes");
    }
  }
  for (const a of rule.actions) {
    if (a.type === "split" && typeof a.chunk_bytes === "string") {
      a.chunk_bytes = parseBoundedInteger(a.chunk_bytes, false);
    } else if (a.type === "change_properties") {
      if (typeof a.modified_unix_seconds === "string") {
        const trimmed = a.modified_unix_seconds.trim();
        a.modified_unix_seconds = trimmed.length === 0 ? null : parseBoundedInteger(trimmed, true);
      }
    } else if (a.type === "upload" || a.type === "send_mail") {
      // 修改点(S6-04): 规范化网络动作端口为 1..=65535 整数，并在非 SFTP 协议下清理 host_key_sha256
      if (typeof a.port === "string") {
        const parsed = parseBoundedInteger(a.port, false);
        if (typeof parsed !== "number" || parsed < 1 || parsed > 65535) throw "rules.integer";
        a.port = parsed;
      }
      if (a.type === "upload") {
        // 修改点(Phase B1): 对称规范化 SFTP host_key_sha256 与 FTPS tls_cert_sha256（切协议自动清零另一方，空白转 null）
        if (a.protocol !== "sftp") {
          a.host_key_sha256 = null;
          if (typeof a.tls_cert_sha256 === "string") {
            const trimmed = a.tls_cert_sha256.trim();
            a.tls_cert_sha256 = trimmed.length === 0 ? null : trimmed;
          }
        } else {
          a.tls_cert_sha256 = null;
          if (typeof a.host_key_sha256 === "string") {
            const trimmed = a.host_key_sha256.trim();
            a.host_key_sha256 = trimmed.length === 0 ? null : trimmed;
          }
        }
      }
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

export const actions = [
  "rename",
  "move",
  "copy",
  "compress",
  "extract",
  "delete",
  "ignore",
  "encrypt",
  "decrypt",
  "split",
  "join",
  "create_shortcut",
  "copy_to_clipboard",
  "change_properties",
  "print",
  "open_with",
  "create_list",
  "create_playlist",
  "create_gallery",
  // 修改点(S6-04): 补齐 21/21 动作：强制加密远程上传与加密邮件发送
  "upload",
  "send_mail",
];
export function action(type: string): Item {
  const base: Item = { type, on_error: "stop" };
  switch (type) {
    case "ignore":
    case "print":
      return base;
    case "delete":
      return { ...base, permanent: false };
    case "rename":
      return { ...base, template: "{counter}-{filename}", conflict_policy: "rename_new" };
    case "copy":
      return { ...base, destination: "", conflict_policy: "rename_new", continue_with: "original" };
    case "compress":
      return { ...base, destination: "", format: "zip", conflict_policy: "rename_new" };
    case "move":
    case "extract":
      return { ...base, destination: "", conflict_policy: "rename_new" };
    case "encrypt":
    case "decrypt":
      return { ...base, destination: "", secret_ref: "", delete_source: false, conflict_policy: "rename_new" };
    case "split":
      // Planner rejects rename_new on split part collisions; default safely to skip.
      return {
        ...base,
        destination_dir: "",
        chunk_bytes: 10_485_760,
        delete_source: false,
        conflict_policy: "skip",
      };
    case "join":
      return { ...base, destination: "", delete_parts: false, conflict_policy: "rename_new" };
    case "create_shortcut":
      return { ...base, destination: "", arguments: "", description: "", conflict_policy: "rename_new" };
    case "copy_to_clipboard":
      return { ...base, mode: "paths" };
    case "change_properties":
      return { ...base, read_only: null, hidden: null, modified_unix_seconds: null };
    case "open_with":
      return { ...base, executable: "", arguments: [] };
    case "create_list":
      return { ...base, destination: "", format: "txt", conflict_policy: "rename_new" };
    case "create_playlist":
      return { ...base, destination: "", format: "m3u8", conflict_policy: "rename_new" };
    case "create_gallery":
      return { ...base, destination: "", title: "", conflict_policy: "rename_new" };
    case "upload":
      // 修改点(S6-04 + Phase B1): 默认强制加密上传为 SFTP，禁止明文 FTP，并预留可选 FTPS tls_cert_sha256 字段
      return {
        ...base,
        protocol: "sftp",
        host: "",
        port: 22,
        username: "",
        remote_path: "/uploads/{filename}",
        secret_ref: "",
        host_key_sha256: "",
        tls_cert_sha256: null,
        overwrite: false,
      };
    case "send_mail":
      // 修改点(S6-04): 默认强制加密发信为 SMTPS，禁止明文 SMTP
      return {
        ...base,
        security: "smtps",
        host: "",
        port: 465,
        username: "",
        from: "",
        to: [],
        subject: "[HAJIMI-Drop] {filename}",
        body: "{filename}",
        attach_source: true,
        secret_ref: "",
      };
    default:
      return { ...base, destination: "", conflict_policy: "rename_new" };
  }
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
  "audio_tag",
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
    case "audio_tag":
      return { type, tag: "artist", value: "", case_sensitive: false };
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
  // 修改点(内置预设): 支持创建配置时可选指定 ID 前缀与预填充规则列表，保持原有 create(name) 调用 100% 兼容
  create(name: string, options?: { idPrefix?: string; rules?: Rule[] }) {
    this.clean();
    this.draft = {
      schema_version: 1,
      id: unique(options?.idPrefix?.trim() || "profile", this.state.profiles.map(([id]) => id)),
      name,
      rules: options?.rules ? structuredClone(options.rules) : [],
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
  // 修改点(安全删除配置): 删除当前已保存配置，调用 IPC delete_profile 并同步自身 state/draft；
  // 拦截冲突/脏草稿/空配置，过期返回 rules.changed 时捕获冲突并刷新基准快照。
  async remove(): Promise<void> {
    if (this.conflict) throw "rules.conflict";
    this.clean();
    if (!this.state.json || !this.draft) throw "drop.profile_unavailable";
    const expected = this.state.json;
    const id = this.draft.id;
    let state: State;
    try {
      state = await invoke<State>("delete_profile", { id, expected });
    } catch (error) {
      await this.captureConflict(error);
      throw error;
    }
    if (this.dirty) {
      // 后端删除已提交，但请求期间草稿被并发修改：同步最新后端基准并转入冲突态保护本地草稿。
      this.state = state;
      this.conflict = true;
      throw "rules.dirty";
    }
    this.accept(state);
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
