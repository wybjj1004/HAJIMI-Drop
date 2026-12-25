import { choices, fieldChoices, profileText } from "../api/profileText";
import {
  pickExecutableFile,
  pickFolder,
  probeUploadFingerprint,
  secretRefApi,
  type UploadProtocol,
} from "../api/dialogs";
import { bindRuleDrag } from "./ruleDrag";
import { checkSecret, credentialError } from "../api/vault";
import { openVaultDialog, passwordInput, vault } from "./VaultView";
import { type Locale, translator } from "../i18n/index";
import type { LocalizedMessage } from "../api";
import {
  action,
  actions,
  clearProfileDraft,
  condition,
  conditions,
  copyRuleToProfile,
  decodeFile,
  getProfiles,
  type Item,
  loadProfileEditorWithDraft,
  move,
  newRule,
  ProfileEditor,
  type Rule,
  stringify,
  writeProfileDraft,
} from "../api/profiles";
import { badge, banner, icon } from "./panel";
import { formatLocalizedMessage, summarizeActions, summarizeConditions, summarizeRuleNatural } from "./viewFormat";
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
  findPrimaryMatchIndex,
  hasAdvancedConfig,
  insertPlaceholderAt,
  isCtrlToggleClick,
  isEditableTarget,
  mergePatternPreset,
  normalizePresetRootDir,
  type PickerGroup,
  PLACEHOLDER_GROUPS,
  readQuickAction,
  readQuickMatch,
  setQuickActionType,
  STARTER_TEMPLATES,
  writeQuickCompressFormat,
  writeQuickDeletePermanent,
  writeQuickMatch,
  writeQuickTarget,
} from "./ruleForm";

const root = document.querySelector<HTMLElement>("#rules")!;
let editor: ProfileEditor | undefined;
let activeLocale: Locale | undefined;
let t: ReturnType<typeof translator>;
// 修改点(Step 4 + P1 草稿隔离/焦点归还): 弹窗内编辑独立副本，仅在点击「完成」后合入 profile.rules 并写入草稿；记录焦点归还目标。
let editingRule: Rule | undefined;
let editingTargetRule: Rule | undefined;
let editingIsNew = false;
let editingTab: "basic" | "advanced" = "basic";
let editorDialog: HTMLDialogElement | undefined;
let editorReturnFocus: HTMLElement | null = null;
let presetDialog: HTMLDialogElement | undefined;
let presetReturnFocus: HTMLElement | null = null;
let selectedRule: Rule | undefined;
let copyTargetRule: Rule | undefined;
let busy = false;
let notice: LocalizedMessage | undefined;
let storageFailed = false;
let cancelDrag: (() => void) | undefined;
// 修改点(内置预设): 记录本次会话中用户选择的预设整理根目录，默认 C:\Sorted
let presetRootDir = DEFAULT_PRESET_ROOT_DIR;
const r = (key: string, params?: Record<string, unknown>) => t(`rules.${key}`, params);

function el<K extends keyof HTMLElementTagNameMap>(tag: K, text = "", cls = "") {
  const node = document.createElement(tag);
  node.textContent = text;
  node.className = cls;
  return node;
}
function row(...children: HTMLElement[]) {
  const group = el("div", "", "rule-row");
  group.append(...children);
  return group;
}
function button(label: string, click: () => void, cls = "secondary") {
  const control = el("button", label, cls);
  control.type = "button";
  control.onclick = click;
  return control;
}
function field(label: string, control: HTMLElement) {
  const wrapper = el("label", label, "rule-field");
  wrapper.append(control);
  return wrapper;
}
function input(value: string, update: (text: string) => void, multiline = false) {
  const control = multiline || /[\n\r]/.test(value) ? el("textarea") : el("input");
  control.value = value;
  control.spellcheck = false;
  control.autocomplete = "off";
  control.oninput = () => {
    update(control.value);
    changed();
  };
  return control;
}
function select(value: string, options: readonly string[], update: (v: string) => void, label = (v: string) => r(v)) {
  const control = el("select");
  for (const v of options) control.add(new Option(label(v), v));
  control.value = value;
  control.onchange = () => update(control.value);
  return control;
}
function check(label: string, checked: boolean, update: (value: boolean) => void) {
  const wrapper = el("label", "", "check");
  const control = el("input");
  control.type = "checkbox";
  control.checked = checked;
  control.onchange = () => {
    update(control.checked);
    changed();
  };
  wrapper.append(control, el("span", label));
  return wrapper;
}
function toggleSwitch(ariaLabel: string, checked: boolean, update: (value: boolean) => void) {
  const wrapper = el("label", "", "switch rule-switch");
  const control = el("input");
  control.type = "checkbox";
  control.checked = checked;
  control.setAttribute("aria-label", ariaLabel);
  control.title = ariaLabel;
  control.onchange = () => {
    update(control.checked);
    changed();
  };
  const track = el("span", "", "switch-track");
  track.setAttribute("aria-hidden", "true");
  wrapper.append(control, track);
  return wrapper;
}

const translate = (message: LocalizedMessage) =>
  activeLocale ? formatLocalizedMessage(activeLocale, message) : profileText(t).message(message);
function note(key: string, params: Record<string, unknown> = {}) {
  notice = { key: `rules.${key}`, params };
}
function remember() {
  if (!editor) return;
  storageFailed = !writeProfileDraft(localStorage, editor.backup());
}
// 修改点(P1 草稿隔离): 规则编辑弹窗打开期间仅修改弹窗副本，不提前写入 localStorage 草稿，避免取消或刷新残留未提交变更。
function changed() {
  notice = undefined;
  if (editorDialog?.open) return;
  remember();
  updateStatus();
}
function updateStatus() {
  if (!editor) return;
  const dirty = editor.dirty;
  root.querySelectorAll<HTMLButtonElement | HTMLSelectElement>(".requires-clean").forEach((control) => {
    control.disabled = dirty;
  });
  const footer = root.querySelector<HTMLElement>(".rule-footer")!;
  const status = el("p", "", "rule-status");
  status.setAttribute("role", "status");
  if (editor.conflict) status.append(el("span", r("draft_conflict"), "warning"));
  if (storageFailed) status.append(el("span", r("backup_failed"), "warning"));
  if (notice && !(editor.conflict && notice.key === "rules.changed")) status.append(el("span", translate(notice)));
  else if (dirty && !editor.importing && !editor.conflict) status.append(el("span", r("dirty_warning"), "warning"));
  footer.replaceChildren(status);
  if (dirty) {
    const cancel = button(r(editor.importing ? "import_cancel" : "discard"), () => {
      disposeDialogs();
      editor!.discard();
      selectedRule = undefined;
      copyTargetRule = undefined;
      redraw();
    });
    const save = button(r(editor.conflict ? "fork_draft" : editor.importing ? "import_confirm" : "save"), () => {
      void run(async (e) => {
        disposeDialogs();
        if (e.conflict) e.forkDraft();
        await e.save();
        selectedRule = undefined;
        copyTargetRule = undefined;
        note("saved");
      });
    }, "primary");
    footer.append(row(cancel, save));
  }
  footer.hidden = !dirty && !notice && !storageFailed;
}

async function run(work: (e: ProfileEditor) => Promise<void>) {
  if (!editor || busy) return;
  busy = true;
  root.inert = true;
  notice = undefined;
  try {
    await work(editor);
  } catch (e) {
    if (typeof e === "object" && e && "key" in e) notice = e as LocalizedMessage;
    else if (typeof e === "string" && e.startsWith("rules.")) notice = { key: e, params: {} };
    else note("write_failed");
  } finally {
    busy = false;
    root.inert = false;
    remember();
    render();
  }
}

function importButton(legacy: boolean) {
  return button(r(legacy ? "import_legacy" : "import_json"), () => {
    const file = el("input");
    file.type = "file";
    file.accept = legacy ? ".ini" : ".json";
    file.onchange = () => {
      const selected = file.files?.[0];
      if (!selected) return;
      void run(async (e) => {
        if (!selected.name.toLowerCase().endsWith(file.accept)) throw "rules.invalid_file";
        let text: string;
        try {
          text = decodeFile(new Uint8Array(await selected.arrayBuffer()));
        } catch {
          throw "rules.invalid_file";
        }
        await e.preview(text, legacy);
        disposeDialogs();
        selectedRule = undefined;
        copyTargetRule = undefined;
      });
    };
    file.click();
  }, "secondary requires-clean");
}
function actionName(kind: string, permanent = false) {
  if (!actions.includes(kind)) return t("action.unsupported", { action_type: kind });
  return t(`action.${kind === "delete" ? permanent ? "delete_permanent" : "delete_trash" : kind}`);
}

function importReview(e: ProfileEditor) {
  const preview = e.importing!;
  const group = el("section", "", "import-review");
  const rules = e.draft!.rules;
  const disabledCount = rules.filter((rule) => !rule.enabled).length;

  const header = el("div", "", "section-head");
  header.append(
    el("h3", r("import_result")),
    badge(r("summary", { total: rules.length, disabled: disabledCount }), disabledCount ? "caution" : "accent"),
  );
  group.append(
    header,
    banner("warning", r(preview.legacy ? "legacy_note" : "json_note"), "caution"),
  );

  if (preview.warnings.length) {
    const warnCard = el("div", "", "import-warnings");
    const warnHead = el("div", "", "import-warnings-head");
    warnHead.append(
      icon("warning", "banner-icon"),
      el("h4", r("warnings")),
      badge(String(preview.warnings.length), "caution"),
    );
    const warnings = el("ul", "", "warning-list");
    for (const { entry_index, message } of preview.warnings) {
      const li = el("li");
      if (entry_index !== null) li.append(badge(r("entry", { n: entry_index + 1 }), "caution"), document.createTextNode(" "));
      li.append(document.createTextNode(translate(message)));
      warnings.append(li);
    }
    warnCard.append(warnHead, warnings);
    group.append(warnCard);
  }

  const text = profileText(t);
  for (const rule of rules) {
    const item = el("article", "", "rule-item import-rule-card");
    const itemHead = el("div", "", "import-rule-head");
    itemHead.append(
      el("strong", rule.name),
      badge(r(rule.enabled ? "enabled" : "disabled"), rule.enabled ? "ok" : "neutral"),
      badge(rule.id, "neutral", "mono-badge"),
      badge(r(rule.target_kind), "neutral"),
      badge(r(rule.filter_mode), "neutral"),
    );
    if (rule.continue_matching) itemHead.append(badge(r("continue_badge"), "accent"));
    item.append(itemHead);

    const grid = el("div", "", "import-rule-columns");
    const condCol = el("div", "", "import-rule-col");
    condCol.append(el("h4", r("conditions")));
    if (!rule.conditions.length) condCol.append(el("p", r("no_conditions"), "muted-text"));
    for (const c of rule.conditions) {
      const entry = el("div", "", "import-entry");
      entry.append(el("strong", r(`condition.${c.type}`)), el("p", text.fields(c)));
      condCol.append(entry);
    }

    const actCol = el("div", "", "import-rule-col");
    actCol.append(el("h4", r("actions")));
    for (const a of rule.actions) {
      const supported = actions.includes(a.type) || (a.type === "legacy_unapproved" && preview.legacy);
      const entry = el("div", "", "import-entry");
      entry.append(
        el("strong", actionName(a.type, a.permanent === true)),
        el("p", supported ? text.fields(a) : stringify(a)),
      );
      actCol.append(entry);
    }
    grid.append(condCol, actCol);
    item.append(grid);
    group.append(item);
  }
  return group;
}

// 修改点(Step 4 + P1 草稿隔离): 弹窗开启时仅局部重绘弹窗体，不提前落盘草稿；关闭提交后才统一写草稿并刷新列表。
function redraw(anchor?: string) {
  notice = undefined;
  if (editorDialog?.open && editingRule) {
    renderEditorDialogContent(anchor);
    return;
  }
  remember();
  render();
  if (anchor) root.querySelector(`#${anchor}`)?.scrollIntoView({ block: "nearest" });
}
function arrows<T>(items: T[], i: number, anchor: (n: number) => string) {
  return [-1, 1].map((delta) => {
    const to = i + delta;
    const label = r(delta < 0 ? "rule_up" : "rule_down");
    const control = button(delta < 0 ? "↑" : "↓", () => {
      move(items, i, to);
      redraw(anchor(to));
    }, "secondary icon-btn");
    control.setAttribute("aria-label", label);
    control.title = label;
    control.disabled = to < 0 || to >= items.length;
    return control;
  });
}

