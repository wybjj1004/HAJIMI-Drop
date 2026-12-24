import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import {
  action,
  actions,
  condition,
  conditions,
  copyRuleToProfile,
  encode,
  parse,
  type Profile,
  type Rule,
} from "../api/profiles.ts";
import {
  ACTION_GROUPS,
  ACTION_NEEDS_ADVANCED,
  applyPickedFolder,
  buildPresetDestination,
  classifyRulesShortcut,
  CONDITION_GROUPS,
  createBuiltinPresetRules,
  createFileTypePresetRule,
  createRuleForPattern,
  createStarterRule,
  DEFAULT_PRESET_ROOT_DIR,
  duplicateRule,
  extractInitialDir,
  FILE_TYPE_PRESETS,
  hasAdvancedConfig,
  insertPlaceholderAt,
  isCtrlToggleClick,
  isEditableTarget,
  mergePatternPreset,
  normalizePresetRootDir,
  PLACEHOLDER_GROUPS,
  QUICK_ACTIONS,
  readQuickAction,
  readQuickMatch,
  setQuickActionType,
  STARTER_TEMPLATES,
  writeQuickCompressFormat,
  writeQuickDeletePermanent,
  writeQuickMatch,
  writeQuickTarget,
} from "./ruleForm.ts";

function sampleProfile(rules: Rule[] = []): Profile {
  return {
    schema_version: 1,
    id: "work",
    name: "Work",
    rules,
  };
}

test("4-field quick match syncs bidirectionally without losing advanced conditions or BigInt bounds", () => {
  const raw =
    '{"schema_version":1,"id":"p","name":"P","rules":[{"id":"r1","name":"Photos","enabled":true,"target_kind":"file","filter_mode":"all","conditions":[{"type":"size","bytes":18446744073709551615,"comparison":"less"},{"type":"exif","tag":"Make","value":"Canon"},{"type":"name_glob","pattern":"*.jpg","case_sensitive":true}],"actions":[{"type":"move","destination":"D:\\\\Photos\\\\{filename}","conflict_policy":"rename_new","on_error":"stop"},{"type":"rename","template":"{counter}-{filename}","conflict_policy":"rename_new","on_error":"skip"}],"continue_matching":true}]}';
  const profile = parse(raw);
  const rule = profile.rules[0];

  assert.deepEqual(readQuickMatch(rule), {
    pattern: "*.jpg",
    isRegex: false,
    conditionIndex: 2,
  });

  // Update pattern with DropIt ';' multi-glob + '/' exclusion
  writeQuickMatch(rule, "*.jpg; *.png; /thumb_*", false);
  assert.equal(rule.conditions.length, 3);
  assert.equal(rule.conditions[0].bytes, 18446744073709551615n);
  assert.equal(rule.conditions[1].type, "exif");
  assert.equal(rule.conditions[2].type, "name_glob");
  assert.equal(rule.conditions[2].pattern, "*.jpg; *.png; /thumb_*");
  assert.equal(rule.conditions[2].case_sensitive, true);

  // Toggle regex mode on and back off — preserves index & case_sensitive & other conditions
  writeQuickMatch(rule, "^IMG_\\d+\\.jpg$", true);
  assert.equal(readQuickMatch(rule).isRegex, true);
  assert.equal(rule.conditions[2].type, "name_regex");
  assert.equal(rule.conditions[2].case_sensitive, true);

  // Round-trip through encode/parse preserves BigInt, EXIF, multi-action pipeline, and continue_matching
  const roundTripped = parse(encode(profile));
  const after = roundTripped.rules[0];
  assert.equal(after.conditions.length, 3);
  assert.equal(after.conditions[0].bytes, 18446744073709551615n);
  assert.equal(after.conditions[1].tag, "Make");
  assert.equal(after.conditions[2].type, "name_regex");
  assert.equal(after.actions.length, 2);
  assert.equal(after.actions[1].type, "rename");
  assert.equal(after.continue_matching, true);
  assert.equal(hasAdvancedConfig(after), true);
});

