import { translator, type Locale } from "../i18n";
import { pickFolder, type DropExecutionResult, type DropPreview } from "../api";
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
import { nextRadioIndex } from "./preferencesHelpers";
import {
  applyWatchMode,
  cancelIgnoreDrawer,
  createIgnoreDrawerState,
  formatLocalizedMessage,
  pruneIgnoreDrawers,
  WATCH_MODES,
  type IgnoreDrawerState,
  hasUnsavedIgnoreEdits,
  shouldReloadWatches,
  type WatchMode,
} from "./viewFormat";

let locale: Locale;
let history: (run: number) => void;
let notifyReviewCount: ((count: number) => void) | undefined;
let watches: Watches = { profiles: [], paused: false, folders: [] };
let draft: Folder | undefined;
const ignoreDrawers = new Map<string, IgnoreDrawerState>();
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
    pruneIgnoreDrawers(ignoreDrawers, watches.folders);
    draft = undefined;
    removing = undefined;
  }, "monitor.saved");
}

async function openIgnoreDrawer(folder: Folder) {
  const existing = ignoreDrawers.get(folder.id) ?? createIgnoreDrawerState();
  existing.open = true;
  existing.error = undefined;
  ignoreDrawers.set(folder.id, existing);
  if (existing.loaded || existing.loading) {
    draw("watches");
    return;
  }
  existing.loading = true;
  draw("watches");
  try {
    const before = await api.read(folder);
    const current = ignoreDrawers.get(folder.id);
    if (!current) return;
    current.before = before;
    current.text = before ?? "";
    current.loaded = true;
    current.error = undefined;
  } catch (error) {
    const current = ignoreDrawers.get(folder.id);
    if (current) current.error = error;
  } finally {
    const current = ignoreDrawers.get(folder.id);
    if (current) current.loading = false;
    draw("watches");
  }
}