function restoreFocus(target: HTMLElement | null) {
  if (target && target.isConnected) {
    target.focus();
  }
}

function disposeDialogs() {
  if (editorDialog) {
    if (editorDialog.open) editorDialog.close();
    editorDialog.remove();
    editorDialog = undefined;
  }
  if (presetDialog) {
    if (presetDialog.open) presetDialog.close();
    presetDialog.remove();
    presetDialog = undefined;
  }
  editingRule = undefined;
  editingTargetRule = undefined;
  editingIsNew = false;
  editorReturnFocus = null;
  presetReturnFocus = null;
}

// 修改点(Step 4 + P1 键盘与无障碍): 固定最大高度分类选择器，支持方向键/Esc 收起并返回触发器焦点。
function groupedPicker(
  current: string,
  groups: readonly PickerGroup[],
  onPick: (value: string) => void,
  labelOf: (value: string) => string,
  ariaLabel?: string,
) {
  const wrap = el("div", "", "grouped-picker");
  const trigger = el("button", "", "secondary grouped-picker-trigger");
  trigger.type = "button";
  trigger.setAttribute("aria-haspopup", "listbox");
  trigger.setAttribute("aria-expanded", "false");
  if (ariaLabel) trigger.setAttribute("aria-label", ariaLabel);
  trigger.append(
    el("span", labelOf(current), "grouped-picker-value"),
    el("span", "▾", "grouped-picker-caret"),
  );

  const panel = el("div", "", "grouped-picker-panel");
  panel.hidden = true;
  panel.setAttribute("role", "listbox");
  if (ariaLabel) panel.setAttribute("aria-label", ariaLabel);

  const optionButtons: HTMLButtonElement[] = [];
  const closePanel = (returnFocus = false) => {
    if (panel.hidden) return;
    panel.hidden = true;
    trigger.setAttribute("aria-expanded", "false");
    if (returnFocus) trigger.focus();
  };

  for (const grp of groups) {
    const section = el("div", "", "grouped-picker-group");
    section.append(el("div", t(grp.labelKey), "grouped-picker-group-title"));
    const grid = el("div", "", "grouped-picker-grid");
    for (const item of grp.items) {
      const opt = el("button", labelOf(item), "grouped-picker-option");
      opt.type = "button";
      opt.setAttribute("role", "option");
      const active = item === current;
      opt.setAttribute("aria-selected", String(active));
      opt.dataset.selected = String(active);
      opt.onclick = () => {
        closePanel(true);
        if (item !== current) onPick(item);
      };
      optionButtons.push(opt);
      grid.append(opt);
    }
    section.append(grid);
    panel.append(section);
  }

  panel.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closePanel(true);
      return;
    }
    if (event.key === "ArrowDown" || event.key === "ArrowUp" || event.key === "ArrowRight" || event.key === "ArrowLeft") {
      const idx = optionButtons.indexOf(document.activeElement as HTMLButtonElement);
      if (idx < 0 || !optionButtons.length) return;
      event.preventDefault();
      const delta = event.key === "ArrowDown" || event.key === "ArrowRight" ? 1 : -1;
      const next = (idx + delta + optionButtons.length) % optionButtons.length;
      optionButtons[next].focus();
    }
  });

  trigger.onclick = () => {
    const nextOpen = panel.hidden;
    const scope = wrap.closest("dialog") ?? root;
    scope.querySelectorAll<HTMLElement>(".grouped-picker-panel:not([hidden])").forEach((other) => {
      if (other !== panel) {
        other.hidden = true;
        other.previousElementSibling?.setAttribute("aria-expanded", "false");
      }
    });
    panel.hidden = !nextOpen;
    trigger.setAttribute("aria-expanded", String(nextOpen));
    if (nextOpen) {
      const selected = panel.querySelector<HTMLElement>("[data-selected='true']") ?? optionButtons[0];
      selected?.scrollIntoView({ block: "nearest" });
      selected?.focus();
    }
  };

  wrap.append(trigger, panel);
  return wrap;
}

// 修改点(Step 4 + P1 无障碍/键盘): 行内分标签固定高度占位符抽屉，支持 ARIA tablist 与 Esc 收起。
function createPlaceholderControl(
  targetInput: HTMLInputElement | HTMLTextAreaElement,
  applyValue: (next: string) => void,
) {
  const trigger = el("button", r("insert_placeholder"), "secondary placeholder-trigger");
  trigger.type = "button";
  trigger.setAttribute("aria-expanded", "false");

  const drawer = el("div", "", "placeholder-drawer");
  drawer.hidden = true;
  let activeGroupId = PLACEHOLDER_GROUPS[0].id;

  const tabs = el("div", "", "placeholder-tabs");
  tabs.setAttribute("role", "tablist");
  const body = el("div", "", "placeholder-drawer-body");
  body.setAttribute("role", "tabpanel");

  const closeDrawer = (returnFocus = false) => {
    if (drawer.hidden) return;
    drawer.hidden = true;
    trigger.setAttribute("aria-expanded", "false");
    if (returnFocus) trigger.focus();
  };

  function renderGroup() {
    tabs.replaceChildren();
    body.replaceChildren();
    for (const grp of PLACEHOLDER_GROUPS) {
      const tab = el("button", t(grp.labelKey), "placeholder-tab");
      tab.type = "button";
      tab.setAttribute("role", "tab");
      const active = grp.id === activeGroupId;
      tab.setAttribute("aria-selected", String(active));
      tab.dataset.active = String(active);
      tab.onclick = () => {
        activeGroupId = grp.id;
        renderGroup();
      };
      tabs.append(tab);
    }
    const current = PLACEHOLDER_GROUPS.find((g) => g.id === activeGroupId) ?? PLACEHOLDER_GROUPS[0];
    if (current.noteKey) {
      body.append(el("p", t(current.noteKey), "placeholder-group-note"));
    }
    const items = el("div", "", "placeholder-drawer-items");
    for (const item of current.items) {
      const btn = el("button", "", "placeholder-item");
      btn.type = "button";
      btn.append(
        el("code", item.token, "placeholder-token"),
        el("span", t(item.labelKey), "placeholder-label"),
        el("span", `→ ${item.example}`, "placeholder-example"),
      );
      btn.onclick = () => {
        const { value, cursor } = insertPlaceholderAt(
          targetInput.value,
          item.token,
          targetInput.selectionStart,
          targetInput.selectionEnd,
        );
        targetInput.value = value;
        applyValue(value);
        targetInput.focus();
        targetInput.setSelectionRange(cursor, cursor);
        changed();
      };
      items.append(btn);
    }
    body.append(items);
  }

  drawer.addEventListener("keydown", (event) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closeDrawer(true);
    }
  });

  trigger.onclick = () => {
    const nextOpen = drawer.hidden;
    drawer.hidden = !nextOpen;
    trigger.setAttribute("aria-expanded", String(nextOpen));
    if (nextOpen && !tabs.childElementCount) renderGroup();
  };

  drawer.append(tabs, body);
  return { trigger, drawer };
}

// 修改点(Step 4): 行内可换行文件类型预设胶囊条，替代易遮挡的下拉菜单，点名称替换、点 + 追加。
function fileTypePresetStrip(
  getCurrent: () => string,
  applyPattern: (next: string) => void,
) {
  const wrap = el("div", "", "preset-chip-strip");
  wrap.append(el("span", r("preset_pattern_title"), "preset-strip-label"));
  const chips = el("div", "", "preset-chips");
  for (const preset of FILE_TYPE_PRESETS) {
    const label = t(preset.labelKey);
    const pill = el("span", "", "preset-chip");
    const fillBtn = el("button", label, "preset-chip-fill");
    fillBtn.type = "button";
    fillBtn.title = preset.pattern;
    fillBtn.onclick = () => {
      applyPattern(mergePatternPreset(getCurrent(), preset.pattern, "replace"));
    };
    const appendBtn = el("button", "+", "preset-chip-add");
    appendBtn.type = "button";
    const appendLabel = r("preset_append_aria", { name: label });
    appendBtn.setAttribute("aria-label", appendLabel);
    appendBtn.title = `${appendLabel} (${preset.pattern})`;
    appendBtn.onclick = () => {
      applyPattern(mergePatternPreset(getCurrent(), preset.pattern, "append"));
    };
    pill.append(fillBtn, appendBtn);
    chips.append(pill);
  }
  wrap.append(chips);
  return wrap;
}

// 修改点(Step 4): 工具栏「预设规则」改为定高居中原生弹窗，彻底消除列表顶部浮动菜单溢出。
function openPresetLibraryDialog(profile: NonNullable<ProfileEditor["draft"]>) {
  if (presetDialog) {
    if (presetDialog.open) presetDialog.close();
    presetDialog.remove();
  }
  presetReturnFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  const dlg = el("dialog", "", "preset-library-dialog");
  dlg.setAttribute("aria-labelledby", "preset-library-dialog-title");
  presetDialog = dlg;

  const head = el("div", "", "editor-dialog-head");
  const titleBox = el("div", "", "editor-dialog-title-box");
  const presetTitle = el("h3", r("preset_add_menu"));
  presetTitle.id = "preset-library-dialog-title";
  titleBox.append(
    presetTitle,
    el("p", r("builtin_preset_card_desc"), "field-hint"),
  );
  const closeBtn = button("✕", () => dlg.close(), "secondary icon-btn");
  closeBtn.setAttribute("aria-label", r("cancel"));
  head.append(titleBox, closeBtn);

  const body = el("div", "", "editor-dialog-body");
  const rootInput = el("input");
  rootInput.type = "text";
  rootInput.value = presetRootDir;
  rootInput.spellcheck = false;
  rootInput.autocomplete = "off";
  rootInput.className = "mono-input";
  rootInput.placeholder = DEFAULT_PRESET_ROOT_DIR;
  const destSpans: Array<{ preset: (typeof FILE_TYPE_PRESETS)[number]; node: HTMLElement }> = [];
  // 修改点：根目录变化时同步更新预览与完整路径提示。
  const syncRoot = (raw: string) => {
    presetRootDir = raw;
    for (const item of destSpans) {
      const fullDest = buildPresetDestination(presetRootDir, item.preset.folder);
      item.node.textContent = `→ ${fullDest}`;
      item.node.title = fullDest;
    }
  };
  rootInput.oninput = () => syncRoot(rootInput.value);

  const rootBar = el("div", "", "target-input-bar");
  const browseBtn = button(t("monitor.browse_folder"), () => {
    browseBtn.disabled = true;
    void pickFolder(normalizePresetRootDir(rootInput.value))
      .then((picked) => {
        if (picked) {
          rootInput.value = picked;
          syncRoot(picked);
        }
      })
      .finally(() => {
        browseBtn.disabled = false;
      });
  });
  browseBtn.prepend(icon("folder"));
  rootBar.append(rootInput, browseBtn);
  body.append(field(r("builtin_preset_root_label"), rootBar));

  const grid = el("div", "", "preset-library-grid");
  for (const preset of FILE_TYPE_PRESETS) {
    const card = el("div", "", "preset-library-card");
    const fullDest = buildPresetDestination(presetRootDir, preset.folder);
    const dest = el("span", `→ ${fullDest}`, "preset-dest");
    dest.title = fullDest;
    destSpans.push({ preset, node: dest });
    const patternCode = el("code", preset.pattern, "preset-card-pattern");
    patternCode.title = preset.pattern;
    const addOne = button(r("starter_apply"), () => {
      const created = createFileTypePresetRule(profile.rules.map((item) => item.id), preset.id, t, presetRootDir);
      profile.rules.push(created);
      selectedRule = created;
      dlg.close();
      redraw(`rule-${profile.rules.length - 1}`);
    }, "secondary preset-card-apply");
    card.append(
      el("strong", t(preset.labelKey), "preset-card-title"),
      patternCode,
      dest,
      addOne,
    );
    grid.append(card);
  }
  body.append(grid);

  const foot = el("div", "", "editor-dialog-foot");
  const addAll = button(r("preset_add_all"), () => {
    const created = createBuiltinPresetRules(profile.rules.map((item) => item.id), t, presetRootDir);
    profile.rules.push(...created);
    selectedRule = created[0];
    dlg.close();
    redraw(`rule-${profile.rules.length - created.length}`);
  }, "primary");
  foot.append(button(r("cancel"), () => dlg.close()), addAll);

  dlg.append(head, body, foot);
  dlg.addEventListener("close", () => {
    const returnTo = presetReturnFocus;
    presetReturnFocus = null;
    dlg.remove();
    if (presetDialog === dlg) presetDialog = undefined;
    restoreFocus(returnTo);
  });
  document.body.append(dlg);
  dlg.showModal();
}