test("4-field quick match inserts a new condition cleanly when only non-name conditions exist", () => {
  const rule: Rule = {
    id: "r2",
    name: "Big files",
    enabled: true,
    target_kind: "file",
    filter_mode: "all",
    conditions: [condition("size")],
    actions: [action("move")],
    continue_matching: false,
  };
  assert.deepEqual(readQuickMatch(rule), { pattern: "", isRegex: false, conditionIndex: -1 });
  assert.equal(writeQuickMatch(rule, "*.zip; /temp_*", false), "inserted");
  assert.equal(rule.conditions.length, 2);
  assert.equal(rule.conditions[0].type, "name_glob");
  assert.equal(rule.conditions[0].pattern, "*.zip; /temp_*");
  assert.equal(rule.conditions[1].type, "size");
});

test("quick match insertion shifts extension-only conditions and triggers advanced index resync", () => {
  const rule: Rule = {
    id: "r-ext",
    name: "PDFs",
    enabled: true,
    target_kind: "file",
    filter_mode: "all",
    conditions: [{ type: "extension", values: ["pdf"], case_sensitive: false }],
    actions: [action("move")],
    continue_matching: false,
  };

  let resyncCount = 0;
  let removeHandlers: Array<() => void> = [];
  const bindAdvancedRemoveHandlers = () => {
    removeHandlers = rule.conditions.map((_, i) => () => {
      rule.conditions.splice(i, 1);
    });
  };
  bindAdvancedRemoveHandlers();

  const change = writeQuickMatch(rule, "*.pdf", false);
  assert.equal(change, "inserted");
  if (change === "inserted" || change === "removed") {
    resyncCount++;
    bindAdvancedRemoveHandlers();
  }
  assert.equal(resyncCount, 1);
  assert.deepEqual(
    rule.conditions.map((c) => c.type),
    ["name_glob", "extension"],
  );

  // Removing the extension condition now uses its synced index (1), keeping the newly typed name_glob intact.
  removeHandlers[1]();
  assert.equal(rule.conditions.length, 1);
  assert.equal(rule.conditions[0].type, "name_glob");
  assert.equal(rule.conditions[0].pattern, "*.pdf");
});

test("clearing quick match removes the primary condition cleanly without leaving empty patterns", () => {
  const rule: Rule = {
    id: "r-clear",
    name: "Docs",
    enabled: true,
    target_kind: "file",
    filter_mode: "all",
    conditions: [
      { type: "name_glob", pattern: "*.docx", case_sensitive: false },
      { type: "extension", values: ["docx"], case_sensitive: false },
    ],
    actions: [action("move")],
    continue_matching: false,
  };

  assert.equal(writeQuickMatch(rule, "", false), "removed");
  assert.deepEqual(rule.conditions, [{ type: "extension", values: ["docx"], case_sensitive: false }]);

  // Whitespace-only input on a rule with no primary match never inserts an empty condition.
  assert.equal(writeQuickMatch(rule, "   \t ", false), "unchanged");
  assert.deepEqual(rule.conditions, [{ type: "extension", values: ["docx"], case_sensitive: false }]);

  // Inserting regex and clearing with whitespace removes it cleanly.
  assert.equal(writeQuickMatch(rule, "^report_\\d+$", true), "inserted");
  assert.equal(rule.conditions[0].type, "name_regex");
  assert.equal(writeQuickMatch(rule, "   ", true), "removed");
  assert.deepEqual(rule.conditions, [{ type: "extension", values: ["docx"], case_sensitive: false }]);
});

