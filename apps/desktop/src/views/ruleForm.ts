import { action, actions, type Item, type Profile, type Rule } from "../api/profiles.ts";
import type { TranslateFn } from "./viewFormat.ts";

export type PlaceholderItem = {
  token: string;
  labelKey: string;
  example: string;
};

export type PlaceholderGroup = {
  id: "file" | "date" | "exif" | "id3" | "meta";
  labelKey: string;
  noteKey?: string;
  items: readonly PlaceholderItem[];
};

// Every token here is accepted by hajimi-core::Template::parse.
export const PLACEHOLDER_GROUPS: readonly PlaceholderGroup[] = [
  {
    id: "file",
    labelKey: "rules.placeholder_group_file",
    items: [
      { token: "{filename}", labelKey: "rules.filename", example: "report.pdf" },
      { token: "{name}", labelKey: "rules.name", example: "report" },
      // 修改点(Phase B4): 暴露常用大小写修饰符供一键插入
      { token: "{name:lower}", labelKey: "rules.placeholder_name_lower", example: "report" },
      { token: "{name:upper}", labelKey: "rules.placeholder_name_upper", example: "REPORT" },
      { token: "{ext}", labelKey: "rules.ext", example: "pdf" },
      { token: "{ext:lower}", labelKey: "rules.placeholder_ext_lower", example: "pdf" },
      { token: "{parent}", labelKey: "rules.parent", example: "Downloads" },
    ],
  },
  {
    id: "date",
    labelKey: "rules.placeholder_group_date",
    items: [
      { token: "{date:YYYY-MM-DD}", labelKey: "rules.date", example: "2026-12-16" },
      { token: "{date:YYYY-MM}", labelKey: "rules.placeholder_date_ym", example: "2026-12" },
      { token: "{modified:YYYY-MM-DD}", labelKey: "rules.modified", example: "2026-12-16" },
      { token: "{modified:YYYY-MM}", labelKey: "rules.placeholder_modified_ym", example: "2026-12" },
      { token: "{created:YYYY-MM-DD}", labelKey: "rules.created", example: "2026-12-16" },
      { token: "{created:YYYY}", labelKey: "rules.placeholder_created_y", example: "2026" },
    ],
  },
  {
    id: "exif",
    labelKey: "rules.placeholder_group_exif",
    noteKey: "rules.placeholder_exif_note",
    items: [
      { token: "{exif:make}", labelKey: "rules.placeholder_exif_make", example: "Canon" },
      { token: "{exif:model}", labelKey: "rules.placeholder_exif_model", example: "EOS R6" },
      { token: "{exif:date}", labelKey: "rules.placeholder_exif_date", example: "2026-12-16" },
    ],
  },
  {
    id: "id3",
    labelKey: "rules.placeholder_group_id3",
    items: [
      { token: "{id3:title}", labelKey: "rules.enum.title", example: "Track 01" },
      { token: "{id3:artist}", labelKey: "rules.enum.artist", example: "Artist" },
      { token: "{id3:album}", labelKey: "rules.enum.album", example: "Album" },
      { token: "{id3:year}", labelKey: "rules.enum.year", example: "2026" },
      { token: "{id3:genre}", labelKey: "rules.enum.genre", example: "Jazz" },
      { token: "{id3:track}", labelKey: "rules.enum.track", example: "01" },
    ],
  },
  {
    id: "meta",
    labelKey: "rules.placeholder_group_meta",
    items: [
      { token: "{counter}", labelKey: "rules.counter", example: "1" },
      // 修改点(Phase B4): 暴露 4 位零填充序号占位符
      { token: "{counter:04}", labelKey: "rules.placeholder_counter_pad4", example: "0001" },
      { token: "{hash}", labelKey: "rules.hash", example: "a1b2c3d4" },
    ],
  },
];

export type QuickMatchState = {
  pattern: string;
  isRegex: boolean;
  conditionIndex: number;
};

export type QuickActionState = {
  type: string;
  supported: boolean;
  targetKey: "destination" | "destination_dir" | "template" | "executable" | null;
  targetValue: string;
  format: string | null;
  permanent: boolean;
};

export const QUICK_ACTIONS = [
  "move",
  "copy",
  "rename",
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
  // 修改点(S6-04): 快速动作列表纳入加密上传与加密发信
  "upload",
  "send_mail",
] as const;