// 修改点(内置预设): 一键载入内置 8 大文件分类预设配置草稿（经标准创建与保存校验链路）
function loadBuiltinPresetProfile(e: ProfileEditor) {
  disposeDialogs();
  const rootDir = normalizePresetRootDir(presetRootDir);
  presetRootDir = rootDir;
  const rules = createBuiltinPresetRules([], t, rootDir);
  e.create(r("builtin_preset_profile_name"), {
    idPrefix: "builtin-preset",
    rules,
  });
  selectedRule = e.draft?.rules[0];
  copyTargetRule = undefined;
  note("builtin_preset_loaded", { count: rules.length });
  remember();
  render();
}

// 修改点(内置预设): 零配置空状态下的内置预设总览与一键创建引导卡片
function builtinPresetProfileSection(e: ProfileEditor) {
  const wrap = el("section", "", "starter-templates fluent-card");
  wrap.append(
    el("h4", r("builtin_preset_card_title")),
    el("p", r("builtin_preset_card_desc"), "section-hint"),
  );

  const rootInput = el("input");
  rootInput.type = "text";
  rootInput.className = "mono-input";
  rootInput.value = presetRootDir;
  rootInput.spellcheck = false;
  rootInput.autocomplete = "off";
  rootInput.oninput = () => {
    presetRootDir = rootInput.value;
    syncPreviews();
  };

  const browseBtn = button(r("browse_folder"), () => {
    void (async () => {
      try {
        const picked = await pickFolder(normalizePresetRootDir(rootInput.value));
        if (!picked) return;
        presetRootDir = normalizePresetRootDir(picked);
        rootInput.value = presetRootDir;
        syncPreviews();
      } catch { /* Ignore native dialog cancel/error cleanly */ }
    })();
  }, "secondary");

  const loadBtn = button(r("builtin_preset_load_all"), () => {
    loadBuiltinPresetProfile(e);
  }, "primary requires-clean");

  const rootBar = el("div", "", "target-input-bar preset-root-bar");
  rootBar.append(rootInput, browseBtn, loadBtn);
  wrap.append(field(r("builtin_preset_root_label"), rootBar));

  const grid = el("div", "", "preset-preview-grid");
  const destNodes: Array<{ folder: string; node: HTMLElement }> = [];
  for (const preset of FILE_TYPE_PRESETS) {
    const card = el("article", "", "starter-card preset-preview-card");
    const fullDest = buildPresetDestination(presetRootDir, preset.folder);
    const destCode = el("code", fullDest, "starter-card-preview");
    destCode.title = fullDest;
    const extCode = el("code", preset.pattern, "preset-ext-list");
    extCode.title = preset.pattern;
    destNodes.push({ folder: preset.folder, node: destCode });
    card.append(
      el("strong", t(preset.labelKey), "starter-card-title"),
      extCode,
      destCode,
    );
    grid.append(card);
  }
  function syncPreviews() {
    const normalized = normalizePresetRootDir(presetRootDir);
    for (const entry of destNodes) {
      const next = buildPresetDestination(normalized, entry.folder);
      entry.node.textContent = next;
      entry.node.title = next;
    }
  }
  wrap.append(grid);
  return wrap;
}

function browseFolderButton(
  getCurrent: () => string,
  actionType: string,
  getFormat: () => string | null,
  applyValue: (next: string) => void,
) {
  return button(r("browse_folder"), () => {
    void (async () => {
      try {
        const chosen = await pickFolder(extractInitialDir(getCurrent()));
        if (!chosen) return;
        const next = applyPickedFolder(getCurrent(), chosen, actionType, getFormat());
        applyValue(next);
        changed();
      } catch (err) {
        notice = {
          key: typeof err === "string" && err.length ? err : "settings.dialog_unavailable",
          params: {},
        };
        updateStatus();
      }
    })();
  });
}

function browseExecutableButton(
  getCurrent: () => string,
  applyValue: (next: string) => void,
) {
  return button(r("browse_executable"), () => {
    void (async () => {
      try {
        const chosen = await pickExecutableFile(extractInitialDir(getCurrent()));
        if (!chosen) return;
        applyValue(chosen);
        changed();
      } catch (err) {
        notice = {
          key: typeof err === "string" && err.length ? err : "settings.dialog_unavailable",
          params: {},
        };
        updateStatus();
      }
    })();
  });
}

const MAX_CREDENTIAL_BYTES = 2560;

function openSecretRefDialog(
  ref: string,
  present: boolean,
  returnTo: HTMLElement,
  refresh: () => void,
  allowSshKey = false,
) {
  const store = vault.snapshot.status?.state;
  if (store !== "system" && store !== "unlocked") return;
  const dialog = el("dialog", "", "secret-dialog");
  dialog.setAttribute("aria-labelledby", "secret-dialog-title");
  const title = el("h3", r("secret_dialog_title"));
  title.id = "secret-dialog-title";
  const desc = el("p", r("secret_dialog_desc", {
    store: t(store === "system" ? "vault_ui.system" : "vault_ui.portable"),
  }), "field-hint");
  const refRow = el("div", "", "secret-dialog-ref");
  refRow.append(el("span", r("action_fields.secret_ref")), el("code", ref || "—"));

  const statusLine = el("p", "", "secret-dialog-status");
  statusLine.setAttribute("role", "status");

  let mode: "password" | "ssh_key" = "password";

  const passInput = passwordInput();
  passInput.placeholder = r("secret_dialog_placeholder");

  const confirmInput = passwordInput();
  confirmInput.placeholder = r("secret_dialog_confirm_placeholder");

  const passFields = el("div", "", "rule-grid");
  passFields.append(
    field(r("secret_dialog_passphrase"), passInput),
    field(r("secret_dialog_confirm"), confirmInput),
  );

  const pemInput = el("textarea");
  pemInput.autocomplete = "off";
  pemInput.spellcheck = false;
  pemInput.className = "mono-input";
  pemInput.placeholder = r("secret_dialog_ssh_key_placeholder");

  const keyPassInput = passwordInput();
  keyPassInput.placeholder = r("secret_dialog_ssh_passphrase_placeholder");

  const sshFields = el("div", "", "rule-grid");
  sshFields.hidden = true;
  sshFields.append(
    field(r("secret_dialog_ssh_key"), pemInput),
    el("p", r("secret_dialog_ssh_key_hint"), "field-hint"),
    field(r("secret_dialog_ssh_passphrase"), keyPassInput),
  );

  const clearInputs = () => {
    passInput.value = "";
    confirmInput.value = "";
    pemInput.value = "";
    keyPassInput.value = "";
  };
  let submitting = false;
  function report(message: string) {
    statusLine.dataset.tone = "error";
    statusLine.textContent = message;
    (mode === "password" ? passInput : pemInput).focus();
  }
  async function write(result: Promise<void>) {
    submitting = true;
    const controls = dialog.querySelectorAll<HTMLInputElement | HTMLButtonElement>("input, textarea, button, select");
    controls.forEach((control) => { control.disabled = true; });
    statusLine.dataset.tone = "neutral";
    statusLine.textContent = t("vault_ui.busy");
    try {
      await result;
      dialog.close();
    } catch (error) {
      const key = credentialError(error, "rules.secret_dialog_failed");
      await vault.refresh();
      if (vault.snapshot.status?.state !== store) dialog.close();
      else {
        controls.forEach((control) => { control.disabled = false; });
        report(t(key));
      }
    } finally {
      submitting = false;
      refresh();
    }
  }
  const saveBtn = button(r(present ? "secret_dialog_replace" : "secret_dialog_save"), () => {
    if (submitting) return;
    let payload: string;
    if (mode === "ssh_key") {
      const pem = pemInput.value.trim();
      const passphrase = keyPassInput.value || undefined;
      clearInputs();
      if (!pem) return report(r("secret_dialog_ssh_key_empty"));
      payload = JSON.stringify({ kind: "ssh_key", private_key_pem: pem, passphrase });
    } else {
      payload = passInput.value;
      const match = payload === confirmInput.value;
      clearInputs();
      if (!payload) return report(t("crypto.empty_passphrase"));
      if (!match) return report(r("secret_dialog_mismatch"));
    }
    if (new TextEncoder().encode(payload).length > MAX_CREDENTIAL_BYTES) {
      return report(t("crypto.secret_too_large", { max_bytes: MAX_CREDENTIAL_BYTES }));
    }
    void write(secretRefApi.set(ref, payload));
  }, "primary");

  const deleteBtn = button(r("secret_dialog_delete"), () => {
    if (submitting) return;
    clearInputs();
    const remove = button(r("delete"), () => void write(secretRefApi.delete(ref)), "secondary danger");
    actionDialog(r("secret_dialog_delete"), [remove], r("secret_dialog_delete_confirm", { ref }));
  }, "secondary danger");
  deleteBtn.hidden = !present;

  const cancelBtn = button(r("cancel"), () => dialog.close());
  dialog.oncancel = (event) => { if (submitting) event.preventDefault(); };
  dialog.onkeydown = (event) => {
    if (event.key === "Escape" && submitting) event.preventDefault();
    if (event.key !== "Enter" || event.isComposing || submitting || !(event.target instanceof HTMLInputElement)) return;
    event.preventDefault();
    if (event.target === passInput) confirmInput.focus();
    else saveBtn.click();
  };
  dialog.addEventListener("close", () => {
    clearInputs();
    dialog.remove();
    restoreFocus(returnTo);
  });

  dialog.append(title, desc, refRow);
  if (allowSshKey) {
    const modeSelect = select(
      mode,
      ["password", "ssh_key"],
      (next) => {
        mode = next === "ssh_key" ? "ssh_key" : "password";
        clearInputs();
        passFields.hidden = mode !== "password";
        sshFields.hidden = mode !== "ssh_key";
        statusLine.textContent = "";
      },
      (v) => r(v === "ssh_key" ? "secret_dialog_mode_ssh_key" : "secret_dialog_mode_password"),
    );
    dialog.append(field(r("secret_dialog_mode"), modeSelect));
  }
  dialog.append(passFields, sshFields, statusLine, row(deleteBtn, cancelBtn, saveBtn));
  document.body.append(dialog);
  dialog.showModal();
  passInput.focus();
}