test("4-field quick action updates action[0] while preserving action[1..] and opaque actions", () => {
  const rule: Rule = {
    id: "r1",
    name: "Pipeline",
    enabled: true,
    target_kind: "file",
    filter_mode: "all",
    conditions: [{ type: "name_glob", pattern: "*.log", case_sensitive: false }],
    actions: [
      { type: "move", destination: "D:\\Logs\\{filename}", conflict_policy: "skip", on_error: "skip" },
      { type: "copy", destination: "E:\\Backup\\{filename}", conflict_policy: "rename_new", continue_with: "original", on_error: "stop" },
    ],
    continue_matching: true,
  };

  setQuickActionType(rule, "compress");
  assert.equal(rule.actions.length, 2);
  assert.equal(rule.actions[0].type, "compress");
  assert.equal(rule.actions[0].destination, "", "a non-archive filename cannot become a compression target");
  assert.equal(rule.actions[0].conflict_policy, "skip");
  assert.equal(rule.actions[0].on_error, "skip");
  assert.equal(rule.actions[0].format, "zip");
  assert.equal(rule.actions[1].type, "copy");

  writeQuickCompressFormat(rule, "tar_gz");
  writeQuickTarget(rule, "D:\\Logs\\Archive-{date:YYYY-MM-DD}.tar.gz");
  assert.equal(readQuickAction(rule).format, "tar_gz");
  assert.equal(readQuickAction(rule).targetValue, "D:\\Logs\\Archive-{date:YYYY-MM-DD}.tar.gz");

  // Delete defaults to safe recycle bin; permanent toggle is explicit
  setQuickActionType(rule, "delete");
  assert.equal(readQuickAction(rule).permanent, false);
  writeQuickDeletePermanent(rule, true);
  assert.equal(readQuickAction(rule).permanent, true);

  // Opaque action is preserved and flagged as unsupported in quick mode
  const opaqueRule: Rule = {
    ...rule,
    actions: [{ type: "future_action", custom: 42 }],
  };
  assert.equal(readQuickAction(opaqueRule).supported, false);
  assert.equal(hasAdvancedConfig(opaqueRule), true);
});

