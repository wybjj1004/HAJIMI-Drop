import { choices, fieldChoices, profileText } from "../api/profileText";
import { pickExecutableFile, pickFolder, secretRefApi } from "../api/dialogs";
import { bindRuleDrag } from "./ruleDrag";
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
  applyPickedFolder,
  buildPresetDestination,
  classifyRulesShortcut,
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
} from "./ruleForm";

const root = document.querySelector<HTMLElement>("#rules")!;
let editor: ProfileEditor | undefined;
let activeLocale: Locale | undefined;
let t: ReturnType<typeof translator>;
let active: Rule | undefined;
let selectedRule: Rule | undefined;
let copyTargetRule: Rule | undefined;
let busy = false;
let notice: LocalizedMessage | undefined;
let storageFailed = false;
let cancelDrag: (() => void) | undefined;
// 修改点(内置预设): 记录本次会话中用户选择的预设整理根目录，默认 C:\Sorted
let presetRootDir = DEFAULT_PRESET_ROOT_DIR;
const advancedOpen = new WeakSet<Rule>();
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
function changed() {
  notice = undefined;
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
      editor!.discard();
      active = undefined;
      selectedRule = undefined;
      copyTargetRule = undefined;
      redraw();
    });
    const save = button(r(editor.conflict ? "fork_draft" : editor.importing ? "import_confirm" : "save"), () => {
      void run(async (e) => {
        if (e.conflict) e.forkDraft();
        await e.save();
        active = undefined;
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
        active = undefined;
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

function redraw(anchor?: string) {
  notice = undefined;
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

function placeholderMenu(
  targetInput: HTMLInputElement | HTMLTextAreaElement,
  applyValue: (next: string) => void,
) {
  const details = el("details", "", "placeholder-menu");
  const trigger = el("summary", r("insert_placeholder"), "secondary placeholder-trigger");
  details.append(trigger);

  const popover = el("div", "", "placeholder-popover");
  for (const group of PLACEHOLDER_GROUPS) {
    const section = el("div", "", "placeholder-group");
    section.append(el("div", t(group.labelKey), "placeholder-group-title"));
    if (group.noteKey) {
      section.append(el("p", t(group.noteKey), "placeholder-group-note"));
    }
    const items = el("div", "", "placeholder-items");
    for (const item of group.items) {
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
        details.open = false;
        targetInput.focus();
        targetInput.setSelectionRange(cursor, cursor);
        changed();
      };
      items.append(btn);
    }
    section.append(items);
    popover.append(section);
  }
  details.append(popover);
  return details;
}

// 修改点(内置预设): 规则匹配输入框旁的 DropIt 风格文件类型预设下拉菜单（支持替换或追加后缀）
function fileTypePresetMenu(
  getCurrent: () => string,
  applyPattern: (next: string) => void,
) {
  const details = el("details", "", "placeholder-menu");
  details.append(el("summary", r("preset_pattern_menu"), "secondary placeholder-trigger"));

  const popover = el("div", "", "placeholder-popover");
  const section = el("div", "", "placeholder-group");
  section.append(el("div", r("preset_pattern_title"), "placeholder-group-title"));

  const items = el("div", "", "placeholder-items");
  for (const preset of FILE_TYPE_PRESETS) {
    const label = t(preset.labelKey);
    const rowWrap = el("div", "", "preset-item-row");
    const fillBtn = el("button", "", "placeholder-item preset-fill-btn");
    fillBtn.type = "button";
    fillBtn.append(
      el("span", label, "placeholder-label"),
      el("code", preset.pattern, "placeholder-token preset-pattern-code"),
    );
    fillBtn.onclick = () => {
      applyPattern(mergePatternPreset(getCurrent(), preset.pattern, "replace"));
      details.open = false;
    };

    const appendBtn = el("button", "+", "secondary preset-append-btn");
    appendBtn.type = "button";
    const appendLabel = r("preset_append_aria", { name: label });
    appendBtn.setAttribute("aria-label", appendLabel);
    appendBtn.title = appendLabel;
    appendBtn.onclick = () => {
      applyPattern(mergePatternPreset(getCurrent(), preset.pattern, "append"));
      details.open = false;
    };

    rowWrap.append(fillBtn, appendBtn);
    items.append(rowWrap);
  }

  section.append(items);
  popover.append(section);
  details.append(popover);
  return details;
}

// 修改点(内置预设): 向当前配置一键添加单条或全部 8 类 DropIt 预设规则的下拉菜单
function addPresetRuleMenu(profile: NonNullable<ProfileEditor["draft"]>) {
  const details = el("details", "", "placeholder-menu");
  details.append(el("summary", r("preset_add_menu"), "secondary placeholder-trigger"));

  const popover = el("div", "", "placeholder-popover");
  const allBtn = button(r("preset_add_all"), () => {
    const created = createBuiltinPresetRules(profile.rules.map((item) => item.id), t, presetRootDir);
    profile.rules.push(...created);
    active = created[0];
    selectedRule = created[0];
    details.open = false;
    redraw();
  }, "primary");
  popover.append(allBtn);

  const items = el("div", "", "placeholder-items");
  for (const preset of FILE_TYPE_PRESETS) {
    const btn = el("button", "", "placeholder-item preset-fill-btn");
    btn.type = "button";
    btn.append(
      el("span", t(preset.labelKey), "placeholder-label"),
      el("code", preset.pattern, "placeholder-token preset-pattern-code"),
    );
    btn.onclick = () => {
      const created = createFileTypePresetRule(profile.rules.map((item) => item.id), preset.id, t, presetRootDir);
      profile.rules.push(created);
      active = created;
      selectedRule = created;
      details.open = false;
      redraw();
    };
    items.append(btn);
  }
  popover.append(items);
  details.append(popover);
  return details;
}

// 修改点(内置预设): 一键载入内置 8 大文件分类预设配置草稿（经标准创建与保存校验链路）
function loadBuiltinPresetProfile(e: ProfileEditor) {
  const rootDir = normalizePresetRootDir(presetRootDir);
  presetRootDir = rootDir;
  const rules = createBuiltinPresetRules([], t, rootDir);
  e.create(r("builtin_preset_profile_name"), {
    idPrefix: "builtin-preset",
    rules,
  });
  active = undefined;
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
    const destCode = el("code", buildPresetDestination(presetRootDir, preset.folder), "starter-card-preview");
    destNodes.push({ folder: preset.folder, node: destCode });
    card.append(
      el("strong", t(preset.labelKey), "starter-card-title"),
      el("code", preset.pattern, "preset-ext-list"),
      destCode,
    );
    grid.append(card);
  }
  function syncPreviews() {
    const normalized = normalizePresetRootDir(presetRootDir);
    for (const entry of destNodes) {
      entry.node.textContent = buildPresetDestination(normalized, entry.folder);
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

// 修改点(S6-04): 凭据对话框支持密码与 SFTP SSH 私钥切换，并前置校验 Win32 2560B 上限与销毁清空
const MAX_WINDOWS_CREDENTIAL_BYTES = 2560;

function openSecretRefDialog(
  secretRef: string,
  onStatusChange: (present: boolean) => void,
  allowSshKey = false,
) {
  const ref = secretRef.trim();
  const dialog = el("dialog", "", "secret-dialog");
  const title = el("h3", r("secret_dialog_title"));
  const desc = el("p", r("secret_dialog_desc"), "field-hint");
  const refRow = el("div", "", "secret-dialog-ref");
  refRow.append(el("span", r("action_fields.secret_ref")), el("code", ref || "—"));

  const statusLine = el("p", "", "secret-dialog-status");
  statusLine.setAttribute("role", "status");

  let mode: "password" | "ssh_key" = "password";

  const passInput = el("input");
  passInput.type = "password";
  passInput.autocomplete = "new-password";
  passInput.spellcheck = false;
  passInput.placeholder = r("secret_dialog_placeholder");

  const confirmInput = el("input");
  confirmInput.type = "password";
  confirmInput.autocomplete = "new-password";
  confirmInput.spellcheck = false;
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

  const keyPassInput = el("input");
  keyPassInput.type = "password";
  keyPassInput.autocomplete = "new-password";
  keyPassInput.spellcheck = false;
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
  const closeDialog = () => {
    clearInputs();
    if (dialog.open) dialog.close();
    dialog.remove();
  };

  const saveBtn = button(r("secret_dialog_save"), () => {
    void (async () => {
      let payload = "";
      if (mode === "ssh_key") {
        const pem = pemInput.value.trim();
        const passphrase = keyPassInput.value;
        clearInputs();
        if (!pem) {
          statusLine.textContent = r("secret_dialog_ssh_key_empty");
          return;
        }
        const encodedObj: Record<string, string> = { kind: "ssh_key", private_key_pem: pem };
        if (passphrase) encodedObj.passphrase = passphrase;
        payload = JSON.stringify(encodedObj);
      } else {
        const value = passInput.value;
        const confirm = confirmInput.value;
        clearInputs();
        if (!value) {
          statusLine.textContent = t("crypto.empty_passphrase");
          return;
        }
        if (value !== confirm) {
          statusLine.textContent = r("secret_dialog_mismatch");
          return;
        }
        payload = value;
      }
      const byteLength = new TextEncoder().encode(payload).length;
      if (byteLength > MAX_WINDOWS_CREDENTIAL_BYTES) {
        statusLine.textContent = t("crypto.secret_too_large", { max_bytes: MAX_WINDOWS_CREDENTIAL_BYTES });
        return;
      }
      saveBtn.disabled = true;
      deleteBtn.disabled = true;
      try {
        await secretRefApi.set(ref, payload);
        onStatusChange(true);
        statusLine.textContent = r("secret_dialog_saved");
        closeDialog();
      } catch (err) {
        statusLine.textContent =
          typeof err === "object" && err && "key" in err
            ? translate(err as LocalizedMessage)
            : r("secret_dialog_failed");
      } finally {
        saveBtn.disabled = false;
        deleteBtn.disabled = false;
      }
    })();
  }, "primary");

  const deleteBtn = button(r("secret_dialog_delete"), () => {
    clearInputs();
    void (async () => {
      saveBtn.disabled = true;
      deleteBtn.disabled = true;
      try {
        await secretRefApi.delete(ref);
        onStatusChange(false);
        statusLine.textContent = r("secret_dialog_deleted");
      } catch (err) {
        statusLine.textContent =
          typeof err === "object" && err && "key" in err
            ? translate(err as LocalizedMessage)
            : r("secret_dialog_failed");
      } finally {
        saveBtn.disabled = false;
        deleteBtn.disabled = false;
      }
    })();
  }, "secondary danger");

  const cancelBtn = button(r("cancel"), closeDialog);
  dialog.addEventListener("cancel", (event) => {
    event.preventDefault();
    closeDialog();
  });
  dialog.addEventListener("close", () => {
    clearInputs();
    dialog.remove();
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
  const box = el("div", "", "template-field");
  const statusBadge = badge(r("secret_status_unchecked"), "neutral");
  let statusSequence = 0;
  const validRef = /^[A-Za-z0-9._-]{1,128}$/;
  const refreshStatus = (ref: string) => {
    const sequence = ++statusSequence;
    const cleaned = ref.trim();
    if (!validRef.test(cleaned)) {
      statusBadge.textContent = t("action.secret_ref_invalid");
      statusBadge.dataset.tone = "error";
      return;
    }
    void secretRefApi
      .has(cleaned)
      .then((present) => {
        if (sequence !== statusSequence) return;
        statusBadge.textContent = r(present ? "secret_status_saved" : "secret_status_missing");
        statusBadge.dataset.tone = present ? "ok" : "caution";
      })
      .catch((error) => {
        if (sequence !== statusSequence) return;
        statusBadge.textContent = t(error?.key === "action.secret_ref_invalid"
          ? "action.secret_ref_invalid" : "crypto.store_unavailable");
        statusBadge.dataset.tone = "error";
      });
  };

  const text = input(String(item.secret_ref ?? ""), (v) => {
    item.secret_ref = v.trim();
    ++statusSequence;
    statusBadge.textContent = r("secret_status_unchecked");
    statusBadge.dataset.tone = "neutral";
    hooks.syncSummary();
  });
  text.classList.add("mono-input");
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
    refreshStatus(text.value);
  });

  const setKeyBtn = button(r("secret_set_key"), () => {
    const currentRef = String(item.secret_ref ?? "").trim();
    if (!validRef.test(currentRef)) {
      statusBadge.textContent = t("action.secret_ref_invalid");
      statusBadge.dataset.tone = "error";
      text.focus();
      return;
    }
    openSecretRefDialog(
      currentRef,
      (present) => {
        if (item.secret_ref !== currentRef) return;
        ++statusSequence;
        statusBadge.textContent = r(present ? "secret_status_saved" : "secret_status_missing");
        statusBadge.dataset.tone = present ? "ok" : "caution";
      },
      item.type === "upload" && item.protocol === "sftp",
    );
  });

  const bar = el("div", "", "target-input-bar");
  bar.append(text, setKeyBtn, statusBadge);
  const wrapper = el("div", "", "rule-field");
  wrapper.append(el("span", r("action_fields.secret_ref"), "field-label-text"), bar);
  box.append(wrapper, el("p", r("secret_ref_hint"), "field-hint"));
  refreshStatus(String(item.secret_ref ?? ""));
  return box;
}

type SyncHooks = {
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
  controls.append(placeholderMenu(text, applyValue));

  const wrapper = el("div", "", "rule-field");
  wrapper.append(el("span", r(`action_fields.${key}`), "field-label-text"), controls);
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
  for (const [key, value] of Object.entries(item)) {
    if (key === "type") continue;
    // 修改点(S6-04): FTPS 走 TLS PKI，无需显示 SFTP 主机公钥指纹字段
    if (item.type === "upload" && key === "host_key_sha256" && item.protocol !== "sftp") {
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
    } else if (key === "host_key_sha256" && item.type === "upload") {
      // 修改点(S6-04): SFTP 主机公钥 SHA-256 指纹输入框与格式提示
      const box = el("div", "", "template-field");
      const ctrl = input(String(value ?? ""), (v) => update(v.trim()));
      ctrl.classList.add("mono-input");
      ctrl.placeholder = "SHA256:...";
      box.append(field(label, ctrl), el("p", r("host_key_sha256_hint"), "field-hint"));
      fields.append(box);
    } else if (key === "remote_path" && item.type === "upload") {
      // 修改点(S6-04): 远程上传路径模板输入框
      const box = el("div", "", "template-field");
      const ctrl = input(String(value ?? "/uploads/{filename}"), (v) => update(v));
      ctrl.classList.add("mono-input");
      ctrl.placeholder = "/uploads/{filename}";
      box.append(field(label, ctrl), el("p", r("remote_path_hint"), "field-hint"));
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
            if (v !== "sftp") item.host_key_sha256 = null;
            else if (item.host_key_sha256 === null || item.host_key_sha256 === undefined) item.host_key_sha256 = "";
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
    const kind = supported
      ? select(item.type, kinds, (v) => {
        items[i] = make(v);
        redraw(anchor(i));
      }, name)
      : el("strong", name(item.type), "warning");
    kind.setAttribute("aria-label", `${r("type")} ${i + 1}`);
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

function ruleForm(rule: Rule, title: HTMLElement, syncSummary: () => void, anchorId: string) {
  const section = el("div", "", "rule-editor");
  const hooks: SyncHooks = { syncSummary };

  // Classic DropIt 4-field rapid form
  const quickCard = el("section", "", "editor-section quick-rule-section");
  const quickGrid = el("div", "", "quick-rule-grid");

  // ① Rule Name
  const nameInput = input(rule.name, (v) => {
    rule.name = v;
    title.textContent = v;
    syncSummary();
  });
  nameInput.classList.add("quick-name-input");
  const nameWrap = el("div", "", "quick-field");
  nameWrap.append(
    el("div", "", "quick-field-head"),
  );
  nameWrap.firstElementChild!.append(
    badge("1", "accent", "step-num"),
    el("label", r("rule_name"), "quick-field-label"),
  );
  nameWrap.append(nameInput);

  // ② Match Files (; multi-wildcards + / exclusions + Regex switch)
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
    const change = writeQuickMatch(rule, matchInput.value, isRegex);
    if (change === "inserted" || change === "removed") {
      hooks.syncAdvancedConditions?.();
    } else if (change === "updated") {
      hooks.onQuickPatternInput?.(matchInput.value);
    }
    syncSummary();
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
    const change = writeQuickMatch(rule, matchInput.value, isRegex);
    if (change !== "unchanged") {
      hooks.syncAdvancedConditions?.();
      syncSummary();
      changed();
    }
  };
  regexSwitch.append(regexBox, el("span", r("quick_regex_toggle")));

  const matchHead = el("div", "", "quick-field-head");
  matchHead.append(
    badge("2", "accent", "step-num"),
    el("span", r("quick_match_label"), "quick-field-label"),
    regexSwitch,
  );
  // 修改点(内置预设): 在快速匹配框右侧增加 DropIt 风格「类型预设」下拉菜单，填入时自动切回通配符模式
  const matchBar = el("div", "", "target-input-bar");
  matchBar.append(
    matchInput,
    fileTypePresetMenu(
      () => matchInput.value,
      (next) => {
        if (isRegex) {
          isRegex = false;
          regexBox.checked = false;
          matchInput.placeholder = r("quick_match_placeholder");
          matchHint.textContent = r("quick_match_hint");
        }
        matchInput.value = next;
        const change = writeQuickMatch(rule, next, false);
        if (change === "inserted" || change === "removed") {
          hooks.syncAdvancedConditions?.();
        } else if (change === "updated") {
          hooks.onQuickPatternInput?.(next);
        }
        syncSummary();
        changed();
        matchInput.focus();
      },
    ),
  );
  const matchWrap = el("div", "", "quick-field");
  matchWrap.append(
    matchHead,
    matchBar,
    matchHint,
  );

  // ③ Action
  const actionState = readQuickAction(rule);
  const actionWrap = el("div", "", "quick-field");
  const actionHead = el("div", "", "quick-field-head");
  actionHead.append(
    badge("3", "accent", "step-num"),
    el("span", r("quick_action_label"), "quick-field-label"),
  );
  actionWrap.append(actionHead);

  if (actionState.supported) {
    const actionControlRow = el("div", "", "quick-action-controls");
    const actionSelect = select(
      actionState.type,
      QUICK_ACTIONS,
      (v) => {
        setQuickActionType(rule, v);
        redraw(anchorId);
      },
      (v) => v === "delete" ? r("delete") : actionName(v),
    );
    actionControlRow.append(actionSelect);

    if (actionState.format !== null && rule.actions[0]) {
      const formatOpts = fieldChoices(rule.actions[0], "format") ?? choices.format;
      const formatSelect = select(
        actionState.format,
        formatOpts,
        (v) => {
          writeQuickCompressFormat(rule, v);
          redraw(anchorId);
        },
        (v) => r(`enum.${v}`),
      );
      formatSelect.setAttribute("aria-label", r("action_fields.format"));
      actionControlRow.append(formatSelect);
    }

    actionWrap.append(actionControlRow);

    if (actionState.type === "delete") {
      actionWrap.append(
        check(r("action_fields.permanent"), actionState.permanent, (v) => {
          writeQuickDeletePermanent(rule, v);
          redraw(anchorId);
        }),
      );
      if (actionState.permanent) {
        actionWrap.append(banner("warning", t("risk.permanent_delete"), "error"));
      }
    } else if (actionState.type === "print") {
      actionWrap.append(banner("warning", t("risk.print_action"), "error"));
    } else if (actionState.type === "open_with") {
      actionWrap.append(banner("warning", t("risk.external_script"), "error"));
    } else if (
      (actionState.type === "encrypt" || actionState.type === "decrypt" || actionState.type === "split")
      && rule.actions[0]?.delete_source === true
    ) {
      actionWrap.append(banner("warning", t("risk.delete_source"), "error"));
    } else if (actionState.type === "join" && rule.actions[0]?.delete_parts === true) {
      actionWrap.append(banner("warning", t("risk.delete_source"), "error"));
    } else if (
      actionState.type === "encrypt"
      || actionState.type === "decrypt"
      || actionState.type === "split"
      || actionState.type === "copy_to_clipboard"
      || actionState.type === "change_properties"
    ) {
      actionWrap.append(el("p", r("m2_quick_hint"), "field-hint"));
    }
  } else {
    actionWrap.append(banner("warning", r("opaque_quick_hint"), "caution"));
  }

  quickGrid.append(nameWrap, matchWrap, actionWrap);

  // ④ Target Location (when action uses destination, destination_dir, template, or executable)
  let quickTargetInput: HTMLInputElement | undefined;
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
      hooks.onQuickTargetInput?.(targetInput.value);
      syncSummary();
      changed();
    };
    quickTargetInput = targetInput;

    const applyTargetValue = (next: string) => {
      targetInput.value = next;
      writeQuickTarget(rule, next);
      hooks.onQuickTargetInput?.(next);
      syncSummary();
    };

    const bar = el("div", "", "target-input-bar");
    bar.append(targetInput);
    if (actionState.targetKey === "destination" || actionState.targetKey === "destination_dir") {
      bar.append(
        browseFolderButton(
          () => targetInput.value,
          actionState.type,
          () => readQuickAction(rule).format,
          applyTargetValue,
        ),
      );
      bar.append(placeholderMenu(targetInput, applyTargetValue));
    } else if (actionState.targetKey === "executable") {
      bar.append(browseExecutableButton(() => targetInput.value, applyTargetValue));
    } else {
      bar.append(placeholderMenu(targetInput, applyTargetValue));
    }

    const hintKey = actionState.targetKey === "template"
      ? "rename_hint"
      : actionState.targetKey === "executable"
      ? "open_with_hint"
      : actionState.targetKey === "destination_dir"
      ? "destination_dir_hint"
      : "destination_hint";
    targetWrap.append(
      targetHead,
      bar,
      el("p", r(hintKey), "field-hint"),
    );
    quickGrid.append(targetWrap);
  }

  quickCard.append(quickGrid);
  section.append(quickCard);

  // Bidirectional live DOM sync between Quick 4-field controls and Advanced inputs
  hooks.onQuickPatternInput = (v) => {
    const adv = section.querySelector<HTMLInputElement | HTMLTextAreaElement>("[data-sync-advanced-pattern]");
    if (adv && adv.value !== v) adv.value = v;
  };
  hooks.onAdvancedPatternInput = (v) => {
    if (matchInput.value !== v) matchInput.value = v;
  };
  hooks.onQuickTargetInput = (v) => {
    const adv = section.querySelector<HTMLInputElement | HTMLTextAreaElement>("[data-sync-advanced-target]");
    if (adv && adv.value !== v) adv.value = v;
  };
  hooks.onAdvancedTargetInput = (v) => {
    if (quickTargetInput && quickTargetInput.value !== v) quickTargetInput.value = v;
  };

  // Collapsible Advanced Section
  const advanced = el("details", "", "advanced-disclosure");
  advanced.open = advancedOpen.has(rule);
  advanced.addEventListener("toggle", () => {
    if (advanced.open) advancedOpen.add(rule);
    else advancedOpen.delete(rule);
  });

  const advSummary = el("summary", "", "advanced-summary");
  const advBadge = badge(
    r("advanced_summary", { conditions: rule.conditions.length, actions: rule.actions.length }),
    hasAdvancedConfig(rule) ? "accent" : "neutral",
  );
  advSummary.append(
    el("span", r("advanced_toggle"), "advanced-summary-title"),
    advBadge,
  );
  advanced.append(advSummary);

  const advBody = el("div", "", "advanced-body");
  const basic = el("section", "", "editor-section");
  const basicHead = el("div", "", "editor-section-head");
  basicHead.append(el("h4", r("basic_info")));
  const grid = el("div", "", "rule-grid");
  grid.append(
    field(r("rule_id"), input(rule.id, (v) => { rule.id = v; })),
    field(
      r("target_kind"),
      select(rule.target_kind, ["file", "directory", "both"], (v) => {
        rule.target_kind = v;
        changed();
      }),
    ),
    field(
      r("filter_mode"),
      select(rule.filter_mode, ["all", "any", "none"], (v) => {
        rule.filter_mode = v;
        redraw(anchorId);
      }),
    ),
  );
  basic.append(
    basicHead,
    grid,
    check(r("continue_matching"), rule.continue_matching, (v) => {
      rule.continue_matching = v;
      redraw(anchorId);
    }),
  );

  let conditionsSection = itemList(rule, "conditions", hooks);
  hooks.syncAdvancedConditions = () => {
    const next = itemList(rule, "conditions", hooks);
    conditionsSection.replaceWith(next);
    conditionsSection = next;
    advBadge.textContent = r("advanced_summary", {
      conditions: rule.conditions.length,
      actions: rule.actions.length,
    });
    advBadge.dataset.tone = hasAdvancedConfig(rule) ? "accent" : "neutral";
  };

  advBody.append(
    basic,
    conditionsSection,
    itemList(rule, "actions", hooks),
  );
  advanced.append(advBody);
  section.append(advanced);

  const footer = el("div", "", "editor-danger-row");
  const remove = button(r("rule_remove"), () => {
    const confirm = row(
      button(r("cancel"), () => confirm.replaceWith(remove)),
      button(r("remove_confirm"), () => {
        const rules = editor!.draft!.rules;
        rules.splice(rules.indexOf(rule), 1);
        active = undefined;
        if (selectedRule === rule) selectedRule = undefined;
        if (copyTargetRule === rule) copyTargetRule = undefined;
        redraw();
      }, "secondary danger"),
    );
    remove.replaceWith(confirm);
  }, "secondary danger");
  footer.append(remove);
  section.append(footer);
  return section;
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
        profile.rules.push(created);
        active = created;
        selectedRule = created;
        redraw();
        const target = root.querySelector<HTMLInputElement>(".quick-target-input");
        target?.focus();
        target?.select();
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
  active = created;
  selectedRule = created;
  copyTargetRule = undefined;
  rules.push(created);
  redraw();
  const name = root.querySelector<HTMLInputElement>(".quick-name-input");
  name?.focus();
  name?.select();
}

function ruleList(e: ProfileEditor) {
  const profile = e.draft!;
  const rules = profile.rules;
  const otherProfiles = e.state.profiles.filter(([id]) => id !== profile.id);
  const section = el("section", "", "rule-list");
  const add = button(r("rule_add"), () => addNewRuleAndFocus(), "primary");
  add.prepend(icon("add"));

  const listHead = el("div", "", "section-head");
  // 修改点(内置预设): 规则列表顶部并排展示「预设规则 ▾」与「+ 添加规则」
  const listActions = el("div", "", "rule-list-actions");
  listActions.append(addPresetRuleMenu(profile), add);
  listHead.append(el("h3", r("rule_count", { count: rules.length })), listActions);
  section.append(listHead, el("p", r(rules.length ? "order" : "no_rules"), "section-hint"));
  if (rules.length) {
    section.append(el("p", r("shortcuts_hint"), "section-hint shortcuts-hint"));
  } else {
    section.append(starterTemplatesSection(profile));
  }

  const anchor = (i: number) => `rule-${i}`;
  rules.forEach((rule, i) => {
    const expanded = active === rule;
    const isSelected = selectedRule === rule;
    const card = el("article", "", "rule-card");
    card.id = anchor(i);
    card.dataset.enabled = String(rule.enabled);
    card.dataset.expanded = String(expanded);
    card.dataset.selected = String(isSelected);

    // Drag grip + priority badge
    const grip = el("div", "", "drag-handle rule-grip");
    grip.append(el("span", "⠿", "grip-dots"), el("span", `#${i + 1}`, "priority-badge"));

    // Toggle switch sits outside .drag-handle so clicking never starts a drag
    const enableToggle = toggleSwitch(r("enabled"), rule.enabled, (v) => {
      rule.enabled = v;
      card.dataset.enabled = String(v);
    });
    const toggleInput = enableToggle.querySelector<HTMLInputElement>("input")!;

    // Main summary block (also draggable via .drag-handle)
    const main = el("div", "", "drag-handle rule-main");
    const titleLine = el("div", "", "rule-title-line");
    const title = el("strong", rule.name, "rule-title");
    titleLine.append(title);
    if (rule.continue_matching) titleLine.append(badge(r("continue_badge"), "accent"));

    const pills = el("div", "", "rule-summary-pills");
    const naturalSummary = el("p", "", "rule-natural-summary");

    function renderSummaryContent() {
      const condSummary = summarizeConditions(rule, t);
      const actSummary = summarizeActions(rule, actionName);
      const fullSentence = summarizeRuleNatural(rule, t, actionName);
      naturalSummary.textContent = fullSentence;
      main.title = fullSentence;

      pills.replaceChildren();
      if (rule.conditions.length > 1 || rule.filter_mode !== "all") {
        pills.append(badge(condSummary.modeTag, "neutral", "mono-badge"));
      }
      pills.append(el("span", condSummary.detail, "rule-cond-detail"));
      const actionWrap = el("span", "", "rule-action-summary");
      actionWrap.append(
        el("span", "→", "rule-arrow"),
        badge(actSummary.label, actSummary.highRisk ? "error" : "accent"),
      );
      if (actSummary.destination) {
        actionWrap.append(el("code", actSummary.destination, "rule-dest-chip"));
      }
      pills.append(actionWrap);
    }
    renderSummaryContent();
    main.append(titleLine, pills, naturalSummary);

    // Compact row actions: ↑ ↓ Duplicate Copy-to Edit
    const dupBtn = button(r("rule_duplicate"), () => {
      const cloned = duplicateRule(profile, rule, r("copy_suffix"));
      selectedRule = cloned;
      active = cloned;
      copyTargetRule = undefined;
      redraw(anchor(i + 1));
    });
    const copyBtn = otherProfiles.length > 0
      ? button(r("copy_to_profile"), () => {
        copyTargetRule = copyTargetRule === rule ? undefined : rule;
        selectedRule = rule;
        render();
      })
      : null;

    const edit = button(r(expanded ? "rule_close" : "rule_edit"), () => {
      active = expanded ? undefined : rule;
      selectedRule = rule;
      render();
      root.querySelector(`#${anchor(i)} .drag-handle`)?.scrollIntoView({ block: "nearest" });
    });
    edit.setAttribute("aria-expanded", String(expanded));

    const controls = el("div", "", "rule-row-actions");
    controls.append(...arrows(rules, i, anchor), dupBtn);
    if (copyBtn) controls.append(copyBtn);
    controls.append(edit);

    const summaryRow = el("div", "", "rule-summary-row");
    summaryRow.append(grip, enableToggle, main, controls);

    summaryRow.addEventListener("click", (event) => {
      if (isInteractiveControl(event.target)) return;
      if (isCtrlToggleClick(event)) {
        event.preventDefault();
        rule.enabled = !rule.enabled;
        toggleInput.checked = rule.enabled;
        card.dataset.enabled = String(rule.enabled);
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
      active = active === rule ? undefined : rule;
      selectedRule = rule;
      render();
      root.querySelector(`#${anchor(i)} .drag-handle`)?.scrollIntoView({ block: "nearest" });
    });

    card.append(summaryRow);
    if (copyTargetRule === rule && otherProfiles.length > 0) {
      card.append(copyToProfileBar(rule, otherProfiles));
    }
    if (expanded) card.append(ruleForm(rule, title, renderSummaryContent, anchor(i)));
    section.append(card);
  });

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

  // Compact Fluent Profile Toolbar Card
  const toolbar = el("section", "", "fluent-card profile-bar");
  const topRow = el("div", "", "profile-bar-top");
  if (e.state.json) {
    const names = new Map(e.state.profiles);
    const current = JSON.parse(e.state.json).id;
    const picker = select(current, [...names.keys()], (id) => {
      picker.value = current;
      void run(async (ed) => {
        await ed.select(id);
        active = undefined;
        selectedRule = undefined;
        copyTargetRule = undefined;
        note("selected");
      });
    }, (id) => `${names.get(id)} · ${id}`);
    picker.className = "requires-clean";
    topRow.append(field(r("profile"), picker));
  } else {
    topRow.append(el("p", r("no_profiles"), "muted-text"));
  }

  const toolButtons = el("div", "", "profile-tool-actions");
  toolButtons.append(
    button(r("new_profile"), () => {
      e.create(r("new_profile"));
      active = undefined;
      selectedRule = undefined;
      copyTargetRule = undefined;
      redraw();
      const name = root.querySelector<HTMLInputElement>("#profile-name");
      name?.focus();
      name?.select();
    }, "secondary requires-clean"),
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
  topRow.append(toolButtons);
  toolbar.append(topRow);

  const p = e.draft;
  if (p) {
    const name = input(p.name, (v) => p.name = v);
    name.id = "profile-name";
    const id = input(p.id, (v) => p.id = v);
    id.readOnly = !e.creating;
    const identity = el("div", "", "profile-identity-row");
    identity.append(field(r("profile_name"), name), field(r("profile_id"), id));
    toolbar.append(identity);
    if (e.creating) toolbar.append(el("p", r("id_hint"), "field-hint"));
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
    toolbar.append(meta);
  }
  root.append(toolbar);

  // Keep .rule-footer immediately after .rule-list so bindRuleDrag's list.nextElementSibling works!
  if (p) {
    root.append(e.importing ? importReview(e) : ruleList(e));
  } else {
    // 修改点(内置预设): 首次使用或无配置时直接展示内置文件类型预设总览与一键创建入口
    root.append(builtinPresetProfileSection(e));
  }
  root.append(el("div", "", "rule-footer"));
  updateStatus();
}

// 修改点(内置预设): 点击空白处、打开其他下拉菜单或按 Escape 时自动收起展开中的 .placeholder-menu，避免多个浮层重叠
document.addEventListener("pointerdown", (event) => {
  if (root.hidden) return;
  const current = event.target instanceof Element ? event.target.closest("details.placeholder-menu") : null;
  root.querySelectorAll<HTMLDetailsElement>("details.placeholder-menu[open]").forEach((menu) => {
    if (menu !== current) menu.open = false;
  });
});

// Guarded keyboard shortcuts for the Rules page (Ctrl+N new rule, Delete remove selected rule).
window.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && !root.hidden) {
    root.querySelectorAll<HTMLDetailsElement>("details.placeholder-menu[open]").forEach((menu) => {
      menu.open = false;
    });
  }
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
    if (active === removed) active = undefined;
    if (copyTargetRule === removed) copyTargetRule = undefined;
    selectedRule = rules[idx] ?? rules[idx - 1];
    redraw();
  }
});

export function openQuickRuleForPattern(pattern: string) {
  if (!t || !editor || editor.importing) return;
  if (!editor.draft) {
    editor.create(r("new_profile"));
  }
  const profile = editor.draft!;
  const created = createRuleForPattern(profile, pattern, r("quick_rule_for", { pattern }));
  profile.rules.push(created);
  active = created;
  selectedRule = created;
  copyTargetRule = undefined;
  redraw(`rule-${profile.rules.length - 1}`);
  const target = root.querySelector<HTMLInputElement>(".quick-target-input")
    ?? root.querySelector<HTMLInputElement>(".quick-name-input");
  target?.focus();
  target?.select();
}

export function isRulesDirty(): boolean {
  return Boolean(editor?.dirty);
}

export function clearRulesDraft() {
  storageFailed = !clearProfileDraft(localStorage);
  active = undefined;
  selectedRule = undefined;
  copyTargetRule = undefined;
  editor?.discard();
}

export function renderRules(locale: Locale) {
  activeLocale = locale;
  t = translator(locale);
  render();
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
    active = undefined;
    selectedRule = undefined;
    copyTargetRule = undefined;
    if (loaded.restored) note("restored");
  } catch (error) {
    note(error === "rules.precision" ? "precision" : "load_failed");
  }
  render();
}
