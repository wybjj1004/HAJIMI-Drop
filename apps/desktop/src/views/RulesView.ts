import { choices, profileText } from "../api/profileText";
import { bindRuleDrag } from "./ruleDrag";
import { type Locale, translator } from "../i18n/index";
import type { LocalizedMessage } from "../api";
import {
  action,
  actions,
  condition,
  conditions,
  decodeFile,
  getProfiles,
  type Item,
  move,
  newRule,
  ProfileEditor,
  type Rule,
  stringify,
} from "../api/profiles";

const root = document.querySelector<HTMLElement>("#rules")!;
const draftKey = "hajimi.profile-draft.v1";
let editor: ProfileEditor | undefined;
let t: ReturnType<typeof translator>;
let active: Rule | undefined;
let busy = false;
let notice: LocalizedMessage | undefined;
let storageFailed = false;
let cancelDrag: (() => void) | undefined;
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
function select(value: string, options: string[], update: (v: string) => void, label = (v: string) => r(v)) {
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

const translate = (message: LocalizedMessage) => profileText(t).message(message);
function note(key: string, params: Record<string, unknown> = {}) {
  notice = { key: `rules.${key}`, params };
}
function remember() {
  if (!editor) return;
  try {
    const backup = editor.backup();
    if (backup) localStorage.setItem(draftKey, backup);
    else localStorage.removeItem(draftKey);
    storageFailed = false;
  } catch {
    storageFailed = true;
  }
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
  else if (dirty && !editor.importing && !editor.conflict) status.append(r("dirty_warning"));
  footer.replaceChildren(status);
  if (dirty) {
    const cancel = button(r(editor.importing ? "import_cancel" : "discard"), () => {
      editor!.discard();
      active = undefined;
      redraw();
    });
    const save = button(r(editor.conflict ? "fork_draft" : editor.importing ? "import_confirm" : "save"), () => {
      void run(async (e) => {
        if (e.conflict) e.forkDraft();
        await e.save();
        active = undefined;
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
      });
    };
    file.click();
  }, "secondary requires-clean");
}
function actionName(kind: string, permanent = false) {
  if (!actions.includes(kind)) return t("action.unsupported", { action_type: kind });
  return t(`action.${kind === "delete" ? permanent ? "delete_permanent" : "delete_trash" : kind}`);
}
function describe(rule: Rule) {
  return rule.actions.map((a) => actionName(a.type, a.permanent === true)).join(" → ");
}
function importReview(e: ProfileEditor) {
  const preview = e.importing!;
  const group = el("section", "", "import-review");
  const rules = e.draft!.rules;
  group.append(
    el("h3", r("import_result")),
    el("p", r(preview.legacy ? "legacy_note" : "json_note"), "warning"),
    el("p", r("summary", { total: rules.length, disabled: rules.filter((rule) => !rule.enabled).length })),
  );
  if (preview.warnings.length) {
    const warnings = el("ul");
    for (const { entry_index, message } of preview.warnings) {
      const prefix = entry_index === null ? "" : `${r("entry", { n: entry_index + 1 })} · `;
      warnings.append(el("li", prefix + translate(message)));
    }
    group.append(el("h4", r("warnings")), warnings);
  }
  for (const rule of rules) {
    const item = el("article", "", "rule-item");
    item.append(
      el("strong", `${rule.name} · ${r(rule.enabled ? "enabled" : "disabled")}`),
      el("p", `${rule.id} · ${r(rule.target_kind)} · ${r(rule.filter_mode)}`),
    );
    const text = profileText(t);
    for (const c of rule.conditions) item.append(el("strong", r(`condition.${c.type}`)), el("p", text.fields(c)));
    for (const a of rule.actions) {
      const supported = actions.includes(a.type) || a.type === "legacy_unapproved" && preview.legacy;
      item.append(
        el("strong", actionName(a.type, a.permanent === true)),
        el("p", supported ? text.fields(a) : stringify(a)),
      );
    }
    item.append(el("p", `${r("continue_matching")} · ${r(rule.continue_matching ? "enabled" : "disabled")}`));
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
    });
    control.setAttribute("aria-label", label);
    control.title = label;
    control.disabled = to < 0 || to >= items.length;
    return control;
  });
}