function secretRefField(item: Item, hooks: SyncHooks) {
  const box = el("div", "", "template-field secret-ref-field");
  const statusBadge = badge(t("vault_ui.busy"));
  statusBadge.setAttribute("role", "status");
  const hint = el("p", "", "field-hint");
  let state: Awaited<ReturnType<typeof checkSecret>> | "unchecked" = "unchecked";
  let statusSequence = 0;
  let pending: Promise<void> | undefined;

  function showStatus(next: typeof state) {
    state = next;
    const { status, errorKey } = vault.snapshot;
    const blocked = state === "locked" || state === "unavailable";
    statusBadge.textContent = state === "locked" ? t("vault_ui.locked") : r(`secret_status_${state}`);
    statusBadge.dataset.tone = state === "saved" ? "ok" : state === "unchecked" ? "neutral"
      : state === "missing" || state === "locked" ? "caution" : "error";
    setKeyBtn.textContent = state === "locked" ? t("vault_ui.unlock")
      : state === "unavailable" ? t("vault_ui.retry") : r("secret_set_key");
    hint.textContent = blocked
      ? t(state === "locked" ? "vault_ui.locked_hint" : errorKey ?? "crypto.store_unavailable")
      : r("secret_ref_hint", { store: t(status?.state === "system" ? "vault_ui.system" : "vault_ui.portable") });
  }

  function refreshStatus() {
    if (!box.isConnected) return;
    const sequence = ++statusSequence;
    const status = vault.snapshot.status;
    statusBadge.textContent = t("vault_ui.busy");
    statusBadge.dataset.tone = "neutral";
    pending = checkSecret(status, text.value.trim()).then(async (result) => {
      if (sequence !== statusSequence || !box.isConnected) return;
      // A file may have changed between the status and presence checks.
      if ((result === "locked" || result === "unavailable") && (status?.state === "system" || status?.state === "unlocked")) {
        await vault.refresh();
        if (sequence !== statusSequence || !box.isConnected) return;
        if (vault.snapshot.status?.state !== status.state) {
          refreshAll();
          return;
        }
      }
      pending = undefined;
      showStatus(result);
    });
  }
  const refreshAll = () => hooks.secretChecks.forEach((refresh) => refresh());
  hooks.secretChecks.push(refreshStatus);

  const text = input(String(item.secret_ref ?? ""), (v) => {
    item.secret_ref = v.trim();
    ++statusSequence;
    pending = undefined;
    if (state !== "locked" && state !== "unavailable") showStatus("unchecked");
    hooks.syncSummary();
  });
  text.classList.add("mono-input");
  text.setAttribute("aria-label", r("action_fields.secret_ref"));
  text.placeholder = "vault-key-1";
  text.addEventListener("input", () => {
    const original = text.value;
    const leading = original.length - original.trimStart().length;
    const cleaned = original.trim();
    if (cleaned !== original) {
      text.value = cleaned;
      const start = Math.max(0, (text.selectionStart ?? cleaned.length) - leading);
      const end = Math.max(0, (text.selectionEnd ?? cleaned.length) - leading);
      text.setSelectionRange(Math.min(start, cleaned.length), Math.min(end, cleaned.length));
    }
    item.secret_ref = text.value;
  });
  text.addEventListener("blur", () => {
    text.value = text.value.trim();
    item.secret_ref = text.value;
    if (state === "unchecked") refreshStatus();
  });

  const setKeyBtn = button(r("secret_set_key"), async () => {
    const sequence = statusSequence;
    if (pending) await pending;
    if (sequence !== statusSequence || !box.isConnected || document.activeElement !== setKeyBtn || vault.snapshot.busy) return;
    if (state === "locked" && vault.snapshot.status?.state === "locked") {
      openVaultDialog("unlock", setKeyBtn, refreshAll);
    } else if (state === "unavailable" || state === "locked") {
      await vault.refresh();
      refreshAll();
    } else if (state === "saved" || state === "missing") {
      openSecretRefDialog(text.value.trim(), state === "saved", setKeyBtn, refreshAll,
        item.type === "upload" && item.protocol === "sftp");
    } else {
      showStatus("invalid");
      text.focus();
    }
  });

  const bar = el("div", "", "target-input-bar");
  bar.append(text, setKeyBtn, statusBadge);
  const wrapper = el("div", "", "rule-field");
  wrapper.append(el("span", r("action_fields.secret_ref"), "field-label-text"), bar);
  box.append(wrapper, hint);
  return box;
}

type SyncHooks = {
  secretChecks: (() => void)[];
  syncSummary: () => void;
  syncAdvancedConditions?: () => void;
  onQuickPatternInput?: (value: string) => void;
  onAdvancedPatternInput?: (value: string) => void;
  onQuickTargetInput?: (value: string) => void;
  onAdvancedTargetInput?: (value: string) => void;
};

function templateField(item: Item, key: string, isPrimaryAction: boolean, hooks: SyncHooks) {
  const box = el("div", "", "template-field");
  const text = input(String(item[key] ?? ""), (v) => {
    item[key] = v;
    if (isPrimaryAction) hooks.onAdvancedTargetInput?.(v);
    hooks.syncSummary();
  });
  text.classList.add("mono-input");
  if (isPrimaryAction) text.dataset.syncAdvancedTarget = "true";

  const applyValue = (next: string) => {
    text.value = next;
    item[key] = next;
    if (isPrimaryAction) hooks.onAdvancedTargetInput?.(next);
    hooks.syncSummary();
  };

  const controls = el("div", "", "target-input-bar");
  controls.append(text);
  if (key === "destination" || key === "destination_dir") {
    controls.append(
      browseFolderButton(
        () => text.value,
        item.type,
        () => (typeof item.format === "string" ? item.format : null),
        applyValue,
      ),
    );
  }
  const ph = createPlaceholderControl(text, applyValue);
  controls.append(ph.trigger);

  const wrapper = el("div", "", "rule-field");
  wrapper.append(el("span", r(`action_fields.${key}`), "field-label-text"), controls, ph.drawer);
  const hintKey = key === "template"
    ? "rename_hint"
    : key === "destination_dir"
    ? "destination_dir_hint"
    : "destination_hint";
  box.append(
    wrapper,
    el("p", r(hintKey), "field-hint"),
  );
  return box;
}

// 修改点(Phase B1): SFTP 主机公钥 / FTPS 证书 SHA-256 指纹输入框 + 显式手动「获取指纹 / 测试连接」按钮（零自动联网、零凭据发送）
function uploadFingerprintField(
  item: Item,
  key: "host_key_sha256" | "tls_cert_sha256",
  value: unknown,
  label: string,
  update: (v: unknown) => void,
) {
  const box = el("div", "", "template-field");
  const ctrl = input(String(value ?? ""), (v) => update(v.trim()));
  ctrl.classList.add("mono-input");
  ctrl.placeholder = "SHA256:...";

  const statusLine = el("p", "", "field-hint");
  statusLine.hidden = true;
  let probeSeq = 0;

  const probeBtn = button(r("probe_fingerprint"), () => {
    const protocol = String(item.protocol ?? "sftp") as UploadProtocol;
    const host = String(item.host ?? "").trim();
    const portText = String(item.port ?? "").trim();
    const port = Number(portText);
    if (!host || !/^\d+$/.test(portText) || !Number.isInteger(port) || port < 1 || port > 65535) {
      statusLine.textContent = r("probe_fingerprint_need_host_port");
      statusLine.hidden = false;
      return;
    }
    const seq = ++probeSeq;
    probeBtn.disabled = true;
    statusLine.textContent = r("probe_fingerprint_loading");
    statusLine.hidden = false;
    void probeUploadFingerprint(protocol, host, port)
      .then((res) => {
        if (seq !== probeSeq) return;
        const stillMatches = String(item.protocol ?? "sftp") === protocol
          && String(item.host ?? "").trim() === host
          && Number(String(item.port ?? "").trim()) === port;
        if (!stillMatches) return;
        if (key === "host_key_sha256") {
          ctrl.value = res.fingerprint_sha256;
          update(res.fingerprint_sha256);
          statusLine.textContent = r("probe_fingerprint_sftp_ok");
        } else if (res.system_ca_trusted === true) {
          statusLine.textContent = r("probe_fingerprint_ftps_ca_trusted");
        } else {
          ctrl.value = res.fingerprint_sha256;
          update(res.fingerprint_sha256);
          statusLine.textContent = r("probe_fingerprint_ftps_self_signed");
        }
        statusLine.hidden = false;
      })
      .catch((error) => {
        if (seq !== probeSeq) return;
        const localized = error && typeof error === "object" && "key" in error
          ? (error as LocalizedMessage)
          : { key: "network.connect_failed", params: {} };
        statusLine.textContent = translate(localized);
        statusLine.hidden = false;
      })
      .finally(() => {
        if (seq === probeSeq) probeBtn.disabled = false;
      });
  });

  const bar = el("div", "", "target-input-bar");
  bar.append(ctrl, probeBtn);
  const wrapper = el("div", "", "rule-field");
  wrapper.append(el("span", label, "field-label-text"), bar);
  const hintKey = key === "host_key_sha256" ? "host_key_sha256_hint" : "tls_cert_sha256_hint";
  box.append(wrapper, statusLine, el("p", r(hintKey), "field-hint"));
  return box;
}

function triStateSelect(value: unknown, update: (next: boolean | null) => void) {
  const encoded = value === true ? "true" : value === false ? "false" : "unchanged";
  return select(
    encoded,
    ["unchanged", "true", "false"],
    (next) => {
      update(next === "true" ? true : next === "false" ? false : null);
      changed();
    },
    (v) => (v === "unchanged" ? r("enum.unchanged") : v === "true" ? r("enabled") : r("disabled")),
  );
}