// 修改点(Step 4 规则添加与编辑重构): 为动作与条件提供分类分组元数据，驱动固定高度可滚动分类选择器，
// 替代 21 项平铺巨长原生下拉框。
export type PickerGroup = {
  id: string;
  labelKey: string;
  items: readonly string[];
};

export const ACTION_GROUPS: readonly PickerGroup[] = [
  {
    id: "organize",
    labelKey: "rules.action_group_organize",
    items: ["move", "copy", "rename", "delete", "ignore"],
  },
  {
    id: "archive",
    labelKey: "rules.action_group_archive",
    items: ["compress", "extract", "split", "join"],
  },
  {
    id: "security_net",
    labelKey: "rules.action_group_security_net",
    items: ["encrypt", "decrypt", "upload", "send_mail"],
  },
  {
    id: "lists",
    labelKey: "rules.action_group_lists",
    items: ["create_shortcut", "create_list", "create_playlist", "create_gallery"],
  },
  {
    id: "system",
    labelKey: "rules.action_group_system",
    items: ["copy_to_clipboard", "change_properties", "print", "open_with"],
  },
];

export const CONDITION_GROUPS: readonly PickerGroup[] = [
  {
    id: "name_path",
    labelKey: "rules.condition_group_name_path",
    items: ["name_glob", "name_regex", "extension", "path_glob"],
  },
  {
    id: "file_meta",
    labelKey: "rules.condition_group_file_meta",
    items: ["size", "date", "attribute", "hash_sha256"],
  },
  {
    id: "content_media",
    labelKey: "rules.condition_group_content_media",
    items: ["text_contains", "exif", "audio_tag"],
  },
];

// 修改点(Step 4): 需要在高级标签补充凭据/主机/属性等参数的动作集合（修复 upload/send_mail 基础页空白无提示）。
export const ACTION_NEEDS_ADVANCED = new Set<string>([
  "encrypt",
  "decrypt",
  "split",
  "copy_to_clipboard",
  "change_properties",
  "upload",
  "send_mail",
]);

const DESTINATION_ACTIONS = new Set([
  "move",
  "copy",
  "compress",
  "extract",
  "encrypt",
  "decrypt",
  "join",
  "create_shortcut",
  "create_list",
  "create_playlist",
  "create_gallery",
]);

const FORMAT_ACTIONS = new Set(["compress", "create_list", "create_playlist"]);

export function findPrimaryMatchIndex(rule: Rule): number {
  return rule.conditions.findIndex((c) => c.type === "name_glob" || c.type === "name_regex");
}

export function readQuickMatch(rule: Rule): QuickMatchState {
  const index = findPrimaryMatchIndex(rule);
  if (index < 0) {
    return { pattern: "", isRegex: false, conditionIndex: -1 };
  }
  const item = rule.conditions[index];
  return {
    pattern: typeof item.pattern === "string" ? item.pattern : "",
    isRegex: item.type === "name_regex",
    conditionIndex: index,
  };
}

export type QuickMatchChange = "unchanged" | "updated" | "inserted" | "removed";

/**
 * Losslessly updates the primary match condition (first name_glob/name_regex)
 * without touching any other advanced conditions (size, date, exif, etc.).
 * Clearing the field removes the primary match condition instead of leaving an
 * empty pattern that breaks FilterMode::All rules.
 */
export function writeQuickMatch(rule: Rule, pattern: string, isRegex: boolean): QuickMatchChange {
  const targetType = isRegex ? "name_regex" : "name_glob";
  const index = findPrimaryMatchIndex(rule);
  if (pattern.trim().length === 0) {
    if (index >= 0) {
      rule.conditions.splice(index, 1);
      return "removed";
    }
    return "unchanged";
  }
  if (index >= 0) {
    const existing = rule.conditions[index];
    const changed = existing.type !== targetType || existing.pattern !== pattern;
    existing.type = targetType;
    existing.pattern = pattern;
    if (typeof existing.case_sensitive !== "boolean") {
      existing.case_sensitive = false;
    }
    return changed ? "updated" : "unchanged";
  }
  rule.conditions.unshift({ type: targetType, pattern, case_sensitive: false });
  return "inserted";
}