test("placeholder insertion and native folder pick helpers preserve cursor and path structure", () => {
  assert.deepEqual(insertPlaceholderAt("D:\\Photos\\{filename}", "{modified:YYYY-MM}\\", 10, 10), {
    value: "D:\\Photos\\{modified:YYYY-MM}\\{filename}",
    cursor: 29,
  });
  assert.deepEqual(insertPlaceholderAt("D:\\Photos\\old", "{name}", 10, 13), {
    value: "D:\\Photos\\{name}",
    cursor: 16,
  });

  assert.equal(extractInitialDir("D:\\Photos\\{modified:YYYY-MM}\\{filename}"), "D:\\Photos\\");
  assert.equal(extractInitialDir("relative\\path"), null);

  assert.equal(applyPickedFolder("", "D:\\Archive", "move"), "D:\\Archive\\{filename}");
  assert.equal(
    applyPickedFolder("C:\\Old\\{name}-{counter}.{ext}", "D:\\Archive\\", "move"),
    "D:\\Archive\\{name}-{counter}.{ext}",
  );
  assert.equal(applyPickedFolder("", "D:\\Out", "extract"), "D:\\Out");
  assert.equal(applyPickedFolder("", "D:\\Zips", "compress", "seven_zip"), "D:\\Zips\\{name}.7z");
  assert.equal(applyPickedFolder("", "E:\\", "move"), "E:\\{filename}");
  assert.equal(applyPickedFolder("", "D:\\Parts", "split"), "D:\\Parts");
  assert.equal(applyPickedFolder("", "D:\\Vault", "encrypt"), "D:\\Vault\\{filename}.hajimi.enc");
  assert.equal(applyPickedFolder("", "D:\\Links", "create_shortcut"), "D:\\Links\\{name}.lnk");
  assert.equal(applyPickedFolder("", "D:\\Lists", "create_list", "csv"), "D:\\Lists\\list.csv");
  assert.equal(applyPickedFolder("", "D:\\Audio", "create_playlist", "pls"), "D:\\Audio\\playlist.pls");
  assert.equal(applyPickedFolder("", "D:\\Gallery", "create_gallery"), "D:\\Gallery\\gallery.html");
  // All 5 placeholder categories exist with valid real EXIF & ID3 tokens
  assert.deepEqual(PLACEHOLDER_GROUPS.map((g) => g.id), ["file", "date", "exif", "id3", "meta"]);
  const allTokens = PLACEHOLDER_GROUPS.flatMap((g) => g.items.map((item) => item.token));
  for (const required of [
    "{name:lower}",
    "{name:upper}",
    "{ext:lower}",
    "{counter:04}",
    "{exif:make}",
    "{exif:model}",
    "{exif:date}",
    "{id3:title}",
    "{id3:artist}",
    "{id3:album}",
    "{id3:year}",
    "{id3:genre}",
    "{id3:track}",
  ]) {
    assert.ok(allTokens.includes(required), `missing placeholder token ${required}`);
  }
  // 修改点(Phase B4 测试): 验证全部占位符 labelKey 在内置中英文 locale 中均有定义
  const zhRules = JSON.parse(readFileSync(new URL("../../../../locales/zh-CN.json", import.meta.url), "utf8")).rules;
  const enRules = JSON.parse(readFileSync(new URL("../../../../locales/en-US.json", import.meta.url), "utf8")).rules;
  const lookup = (obj: Record<string, unknown>, key: string) =>
    key.replace(/^rules\./, "").split(".").reduce<unknown>((cur, seg) => (cur && typeof cur === "object" ? (cur as Record<string, unknown>)[seg] : undefined), obj);
  for (const group of PLACEHOLDER_GROUPS) {
    assert.ok(group.items.length > 0);
    for (const item of group.items) {
      assert.match(item.token, /^\{[a-z0-9]+(?::[a-zA-Z0-9\-_. ]+)?\}$/);
      assert.equal(typeof lookup(zhRules, item.labelKey), "string", `missing zh-CN key ${item.labelKey}`);
      assert.equal(typeof lookup(enRules, item.labelKey), "string", `missing en-US key ${item.labelKey}`);
    }
  }

  // Switching primary action to split must never inherit unsupported rename_new conflict policy.
  const splitSwitchRule: Rule = {
    id: "r-split",
    name: "Split",
    enabled: true,
    target_kind: "file",
    filter_mode: "all",
    conditions: [],
    actions: [{ type: "move", destination: "D:\\Out\\{filename}", conflict_policy: "rename_new", on_error: "stop" }],
    continue_matching: false,
  };
  setQuickActionType(splitSwitchRule, "split");
  assert.equal(splitSwitchRule.actions[0].type, "split");
  assert.equal(splitSwitchRule.actions[0].conflict_policy, "skip");
  assert.equal(splitSwitchRule.actions[0].destination, undefined, "incompatible destination must not leak across action types");
  const destructive: Rule = {
    ...splitSwitchRule,
    actions: [{ type: "move", destination: "D:\\Out\\{filename}", delete_source: true }],
  };
  assert.equal(hasAdvancedConfig(destructive), true);
  const cryptoRule: Rule = { ...destructive, actions: [{ type: "encrypt", destination: "D:\\Vault\\{filename}.hajimi.enc" }] };
  assert.equal(hasAdvancedConfig(cryptoRule), true);
});

test("duplicateRule and copyRuleToProfile generate unique IDs and invoke backend cleanly", async (t) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  t.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });

  const baseRule: Rule = {
    id: "photos",
    name: "Sort Photos",
    enabled: true,
    target_kind: "file",
    filter_mode: "all",
    conditions: [{ type: "name_glob", pattern: "*.jpg; *.png", case_sensitive: false }],
    actions: [{ type: "move", destination: "D:\\Photos\\{filename}", conflict_policy: "rename_new", on_error: "stop" }],
    continue_matching: false,
  };
  const profile = sampleProfile([baseRule]);
  const copy1 = duplicateRule(profile, baseRule, "Copy");
  const copy2 = duplicateRule(profile, baseRule, "Copy");
  assert.equal(profile.rules.length, 3);
  assert.equal(copy1.id, "photos-2");
  assert.equal(copy2.id, "photos-3");
  assert.equal(copy1.name, "Sort Photos (Copy)");
  assert.notEqual(copy1.conditions, baseRule.conditions);

  let payload: unknown;
  mockIPC((cmd, args) => {
    assert.equal(cmd, "copy_rule_to_profile");
    payload = args;
    return "photos-4";
  });
  const assigned = await copyRuleToProfile("archive", copy1);
  assert.equal(assigned, "photos-4");
  const parsedArgs = payload as { targetProfileId: string; ruleJson: string };
  assert.equal(parsedArgs.targetProfileId, "archive");
  assert.equal(JSON.parse(parsedArgs.ruleJson).id, "photos-2");
});