function editFields(item: Item, isPrimaryCondition: boolean, isPrimaryAction: boolean, hooks: SyncHooks) {
  const fields = el("div", "", "rule-grid");
  if (item.type === "print") {
    fields.append(banner("warning", t("risk.print_action"), "error"));
  } else if (item.type === "open_with") {
    fields.append(banner("warning", t("risk.external_script"), "error"));
  } else if (item.type === "upload") {
    // 修改点(S6-04): 远程上传动作展示强制高危提示
    fields.append(banner("warning", t("risk.network_upload"), "error"));
  } else if (item.type === "send_mail") {
    // 修改点(S6-04): 加密邮件动作展示强制高危提示
    fields.append(banner("warning", t("risk.network_mail"), "error"));
  }
  // 修改点(Phase B1): 构造只读渲染条目列表，确保旧版 JSON 省略的可选指纹字段仍能按协议展示且不修改原 item 触发误脏标记
  const entries: [string, unknown][] = Object.entries(item);
  if (item.type === "upload") {
    const activePinKey = item.protocol === "sftp" ? "host_key_sha256" : "tls_cert_sha256";
    if (!entries.some(([k]) => k === activePinKey)) {
      const insertAfter = entries.findIndex(([k]) => k === "secret_ref");
      const entry: [string, unknown] = [activePinKey, ""];
      if (insertAfter >= 0) entries.splice(insertAfter + 1, 0, entry);
      else entries.push(entry);
    }
  }
  for (const [key, value] of entries) {
    if (key === "type") continue;
    // 修改点(S6-04 + Phase B1): SFTP 仅显示主机公钥指纹，FTPS 仅显示可选 TLS 证书指纹
    if (item.type === "upload" && key === "host_key_sha256" && item.protocol !== "sftp") {
      continue;
    }
    if (item.type === "upload" && key === "tls_cert_sha256" && item.protocol === "sftp") {
      continue;
    }
    const label = r(`action_fields.${key}`);
    const update = (v: unknown) => {
      item[key] = v;
      hooks.syncSummary();
    };
    const keyChoices = fieldChoices(item, key);
    if (key === "values") {
      const values = value as string[];
      const extBox = el("div", "", "template-field");
      values.forEach((v, i) =>
        extBox.append(
          row(
            field(
              r("extension_value", { n: i + 1 }),
              input(v, (s) => {
                values[i] = s;
                hooks.syncSummary();
              }),
            ),
            button(r("remove"), () => {
              values.splice(i, 1);
              redraw();
            }),
          ),
        )
      );
      extBox.append(button(r("add_extension"), () => {
        values.push("");
        redraw();
      }));
      fields.append(extBox);
    } else if (key === "destination" || key === "destination_dir" || key === "template") {
      fields.append(templateField(item, key, isPrimaryAction, hooks));
    } else if (key === "secret_ref") {
      fields.append(secretRefField(item, hooks));
    } else if (key === "executable" && item.type === "open_with") {
      const exeBox = el("div", "", "template-field");
      const exeInput = input(String(value ?? ""), (v) => {
        update(v);
        if (isPrimaryAction) hooks.onAdvancedTargetInput?.(v);
      });
      exeInput.classList.add("mono-input");
      if (isPrimaryAction) exeInput.dataset.syncAdvancedTarget = "true";
      const applyExe = (next: string) => {
        exeInput.value = next;
        update(next);
        if (isPrimaryAction) hooks.onAdvancedTargetInput?.(next);
      };
      const bar = el("div", "", "target-input-bar");
      bar.append(exeInput, browseExecutableButton(() => exeInput.value, applyExe));
      const wrapper = el("div", "", "rule-field");
      wrapper.append(el("span", label, "field-label-text"), bar);
      exeBox.append(wrapper, el("p", r("open_with_hint"), "field-hint"));
      fields.append(exeBox);
    } else if (key === "arguments" && item.type === "open_with") {
      const lines = Array.isArray(value) ? value.map((v) => String(v)).join("\n") : "";
      const area = input(lines, (v) => {
        const parsed = v.split(/\r?\n/).map((line) => line.trim()).filter((line) => line.length > 0);
        update(parsed);
      }, true);
      area.classList.add("mono-input");
      area.placeholder = r("open_with_args_hint");
      fields.append(field(label, area));
    } else if ((key === "read_only" || key === "hidden") && item.type === "change_properties") {
      fields.append(field(label, triStateSelect(value, (next) => update(next))));
    } else if (key === "modified_unix_seconds" && item.type === "change_properties") {
      const ctrl = input(value === null || value === undefined ? "" : String(value), (v) => {
        update(v.trim().length === 0 ? null : v.trim());
      });
      ctrl.classList.add("mono-input");
      ctrl.placeholder = r("modified_unix_hint");
      fields.append(field(label, ctrl));
    } else if (key === "chunk_bytes" && item.type === "split") {
      const box = el("div", "", "template-field");
      const ctrl = input(String(value ?? 10_485_760), (v) => {
        update(v);
      });
      ctrl.classList.add("mono-input");
      box.append(field(label, ctrl), el("p", r("chunk_bytes_hint"), "field-hint"));
      fields.append(box);
    } else if ((key === "host_key_sha256" || key === "tls_cert_sha256") && item.type === "upload") {
      // 修改点(Phase B1): 统一渲染 SFTP 主机公钥 / FTPS 可选 TLS 证书指纹输入框与一键探测按钮
      fields.append(uploadFingerprintField(item, key, value, label, update));
    } else if (key === "remote_path" && item.type === "upload") {
      // 修改点(S6-04 + Phase B1): 远程上传路径模板输入框接入右侧模板变量选择器
      const box = el("div", "", "template-field");
      const ctrl = input(String(value ?? "/uploads/{filename}"), (v) => update(v));
      ctrl.classList.add("mono-input");
      ctrl.placeholder = "/uploads/{filename}";
      const applyRemote = (next: string) => {
        ctrl.value = next;
        update(next);
      };
      const controls = el("div", "", "target-input-bar");
      const ph = createPlaceholderControl(ctrl, applyRemote);
      controls.append(ctrl, ph.trigger);
      const wrapper = el("div", "", "rule-field");
      wrapper.append(el("span", label, "field-label-text"), controls, ph.drawer);
      box.append(wrapper, el("p", r("remote_path_hint"), "field-hint"));
      fields.append(box);
    } else if (key === "to" && item.type === "send_mail") {
      // 修改点(S6-04): 邮件收件人列表（支持换行或逗号分隔）
      const lines = Array.isArray(value) ? value.map((v) => String(v)).join("\n") : "";
      const area = input(lines, (v) => {
        const parsed = v.split(/[\r\n,]+/).map((line) => line.trim()).filter((line) => line.length > 0);
        update(parsed);
      }, true);
      area.classList.add("mono-input");
      area.placeholder = r("mail_to_hint");
      fields.append(field(label, area));
    } else if (key === "body" && item.type === "send_mail") {
      // 修改点(S6-04): 邮件纯文本正文模板
      const area = input(String(value ?? ""), (v) => update(v), true);
      area.placeholder = r("mail_body_hint");
      fields.append(field(label, area));
    } else if (key === "port" && (item.type === "upload" || item.type === "send_mail")) {
      const ctrl = input(String(value ?? ""), (v) => update(v.trim()));
      ctrl.classList.add("mono-input");
      fields.append(field(label, ctrl));
    } else if (typeof value === "boolean") {
      fields.append(check(label, value, (v) => {
        update(v);
        if (key === "permanent" || key === "delete_source" || key === "delete_parts") redraw();
      }));
      if (key === "permanent" && value) {
        fields.append(banner("warning", t("risk.permanent_delete"), "error"));
      }
      if ((key === "delete_source" || key === "delete_parts") && value) {
        fields.append(banner("warning", t("risk.delete_source"), "error"));
      }
    } else if (keyChoices) {
      fields.append(field(
        label,
        select(String(value), keyChoices, (v) => {
          update(v);
          // 修改点(S6-04): 切换上传/邮件加密协议时自动同步标准默认端口并刷新可见字段
          if (item.type === "upload" && key === "protocol") {
            const curPort = Number(item.port);
            if (!Number.isFinite(curPort) || [22, 21, 990].includes(curPort)) {
              item.port = v === "sftp" ? 22 : v === "ftps_implicit" ? 990 : 21;
            }
            if (v !== "sftp") {
              item.host_key_sha256 = null;
              if (item.tls_cert_sha256 === null || item.tls_cert_sha256 === undefined) item.tls_cert_sha256 = "";
            } else {
              item.tls_cert_sha256 = null;
              if (item.host_key_sha256 === null || item.host_key_sha256 === undefined) item.host_key_sha256 = "";
            }
            redraw();
          } else if (item.type === "send_mail" && key === "security") {
            const curPort = Number(item.port);
            if (!Number.isFinite(curPort) || [465, 587].includes(curPort)) {
              item.port = v === "smtps" ? 465 : 587;
            }
            redraw();
          } else if (isPrimaryAction && key === "format") {
            redraw();
          } else {
            changed();
          }
        }, (v) => r(`enum.${v}`)),
      ));
    } else {
      const ctrl = input(String(value ?? ""), (v) => {
        update(v);
        if (isPrimaryCondition && key === "pattern") hooks.onAdvancedPatternInput?.(v);
      }, item.type === "text_contains");
      if (isPrimaryCondition && key === "pattern") ctrl.dataset.syncAdvancedPattern = "true";
      const wrapped = field(label, ctrl);
      if (item.type === "text_contains" && key === "value") {
        const box = el("div", "", "template-field");
        box.append(wrapped, el("p", r("text_contains_hint"), "field-hint"));
        fields.append(box);
      } else {
        fields.append(wrapped);
      }
    }
  }
  return fields;
}

function itemList(rule: Rule, group: "conditions" | "actions", hooks: SyncHooks) {
  const items = rule[group];
  const isAction = group === "actions";
  const kinds = isAction ? actions : conditions;
  const make = isAction ? action : condition;
  const primaryCondIndex = isAction ? -1 : findPrimaryMatchIndex(rule);
  const name = isAction
    ? (v: string) => v === "delete" ? r("delete") : actionName(v)
    : (v: string) => r(`condition.${v}`);
  const section = el("section", "", "rule-group editor-section");
  const head = el("div", "", "editor-section-head");
  const addBtn = button(r(isAction ? "action_add" : "condition_add"), () => {
    items.push(make(kinds[0]));
    redraw(anchor(items.length - 1));
  });
  head.append(el("h4", r(group)), badge(String(items.length), "neutral"), addBtn);
  section.append(head);

  const anchor = (i: number) => `${group}-${i}`;
  if (!isAction && !items.length) {
    section.append(banner("info", r(rule.filter_mode === "any" ? "empty_any" : "empty_all"), "caution"));
  }
  items.forEach((item, i) => {
    const block = el("div", "", "rule-item");
    block.id = anchor(i);
    const supported = kinds.includes(item.type);
    // 修改点(Step 4): 高级标签中的动作/条件类型也统一使用固定高度分类选择器，告别巨长平铺下拉框。
    const kind = supported
      ? groupedPicker(
        item.type,
        isAction ? ACTION_GROUPS : CONDITION_GROUPS,
        (v) => {
          items[i] = make(v);
          redraw(anchor(i));
        },
        name,
        `${r("type")} ${i + 1}`,
      )
      : el("strong", name(item.type), "warning");
    const remove = button(r(isAction ? "action_remove" : "condition_remove"), () => {
      items.splice(i, 1);
      redraw();
    }, "secondary danger");
    remove.disabled = isAction && items.length === 1;
    block.append(row(badge(`#${i + 1}`, "neutral", "mono-badge"), kind, ...arrows(items, i, anchor), remove));
    if (supported) {
      block.append(editFields(item, !isAction && i === primaryCondIndex, isAction && i === 0, hooks));
    } else {
      const raw = el("details");
      raw.append(el("summary", r("opaque")), el("pre", stringify(item)));
      block.append(raw);
    }
    section.append(block);
  });
  return section;
}

// 修改点(Step 4 规则添加与编辑重构): 独立居中定高弹窗 + 「基础设置 / 高级条件与动作链」双标签，
// 替代原列表内 3–4 层展开/收起；基础标签内嵌文件类型胶囊条、固定高度分类动作选择器与行内占位符抽屉。
function buildRuleEditorTabs(rule: Rule, onSwitchTab: (tab: "basic" | "advanced") => void) {
  const wrap = el("div", "", "editor-tabs");
  wrap.setAttribute("role", "tablist");

  const basicTab = el("button", r("editor_tab_basic"), "editor-tab");
  basicTab.type = "button";
  basicTab.setAttribute("role", "tab");
  basicTab.setAttribute("aria-selected", String(editingTab === "basic"));
  basicTab.dataset.active = String(editingTab === "basic");
  basicTab.onclick = () => onSwitchTab("basic");

  const advTab = el("button", "", "editor-tab");
  advTab.type = "button";
  advTab.setAttribute("role", "tab");
  advTab.setAttribute("aria-selected", String(editingTab === "advanced"));
  advTab.dataset.active = String(editingTab === "advanced");
  const advBadge = badge(
    r("advanced_summary", { conditions: rule.conditions.length, actions: rule.actions.length }),
    hasAdvancedConfig(rule) ? "accent" : "neutral",
  );
  advTab.append(el("span", r("editor_tab_advanced")), advBadge);
  advTab.onclick = () => onSwitchTab("advanced");

  wrap.append(basicTab, advTab);
  // 修改点(P1 无障碍/键盘): 标签栏支持左右方向键切换基础/高级标签。
  wrap.addEventListener("keydown", (event) => {
    if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
      event.preventDefault();
      onSwitchTab(editingTab === "basic" ? "advanced" : "basic");
    }
  });
  return { wrap, advBadge };
}