function templateField(item: Item, key: string) {
  const box = el("div", "", "template-field");
  const text = input(String(item[key]), (v) => item[key] = v);
  const list = el("details");
  list.append(el("summary", r("placeholder_help")));
  const tokens = ["filename", "name", "ext", "parent", "counter", "hash", "date", "created", "modified"];
  list.append(row(...tokens.map((name) => {
    const token = ["date", "created", "modified"].includes(name) ? `{${name}:YYYY-MM-DD}` : `{${name}}`;
    const control = button(token, () => {
      text.setRangeText(
        token,
        text.selectionStart ?? text.value.length,
        text.selectionEnd ?? text.value.length,
        "end",
      );
      item[key] = text.value;
      text.focus();
      changed();
    });
    control.title = r(name);
    return control;
  })));
  box.append(
    field(r(`action_fields.${key}`), text),
    el("p", r(key === "template" ? "rename_hint" : "destination_hint")),
    list,
  );
  return box;
}
function editFields(item: Item) {
  const fields = el("div", "", "rule-grid");
  for (const [key, value] of Object.entries(item)) {
    if (key === "type") continue;
    const label = r(`action_fields.${key}`);
    const update = (v: unknown) => {
      item[key] = v;
    };
    if (key === "values") {
      const values = value as string[];
      values.forEach((v, i) =>
        fields.append(
          row(
            field(
              r("extension_value", { n: i + 1 }),
              input(v, (s) => values[i] = s),
            ),
            button(r("remove"), () => {
              values.splice(i, 1);
              redraw();
            }),
          ),
        )
      );
      fields.append(button(r("add_extension"), () => {
        values.push("");
        redraw();
      }));
    } else if (key === "destination" || key === "template") {
      fields.append(templateField(item, key));
    } else if (typeof value === "boolean") {
      fields.append(check(label, value, (v) => {
        update(v);
        if (key === "permanent") redraw();
      }));
      if (key === "permanent" && value) fields.append(el("p", t("risk.permanent_delete"), "warning"));
    } else if (choices[key]) {
      fields.append(field(
        label,
        select(String(value), choices[key], (v) => {
          update(v);
          changed();
        }, (v) => r(`enum.${v}`)),
      ));
    } else {
      fields.append(field(label, input(String(value), update, item.type === "text_contains")));
    }
  }
  return fields;
}

function itemList(rule: Rule, group: "conditions" | "actions") {
  const items = rule[group];
  const isAction = group === "actions";
  const kinds = isAction ? actions : conditions;
  const make = isAction ? action : condition;
  const name = isAction
    ? (v: string) => v === "delete" ? r("delete") : actionName(v)
    : (v: string) => r(`condition.${v}`);
  const section = el("section", "", "rule-group");
  section.append(el("h4", r(group)));
  const anchor = (i: number) => `${group}-${i}`;
  if (!isAction && !items.length) {
    section.append(el("p", r(rule.filter_mode === "any" ? "empty_any" : "empty_all"), "warning"));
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
    block.append(row(el("strong", String(i + 1)), kind, ...arrows(items, i, anchor), remove));
    if (supported) block.append(editFields(item));
    else {
      const raw = el("details");
      raw.append(el("summary", r("opaque")), el("pre", stringify(item)));
      block.append(raw);
    }
    section.append(block);
  });
  section.append(button(r(isAction ? "action_add" : "condition_add"), () => {
    items.push(make(kinds[0]));
    redraw(anchor(items.length - 1));
  }));
  return section;
}

function ruleForm(rule: Rule, title: HTMLElement) {
  const section = el("div", "", "rule-editor");
  const grid = el("div", "", "rule-grid");
  grid.append(
    field(
      r("rule_name"),
      input(rule.name, (v) => {
        rule.name = v;
        title.textContent = v;
      }),
    ),
    field(r("rule_id"), input(rule.id, (v) => rule.id = v)),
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
        redraw();
      }),
    ),
  );
  section.append(
    grid,
    check(r("continue_matching"), rule.continue_matching, (v) => rule.continue_matching = v),
    itemList(rule, "conditions"),
    itemList(rule, "actions"),
  );
  const remove = button(r("rule_remove"), () => {
    const confirm = row(
      button(r("cancel"), () => confirm.replaceWith(remove)),
      button(r("remove_confirm"), () => {
        const rules = editor!.draft!.rules;
        rules.splice(rules.indexOf(rule), 1);
        active = undefined;
        redraw();
      }, "secondary danger"),
    );
    remove.replaceWith(confirm);
  }, "secondary danger");
  section.append(remove);
  return section;
}