export function readQuickAction(rule: Rule): QuickActionState {
  const primary = rule.actions[0];
  if (!primary) {
    return {
      type: "ignore",
      supported: true,
      targetKey: null,
      targetValue: "",
      format: null,
      permanent: false,
    };
  }
  const supported = actions.includes(primary.type);
  const targetKey = !supported
    ? null
    : primary.type === "rename"
    ? "template"
    : primary.type === "split"
    ? "destination_dir"
    : primary.type === "open_with"
    ? "executable"
    : DESTINATION_ACTIONS.has(primary.type)
    ? "destination"
    : null;
  const targetValue = targetKey && typeof primary[targetKey] === "string" ? String(primary[targetKey]) : "";
  const format = FORMAT_ACTIONS.has(primary.type) && typeof primary.format === "string" ? primary.format : null;
  const permanent = primary.type === "delete" && primary.permanent === true;
  return {
    type: primary.type,
    supported,
    targetKey,
    targetValue,
    format,
    permanent,
  };
}

/**
 * Replaces only action[0], preserving action[1..], safe policies and compatible move/copy targets.
 */
export function setQuickActionType(rule: Rule, nextType: string): void {
  const current = rule.actions[0];
  if (current?.type === nextType) return;
  const next = action(nextType);
  if (current) {
    const sameTargetKind = (current.type === "move" && nextType === "copy")
      || (current.type === "copy" && nextType === "move");
    if (sameTargetKind && "destination" in next && typeof current.destination === "string" && current.destination.trim()) {
      next.destination = current.destination;
    }
    if (
      "conflict_policy" in next
      && typeof current.conflict_policy === "string"
      && !["overwrite", "trash_existing"].includes(current.conflict_policy)
      && !(nextType === "split" && current.conflict_policy === "rename_new")
    ) {
      next.conflict_policy = current.conflict_policy;
    }
    if ("on_error" in next && typeof current.on_error === "string") {
      next.on_error = current.on_error;
    }
  }
  if (rule.actions.length === 0) {
    rule.actions.push(next);
  } else {
    rule.actions[0] = next;
  }
}

export function writeQuickTarget(rule: Rule, value: string): void {
  const state = readQuickAction(rule);
  if (!state.targetKey || !rule.actions[0]) return;
  rule.actions[0][state.targetKey] = value;
}

export function writeQuickCompressFormat(rule: Rule, format: string): void {
  const primary = rule.actions[0];
  if (!primary || !FORMAT_ACTIONS.has(primary.type)) return;
  primary.format = format;
}

export function writeQuickDeletePermanent(rule: Rule, permanent: boolean): void {
  const primary = rule.actions[0];
  if (!primary || primary.type !== "delete") return;
  primary.permanent = permanent;
}

export function hasAdvancedConfig(rule: Rule): boolean {
  const primaryIdx = findPrimaryMatchIndex(rule);
  const extraConditions = rule.conditions.filter((_, i) => i !== primaryIdx).length;
  return (
    rule.actions.some((item) => item.delete_source === true || item.delete_parts === true
      || item.conflict_policy === "overwrite" || item.conflict_policy === "trash_existing"
      || ["encrypt", "decrypt", "split", "copy_to_clipboard", "change_properties", "open_with", "upload", "send_mail"].includes(item.type))
    || extraConditions > 0
    || rule.actions.length > 1
    || rule.filter_mode !== "all"
    || rule.target_kind !== "file"
    || rule.continue_matching
    || (rule.actions[0] !== undefined && !actions.includes(rule.actions[0].type))
  );
}

export function insertPlaceholderAt(
  current: string,
  token: string,
  start?: number | null,
  end?: number | null,
): { value: string; cursor: number } {
  const s = typeof start === "number" && start >= 0 ? Math.min(start, current.length) : current.length;
  const e = typeof end === "number" && end >= s ? Math.min(end, current.length) : s;
  const value = `${current.slice(0, s)}${token}${current.slice(e)}`;
  return { value, cursor: s + token.length };
}

export function extractInitialDir(value: string): string | null {
  const trimmed = value.trim();
  if (!trimmed) return null;
  const brace = trimmed.indexOf("{");
  const prefix = brace >= 0 ? trimmed.slice(0, brace) : trimmed;
  const sep = Math.max(prefix.lastIndexOf("\\"), prefix.lastIndexOf("/"));
  if (sep < 0) return null;
  const dir = prefix.slice(0, sep + 1);
  return /^[A-Za-z]:[\\/]/.test(dir) ? dir : null;
}

function archiveExtension(format?: string | null): string {
  if (format === "seven_zip") return "7z";
  if (format === "tar_gz") return "tar.gz";
  return "zip";
}