function buildBasicRulePanel(
  rule: Rule,
  syncHeader: () => void,
  switchToAdvanced: () => void,
) {
  const panel = el("div", "", "quick-rule-grid");

  // ① 规则名称 + 启用开关
  const nameInput = input(rule.name, (v) => {
    rule.name = v;
    syncHeader();
  });
  nameInput.id = "rule-editor-name-input";
  nameInput.classList.add("quick-name-input");
  const nameWrap = el("div", "", "quick-field quick-field-wide");
  const nameHead = el("div", "", "quick-field-head");
  const nameLabel = el("label", r("rule_name"), "quick-field-label");
  nameLabel.htmlFor = nameInput.id;
  nameHead.append(
    badge("1", "accent", "step-num"),
    nameLabel,
    toggleSwitch(r("enabled"), rule.enabled, (v) => {
      rule.enabled = v;
      syncHeader();
    }),
  );
  nameWrap.append(nameHead, nameInput);

  // ② 文件匹配（输入框 + 正则开关 + 行内文件类型预设胶囊条，零弹出菜单）
  const matchState = readQuickMatch(rule);
  const matchInput = el("input");
  matchInput.type = "text";
  matchInput.value = matchState.pattern;
  matchInput.spellcheck = false;
  matchInput.autocomplete = "off";
  matchInput.className = "mono-input quick-match-input";
  matchInput.placeholder = r(matchState.isRegex ? "quick_regex_placeholder" : "quick_match_placeholder");

  let isRegex = matchState.isRegex;
  const matchHint = el("p", r(isRegex ? "quick_regex_hint" : "quick_match_hint"), "field-hint");
  matchInput.oninput = () => {
    writeQuickMatch(rule, matchInput.value, isRegex);
    syncHeader();
    changed();
  };

  const regexSwitch = el("label", "", "regex-toggle");
  const regexBox = el("input");
  regexBox.type = "checkbox";
  regexBox.checked = isRegex;
  regexBox.onchange = () => {
    isRegex = regexBox.checked;
    matchInput.placeholder = r(isRegex ? "quick_regex_placeholder" : "quick_match_placeholder");
    matchHint.textContent = r(isRegex ? "quick_regex_hint" : "quick_match_hint");
    writeQuickMatch(rule, matchInput.value, isRegex);
    syncHeader();
    changed();
  };
  regexSwitch.append(regexBox, el("span", r("quick_regex_toggle")));

  const matchHead = el("div", "", "quick-field-head");
  matchHead.append(
    badge("2", "accent", "step-num"),
    el("span", r("quick_match_label"), "quick-field-label"),
    regexSwitch,
  );
  const presetStrip = fileTypePresetStrip(
    () => matchInput.value,
    (next) => {
      if (isRegex) {
        isRegex = false;
        regexBox.checked = false;
        matchInput.placeholder = r("quick_match_placeholder");
        matchHint.textContent = r("quick_match_hint");
      }
      matchInput.value = next;
      writeQuickMatch(rule, next, false);
      syncHeader();
      changed();
      matchInput.focus();
    },
  );
  const matchWrap = el("div", "", "quick-field quick-field-wide");
  matchWrap.append(matchHead, matchInput, presetStrip, matchHint);

  // ③ 执行动作（5 大分组固定最大高度可滚动面板，替代 21 项巨长原生 select）
  const actionState = readQuickAction(rule);
  const actionWrap = el("div", "", "quick-field quick-field-wide");
  const actionHead = el("div", "", "quick-field-head");
  actionHead.append(
    badge("3", "accent", "step-num"),
    el("span", r("quick_action_label"), "quick-field-label"),
  );
  actionWrap.append(actionHead);

  if (actionState.supported) {
    const actionPicker = groupedPicker(
      actionState.type,
      ACTION_GROUPS,
      (v) => {
        setQuickActionType(rule, v);
        redraw();
      },
      (v) => v === "delete" ? r("delete") : actionName(v),
      r("quick_action_label"),
    );
    actionWrap.append(actionPicker);

    if (actionState.format !== null && rule.actions[0]) {
      const formatOpts = fieldChoices(rule.actions[0], "format") ?? choices.format;
      const formatRow = el("div", "", "quick-inline-segment");
      formatRow.append(el("span", r("action_fields.format"), "field-label-text"));
      const seg = el("div", "", "segmented-radio-group");
      seg.setAttribute("role", "radiogroup");
      seg.setAttribute("aria-label", r("action_fields.format"));
      for (const fmt of formatOpts) {
        const b = el("button", r(`enum.${fmt}`), "segmented-radio-btn");
        b.type = "button";
        b.setAttribute("role", "radio");
        b.setAttribute("aria-checked", String(fmt === actionState.format));
        b.onclick = () => {
          writeQuickCompressFormat(rule, fmt);
          redraw();
        };
        seg.append(b);
      }
      formatRow.append(seg);
      actionWrap.append(formatRow);
    }

    if (actionState.type === "delete") {
      actionWrap.append(
        check(r("action_fields.permanent"), actionState.permanent, (v) => {
          writeQuickDeletePermanent(rule, v);
          redraw();
        }),
      );
      if (actionState.permanent) {
        actionWrap.append(banner("warning", t("risk.permanent_delete"), "error"));
      }
    } else if (actionState.type === "print") {
      actionWrap.append(banner("warning", t("risk.print_action"), "error"));
    } else if (actionState.type === "open_with") {
      actionWrap.append(banner("warning", t("risk.external_script"), "error"));
    } else if (actionState.type === "upload") {
      // 修改点(P1 风险横幅一致性): 基础标签选中 upload/send_mail 时与高级标签同样展示网络传输风险提示。
      actionWrap.append(banner("warning", t("risk.network_upload"), "error"));
    } else if (actionState.type === "send_mail") {
      actionWrap.append(banner("warning", t("risk.network_mail"), "error"));
    } else if (
      (actionState.type === "encrypt" || actionState.type === "decrypt" || actionState.type === "split")
      && rule.actions[0]?.delete_source === true
    ) {
      actionWrap.append(banner("warning", t("risk.delete_source"), "error"));
    } else if (actionState.type === "join" && rule.actions[0]?.delete_parts === true) {
      actionWrap.append(banner("warning", t("risk.delete_source"), "error"));
    }

    // 修复 upload / send_mail / encrypt / split 等需要高级参数的动作在基础页缺少引导的问题
    if (ACTION_NEEDS_ADVANCED.has(actionState.type)) {
      const hintBar = el("div", "", "quick-advanced-prompt");
      hintBar.append(
        el("span", r("m2_quick_hint"), "field-hint"),
        button(r("open_advanced_params"), switchToAdvanced, "secondary"),
      );
      actionWrap.append(hintBar);
    }
  } else {
    actionWrap.append(banner("warning", r("opaque_quick_hint"), "caution"));
  }

  panel.append(nameWrap, matchWrap, actionWrap);

  // ④ 目标位置 / 命名模板 / 程序路径 + 行内分标签占位符抽屉
  if (actionState.supported && actionState.targetKey) {
    const targetWrap = el("div", "", "quick-field quick-field-wide");
    const targetHead = el("div", "", "quick-field-head");
    const targetLabelKey = actionState.targetKey === "template"
      ? "quick_rename_label"
      : actionState.targetKey === "executable"
      ? "action_fields.executable"
      : actionState.targetKey === "destination_dir"
      ? "action_fields.destination_dir"
      : "quick_target_label";
    targetHead.append(
      badge("4", "accent", "step-num"),
      el("span", r(targetLabelKey), "quick-field-label"),
    );

    const targetInput = el("input");
    targetInput.type = "text";
    targetInput.value = actionState.targetValue;
    targetInput.spellcheck = false;
    targetInput.autocomplete = "off";
    targetInput.className = "mono-input quick-target-input";
    targetInput.oninput = () => {
      writeQuickTarget(rule, targetInput.value);
      syncHeader();
      changed();
    };

    const applyTargetValue = (next: string) => {
      targetInput.value = next;
      writeQuickTarget(rule, next);
      syncHeader();
    };

    const bar = el("div", "", "target-input-bar");
    bar.append(targetInput);
    let placeholderDrawer: HTMLElement | undefined;
    if (actionState.targetKey === "destination" || actionState.targetKey === "destination_dir") {
      bar.append(
        browseFolderButton(
          () => targetInput.value,
          actionState.type,
          () => readQuickAction(rule).format,
          applyTargetValue,
        ),
      );
      const ph = createPlaceholderControl(targetInput, applyTargetValue);
      bar.append(ph.trigger);
      placeholderDrawer = ph.drawer;
    } else if (actionState.targetKey === "executable") {
      bar.append(browseExecutableButton(() => targetInput.value, applyTargetValue));
    } else {
      const ph = createPlaceholderControl(targetInput, applyTargetValue);
      bar.append(ph.trigger);
      placeholderDrawer = ph.drawer;
    }

    const hintKey = actionState.targetKey === "template"
      ? "rename_hint"
      : actionState.targetKey === "executable"
      ? "open_with_hint"
      : actionState.targetKey === "destination_dir"
      ? "destination_dir_hint"
      : "destination_hint";
    targetWrap.append(targetHead, bar);
    if (placeholderDrawer) targetWrap.append(placeholderDrawer);
    targetWrap.append(el("p", r(hintKey), "field-hint"));
    panel.append(targetWrap);
  }

  return panel;
}

function buildAdvancedRulePanel(rule: Rule, syncHeader: () => void) {
  const advBody = el("div", "", "advanced-body");
  const hooks: SyncHooks = { syncSummary: syncHeader, secretChecks: [] };

  const basic = el("section", "", "editor-section");
  const basicHead = el("div", "", "editor-section-head");
  basicHead.append(el("h4", r("basic_info")));
  const grid = el("div", "", "rule-grid");

  const makeSegment = (
    current: string,
    opts: readonly string[],
    onChange: (v: string) => void,
    ariaLabel: string,
  ) => {
    const seg = el("div", "", "segmented-radio-group");
    seg.setAttribute("role", "radiogroup");
    seg.setAttribute("aria-label", ariaLabel);
    for (const opt of opts) {
      const b = el("button", r(opt), "segmented-radio-btn");
      b.type = "button";
      b.setAttribute("role", "radio");
      b.setAttribute("aria-checked", String(opt === current));
      b.onclick = () => {
        if (opt !== current) onChange(opt);
      };
      seg.append(b);
    }
    return seg;
  };

  const targetField = el("div", "", "rule-field");
  targetField.append(
    el("span", r("target_kind"), "field-label-text"),
    makeSegment(rule.target_kind, ["file", "directory", "both"], (v) => {
      rule.target_kind = v;
      redraw();
    }, r("target_kind")),
  );
  const modeField = el("div", "", "rule-field");
  modeField.append(
    el("span", r("filter_mode"), "field-label-text"),
    makeSegment(rule.filter_mode, ["all", "any", "none"], (v) => {
      rule.filter_mode = v;
      redraw();
    }, r("filter_mode")),
  );

  grid.append(
    field(r("rule_id"), input(rule.id, (v) => { rule.id = v; })),
    targetField,
    modeField,
  );
  basic.append(
    basicHead,
    grid,
    check(r("continue_matching"), rule.continue_matching, (v) => {
      rule.continue_matching = v;
      redraw();
    }),
  );

  advBody.append(
    basic,
    itemList(rule, "conditions", hooks),
    itemList(rule, "actions", hooks),
  );
  if (hooks.secretChecks.length) {
    void vault.refresh().then(() => hooks.secretChecks.forEach((check) => check()));
  }
  return advBody;
}

function renderEditorDialogContent(anchor?: string) {
  if (!editorDialog || !editingRule) return;
  const rule = editingRule;
  const body = editorDialog.querySelector<HTMLElement>(".editor-dialog-body");
  const titleEl = editorDialog.querySelector<HTMLElement>(".editor-dialog-title");
  const summaryEl = editorDialog.querySelector<HTMLElement>(".editor-dialog-summary");
  const tabsSlot = editorDialog.querySelector<HTMLElement>(".editor-dialog-tabs-slot");
  if (!body || !titleEl || !summaryEl || !tabsSlot) return;

  const syncHeader = () => {
    // 修改点：弹窗标题截断时仍可检查完整规则名和动作链。
    titleEl.textContent = rule.name || r("rule_edit");
    titleEl.title = titleEl.textContent;
    summaryEl.textContent = summarizeRuleNatural(rule, t, actionName);
    summaryEl.title = summaryEl.textContent;
    const badgeEl = tabsSlot.querySelector<HTMLElement>(".badge");
    if (badgeEl) {
      badgeEl.textContent = r("advanced_summary", {
        conditions: rule.conditions.length,
        actions: rule.actions.length,
      });
      badgeEl.dataset.tone = hasAdvancedConfig(rule) ? "accent" : "neutral";
    }
  };

  const { wrap: tabs } = buildRuleEditorTabs(rule, (nextTab) => {
    if (editingTab === nextTab) return;
    editingTab = nextTab;
    renderEditorDialogContent();
  });
  tabsSlot.replaceChildren(tabs);
  syncHeader();

  body.replaceChildren(
    editingTab === "basic"
      ? buildBasicRulePanel(rule, syncHeader, () => {
        editingTab = "advanced";
        renderEditorDialogContent();
      })
      : buildAdvancedRulePanel(rule, syncHeader),
  );
  if (anchor) {
    body.querySelector(`#${anchor}`)?.scrollIntoView({ block: "nearest" });
  }
}

// 修改点(P1 草稿隔离/Esc 分层关闭/焦点归还): 仅在点击「完成」时将弹窗副本合入 profile.rules 并落盘草稿，
// 取消时直接丢弃临时副本；关闭弹窗后归还触发按钮焦点。
function closeRuleDialog(commit: boolean) {
  const rule = editingRule;
  const target = editingTargetRule;
  const isNew = editingIsNew;
  const returnTo = editorReturnFocus;
  const profile = editor?.draft;
  let targetIdx = -1;
  if (commit && rule && profile) {
    if (isNew) {
      profile.rules.push(rule);
      targetIdx = profile.rules.length - 1;
      selectedRule = rule;
    } else if (target) {
      const idx = profile.rules.indexOf(target);
      if (idx >= 0) {
        profile.rules[idx] = rule;
        targetIdx = idx;
        if (selectedRule === target) selectedRule = rule;
        if (copyTargetRule === target) copyTargetRule = rule;
      }
    }
  }
  disposeDialogs();
  if (commit) {
    redraw(targetIdx >= 0 ? `rule-${targetIdx}` : undefined);
    // 修改点：重绘后原按钮已移除，明确回到编辑按钮，避免聚焦首行禁用的上移按钮。
    const edit = root.querySelector<HTMLButtonElement>(`#rule-${targetIdx} .rule-edit`);
    restoreFocus(edit ?? returnTo);
  } else {
    restoreFocus(returnTo);
  }
}