test("3 starter templates are safe, valid, and use non-destructive conflict policies", () => {
  assert.equal(STARTER_TEMPLATES.length, 3);
  const profile = sampleProfile();
  const locale = JSON.parse(readFileSync(new URL("../../../../locales/zh-CN.json", import.meta.url), "utf8"));
  const t = (key: string) => key.split(".").reduce((acc, k) => acc[k], locale) as string;

  for (const meta of STARTER_TEMPLATES) {
    const rule = createStarterRule(profile, meta.id, t);
    profile.rules.push(rule);
    assert.equal(rule.enabled, true);
    assert.equal(rule.actions.length, 1);
    assert.equal(rule.actions[0].conflict_policy, "rename_new");
    assert.notEqual(rule.actions[0].type, "delete");
    assert.match(String(rule.actions[0].destination), /^[A-Za-z]:\\/);
    assert.ok(rule.conditions[0].type === "name_glob");
    assert.ok(String(rule.conditions[0].pattern).length > 0);
  }
  assert.equal(new Set(profile.rules.map((r) => r.id)).size, 3);
  // Encodes cleanly without throwing
  assert.ok(encode(profile).length > 0);
});

test("createRuleForPattern pre-fills *.ext pattern cleanly for unmatched preview files", () => {
  const profile = sampleProfile();
  const created = createRuleForPattern(profile, "*.pdf", "Organize *.pdf");
  assert.equal(created.id, "rule");
  assert.equal(created.name, "Organize *.pdf");
  assert.deepEqual(created.conditions, [{ type: "name_glob", pattern: "*.pdf", case_sensitive: false }]);
  assert.equal(created.actions[0].type, "move");
  assert.equal(created.actions[0].conflict_policy, "rename_new");
});

test("keyboard and mouse shortcuts ignore editable inputs, hidden tabs, and open dialogs", () => {
  const base = {
    key: "n",
    ctrlKey: true,
    altKey: false,
    metaKey: false,
    shiftKey: false,
    targetEditable: false,
    rulesVisible: true,
    dialogOpen: false,
    hasProfile: true,
    importing: false,
    hasSelected: true,
    busy: false,
  };
  assert.equal(classifyRulesShortcut(base), "new");
  assert.equal(classifyRulesShortcut({ ...base, key: "N" }), "new");
  assert.equal(classifyRulesShortcut({ ...base, targetEditable: true }), null);
  assert.equal(classifyRulesShortcut({ ...base, rulesVisible: false }), null);
  assert.equal(classifyRulesShortcut({ ...base, dialogOpen: true }), null);
  assert.equal(classifyRulesShortcut({ ...base, importing: true }), null);
  assert.equal(classifyRulesShortcut({ ...base, hasProfile: false }), null);

  assert.equal(classifyRulesShortcut({ ...base, key: "Delete", ctrlKey: false }), "delete");
  assert.equal(classifyRulesShortcut({ ...base, key: "Delete", ctrlKey: false, hasSelected: false }), null);
  assert.equal(classifyRulesShortcut({ ...base, key: "Delete", ctrlKey: false, targetEditable: true }), null);

  assert.equal(isEditableTarget({ tagName: "INPUT" }), true);
  assert.equal(isEditableTarget({ tagName: "textarea" }), true);
  assert.equal(isEditableTarget({ tagName: "SELECT" }), true);
  assert.equal(isEditableTarget({ tagName: "DIV", isContentEditable: true }), true);
  assert.equal(isEditableTarget({ tagName: "BUTTON" }), false);
  assert.equal(isEditableTarget(null), false);

  assert.equal(isCtrlToggleClick({ ctrlKey: true, altKey: false, metaKey: false, shiftKey: false }), true);
  assert.equal(isCtrlToggleClick({ ctrlKey: false, altKey: false, metaKey: false, shiftKey: false }), false);
  assert.equal(isCtrlToggleClick({ ctrlKey: true, altKey: false, metaKey: false, shiftKey: true }), false);
});


