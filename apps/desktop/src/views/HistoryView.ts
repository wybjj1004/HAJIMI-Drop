import { translator, type Locale } from "../i18n";
import { operations as api, historyFilter, undoHint, type Row, type UndoOutcome } from "../api/operations";
import { node, group, field, button, message } from "./panel";

const root = document.querySelector<HTMLElement>("#history")!;
let locale: Locale;
let rows: Row[] = [];
let run: number|null = null;
const fields = ["", "", "", ""];
let offset = 0;
let confirmed: {run: number; id: number|null; anchor: number} | undefined;
let report: UndoOutcome | undefined;
let busy = false;
let failure: unknown;
let loaded = false;

async function query(next = 0, undo = false) {
  if (busy) return;
  busy = true;
  failure = undefined;
  report = undefined;
  const request = confirmed;
  confirmed = undefined;
  rows = [];
  draw();
  try {
    const filter = historyFilter(fields[0], fields[1], fields[2], fields[3], run, next);
    if (undo && request) report = await api.undo(request.run, request.id);
    rows = await api.history(filter);
    offset = next;
  } catch (error) {
    failure = undo ? {key: "undo.recovery_required"} : error;
  } finally { busy = false; draw(); }
}
function draw() {
  if (!locale || !loaded) return;
  const t = translator(locale);
  const form = node("fieldset");
  form.disabled = busy;
  const filters = node("div", "", "rule-grid");
  ["filename", "rule", "from", "to"].forEach((key, i) => {
    const input = node("input");
    input.type = i < 2 ? "search" : "datetime-local";
    input.value = fields[i];
    input.oninput = () => { fields[i] = input.value; };
    input.onkeydown = e => { if (e.key === "Enter") void query(); };
    filters.append(field(t(`journal.${key}`), input));
  });
  form.append(filters, group(button(t("journal.search"), () => void query(), true), button(t("journal.clear"), () => {
    fields.fill(""); run = null; void query();
  })));
  if (run !== null) form.append(node("strong", t("journal.run", {run})));
  const live = node("div");
  live.setAttribute("role", "status");
  if (failure) live.append(node("p", t(message(failure).key,message(failure).params), "risk"));
  else if (busy || !rows.length) live.append(node("p", t(busy ? "monitor.wait" : run !== null ? "journal.noActions" : "journal.empty")));
  if (report) {
    if (report.uncertain) live.append(node("p", t("undo.recovery_required"), "risk"));
    if (report.cleanup_failures) live.append(node("p", t("settings.preview_cleanup_warning", {count: report.cleanup_failures}), "risk"));
    for (const result of report.results) live.append(node("p", `#${result.execution_record_id} · ${t(`status.${result.status}`)} · ${t(result.message.key,result.message.params)}`));
  }
  form.append(live);
  for (const row of rows.slice(0,50)) {
    const card = node("article", "", "rule-card");
    card.append(node("p", `${t("journal.run", {run:row.run_id})} · #${row.id} · ${new Date(row.time).toLocaleString()}`),
      node("strong", `${t(`journal.${row.phase}`)} · ${t(row.action)} · ${t(`status.${row.status}`)}`),
      node("p", `${row.profile_id} / ${row.rule} · ${row.source}${row.target ? ` → ${row.target}` : ""}`));
    if (row.committed) card.append(node("p",t("settings.preview_committed")));
    if (row.message.key) card.append(node("p", t(row.message.key,row.message.params)));
    const hint = undoHint(row);
    if (hint) card.append(node("p",t(hint),"risk"));
    if (hint === null) {
      const choose = (id: number|null) => { confirmed = {id,run: row.run_id,anchor:row.id}; draw(); };
      if (confirmed?.anchor === row.id) {
        card.append(node("p",t(confirmed.id === null ? "journal.confirmRun" : "journal.confirmOne",{run:row.run_id}),"risk"),
          group(button(t("journal.confirm"), () => void query(0,true), true), button(t("rules.cancel"), () => { confirmed=undefined; draw(); })));
      } else card.append(group(button(t("journal.one"), () => choose(row.id)), button(t("journal.batch"), () => choose(null))));
    }
    form.append(card);
  }
  const pages = group();
  if (offset) pages.append(button(t("monitor.previous"), () => void query(offset-50)));
  if (rows.length > 50) pages.append(button(t("monitor.next"), () => void query(offset+50)));
  form.append(pages);
  root.replaceChildren(form);
}
export function renderHistory(next: Locale) { locale = next; draw(); }
export function loadHistory(id?: number) {
  if (busy) return;
  loaded = true;
  run = id ?? null;
  if (id !== undefined) fields.fill("");
  void query();
}