function openRuleDialog(
  rule: Rule,
  options: { isNew?: boolean; focusSelector?: string; tab?: "basic" | "advanced" } = {},
) {
  const returnTo = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  disposeDialogs();
  editingIsNew = Boolean(options.isNew);
  editingTargetRule = editingIsNew ? undefined : rule;
  editingRule = editingIsNew ? rule : structuredClone(rule);
  editingTab = options.tab ?? "basic";
  editorReturnFocus = returnTo;
  if (!editingIsNew) selectedRule = rule;

  const dlg = el("dialog", "", "rule-editor-dialog");
  dlg.setAttribute("aria-labelledby", "rule-editor-dialog-title");
  editorDialog = dlg;

  const head = el("div", "", "editor-dialog-head");
  const titleBox = el("div", "", "editor-dialog-title-box");
  const titleEl = el("h3", editingRule.name || r("rule_edit"), "editor-dialog-title");
  titleEl.id = "rule-editor-dialog-title";
  titleBox.append(
    titleEl,
    el("p", "", "editor-dialog-summary field-hint"),
  );
  const closeBtn = button("✕", () => closeRuleDialog(false), "secondary icon-btn");
  closeBtn.setAttribute("aria-label", r("cancel"));
  head.append(titleBox, closeBtn);

  const tabsSlot = el("div", "", "editor-dialog-tabs-slot");
  const body = el("div", "", "editor-dialog-body");

  const foot = el("div", "", "editor-dialog-foot");
  const leftFoot = el("div", "", "editor-dialog-foot-left");
  if (!editingIsNew && editingTargetRule) {
    const targetRef = editingTargetRule;
    const removeBtn = button(r("rule_remove"), () => {
      const confirm = row(
        button(r("cancel"), () => confirm.replaceWith(removeBtn)),
        button(r("remove_confirm"), () => {
          const rules = editor!.draft!.rules;
          const idx = rules.indexOf(targetRef);
          if (idx >= 0) rules.splice(idx, 1);
          if (selectedRule === targetRef) selectedRule = rules[idx] ?? rules[idx - 1];
          if (copyTargetRule === targetRef) copyTargetRule = undefined;
          disposeDialogs();
          redraw();
        }, "secondary danger"),
      );
      removeBtn.replaceWith(confirm);
    }, "secondary danger");
    leftFoot.append(removeBtn);
  }
  const rightFoot = row(
    button(r("cancel"), () => closeRuleDialog(false)),
    button(r("editor_done"), () => closeRuleDialog(true), "primary"),
  );
  foot.append(leftFoot, rightFoot);

  dlg.append(head, tabsSlot, body, foot);
  // 修改点(P1 弹窗交互): Esc 先关闭已展开的分类动作面板或占位符抽屉，避免一次 Esc 意外丢失整个编辑弹窗；
  // 点击面板外区域时自动收起分类动作面板。
  dlg.addEventListener("keydown", (event) => {
    if (event.key !== "Escape") return;
    const openPanel = dlg.querySelector<HTMLElement>(".grouped-picker-panel:not([hidden])");
    if (openPanel) {
      event.preventDefault();
      openPanel.hidden = true;
      const trig = openPanel.previousElementSibling as HTMLElement | null;
      trig?.setAttribute("aria-expanded", "false");
      trig?.focus();
      return;
    }
    const openDrawer = dlg.querySelector<HTMLElement>(".placeholder-drawer:not([hidden])");
    if (openDrawer) {
      event.preventDefault();
      openDrawer.hidden = true;
      const trig = openDrawer.parentElement?.querySelector<HTMLElement>(".placeholder-trigger") ?? null;
      trig?.setAttribute("aria-expanded", "false");
      trig?.focus();
    }
  });
  dlg.addEventListener("click", (event) => {
    const targetNode = event.target instanceof Node ? event.target : null;
    dlg.querySelectorAll<HTMLElement>(".grouped-picker-panel:not([hidden])").forEach((openPanel) => {
      const pickerWrap = openPanel.closest(".grouped-picker");
      if (!targetNode || !pickerWrap?.contains(targetNode)) {
        openPanel.hidden = true;
        openPanel.previousElementSibling?.setAttribute("aria-expanded", "false");
      }
    });
  });
  dlg.addEventListener("cancel", (event) => {
    event.preventDefault();
    const openPanel = dlg.querySelector<HTMLElement>(".grouped-picker-panel:not([hidden])");
    if (openPanel) {
      openPanel.hidden = true;
      const trig = openPanel.previousElementSibling as HTMLElement | null;
      trig?.setAttribute("aria-expanded", "false");
      trig?.focus();
      return;
    }
    const openDrawer = dlg.querySelector<HTMLElement>(".placeholder-drawer:not([hidden])");
    if (openDrawer) {
      openDrawer.hidden = true;
      const trig = openDrawer.parentElement?.querySelector<HTMLElement>(".placeholder-trigger") ?? null;
      trig?.setAttribute("aria-expanded", "false");
      trig?.focus();
      return;
    }
    closeRuleDialog(false);
  });
  document.body.append(dlg);
  renderEditorDialogContent();
  dlg.showModal();
  if (options.focusSelector) {
    const target = dlg.querySelector<HTMLInputElement>(options.focusSelector);
    target?.focus();
    target?.select();
  }
}

function starterTemplatesSection(profile: ProfileEditor["draft"]) {
  const wrap = el("section", "", "starter-templates fluent-card");
  wrap.append(
    el("h4", r("starter_title")),
    el("p", r("starter_subtitle"), "section-hint"),
  );
  const grid = el("div", "", "starter-grid");
  for (const tpl of STARTER_TEMPLATES) {
    const card = el("article", "", "starter-card");
    card.append(
      el("strong", t(tpl.titleKey), "starter-card-title"),
      el("p", t(tpl.descKey), "starter-card-desc"),
      el("code", `${tpl.pattern} → ${tpl.destination}`, "starter-card-preview"),
      button(r("starter_apply"), () => {
        if (!profile) return;
        const created = createStarterRule(profile, tpl.id, t);
        // 修改点(P1 草稿隔离): 新建模板规则在点「完成」前不合入 profile.rules。
        openRuleDialog(created, { isNew: true, focusSelector: ".quick-target-input" });
      }, "secondary"),
    );
    grid.append(card);
  }
  wrap.append(grid);
  return wrap;
}

function copyToProfileBar(rule: Rule, otherProfiles: [string, string][]) {
  const bar = el("div", "", "copy-profile-bar");
  const picker = select(
    otherProfiles[0][0],
    otherProfiles.map(([id]) => id),
    () => {},
    (id) => {
      const found = otherProfiles.find(([pid]) => pid === id);
      return found ? `${found[1]} · ${found[0]}` : id;
    },
  );
  const confirm = button(r("copy_to_profile_confirm"), () => {
    const targetId = picker.value;
    const targetName = otherProfiles.find(([pid]) => pid === targetId)?.[1] ?? targetId;
    void run(async () => {
      await copyRuleToProfile(targetId, rule);
      copyTargetRule = undefined;
      note("copied_to_profile", { rule: rule.name, profile: targetName });
    });
  }, "primary");
  const cancel = button(r("cancel"), () => {
    copyTargetRule = undefined;
    render();
  });
  bar.append(field(r("copy_to_profile_label"), picker), row(cancel, confirm));
  return bar;
}

function isInteractiveControl(target: EventTarget | null): boolean {
  return target instanceof Element && Boolean(target.closest("button, input, select, textarea, label.rule-switch, a"));
}

function addNewRuleAndFocus() {
  if (!editor?.draft || editor.importing) return;
  const rules = editor.draft.rules;
  const created = newRule(editor.draft, r("rule_default", { n: rules.length + 1 }));
  created.actions = [action("move")];
  copyTargetRule = undefined;
  // 修改点(Step 4 + P1 草稿隔离): 新增规则直接打开居中编辑弹窗，点击「完成」后再合入 profile.rules 并写草稿。
  openRuleDialog(created, { isNew: true, focusSelector: ".quick-name-input" });
}

// 修改点：次级操作在原生对话框内展开，列表重绘时连同旧目标一起移除。
function actionDialog(title: string, actions: HTMLButtonElement[], question?: string) {
  const dialog = el("dialog", "", "rule-actions-dialog");
  dialog.setAttribute("aria-label", title);
  const cancel = button(r("cancel"), () => dialog.close());
  dialog.append(el("h3", title));
  if (question) dialog.append(el("p", question));
  for (const control of actions) control.addEventListener("click", () => dialog.close(), { capture: true });
  dialog.append(row(...actions, cancel));
  dialog.onclose = () => dialog.remove();
  root.append(dialog);
  dialog.showModal();
  if (question) cancel.focus();
}