test("M2 quick switches reset dangerous policies and folder targets match the action", () => {
  const expected = {
    encrypt: "{filename}.hajimi.enc", decrypt: "{filename}", split: "", join: "{filename}",
    create_shortcut: "{name}.lnk", copy_to_clipboard: null, change_properties: null,
    print: null, open_with: null, create_list: "list.txt", create_playlist: "playlist.m3u8",
    create_gallery: "gallery.html",
  };
  const rule: Rule = {
    id: "r", name: "Rule", enabled: true, target_kind: "file", filter_mode: "all",
    conditions: [], actions: [], continue_matching: false,
  };
  for (const [type, leaf] of Object.entries(expected)) {
    for (const policy of ["overwrite", "trash_existing"]) {
      rule.actions = [{ ...action("move"), destination: "C:\\Old\\{name}.zip", conflict_policy: policy }];
      assert.equal(hasAdvancedConfig(rule), true);
      setQuickActionType(rule, type);
      const quick = readQuickAction(rule);
      assert.equal(quick.targetValue, "", type);
      assert.deepEqual(rule.actions[0], action(type));
      if (["encrypt", "decrypt", "split", "copy_to_clipboard", "change_properties", "open_with"].includes(type)) {
        assert.equal(hasAdvancedConfig(rule), true, type);
      }
      const picked = applyPickedFolder("C:\\Old\\{filename}", "D:\\Picked", type, quick.format);
      assert.equal(picked, leaf === null ? "C:\\Old\\{filename}" : "D:\\Picked" + (leaf ? "\\" + leaf : ""), type);
    }
  }
  rule.actions = [{ ...action("join"), delete_parts: true }];
  assert.equal(hasAdvancedConfig(rule), true);
});

// 修改点(内置预设): 验证 8 类 DropIt 风格文件类型预设、目录规范化、去重追加与双语键完整性
test("built-in DropIt file-type presets are safe, complete, and merge cleanly", () => {
  assert.equal(FILE_TYPE_PRESETS.length, 8);
  assert.equal(normalizePresetRootDir(""), DEFAULT_PRESET_ROOT_DIR);
  assert.equal(normalizePresetRootDir("relative/path"), DEFAULT_PRESET_ROOT_DIR);
  assert.equal(normalizePresetRootDir("D:/MyFiles///"), "D:\\MyFiles");
  assert.equal(normalizePresetRootDir("E:\\"), "E:\\");
  assert.equal(buildPresetDestination("E:\\", "Images"), "E:\\Images\\{filename}");
  assert.equal(buildPresetDestination("D:\\Archive\\", "Videos"), "D:\\Archive\\Videos\\{filename}");

  assert.equal(mergePatternPreset("*.txt", "*.jpg; *.png", "replace"), "*.jpg; *.png");
  assert.equal(
    mergePatternPreset("*.jpg; *.PNG", "*.png; *.webp; *.gif", "append"),
    "*.jpg; *.PNG; *.webp; *.gif",
  );
  assert.equal(mergePatternPreset("   ", "*.mp4; *.mkv", "append"), "*.mp4; *.mkv");

  const zh = JSON.parse(readFileSync(new URL("../../../../locales/zh-CN.json", import.meta.url), "utf8"));
  const en = JSON.parse(readFileSync(new URL("../../../../locales/en-US.json", import.meta.url), "utf8"));
  const makeT = (locale: Record<string, unknown>) =>
    (key: string, params?: Record<string, unknown>) => {
      let text = key.split(".").reduce<unknown>((acc, k) => (acc as Record<string, unknown>)[k], locale) as string;
      assert.equal(typeof text, "string", key);
      if (params) {
        for (const [k, v] of Object.entries(params)) {
          text = text.replace(`{${k}}`, String(v));
        }
      }
      return text;
    };

  for (const locale of [zh, en]) {
    const t = makeT(locale);
    const rules = createBuiltinPresetRules(["preset-images"], t, "D:\\Sorted");
    assert.equal(rules.length, FILE_TYPE_PRESETS.length);
    assert.equal(new Set(rules.map((r) => r.id)).size, FILE_TYPE_PRESETS.length);
    assert.equal(rules[0].id, "preset-images-2");
    for (const rule of rules) {
      assert.equal(rule.enabled, true);
      assert.equal(rule.target_kind, "file");
      assert.equal(rule.actions.length, 1);
      assert.equal(rule.actions[0].type, "move");
      assert.equal(rule.actions[0].conflict_policy, "rename_new");
      assert.match(String(rule.actions[0].destination), /^D:\\Sorted\\[A-Za-z]+\\\{filename\}$/);
      assert.equal(rule.conditions[0].type, "name_glob");
      assert.ok(String(rule.conditions[0].pattern).includes("*."));
    }
    const single = createFileTypePresetRule([], "videos", t, "E:\\");
    assert.equal(single.id, "preset-videos");
    assert.equal(single.actions[0].destination, "E:\\Videos\\{filename}");
    assert.ok(encode(sampleProfile(rules)).length > 0);
  }
});