export function applyPickedFolder(
  currentValue: string,
  pickedDir: string,
  actionType: string,
  format?: string | null,
): string {
  const trimmed = pickedDir.trim();
  if (!trimmed || (!DESTINATION_ACTIONS.has(actionType) && actionType !== "split")) return currentValue;
  const isDriveRoot = /^[A-Za-z]:[\\/]?$/.test(trimmed);
  const cleanDir = isDriveRoot
    ? `${trimmed.slice(0, 2)}\\`
    : trimmed.replace(/[\\/]+$/, "");
  if (actionType === "extract" || actionType === "split") {
    return cleanDir;
  }
  const join = (leaf: string) => (cleanDir.endsWith("\\") || cleanDir.endsWith("/") ? `${cleanDir}${leaf}` : `${cleanDir}\\${leaf}`);
  const cur = currentValue.trim();
  const sep = Math.max(cur.lastIndexOf("\\"), cur.lastIndexOf("/"));
  const existingLeaf = sep >= 0 ? cur.slice(sep + 1) : "";
  if (actionType === "compress") {
    if (existingLeaf.toLowerCase().endsWith(`.${archiveExtension(format)}`)) {
      return join(existingLeaf);
    }
    return join(`{name}.${archiveExtension(format)}`);
  }
  if (actionType === "create_list") {
    const ext = format === "markdown" ? "md" : (format || "txt");
    return join(existingLeaf && existingLeaf.toLowerCase().endsWith(`.${ext}`) ? existingLeaf : `list.${ext}`);
  }
  if (actionType === "create_playlist") {
    const ext = format === "pls" ? "pls" : "m3u8";
    return join(existingLeaf && existingLeaf.toLowerCase().endsWith(`.${ext}`) ? existingLeaf : `playlist.${ext}`);
  }
  if (actionType === "create_gallery") {
    return join(existingLeaf?.toLowerCase().endsWith(".html") ? existingLeaf : "gallery.html");
  }
  if (actionType === "encrypt") {
    return join(/\.enc$/i.test(existingLeaf) ? existingLeaf : "{filename}.hajimi.enc");
  }
  if (actionType === "create_shortcut") {
    return join(/\.lnk$/i.test(existingLeaf) ? existingLeaf : "{name}.lnk");
  }
  if (existingLeaf && existingLeaf.includes("{")) {
    return join(existingLeaf);
  }
  return join("{filename}");
}

export function uniqueRuleId(base: string, existingIds: readonly string[]): string {
  const clean = base.trim() || "rule";
  if (!existingIds.includes(clean)) return clean;
  let i = 2;
  while (existingIds.includes(`${clean}-${i}`)) i++;
  return `${clean}-${i}`;
}

export function duplicateRule(profile: Profile, source: Rule, copySuffix: string): Rule {
  const cloned = structuredClone(source);
  cloned.id = uniqueRuleId(source.id, profile.rules.map((r) => r.id));
  cloned.name = `${source.name} (${copySuffix})`;
  const index = profile.rules.indexOf(source);
  if (index >= 0) {
    profile.rules.splice(index + 1, 0, cloned);
  } else {
    profile.rules.push(cloned);
  }
  return cloned;
}

export function createRuleForPattern(profile: Profile, pattern: string, name: string): Rule {
  const id = uniqueRuleId("rule", profile.rules.map((r) => r.id));
  const moveAction: Item = action("move");
  return {
    id,
    name,
    enabled: true,
    target_kind: "file",
    filter_mode: "all",
    conditions: [{ type: "name_glob", pattern, case_sensitive: false }],
    actions: [moveAction],
    continue_matching: false,
  };
}

export type StarterTemplateId = "by_type" | "quick_zip" | "photos_by_date";

export type StarterTemplateMeta = {
  id: StarterTemplateId;
  titleKey: string;
  descKey: string;
  pattern: string;
  actionType: "move" | "compress";
  destination: string;
};

// 修改点(内置预设): DropIt 风格 APP 自带常见文件类型预设（单真源，同时服务于配置级预设、快速添加规则与匹配框一键填入）
export type FileTypePresetId =
  | "images"
  | "videos"
  | "audio"
  | "documents"
  | "archives"
  | "installers"
  | "code"
  | "fonts";

export type FileTypePresetMeta = {
  id: FileTypePresetId;
  labelKey: string;
  folder: string;
  pattern: string;
};

export const DEFAULT_PRESET_ROOT_DIR = "C:\\Sorted";