function ruleList(e: ProfileEditor) {
  const profile = e.draft!;
  const rules = profile.rules;
  const section = el("section", "", "rule-list");
  const add = button(r("rule_add"), () => {
    active = newRule(profile, r("rule_default", { n: rules.length + 1 }));
    rules.push(active);
    redraw();
    const name = root.querySelector<HTMLInputElement>(".rule-editor input");
    name?.focus();
    name?.select();
  }, "primary");
  section.append(
    row(el("h3", r("rule_count", { count: rules.length })), add),
    el("p", r(rules.length ? "order" : "no_rules")),
  );
  const anchor = (i: number) => `rule-${i}`;
  rules.forEach((rule, i) => {
    const card = el("article", "", "rule-card");
    card.id = anchor(i);
    const title = el("strong", rule.name);
    const handle = el("div", "", "drag-handle");
    handle.append(el("span", `⠿ ${i + 1}`), title);
    const edit = button(r(active === rule ? "rule_close" : "rule_edit"), () => {
      active = active === rule ? undefined : rule;
      render();
      root.querySelector(`#${anchor(i)} .drag-handle`)?.scrollIntoView({ block: "nearest" });
    });
    edit.setAttribute("aria-expanded", String(active === rule));
    card.append(
      row(handle, ...arrows(rules, i, anchor), edit),
      row(check(r("enabled"), rule.enabled, (v) => rule.enabled = v), el("p", describe(rule))),
    );
    if (active === rule) card.append(ruleForm(rule, title));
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
    root.append(el("p", notice ? translate(notice) : r("loading")));
    if (notice) root.append(button(r("retry"), () => void loadRules()));
    return;
  }
  if (e.state.json) {
    const names = new Map(e.state.profiles);
    const current = JSON.parse(e.state.json).id;
    const picker = select(current, [...names.keys()], (id) => {
      picker.value = current;
      void run(async (ed) => {
        await ed.select(id);
        active = undefined;
        note("selected");
      });
    }, (id) => `${names.get(id)} · ${id}`);
    picker.className = "requires-clean";
    root.append(
      field(r("profile"), picker),
      el("p", r("profile_hint")),
      el("p", `${r("path")} · ${e.state.path}`, "profile-path"),
    );
  } else root.append(el("p", r("no_profiles")));
  const tools = row(
    button(r("new_profile"), () => {
      e.create(r("new_profile"));
      active = undefined;
      redraw();
      const name = root.querySelector<HTMLInputElement>("#profile-name");
      name?.focus();
      name?.select();
    }, "secondary requires-clean"),
    importButton(false),
    importButton(true),
  );
  if (e.state.json) {
    tools.append(
      button(
        r("export"),
        () => void run(async (ed) => note("exported", { path: await ed.export() })),
        "secondary requires-clean",
      ),
    );
  }
  root.append(tools);
  const p = e.draft;
  if (p) {
    const name = input(p.name, (v) => p.name = v);
    name.id = "profile-name";
    const id = input(p.id, (v) => p.id = v);
    id.readOnly = !e.creating;
    root.append(row(field(r("profile_name"), name), field(r("profile_id"), id)));
    if (e.creating) root.append(el("p", r("id_hint")));
    root.append(e.importing ? importReview(e) : ruleList(e));
  }
  root.append(el("div", "", "rule-footer"));
  updateStatus();
}

export function renderRules(locale: Locale) {
  t = translator(locale);
  render();
}
export async function loadRules() {
  notice = undefined;
  try {
    const state = await getProfiles();
    let backup: string | null = null;
    try {
      backup = localStorage.getItem(draftKey);
    } catch {
      storageFailed = true;
    }
    editor = new ProfileEditor(state, backup);
    if (backup) note("restored");
  } catch (error) {
    note(error === "rules.precision" ? "precision" : "load_failed");
  }
  render();
}
