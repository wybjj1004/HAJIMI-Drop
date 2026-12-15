import { translator, type Locale } from "../i18n";
import type { DropExecutionResult, DropPreview } from "../api";
import {
  newFolder,
  operations as api,
  ReviewLookups,
  ReviewSession,
  type Folder,
  type Review,
  type Watches,
} from "../api/operations";
import { badge, banner, button, check, field, group, icon, message, node, pathLabel } from "./panel";
import { renderResult, renderStep } from "./DropPreview";
import { watchModeTone } from "./viewFormat";

let locale: Locale;
let history: (run: number) => void;
let notifyReviewCount: ((count: number) => void) | undefined;
let watches: Watches = { profiles: [], paused: false, folders: [] };
let draft: Folder | undefined;
let ignore: { folder: Folder; before: string | null; text: string } | undefined;
let removing: string | undefined;
let rows: Review[] = [];
let offset = 0;
let plan: DropPreview | undefined;
let outcome: DropExecutionResult | undefined;
let resultId: number | undefined;
const session = new ReviewSession();
const lookups = new ReviewLookups({
  getItem: (key) => localStorage.getItem(key),
  setItem: (key, value) => localStorage.setItem(key, value),
  removeItem: (key) => localStorage.removeItem(key),
});
const panels = {
  watches: { busy: false, status: "", failure: undefined as unknown },
  review: { busy: false, status: "", failure: undefined as unknown },
};
type Page = keyof typeof panels;

async function perform(page: Page, task: () => Promise<void>, success = "") {
  const state = panels[page];
  if (state.busy) return;
  state.busy = true;
  state.failure = undefined;
  state.status = "monitor.wait";
  draw(page);
  try {
    await task();
    if (state.status === "monitor.wait") state.status = success;
  } catch (error) {
    state.failure = error;
    state.status = "";
  } finally {
    state.busy = false;
    draw(page);
  }
}

function save(folders: Folder[]) {
  void perform("watches", async () => {
    watches = await api.save(watches.folders, folders);
    draft = undefined;
    removing = undefined;
  }, "monitor.saved");
}

function select(options: [string, string][], value: string, change: (value: string) => void) {
  const control = node("select");
  for (const [id, name] of options) control.add(new Option(name, id));
  control.value = value;
  control.onchange = () => change(control.value);
  return control;
}

function watchForm(form: HTMLElement) {
  const t = translator(locale);
  const add = button(t("monitor.add"), () => {
    draft = newFolder(watches.profiles[0][0]);
    draw("watches");
  }, true);
  add.prepend(icon("add"));
  add.disabled = !watches.profiles.length || !!draft || !!ignore || !!removing;

  const refresh = button(t("monitor.refresh"), () => loadWatches("watches"));
  refresh.prepend(icon("refresh"));

  const toolbar = node("div", "", "fluent-card view-toolbar");
  toolbar.append(group(add, refresh));
  form.append(toolbar);

  if (!watches.profiles.length && !panels.watches.busy) {
    form.append(banner("info", t("monitor.noProfiles"), "accent"));
  }
  if (watches.paused) {
    form.append(banner("pause", t("monitor.paused"), "caution"));
  }

  const cancel = () => {
    draft = ignore = removing = undefined;
    draw("watches");
  };
  const profileMap = new Map(watches.profiles);
  const profiles: [string, string][] = watches.profiles.map(([id, name]) => [id, `${name} (${id})`]);
  const modes: [string, string][] = ["review", "auto", "paused"].map((id) => [id, t(`watch_mode.${id}`)]);

  function editor(folder: Folder, fresh: boolean) {
    const box = node("article", "", "fluent-card watch-editor-card");
    const path = node("input");
    path.className = "mono-input";
    path.value = folder.path;
    path.readOnly = !fresh;
    path.spellcheck = false;
    path.autocomplete = "off";
    path.oninput = () => {
      folder.path = path.value;
    };
    const grid = node("div", "", "rule-grid");
    grid.append(
      field(t("monitor.profile"), select(profiles, folder.profile_id, (value) => {
        folder.profile_id = value;
      })),
      field(t("monitor.mode"), select(modes, folder.mode, (value) => {
        folder.mode = value as Folder["mode"];
      })),
    );
    box.append(
      field(t("monitor.path"), path),
      grid,
      check(t("monitor.recursive"), folder.recursive, (value) => {
        folder.recursive = value;
      }),
      group(
        button(
          t("rules.save"),
          () => save(fresh ? [...watches.folders, folder] : watches.folders.map((w) => w.id === folder.id ? folder : w)),
          true,
        ),
        button(t("rules.cancel"), cancel),
      ),
    );
    return box;
  }

  if (draft && !watches.folders.some((w) => w.id === draft?.id)) {
    form.append(editor(draft, true));
  }

  if (!watches.folders.length && !draft && !panels.watches.busy && watches.profiles.length) {
    const empty = node("div", "", "fluent-card empty-card");
    empty.append(node("p", t("monitor.empty")));
    form.append(empty);
  }

  for (const w of watches.folders) {
    if (draft?.id === w.id) {
      form.append(editor(draft, false));
      continue;
    }
    const card = node("article", "", "fluent-card watch-card");

    const head = node("div", "", "watch-card-head");
    const pathGroup = node("div", "", "watch-card-path");
    pathGroup.append(icon("folder", "card-icon"), node("strong", w.path, "path-text"));
    head.append(pathGroup, badge(t(`watch_mode.${w.mode}`), watchModeTone(w.mode)));

    const profileLabel = profileMap.has(w.profile_id)
      ? `${profileMap.get(w.profile_id)} · ${w.profile_id}`
      : w.profile_id;
    const meta = node("div", "", "card-meta-pills");
    meta.append(
      badge(profileLabel, "neutral", "mono-badge"),
      badge(t(w.recursive ? "monitor.recursive" : "monitor.shallow"), "neutral"),
    );

    card.append(head, meta);

    if (ignore?.folder.id === w.id) {
      const edit = ignore;
      const panel = node("div", "", "sub-panel");
      const area = node("textarea");
      area.className = "mono-input";
      area.value = edit.text;
      area.spellcheck = false;
      area.oninput = () => {
        edit.text = area.value;
      };
      panel.append(
        field(t("monitor.ignore"), area),
        node("p", t("monitor.syntax"), "field-hint"),
        group(
          button(t("rules.save"), () =>
            void perform("watches", async () => {
              watches = await api.write(w, edit.before, edit.text);
              ignore = undefined;
            }, "monitor.saved"), true),
          button(t("rules.cancel"), cancel),
        ),
      );
      card.append(panel);
    } else if (removing === w.id) {
      const confirmBox = node("div", "", "confirm-box");
      confirmBox.append(
        group(
          button(t("rules.remove_confirm"), () => save(watches.folders.filter((x) => x.id !== w.id)), false, "danger"),
          button(t("rules.cancel"), cancel),
        ),
      );
      card.append(confirmBox);
    } else if (!draft && !ignore && !removing) {
      card.append(
        group(
          button(t("monitor.edit"), () => {
            draft = { ...w };
            draw("watches");
          }),
          button(t("monitor.ignore"), () =>
            void perform("watches", async () => {
              const before = await api.read(w);
              ignore = { folder: w, before, text: before ?? "" };
            })),
          button(t("monitor.remove"), () => {
            removing = w.id;
            draw("watches");
          }, false, "danger"),
        ),
      );
    }
    form.append(card);
  }
}