function buildModeSegment(
  folder: Folder,
  t: ReturnType<typeof translator>,
  disabled: boolean,
) {
  const segment = node("div", "", "segmented-radio-group watch-mode-segment");
  segment.setAttribute("role", "radiogroup");
  segment.setAttribute("aria-label", `${t("monitor.mode")} · ${folder.path}`);

  const buttons: HTMLButtonElement[] = WATCH_MODES.map((mode: WatchMode) => {
    const btn = node("button", t(`watch_mode.${mode}`), "segmented-radio-btn");
    btn.type = "button";
    btn.setAttribute("role", "radio");
    btn.dataset.watchMode = mode;
    const active = folder.mode === mode;
    btn.setAttribute("aria-checked", String(active));
    btn.tabIndex = active ? 0 : -1;
    btn.disabled = disabled;
    return btn;
  });

  const commitMode = (nextMode: WatchMode) => {
    if (disabled) return;
    const updated = applyWatchMode(watches.folders, folder.id, nextMode);
    if (updated) save(updated);
  };

  buttons.forEach((btn, index) => {
    const mode = WATCH_MODES[index];
    btn.addEventListener("click", () => commitMode(mode));
    btn.addEventListener("keydown", (event) => {
      const next = nextRadioIndex(index, buttons.length, event.key);
      if (next === null) return;
      event.preventDefault();
      buttons[next].focus();
      commitMode(WATCH_MODES[next]);
    });
  });

  segment.append(...buttons);
  return segment;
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
  add.disabled = !watches.profiles.length || !!draft || !!removing;

  const refresh = button(t("monitor.refresh"), () => loadWatches("watches"));
  refresh.disabled = isWatchesDirty();
  refresh.prepend(icon("refresh"));

  // 修改点(Step 2 + P1 工具栏脏态同步): 统一同步 refresh/rescanBtn/pauseBtn 禁用状态，编辑 .dropitignore 时同步禁用。
  const rescanBtn = button(t("monitor.rescan"), () => {
    void perform("watches", async () => {
      watches = await api.rescan();
      pruneIgnoreDrawers(ignoreDrawers, watches.folders);
    }, "monitor.rescanned");
  });
  rescanBtn.prepend(icon("refresh"));

  const pauseBtn = button(
    t(watches.paused ? "tray.resume_watches" : "tray.pause_watches"),
    () => {
      void perform("watches", async () => {
        watches = await api.setPaused(!watches.paused);
        pruneIgnoreDrawers(ignoreDrawers, watches.folders);
      });
    },
  );
  pauseBtn.prepend(icon("pause"));

  const syncToolbarDisabled = () => {
    const dirty = isWatchesDirty();
    refresh.disabled = dirty;
    rescanBtn.disabled = dirty || !watches.folders.length || watches.paused;
    pauseBtn.disabled = dirty;
  };
  syncToolbarDisabled();

  const toolbar = node("div", "", "fluent-card view-toolbar");
  toolbar.append(group(add, rescanBtn, pauseBtn, refresh));
  form.append(toolbar);

  form.append(banner("info", t("monitor.guide"), "accent"));

  if (!watches.profiles.length && !panels.watches.busy) {
    form.append(banner("info", t("monitor.noProfiles"), "accent"));
  }
  if (watches.paused) {
    form.append(banner("pause", t("monitor.paused"), "caution"));
  }

  const cancel = () => {
    draft = removing = undefined;
    draw("watches");
  };
  const profileMap = new Map(watches.profiles);
  const degradedSet = new Set(watches.degraded_ids ?? []);
  const profiles: [string, string][] = watches.profiles.map(([id, name]) => [id, `${name} (${id})`]);
  const modes: [string, string][] = ["auto", "review", "paused"].map((id) => [id, t(`watch_mode.${id}`)]);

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

    let pathControl: HTMLElement = path;
    if (fresh) {
      const pathRow = node("div", "", "path-input-row");
      const browseBtn = button(t("monitor.browse_folder"), () => {
        browseBtn.disabled = true;
        void pickFolder(folder.path)
          .then((picked) => {
            if (picked) {
              folder.path = picked;
              path.value = picked;
            }
          })
          .catch((error) => {
            panels.watches.failure = typeof error === "string"
              ? { key: error, params: {} }
              : { key: "settings.dialog_unavailable", params: {} };
            draw("watches");
          })
          .finally(() => {
            browseBtn.disabled = false;
          });
      });
      browseBtn.prepend(icon("folder"));
      pathRow.append(path, browseBtn);
      pathControl = pathRow;
    }

    const modeHint = node("p", t(`watch_mode.${folder.mode}_hint`), "hint");
    const grid = node("div", "", "rule-grid");
    grid.append(
      field(t("monitor.profile"), select(profiles, folder.profile_id, (value) => {
        folder.profile_id = value;
      })),
      field(t("monitor.mode"), select(modes, folder.mode, (value) => {
        folder.mode = value as Folder["mode"];
        modeHint.textContent = t(`watch_mode.${folder.mode}_hint`);
      })),
    );
    box.append(
      field(t("monitor.path"), pathControl),
      grid,
      modeHint,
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
    const card = node("article", "", "settings-card settings-card-stacked watch-card");
    const locked = !!draft || !!removing;

    const head = node("div", "", "watch-card-head");
    const pathBlock = node("div", "", "watch-card-main");
    const pathGroup = node("div", "", "watch-card-path");
    pathGroup.append(icon("folder", "card-icon"), node("strong", w.path, "path-text"));

    const profileLabel = profileMap.has(w.profile_id)
      ? `${profileMap.get(w.profile_id)} · ${w.profile_id}`
      : w.profile_id;
    const meta = node("div", "", "card-meta-pills");
    // 修改点(Step 2): 展示目录实时运行状态徽章（运行中 / 目录不可用降级 / 已暂停）。
    const isDegraded = degradedSet.has(w.id);
    const runtimeBadge = isDegraded
      ? badge(t("monitor.status_degraded"), "error")
      : watches.paused || w.mode === "paused"
        ? badge(t("monitor.status_paused"), "caution")
        : badge(t("monitor.status_running"), "ok");
    meta.append(
      runtimeBadge,
      badge(profileLabel, "neutral", "mono-badge"),
      badge(t(w.recursive ? "monitor.recursive" : "monitor.shallow"), "neutral"),
    );
    pathBlock.append(pathGroup, meta);

    head.append(pathBlock, buildModeSegment(w, t, locked));
    card.append(head);

    if (removing === w.id) {
      const confirmBox = node("div", "", "confirm-box");
      confirmBox.append(
        group(
          button(t("rules.remove_confirm"), () => save(watches.folders.filter((x) => x.id !== w.id)), false, "danger"),
          button(t("rules.cancel"), cancel),
        ),
      );
      card.append(confirmBox);
    } else if (!locked) {
      const footer = node("div", "", "watch-card-foot");
      footer.append(
        group(
          button(t("monitor.edit"), () => {
            draft = { ...w };
            draw("watches");
          }),
          button(t("monitor.remove"), () => {
            removing = w.id;
            draw("watches");
          }, false, "danger"),
        ),
      );
      card.append(footer);
    }

    // Collapsible .dropitignore drawer inside each folder card (lazy-loaded on open).
    const drawerState = ignoreDrawers.get(w.id) ?? createIgnoreDrawerState();
    const details = node("details", "", "watch-ignore-drawer");
    details.open = drawerState.open;
    const summary = node("summary", "", "watch-ignore-summary");
    summary.append(icon("ignore"), node("span", t("monitor.ignore")));
    details.append(summary);

    details.addEventListener("toggle", () => {
      if (details.open) {
        if (!drawerState.open) {
          void openIgnoreDrawer(w);
        }
      } else {
        const current = ignoreDrawers.get(w.id);
        if (current) {
          current.open = false;
        }
      }
    });

    if (drawerState.open) {
      const body = node("div", "", "watch-ignore-body");
      if (drawerState.loading) {
        body.append(node("p", t("monitor.ignore_loading"), "field-hint"));
      } else {
        if (drawerState.error) {
          const err = message(drawerState.error);
          body.append(banner("error", formatLocalizedMessage(locale, err), "error"));
        }
        const area = node("textarea");
        area.className = "mono-input";
        area.value = drawerState.text;
        area.spellcheck = false;
        area.oninput = () => {
          const current = ignoreDrawers.get(w.id);
          if (current) current.text = area.value;
          // 修改点(P1 工具栏脏态同步): 编辑 .dropitignore 时同步禁用立即扫描/暂停/刷新，防止丢弃未保存内容。
          syncToolbarDisabled();
        };
        body.append(
          area,
          node("p", t("monitor.syntax"), "field-hint"),
          group(
            button(
              t("rules.save"),
              () =>
                void perform(
                  "watches",
                  async () => {
                    const current = ignoreDrawers.get(w.id);
                    if (!current) return;
                    watches = await api.write(w, current.before, current.text);
                    current.before = current.text;
                    current.open = false;
                    current.error = undefined;
                    pruneIgnoreDrawers(ignoreDrawers, watches.folders);
                  },
                  "monitor.saved",
                ),
              true,
            ),
            button(t("rules.cancel"), () => {
              const current = ignoreDrawers.get(w.id);
              if (current) ignoreDrawers.set(w.id, cancelIgnoreDrawer(current));
              draw("watches");
            }),
          ),
        );
      }
      details.append(body);
    }

    card.append(details);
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
    form.append(renderResult(outcome, locale, () => {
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
      badge(formatLocalizedMessage(locale, item.reason), "caution"),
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
          m.append(mh, node("p", formatLocalizedMessage(locale, hit.reason), "preview-note"));
          matches.append(m);
        }
        inspectBox.append(matches);
      }

      if (chain.steps.length) {
        const steps = node("ol", "", "preview-steps");
        for (const step of chain.steps) steps.append(renderStep(step, locale));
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
            riskBox.append(node("p", formatLocalizedMessage(locale, risk), "risk-detail"));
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
    statusWrap.append(banner("error", formatLocalizedMessage(locale, err), "error"));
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

export function loadWatches(page: Page): Promise<void> {
  if (page === "review") {
    return perform(page, async () => {
      outcome = undefined;
      await list(0);
    });
  }
  return perform(page, async () => {
    const next = await api.watches();
    if (isWatchesDirty()) return;
    watches = next;
    draft = undefined;
    removing = undefined;
    ignoreDrawers.clear();
  });
}

export function isWatchesDirty(): boolean {
  return !shouldReloadWatches(draft !== undefined, ignoreDrawers.values());
}