export const FILE_TYPE_PRESETS: readonly FileTypePresetMeta[] = [
  {
    id: "images",
    labelKey: "rules.preset_images",
    folder: "Images",
    pattern: "*.jpg; *.jpeg; *.png; *.gif; *.bmp; *.webp; *.heic; *.svg; *.ico; *.tif; *.tiff",
  },
  {
    id: "videos",
    labelKey: "rules.preset_videos",
    folder: "Videos",
    pattern: "*.mp4; *.mkv; *.avi; *.mov; *.wmv; *.flv; *.webm; *.m4v; *.ts",
  },
  {
    id: "audio",
    labelKey: "rules.preset_audio",
    folder: "Audio",
    pattern: "*.mp3; *.flac; *.wav; *.aac; *.ogg; *.m4a; *.wma; *.opus",
  },
  {
    id: "documents",
    labelKey: "rules.preset_documents",
    folder: "Documents",
    pattern: "*.pdf; *.doc; *.docx; *.xls; *.xlsx; *.ppt; *.pptx; *.txt; *.md; *.csv; *.rtf; *.epub",
  },
  {
    id: "archives",
    labelKey: "rules.preset_archives",
    folder: "Archives",
    pattern: "*.zip; *.rar; *.7z; *.tar; *.gz; *.tgz; *.bz2; *.xz",
  },
  {
    id: "installers",
    labelKey: "rules.preset_installers",
    folder: "Installers",
    pattern: "*.exe; *.msi; *.msix; *.appx",
  },
  {
    id: "code",
    labelKey: "rules.preset_code",
    folder: "Code",
    pattern: "*.js; *.ts; *.py; *.rs; *.go; *.java; *.c; *.cpp; *.h; *.json; *.yaml; *.yml; *.toml; *.xml; *.html; *.css; *.sql; *.ps1; *.sh",
  },
  {
    id: "fonts",
    labelKey: "rules.preset_fonts",
    folder: "Fonts",
    pattern: "*.ttf; *.otf; *.woff; *.woff2; *.fon",
  },
];