async function list(next: number) {
  plan = undefined;
  rows = await api.queue(next);
  offset = next;
  notifyReviewCount?.(next + rows.length);
}

async function decide(item: Review, approve: boolean) {
  await perform("review", async () => {
    lookups.begin(item.id);
    plan = undefined;
    outcome = undefined;
    resultId = item.id;
    if (approve) outcome = await session.approve();
    else await api.reject(item.id);
    if (!approve || outcome?.uncertain === false) lookups.finish(item.id);
    await list(0);
  }, approve ? "" : "queue.rejected");
}

function reviewForm(form: HTMLElement) {
  const t = translator(locale);
  const page = (start: number) => void perform("review", () => list(start));

  const toolbar = node("div", "", "fluent-card view-toolbar");
  const refresh = button(t("monitor.refresh"), () => page(0));
  refresh.prepend(icon("refresh"));
  const barRow = group(refresh);
  if (rows.length) {
    const label = rows.length > 30 ? "30+" : String(rows.length);
    barRow.append(badge(t("nav.review_pending", { count: label }), "accent"));
  }
  toolbar.append(barRow);
  form.append(toolbar);

  let unresolved: number[];
  try {
    unresolved = lookups.ids();
  } catch {
    form.append(banner("error", t("queue.storage"), "error"));
    return;
  }

  if (unresolved.length) {
    const lookupCard = node("section", "", "fluent-card lookup-card");
    const lookupHead = node("div", "", "lookup-card-head");
    lookupHead.append(
      icon("warning", "banner-icon"),
      node("h3", t("queue.unknown_title")),
      badge(String(unresolved.length), "error"),
    );
    lookupCard.append(lookupHead);
    for (const id of unresolved) {
      const entry = node("div", "", "lookup-entry");
      entry.append(
        node("p", t("queue.unknown", { id }), "risk"),
        button(t("settings.preview_check_result"), () =>
          void perform("review", async () => {
            const decision = await lookups.check(id);
            if (resultId === id && !decision.uncertain) outcome = undefined;
            if (decision.run_id) history(decision.run_id);
            else if (!decision.uncertain) {
              panels.review.status = decision.decision === "rejected" ? "queue.rejected" : "queue.unclaimed";
            }
            await list(0);
          }), true),
      );
      lookupCard.append(entry);
    }
    form.append(lookupCard);
  }

  if (outcome) {
    form.append(renderResult(outcome, t, () => {
      outcome = undefined;
      draw("review");
    }));
  }

  if (!unresolved.length && !rows.length && !panels.review.busy && !panels.review.failure) {
    const empty = node("div", "", "fluent-card empty-card");
    empty.append(node("p", t("queue.empty")));
    form.append(empty);
  }

  for (const item of rows.slice(0, 30)) {
    const card = node("article", "", "fluent-card review-card");

    const head = node("div", "", "review-card-head");
    head.append(
      pathLabel(item.path),
      badge(`#${item.id}`, "neutral", "mono-badge"),
    );

    const meta = node("div", "", "card-meta-pills");
    meta.append(
      badge(item.profile_id, "neutral", "mono-badge"),
      node("span", new Date(item.time).toLocaleString(), "meta-time"),
      badge(t(item.reason.key, item.reason.params), "caution"),
    );
    card.append(head, meta);

    const actions = group(button(t("journal.run", { run: item.run_id }), () => history(item.run_id)));
    if (!item.inspectable) {
      card.append(banner("error", t("queue.blocked"), "error"));
    } else if (item.id === session.id && plan) {
      const chain = plan.chains[0];
      const inspectBox = node("div", "", "sub-panel review-inspect-box");
      if (chain.matches.length) {
        const matches = node("div", "", "preview-matches");
        for (const hit of chain.matches) {
          const m = node("div", "", "preview-detail");
          const mh = node("div", "", "preview-match-head");
          mh.append(
            badge(t("settings.preview_match"), "accent"),
            node("strong", hit.name),
            badge(hit.rule_id, "neutral", "mono-badge"),
          );
          m.append(mh, node("p", t(hit.reason.key, hit.reason.params), "preview-note"));
          matches.append(m);
        }
        inspectBox.append(matches);
      }

      if (chain.steps.length) {
        const steps = node("ol", "", "preview-steps");
        for (const step of chain.steps) steps.append(renderStep(step, t));
        inspectBox.append(steps);
      }

      if (!chain.steps.length) {
        inspectBox.append(node("p", t("settings.preview_no_actions"), "muted-text"));
      } else {
        if (session.high) {
          const riskBox = node("div", "", "risk-confirm-box");
          const riskHead = node("div", "", "risk-confirm-head");
          riskHead.append(
            icon("shield", "banner-icon"),
            node("strong", t("settings.preview_high_risk")),
          );
          riskBox.append(riskHead);
          for (const risk of chain.risks) {
            riskBox.append(node("p", t(risk.key, risk.params), "risk-detail"));
          }
          riskBox.append(
            check(t("settings.preview_select_chain"), session.chosen, (value) => {
              session.choose(value);
              draw("review");
            }),
            check(t("settings.preview_approve_risk"), session.risk, (value) => {
              session.risk = value;
              draw("review");
            }, !session.chosen),
          );
          inspectBox.append(riskBox);
        }
        const submit = button(t("queue.approve"), () => void decide(item, true), true);
        submit.disabled = !session.ready() || unresolved.includes(item.id);
        actions.prepend(submit);
      }
      card.append(inspectBox);
    } else if (!unresolved.includes(item.id)) {
      actions.prepend(button(t("queue.inspect"), () =>
        void perform("review", async () => {
          plan = undefined;
          plan = await api.inspect(item.id);
          session.open(item.id, plan.id, plan.chains[0].requires_high_risk_approval);
        }), true));
    }

    if (!unresolved.includes(item.id)) {
      actions.append(button(t("queue.reject"), () => void decide(item, false), false, "danger"));
    }
    card.append(actions);
    form.append(card);
  }

  if (offset > 0 || rows.length > 30) {
    const pages = group();
    pages.classList.add("pagination-row");
    if (offset) pages.append(button(t("monitor.previous"), () => page(offset - 30)));
    if (rows.length > 30) pages.append(button(t("monitor.next"), () => page(offset + 30)));
    form.append(pages);
  }
}

function draw(page: Page) {
  if (!locale) return;
  const state = panels[page];
  const t = translator(locale);
  const form = node("fieldset");
  form.disabled = state.busy;

  const statusWrap = node("div", "", "view-live-status");
  statusWrap.setAttribute("role", "status");
  if (state.failure) {
    const err = message(state.failure);
    statusWrap.append(banner("error", t(err.key, err.params), "error"));
  } else if (state.status) {
    statusWrap.append(node("p", t(state.status), "section-status"));
  }
  form.append(statusWrap);

  if (page === "watches") watchForm(form);
  else reviewForm(form);
  document.getElementById(page)!.replaceChildren(form);
}

export function renderWatches(
  next: Locale,
  open: (run: number) => void,
  onReviewCount?: (count: number) => void,
) {
  locale = next;
  history = open;
  if (onReviewCount) notifyReviewCount = onReviewCount;
  draw("watches");
  draw("review");
}

export function loadWatches(page: Page) {
  if (page === "review") {
    void perform(page, () => list(0));
  } else {
    void perform(page, async () => {
      watches = await api.watches();
    });
  }
}