// 修改点(Step 4 规则添加与编辑重构): 验证动作/条件分组完整无遗漏、无重复，且网络动作包含高级引导标记。
test("action and condition picker groups cover every supported kind without duplicates", () => {
  const flatActions = ACTION_GROUPS.flatMap((g) => [...g.items]);
  assert.equal(flatActions.length, new Set(flatActions).size);
  assert.deepEqual([...flatActions].sort(), [...QUICK_ACTIONS].sort());
  assert.deepEqual([...flatActions].sort(), [...actions].sort());

  const flatConditions = CONDITION_GROUPS.flatMap((g) => [...g.items]);
  assert.equal(flatConditions.length, new Set(flatConditions).size);
  assert.deepEqual([...flatConditions].sort(), [...conditions].sort());

  assert.equal(ACTION_NEEDS_ADVANCED.has("upload"), true);
  assert.equal(ACTION_NEEDS_ADVANCED.has("send_mail"), true);
  assert.equal(ACTION_NEEDS_ADVANCED.has("encrypt"), true);
  assert.equal(ACTION_NEEDS_ADVANCED.has("move"), false);

  const zh = JSON.parse(readFileSync(new URL("../../../../locales/zh-CN.json", import.meta.url), "utf8"));
  const en = JSON.parse(readFileSync(new URL("../../../../locales/en-US.json", import.meta.url), "utf8"));
  for (const grp of [...ACTION_GROUPS, ...CONDITION_GROUPS]) {
    for (const locale of [zh, en]) {
      const value = grp.labelKey.split(".").reduce<unknown>((acc, k) => (acc as Record<string, unknown>)[k], locale);
      assert.equal(typeof value, "string", grp.labelKey);
    }
  }
});

// 修改点(P0 弹窗样式作用域回归测试): 确保挂载在 document.body 的规则弹窗不会因 #rules 作用域丢失表单与占位符样式。
test("rule modal dialogs inherit shared form and placeholder styles in style.css", () => {
  const css = readFileSync(new URL("../style.css", import.meta.url), "utf8");
  assert.doesNotMatch(css, /^#rules\s+\.placeholder-item\b/m);
  assert.doesNotMatch(css, /^#rules\s+\.rule-field\b/m);
  assert.match(css, /:where\(#rules,\s*\.rule-editor-dialog,\s*\.preset-library-dialog\)\s+\.placeholder-item\b/);
  assert.match(css, /:where\(#rules,\s*\.rule-editor-dialog,\s*\.preset-library-dialog,\s*\.secret-dialog\)\s+\.rule-field\b/);
});