// 修改点(内置预设): 规范化预设整理根目录，确保生成合法 Windows 绝对路径
export function normalizePresetRootDir(rootDir?: string | null): string {
  const trimmed = (rootDir ?? "").trim();
  if (!/^[A-Za-z]:[\\/]/.test(trimmed)) return DEFAULT_PRESET_ROOT_DIR;
  if (/^[A-Za-z]:[\\/]+$/.test(trimmed)) return `${trimmed.slice(0, 2)}\\`;
  return trimmed.replace(/\//g, "\\").replace(/\\+$/, "");
}

// 修改点(内置预设): 安全拼接预设规则的目标路径模板（<root>\<folder>\{filename}）
export function buildPresetDestination(rootDir: string, folder: string): string {
  const base = normalizePresetRootDir(rootDir);
  const sep = base.endsWith("\\") ? "" : "\\";
  return `${base}${sep}${folder}\\{filename}`;
}

// 修改点(内置预设): 将文件类型预设替换或追加合并到匹配条件中，自动按大小写无关去重
export function mergePatternPreset(
  currentPattern: string,
  presetPattern: string,
  mode: "replace" | "append" = "replace",
): string {
  if (mode === "replace" || currentPattern.trim().length === 0) {
    return presetPattern;
  }
  const existing = currentPattern.split(";").map((part) => part.trim()).filter(Boolean);
  const seen = new Set(existing.map((part) => part.toLowerCase()));
  for (const token of presetPattern.split(";").map((part) => part.trim()).filter(Boolean)) {
    const key = token.toLowerCase();
    if (!seen.has(key)) {
      seen.add(key);
      existing.push(token);
    }
  }
  return existing.join("; ");
}

// 修改点(内置预设): 根据指定文件类型预设生成单条安全移动规则（rename_new，不覆盖不删除）
export function createFileTypePresetRule(
  existingIds: readonly string[],
  presetId: FileTypePresetId,
  t: TranslateFn,
  rootDir = DEFAULT_PRESET_ROOT_DIR,
): Rule {
  const meta = FILE_TYPE_PRESETS.find((item) => item.id === presetId) ?? FILE_TYPE_PRESETS[0];
  const act: Item = action("move");
  act.destination = buildPresetDestination(rootDir, meta.folder);
  act.conflict_policy = "rename_new";
  return {
    id: uniqueRuleId(`preset-${meta.id}`, existingIds),
    name: t("rules.preset_rule_name", { category: t(meta.labelKey) }),
    enabled: true,
    target_kind: "file",
    filter_mode: "all",
    conditions: [{ type: "name_glob", pattern: meta.pattern, case_sensitive: false }],
    actions: [act],
    continue_matching: false,
  };
}

// 修改点(内置预设): 批量生成一套或多套内置分类预设规则，保证 ID 全部唯一
export function createBuiltinPresetRules(
  existingIds: readonly string[],
  t: TranslateFn,
  rootDir = DEFAULT_PRESET_ROOT_DIR,
  presetIds?: readonly FileTypePresetId[],
): Rule[] {
  const ids = [...existingIds];
  const selected = presetIds && presetIds.length > 0
    ? presetIds
    : FILE_TYPE_PRESETS.map((item) => item.id);
  const rules: Rule[] = [];
  for (const presetId of selected) {
    const created = createFileTypePresetRule(ids, presetId, t, rootDir);
    ids.push(created.id);
    rules.push(created);
  }
  return rules;
}

// All 3 starter templates use safe rename_new conflict policy, never permanent delete or overwrite,
// and use absolute Windows paths with supported hajimi-core placeholders.
export const STARTER_TEMPLATES: readonly StarterTemplateMeta[] = [
  {
    id: "by_type",
    titleKey: "rules.starter_type_title",
    descKey: "rules.starter_type_desc",
    pattern: "*.pdf; *.docx; *.xlsx; *.pptx",
    actionType: "move",
    destination: "C:\\Sorted\\Documents\\{filename}",
  },
  {
    id: "quick_zip",
    titleKey: "rules.starter_zip_title",
    descKey: "rules.starter_zip_desc",
    pattern: "*.log; *.txt; /*.tmp",
    actionType: "compress",
    destination: "C:\\Sorted\\Archives\\Archive-{date:YYYY-MM-DD}.zip",
  },
  {
    id: "photos_by_date",
    titleKey: "rules.starter_photo_title",
    descKey: "rules.starter_photo_desc",
    pattern: "*.jpg; *.jpeg; *.png; *.heic; /thumb_*",
    actionType: "move",
    destination: "C:\\Sorted\\Photos\\{modified:YYYY-MM}\\{filename}",
  },
];

export function createStarterRule(profile: Profile, templateId: StarterTemplateId, t: TranslateFn): Rule {
  const existing = profile.rules.map((r) => r.id);
  const meta = STARTER_TEMPLATES.find((item) => item.id === templateId) ?? STARTER_TEMPLATES[0];
  const nameKey = meta.id === "by_type"
    ? "rules.starter_type_rule_name"
    : meta.id === "quick_zip"
    ? "rules.starter_zip_rule_name"
    : "rules.starter_photo_rule_name";
  const act: Item = action(meta.actionType);
  act.destination = meta.destination;
  act.conflict_policy = "rename_new";
  if (meta.actionType === "compress") act.format = "zip";
  return {
    id: uniqueRuleId(`starter-${meta.id}`, existing),
    name: t(nameKey),
    enabled: true,
    target_kind: "file",
    filter_mode: "all",
    conditions: [{ type: "name_glob", pattern: meta.pattern, case_sensitive: false }],
    actions: [act],
    continue_matching: false,
  };
}

export function isEditableTarget(target: unknown): boolean {
  if (!target || typeof target !== "object") return false;
  const el = target as { tagName?: string; isContentEditable?: boolean };
  if (el.isContentEditable) return true;
  const tag = typeof el.tagName === "string" ? el.tagName.toUpperCase() : "";
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT";
}

export type RulesShortcutInput = {
  key: string;
  ctrlKey: boolean;
  altKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
  targetEditable: boolean;
  rulesVisible: boolean;
  dialogOpen: boolean;
  hasProfile: boolean;
  importing: boolean;
  hasSelected: boolean;
  busy: boolean;
};

export function classifyRulesShortcut(input: RulesShortcutInput): "new" | "delete" | null {
  if (
    !input.rulesVisible
    || input.dialogOpen
    || !input.hasProfile
    || input.importing
    || input.busy
    || input.targetEditable
  ) {
    return null;
  }
  if (input.ctrlKey && !input.altKey && !input.metaKey && !input.shiftKey && input.key.toLowerCase() === "n") {
    return "new";
  }
  if (!input.ctrlKey && !input.altKey && !input.metaKey && input.key === "Delete" && input.hasSelected) {
    return "delete";
  }
  return null;
}

export function isCtrlToggleClick(event: {
  ctrlKey: boolean;
  altKey: boolean;
  metaKey: boolean;
  shiftKey: boolean;
}): boolean {
  return event.ctrlKey && !event.altKey && !event.metaKey && !event.shiftKey;
}