function ruleList(e: ProfileEditor, topRow: HTMLElement) {
  const profile = e.draft!;
  const rules = profile.rules;
  const otherProfiles = e.state.profiles.filter(([id]) => id !== profile.id);
  const section = el("section", "", "rule-list");
  const add = button(r("rule_add"), () => addNewRuleAndFocus(), "primary");
  add.prepend(icon("add"));
  const presetBtn = button(r("preset_add_menu"), () => openPresetLibraryDialog(profile), "secondary");

  const listHead = el("div", "", "section-head");
  // 修改点：预设库与添加规则并列常驻，配置管理收起时不影响模板和高级编辑。
  const listActions = el("div", "", "rule-list-actions");
  listActions.append(presetBtn, add);
  topRow.append(listActions);
  const count = el("span", "", "muted-text");
  const updateCount = () => {
    count.textContent = r("rule_summary", { count: rules.length, enabled: rules.filter(rule => rule.enabled).length });
  };
  updateCount();
  listHead.append(el("h3", r("rule_order")), count);
  section.append(listHead);
  if (!rules.length) section.append(el("p", r("no_rules"), "section-hint"), starterTemplatesSection(profile));

  const anchor = (i: number) => `rule-${i}`;
  rules.forEach((rule, i) => {
    const isSelected = selectedRule === rule;
    const card = el("article", "", "rule-card");
    card.id = anchor(i);
    card.dataset.enabled = String(rule.enabled);
    card.dataset.expanded = "false";
    card.dataset.selected = String(isSelected);

    // Drag grip + priority badge
    const grip = el("div", "", "drag-handle rule-grip");
    grip.append(el("span", "⠿", "grip-dots"), el("span", `#${i + 1}`, "priority-badge"));

    // Toggle switch sits outside .drag-handle so clicking never starts a drag
    const enableToggle = toggleSwitch(r("enabled"), rule.enabled, (v) => {
      rule.enabled = v;
      card.dataset.enabled = String(v);
      updateCount();
    });
    const toggleInput = enableToggle.querySelector<HTMLInputElement>("input")!;

    // Main summary block (also draggable via .drag-handle)
    const main = el("div", "", "drag-handle rule-main");
    const titleLine = el("div", "", "rule-title-line");
    const title = el("strong", rule.name, "rule-title");
    titleLine.append(title);
    if (rule.continue_matching) titleLine.append(badge(r("continue_badge"), "accent"));

    const pills = el("div", "", "rule-summary-pills");

    // 修改点：摘要只显示一次，长文本可悬停查看，也可用键盘进入编辑器查看原值。
    const condSummary = summarizeConditions(rule, t);
    const actSummary = summarizeActions(rule, actionName);
    main.title = summarizeRuleNatural(rule, t, actionName);
    if (rule.conditions.length > 1 || rule.filter_mode !== "all") {
      pills.append(badge(condSummary.modeTag, "neutral", "mono-badge"));
    }
    const condEl = el("span", condSummary.detail, "rule-cond-detail");
    condEl.title = condSummary.detail;
    const actionWrap = el("span", "", "rule-action-summary");
    actionWrap.append(
      el("span", "→", "rule-arrow"),
      badge(actSummary.label, actSummary.highRisk ? "error" : "accent"),
    );
    if (actSummary.destination) {
      const destChip = el("code", actSummary.destination, "rule-dest-chip");
      destChip.title = actSummary.destination;
      actionWrap.append(destChip);
    }
    pills.append(condEl);
    main.append(titleLine, pills, actionWrap);

    // Compact row actions: ↑ ↓ Duplicate Copy-to Edit
    const dupBtn = button(r("rule_duplicate"), () => {
      const cloned = duplicateRule(profile, rule, r("copy_suffix"));
      selectedRule = cloned;
      copyTargetRule = undefined;
      redraw(anchor(i + 1));
      openRuleDialog(cloned, { focusSelector: ".quick-name-input" });
    });
    const copyBtn = otherProfiles.length > 0
      ? button(r("copy_to_profile"), () => {
        copyTargetRule = copyTargetRule === rule ? undefined : rule;
        selectedRule = rule;
        render();
      })
      : null;

    // 修改点(Step 4): 点击「编辑」或双击卡片统一打开居中规则编辑弹窗，无需行内展开/收起。
    const edit = button(r("rule_edit"), () => openRuleDialog(rule), "secondary rule-edit");

    // 修改点：保留全部原动作；快捷键排序只作用于当前规则行，不截获表单按键。
    const controls = el("div", "", "rule-row-actions");
    const more = button("", () => {
      const ops = [...arrows(rules, i, anchor), dupBtn];
      if (copyBtn) ops.push(copyBtn);
      actionDialog(rule.name, ops);
    }, "secondary rule-more");
    for (const [control, key, glyph] of [[edit, "rule_edit", "edit"], [more, "rule_more", "more"]] as const) {
      control.title = r(key);
      control.setAttribute("aria-label", control.title);
      control.replaceChildren(icon(glyph));
    }
    controls.append(enableToggle, edit, more);

    const summaryRow = el("div", "", "rule-summary-row");
    summaryRow.append(grip, main, controls);
    summaryRow.tabIndex = 0;
    summaryRow.onkeydown = (event) => {
      if (event.target !== summaryRow || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
      if (event.key === "Enter") openRuleDialog(rule);
      if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
      event.preventDefault();
      const to = i + (event.key === "ArrowUp" ? -1 : 1);
      if (to < 0 || to >= rules.length) return;
      selectedRule = rule;
      move(rules, i, to);
      redraw(anchor(to));
      root.querySelector<HTMLElement>(`#${anchor(to)} .rule-summary-row`)?.focus();
    };

    summaryRow.addEventListener("click", (event) => {
      if (isInteractiveControl(event.target)) return;
      if (isCtrlToggleClick(event)) {
        event.preventDefault();
        rule.enabled = !rule.enabled;
        toggleInput.checked = rule.enabled;
        card.dataset.enabled = String(rule.enabled);
        updateCount();
        changed();
        return;
      }
      selectedRule = rule;
      root.querySelectorAll<HTMLElement>(".rule-card").forEach((node) => {
        node.dataset.selected = String(node === card);
      });
    });

    summaryRow.addEventListener("dblclick", (event) => {
      if (isInteractiveControl(event.target)) return;
      openRuleDialog(rule);
    });

    card.append(summaryRow);
    if (copyTargetRule === rule && otherProfiles.length > 0) {
      card.append(copyToProfileBar(rule, otherProfiles));
    }
    section.append(card);
  });

  if (rules.length) section.append(el("p", `${r("order")} ${r("shortcuts_hint")}`, "section-hint shortcuts-hint"));
  cancelDrag = bindRuleDrag(section, (from, to) => {
    move(rules, from, to);
    redraw(anchor(to));
  });
  return section;
}

function render() {
  if (!t) return;
  cancelDrag?.();
  cancelDrag = undefined;
  root.replaceChildren();
  const e = editor;
  if (!e) {
    const empty = el("div", "", "fluent-card empty-card");
    empty.append(el("p", notice ? translate(notice) : r("loading")));
    if (notice) empty.append(button(r("retry"), () => void loadRules()));
    root.append(empty);
    return;
  }

  // 修改点：管理区按需展开；新建/导入时自动展示名称和 ID，避免误编辑原配置。
  const toolbar = el("section", "", "profile-bar");
  const topRow = el("div", "", "profile-bar-top");
  const management = el("div", "", "fluent-card profile-management");
  management.id = "profile-management";
  management.hidden = Boolean(e.state.json && !e.creating && !e.importing);
  const manage = button(r("manage_profile"), () => {
    management.hidden = !management.hidden;
    manage.setAttribute("aria-expanded", String(!management.hidden));
  }, "secondary profile-manager");
  manage.setAttribute("aria-controls", management.id);
  manage.setAttribute("aria-expanded", String(!management.hidden));
  const createProfile = () => {
    disposeDialogs();
    e.create(r("new_profile"));
    selectedRule = undefined;
    copyTargetRule = undefined;
    redraw();
    const name = root.querySelector<HTMLInputElement>("#profile-name");
    name?.focus();
    name?.select();
  };
  if (e.state.json) {
    const names = new Map(e.state.profiles);
    const current = JSON.parse(e.state.json).id;
    const picker = select(current, [...names.keys()], (id) => {
      picker.value = current;
      // 空 ID 不是合法配置 ID，可安全作为新建入口，不与自定义名称冲突。
      if (!id) return createProfile();
      void run(async (ed) => {
        await ed.select(id);
        disposeDialogs();
        selectedRule = undefined;
        copyTargetRule = undefined;
        note("selected");
      });
    }, (id) => `${names.get(id)} · ${id}`);
    picker.className = "requires-clean";
    picker.add(new Option(`＋ ${r("new_profile")}`, ""));
    picker.setAttribute("aria-label", r("profile"));
    picker.title = r("profile_hint");
    topRow.append(picker);
  } else {
    topRow.append(el("p", r("no_profiles"), "muted-text"));
  }

  const toolButtons = el("div", "", "profile-tool-actions");
  toolButtons.append(
    button(r("new_profile"), createProfile, "secondary requires-clean"),
    // 修改点(内置预设): 工具栏提供一键载入 APP 内置分类预设配置入口
    button(r("builtin_preset_btn"), () => {
      loadBuiltinPresetProfile(e);
    }, "secondary requires-clean"),
    importButton(false),
    importButton(true),
  );
  if (e.state.json) {
    toolButtons.append(
      button(
        r("export"),
        () => void run(async (ed) => note("exported", { path: await ed.export() })),
        "secondary requires-clean",
      ),
    );
  }
  topRow.append(manage);
  toolbar.append(topRow, management);
  management.append(toolButtons);

  const p = e.draft;
  if (p && e.state.json && !e.creating && !e.importing) {
    // 修改点：只向后端提交已核对的保存快照；切换配置或重绘后旧确认框不能删除新配置。
    toolButtons.append(button(r("delete_profile"), () => {
      const expected = e.state.json;
      const confirm = button(r("delete_profile"), () => {
        if (editor !== e || e.dirty || e.state.json !== expected) return;
        void run(async (ed) => {
          await ed.remove();
          selectedRule = undefined;
          copyTargetRule = undefined;
          note("profile_deleted");
        });
      }, "danger-primary");
      actionDialog(r("delete_profile"), [confirm], r("delete_profile_confirm", {
        name: p.name, id: p.id, count: p.rules.length,
      }));
    }, "secondary danger requires-clean profile-delete"));
  }
  if (p) {
    const name = input(p.name, (v) => p.name = v);
    name.id = "profile-name";
    const id = input(p.id, (v) => p.id = v);
    id.readOnly = !e.creating;
    const identity = el("div", "", "profile-identity-row");
    identity.append(field(r("profile_name"), name), field(r("profile_id"), id));
    management.append(identity);
    if (e.creating) management.append(el("p", r("id_hint"), "field-hint"));
  }

  if (e.state.json) {
    const meta = el("div", "", "profile-meta-bar");
    meta.append(el("span", r("profile_hint"), "profile-hint-text"));
    if (e.state.path) {
      const pathDetails = el("details", "", "path-disclosure");
      pathDetails.append(
        el("summary", r("path")),
        el("code", e.state.path, "profile-path"),
      );
      meta.append(pathDetails);
    }
    management.append(meta);
  }
  root.append(toolbar);

  // Keep .rule-footer immediately after .rule-list so bindRuleDrag's list.nextElementSibling works!
  if (p) {
    root.append(e.importing ? importReview(e) : ruleList(e, topRow));
  } else {
    // 修改点(内置预设): 首次使用或无配置时直接展示内置文件类型预设总览与一键创建入口
    root.append(builtinPresetProfileSection(e));
  }
  root.append(el("div", "", "rule-footer"));
  updateStatus();
}

// 修改点(Step 4): 点击分类选择器外部时自动收起展开中的 .grouped-picker-panel。
document.addEventListener("pointerdown", (event) => {
  const target = event.target instanceof Element ? event.target : null;
  const currentPicker = target?.closest(".grouped-picker") ?? null;
  document.querySelectorAll<HTMLElement>(".grouped-picker-panel:not([hidden])").forEach((panel) => {
    if (panel.closest(".grouped-picker") !== currentPicker) {
      panel.hidden = true;
      panel.previousElementSibling?.setAttribute("aria-expanded", "false");
    }
  });
});

// Guarded keyboard shortcuts for the Rules page (Ctrl+N new rule, Delete remove selected rule).
window.addEventListener("keydown", (event) => {
  const cmd = classifyRulesShortcut({
    key: event.key,
    ctrlKey: event.ctrlKey,
    altKey: event.altKey,
    metaKey: event.metaKey,
    shiftKey: event.shiftKey,
    targetEditable: isEditableTarget(event.target),
    rulesVisible: !root.hidden,
    dialogOpen: Boolean(document.querySelector("dialog[open]")),
    hasProfile: Boolean(editor?.draft),
    importing: Boolean(editor?.importing),
    hasSelected: Boolean(selectedRule && editor?.draft?.rules.includes(selectedRule)),
    busy,
  });
  if (!cmd || !editor?.draft) return;
  event.preventDefault();
  if (cmd === "new") {
    addNewRuleAndFocus();
  } else if (cmd === "delete" && selectedRule) {
    const rules = editor.draft.rules;
    const idx = rules.indexOf(selectedRule);
    if (idx < 0) return;
    const removed = rules.splice(idx, 1)[0];
    if (editingTargetRule === removed || editingRule === removed) disposeDialogs();
    if (copyTargetRule === removed) copyTargetRule = undefined;
    selectedRule = rules[idx] ?? rules[idx - 1];
    redraw();
  }
});

export function openQuickRuleForPattern(pattern: string) {
  if (!t || !editor || editor.importing) return;
  if (!editor.draft) {
    editor.create(r("new_profile"));
    render();
  }
  const profile = editor.draft!;
  const created = createRuleForPattern(profile, pattern, r("quick_rule_for", { pattern }));
  copyTargetRule = undefined;
  // 修改点(P1 草稿隔离): 快捷创建规则在点「完成」前不合入 profile.rules。
  openRuleDialog(created, { isNew: true, focusSelector: ".quick-target-input" });
}

export function isRulesDirty(): boolean {
  // An uncommitted modal edits a clone, so editor.dirty alone misses it.
  return Boolean(editor?.dirty || editorDialog?.open);
}

export function clearRulesDraft() {
  storageFailed = !clearProfileDraft(localStorage);
  disposeDialogs();
  selectedRule = undefined;
  copyTargetRule = undefined;
  editor?.discard();
}

export function renderRules(locale: Locale) {
  activeLocale = locale;
  t = translator(locale);
  render();
  if (editorDialog?.open && editingRule) renderEditorDialogContent();
}
export async function loadRules(options: { discardDraft?: boolean } = {}) {
  notice = undefined;
  if (options.discardDraft) {
    clearRulesDraft();
  }
  try {
    const state = await getProfiles();
    if (isRulesDirty()) return;
    const loaded = loadProfileEditorWithDraft(state, localStorage, options);
    editor = loaded.editor;
    storageFailed = loaded.storageFailed;
    disposeDialogs();
    selectedRule = undefined;
    copyTargetRule = undefined;
    if (loaded.restored) note("restored");
  } catch (error) {
    note(error === "rules.precision" ? "precision" : "load_failed");
  }
  render();
}
