import { translator, type Locale } from "../i18n";
import type { DropExecutionResult, DropPreview } from "../api";
import { newFolder, operations as api, ReviewSession, ReviewLookups, type Folder, type Review, type Watches } from "../api/operations";
import { node, group, button, check, field, message } from "./panel";
import { renderStep, renderResult } from "./DropPreview";

let locale: Locale;
let history: (run: number) => void;
let watches: Watches = {profiles: [], paused: false, folders: []};
let draft: Folder | undefined;
let ignore: {folder: Folder; before: string|null; text: string} | undefined;
let removing: string | undefined;
let rows: Review[] = [];
let offset = 0;
let plan: DropPreview | undefined;
let outcome: DropExecutionResult | undefined;
let resultId: number | undefined;
const session = new ReviewSession();
const lookups = new ReviewLookups({
  getItem: key => localStorage.getItem(key),
  setItem: (key, value) => localStorage.setItem(key, value),
  removeItem: key => localStorage.removeItem(key),
});
const panels = {
  watches: {busy: false, status: "", failure: undefined as unknown},
  review: {busy: false, status: "", failure: undefined as unknown},
};
type Page = keyof typeof panels;
async function perform(page: Page, task: () => Promise<void>, success = "") {
  const state = panels[page];
  if (state.busy) return;
  state.busy = true;
  state.failure = undefined;
  state.status = "monitor.wait";
  draw(page);
  try { await task(); if (state.status === "monitor.wait") state.status = success; }
  catch (error) { state.failure = error; state.status = ""; }
  finally { state.busy = false; draw(page); }
}
function save(folders: Folder[]) {
  void perform("watches", async () => {
    watches = await api.save(watches.folders, folders);
    draft = undefined;
    removing = undefined;
  }, "monitor.saved");
}
function select(options: [string,string][], value: string, change: (value: string) => void) {
  const control = node("select");
  for (const [id, name] of options) control.add(new Option(name,id));
  control.value = value;
  control.onchange = () => change(control.value);
  return control;
}
function watchForm(form: HTMLElement) {
  const t = translator(locale);
  const add = button(t("monitor.add"), () => { draft = newFolder(watches.profiles[0][0]); draw("watches"); }, true);
  add.disabled = !watches.profiles.length || !!draft || !!ignore || !!removing;
  form.append(group(add, button(t("monitor.refresh"), () => loadWatches("watches"))));
  if (!watches.profiles.length && !panels.watches.busy) form.append(node("p", t("monitor.noProfiles")));
  if (watches.paused) form.append(node("p", t("monitor.paused"), "risk"));
  const cancel = () => { draft = ignore = removing = undefined; draw("watches"); };
  const profiles: [string,string][] = watches.profiles.map(([id,name]) => [id,`${name} (${id})`]);
  const modes: [string,string][] = ["review","auto","paused"].map(id => [id,t(`watch_mode.${id}`)]);
  function editor(folder: Folder, fresh: boolean) {
    const box = node("article", "", "rule-card");
    const path = node("input");
    path.value = folder.path;
    path.readOnly = !fresh;
    path.oninput = () => {folder.path = path.value;};
    box.append(field(t("monitor.path"), path), group(
      field(t("monitor.profile"), select(profiles,folder.profile_id,value => {folder.profile_id = value;})),
      field(t("monitor.mode"),select(modes,folder.mode,value => {folder.mode = value as Folder["mode"];}))),
      check(t("monitor.recursive"),folder.recursive,value => {folder.recursive = value;}),
      group(button(t("rules.save"), () => save(fresh ? [...watches.folders,folder] : watches.folders.map(w => w.id === folder.id ? folder : w)),true),button(t("rules.cancel"),cancel)));
    return box;
  }
  if (draft && !watches.folders.some(w => w.id === draft?.id)) form.append(editor(draft,true));
  for (const w of watches.folders) {
    if (draft?.id === w.id) { form.append(editor(draft,false)); continue; }
    const card = node("article", "", "rule-card");
    card.append(node("strong", w.path),node("p",`${w.profile_id} · ${t(`watch_mode.${w.mode}`)} · ${t(w.recursive ? "monitor.recursive" : "monitor.shallow")}`));
    if (ignore?.folder.id === w.id) {
      const edit = ignore;
      const area = node("textarea");
      area.value = edit.text;
      area.spellcheck = false;
      area.oninput = () => { edit.text = area.value; };
      card.append(field(t("monitor.ignore"),area),node("p",t("monitor.syntax")),group(
        button(t("rules.save"), () => void perform("watches",async () => {
          watches = await api.write(w,edit.before,edit.text); ignore = undefined;
        },"monitor.saved"),true),button(t("rules.cancel"), cancel)));
    } else if (removing === w.id) {
      card.append(group(button(t("rules.remove_confirm"), () => save(watches.folders.filter(x => x.id !== w.id))),button(t("rules.cancel"),cancel)));
    } else if (!draft && !ignore && !removing) {
      card.append(group(button(t("monitor.edit"), () => {draft = {...w}; draw("watches");}),
        button(t("monitor.ignore"), () => void perform("watches",async () => {
          const before = await api.read(w); ignore = {folder:w,before,text:before ?? ""};
        })), button(t("monitor.remove"), () => {removing = w.id; draw("watches");})));
    }
    form.append(card);
  }
}
async function list(next: number) {
  plan = undefined;
  rows = await api.queue(next);
  offset = next;
}
async function decide(item: Review, approve: boolean) {
  await perform("review",async () => {
    lookups.begin(item.id);
    plan = undefined;
    outcome = undefined;
    resultId = item.id;
    if (approve) outcome = await session.approve();
    else await api.reject(item.id);
    if (!approve || outcome?.uncertain === false) lookups.finish(item.id);
    await list(0);
  },approve ? "" : "queue.rejected");
}
function reviewForm(form: HTMLElement) {
  const t = translator(locale);
  const page = (start: number) => void perform("review",() => list(start));
  form.append(group(button(t("monitor.refresh"), () => page(0))));
  let unresolved: number[];
  try { unresolved = lookups.ids(); }
  catch { form.append(node("p", t("queue.storage"),"risk")); return; }
  for (const id of unresolved) {
    form.append(node("p", t("queue.unknown",{id}),"risk"),button(t("settings.preview_check_result"), () => void perform("review",async () => {
      const decision = await lookups.check(id);
      if (resultId === id && !decision.uncertain) outcome = undefined;
      if (decision.run_id) history(decision.run_id);
      else if (!decision.uncertain) panels.review.status = decision.decision === "rejected" ? "queue.rejected" : "queue.unclaimed";
      await list(0);
    })));
  }
  if (outcome) form.append(renderResult(outcome,t,() => {outcome = undefined; draw("review");}));
  if (!unresolved.length && !rows.length && !panels.review.busy && !panels.review.failure) form.append(node("p", t("queue.empty")));
  for (const item of rows.slice(0,30)) {
    const card = node("article", "", "rule-card");
    card.append(node("strong",item.path),node("p",`#${item.id} · ${item.profile_id} · ${new Date(item.time).toLocaleString()}`),node("p",t(item.reason.key,item.reason.params)));
    const actions = group(button(t("journal.run", {run:item.run_id}), () => history(item.run_id)));
    if (!item.inspectable) card.append(node("p",t("queue.blocked"),"risk"));
    else if (item.id === session.id && plan) {
      const chain = plan.chains[0];
      for (const hit of chain.matches) card.append(node("p",`${hit.name} (${hit.rule_id}) · ${t(hit.reason.key,hit.reason.params)}`));
      const steps = node("ol");
      for (const step of chain.steps) steps.append(renderStep(step,t));
      card.append(steps);
      if (!chain.steps.length) card.append(node("p",t("settings.preview_no_actions")));
      else {
        if (session.high) {
          for (const risk of chain.risks) card.append(node("p",t(risk.key,risk.params),"risk"));
          card.append(node("p",t("settings.preview_high_risk"),"risk"),
            check(t("settings.preview_select_chain"),session.chosen,value => {session.choose(value); draw("review");}),
            check(t("settings.preview_approve_risk"),session.risk,value => {session.risk=value; draw("review");},!session.chosen));
        }
        const submit = button(t("queue.approve"),() => void decide(item,true),true);
        submit.disabled = !session.ready() || unresolved.includes(item.id);
        actions.prepend(submit);
      }
    } else if (!unresolved.includes(item.id)) actions.prepend(button(t("queue.inspect"), () => void perform("review",async () => {
      plan = undefined;
      plan = await api.inspect(item.id);
      session.open(item.id,plan.id,plan.chains[0].requires_high_risk_approval);
    }),true));
    if (!unresolved.includes(item.id)) actions.append(button(t("queue.reject"), () => void decide(item,false)));
    card.append(actions);
    form.append(card);
  }
  const pages = group();
  if (offset) pages.append(button(t("monitor.previous"),() => page(offset-30)));
  if (rows.length > 30) pages.append(button(t("monitor.next"),() => page(offset+30)));
  form.append(pages);
}
function draw(page: Page) {
  if (!locale) return;
  const state = panels[page];
  const t = translator(locale);
  const form = node("fieldset");
  form.disabled = state.busy;
  const status = node("p", state.failure ? t(message(state.failure).key,message(state.failure).params) : t(state.status), state.failure ? "risk" : "");
  status.setAttribute("role","status");
  form.append(status);
  if (page === "watches") watchForm(form); else reviewForm(form);
  document.getElementById(page)!.replaceChildren(form);
}
export function renderWatches(next: Locale, open: (run:number) => void) {
  locale = next;
  history = open;
  draw("watches"); draw("review");
}
export function loadWatches(page: Page) {
  if (page === "review") {
    void perform(page,() => list(0));
  } else void perform(page,async () => { watches = await api.watches(); });
}
