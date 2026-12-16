import { loadWatches, renderWatches } from "./views/WatchesView";
import { loadHistory, renderHistory } from "./views/HistoryView";
import builtin from "../../../locales/zh-CN.json";
import { listLocales, loadLocale, type Locale, type LocaleMeta, translator } from "./i18n";
import { backupApi, integrationApi, startupApi } from "./api/dialogs";
import { operations } from "./api/operations";
import { loadFloatingTarget, refreshFloatingProfiles, renderFloatingTarget } from "./views/FloatingTarget";
import { loadPendingDropPreviews, renderDropPreviews } from "./views/DropPreview";
import { loadRules, openQuickRuleForPattern, renderRules } from "./views/RulesView";
import { nextRadioIndex, syncRadioCards, syncTooltip } from "./views/preferencesHelpers";
import {
  applyThemeToDocument,
  loadTheme,
  normalizeTheme,
  setTheme,
  syncWindowTheme,
  type ThemeMode,
} from "./theme";

const language = document.querySelector<HTMLSelectElement>("#language")!;
const refresh = document.querySelector<HTMLButtonElement>("#refresh-locales")!;
const themeCardsGroup = document.querySelector<HTMLElement>("#theme-cards")!;
const themeCards = [...themeCardsGroup.querySelectorAll<HTMLButtonElement>("button[data-theme-card]")];
const themeGroup = document.querySelector<HTMLElement>("#sidebar-theme")!;
const themeButtons = [...themeGroup.querySelectorAll<HTMLButtonElement>("button[data-theme-option]")];
const autostartToggle = document.querySelector<HTMLInputElement>("#autostart-toggle")!;
const startHiddenToggle = document.querySelector<HTMLInputElement>("#start-hidden-toggle")!;
const sendtoToggle = document.querySelector<HTMLInputElement>("#sendto-toggle")!;
const sendtoCleanupToggle = document.querySelector<HTMLInputElement>("#sendto-cleanup-toggle")!;
const sendtoPortableNote = document.querySelector<HTMLElement>("#sendto-portable-note")!;
const backupExportBtn = document.querySelector<HTMLButtonElement>("#backup-export-btn")!;
const backupImportBtn = document.querySelector<HTMLButtonElement>("#backup-import-btn")!;
const integrationStatus = document.querySelector<HTMLElement>("#integration-status")!;
const nav = document.querySelector<HTMLElement>("#main-nav")!;
const tabs = [...document.querySelectorAll<HTMLButtonElement>(".sections button")];
const pageTitle = document.querySelector<HTMLElement>("#page-title")!;
const reviewBadge = document.querySelector<HTMLElement>("#review-badge")!;
const status = document.querySelector("#status")!;

let current: Locale | undefined;
let renderedLocale: Locale | undefined;
let activePage = "rules";
let reviewCount = 0;
let portableMode = false;
let themeMode: ThemeMode = applyThemeToDocument(loadTheme());

void syncWindowTheme(themeMode);

function setTooltip(id: string, infoLabel: string, hintText: string) {
  const popover = document.getElementById(id);
  const trigger = document.querySelector<HTMLButtonElement>(`button[data-tip-for="${id}"]`);
  if (!popover || !trigger) return;
  syncTooltip(
    {
      setText: (text) => {
        popover.textContent = text;
      },
      setTriggerLabel: (label, tooltip) => {
        trigger.setAttribute("aria-label", label);
        trigger.title = tooltip;
      },
    },
    infoLabel,
    hintText,
  );
}

function syncThemeControls(mode: ThemeMode) {
  syncRadioCards(
    themeCards.map((card) => ({
      value: normalizeTheme(card.dataset.themeCard),
      setChecked: (checked) => card.setAttribute("aria-checked", String(checked)),
      setTabIndex: (value) => {
        card.tabIndex = value;
      },
    })),
    mode,
  );
  for (const button of themeButtons) {
    button.setAttribute("aria-pressed", String(button.dataset.themeOption === mode));
  }
}

async function selectTheme(next: unknown) {
  themeMode = await setTheme(next);
  syncThemeControls(themeMode);
}

function showGeneralError(error: unknown, fallbackKey: string) {
  const locale = renderedLocale ?? current;
  if (!locale) return;
  const key = typeof error === "string" && error.length > 0 ? error : fallbackKey;
  status.textContent = translator(locale)(key);
}

function showIntegrationMessage(key: string, params: Record<string, unknown> = {}) {
  const locale = renderedLocale ?? current;
  if (!locale) return;
  integrationStatus.textContent = translator(locale)(key, params);
}

function showIntegrationError(error: unknown, fallbackKey: string) {
  const key = typeof error === "string" && error.length > 0 ? error : fallbackKey;
  showIntegrationMessage(key);
}

async function loadStartupSettings() {
  try {
    const settings = await startupApi.get();
    autostartToggle.checked = settings.autostart;
    startHiddenToggle.checked = settings.start_hidden;
  } catch (error) {
    showGeneralError(error, "settings.autostart_read_failed");
  } finally {
    autostartToggle.disabled = false;
    startHiddenToggle.disabled = false;
  }
}

async function loadIntegrationSettings() {
  try {
    const settings = await integrationApi.get();
    sendtoToggle.checked = settings.sendto_enabled;
    sendtoCleanupToggle.checked = settings.sendto_cleanup_on_exit;
    portableMode = settings.portable_mode;
    sendtoPortableNote.hidden = portableMode;
    sendtoCleanupToggle.disabled = !portableMode;
  } catch (error) {
    showIntegrationError(error, "settings.sendto_read_failed");
    sendtoCleanupToggle.disabled = !portableMode;
  } finally {
    sendtoToggle.disabled = false;
  }
}

function updatePageTitle(locale?: Locale) {
  if (!locale) return;
  const activeTab = tabs.find((tab) => tab.getAttribute("aria-controls") === activePage);
  if (!activeTab) return;
  pageTitle.textContent = translator(locale)(`nav.${activeTab.id.slice(5)}`);
}

function renderReviewBadge(locale?: Locale) {
  if (reviewCount <= 0) {
    reviewBadge.hidden = true;
    reviewBadge.textContent = "";
    reviewBadge.removeAttribute("aria-label");
    return;
  }
  const label = reviewCount > 30 ? "30+" : String(reviewCount);
  reviewBadge.textContent = label;
  reviewBadge.hidden = false;
  if (locale) {
    reviewBadge.setAttribute("aria-label", translator(locale)("nav.review_pending", { count: label }));
  }
}

async function refreshReviewBadge() {
  try {
    const rows = await operations.queue(0);
    reviewCount = rows.length;
    renderReviewBadge(renderedLocale);
  } catch {
    reviewCount = 0;
    renderReviewBadge();
  }
}

function show(page: string, run?: number) {
  activePage = page;
  for (const tab of tabs) {
    const id = tab.getAttribute("aria-controls")!;
    document.getElementById(id)!.hidden = id !== page;
    tab.setAttribute("aria-pressed", String(id === page));
  }
  updatePageTitle(renderedLocale);
  if (page === "watches" || page === "review") loadWatches(page);
  if (page === "history") loadHistory(run);
  if (page === "preferences") {
    void refreshFloatingProfiles();
    void loadIntegrationSettings();
  }
  void refreshReviewBadge();
}

for (const tab of tabs) {
  tab.onclick = () => show(tab.getAttribute("aria-controls")!);
}

for (const [index, card] of themeCards.entries()) {
  card.addEventListener("click", () => void selectTheme(normalizeTheme(card.dataset.themeCard)));
  card.addEventListener("keydown", (event) => {
    const next = nextRadioIndex(index, themeCards.length, event.key);
    if (next === null) return;
    event.preventDefault();
    const target = themeCards[next];
    void selectTheme(normalizeTheme(target.dataset.themeCard));
    target.focus();
  });
}
for (const button of themeButtons) {
  button.addEventListener("click", () => void selectTheme(normalizeTheme(button.dataset.themeOption)));
}

autostartToggle.addEventListener("change", async () => {
  const next = autostartToggle.checked;
  autostartToggle.disabled = true;
  status.textContent = "";
  try {
    autostartToggle.checked = await startupApi.setAutostart(next);
  } catch (error) {
    autostartToggle.checked = !next;
    showGeneralError(error, "settings.autostart_save_failed");
  } finally {
    autostartToggle.disabled = false;
  }
});

startHiddenToggle.addEventListener("change", async () => {
  const next = startHiddenToggle.checked;
  startHiddenToggle.disabled = true;
  status.textContent = "";
  try {
    startHiddenToggle.checked = await startupApi.setStartHidden(next);
  } catch (error) {
    startHiddenToggle.checked = !next;
    showGeneralError(error, "settings.startup_save_failed");
  } finally {
    startHiddenToggle.disabled = false;
  }
});

sendtoToggle.addEventListener("change", async () => {
  const next = sendtoToggle.checked;
  sendtoToggle.disabled = true;
  integrationStatus.textContent = "";
  try {
    sendtoToggle.checked = await integrationApi.setSendTo(next);
  } catch (error) {
    sendtoToggle.checked = !next;
    showIntegrationError(error, "settings.sendto_save_failed");
  } finally {
    sendtoToggle.disabled = false;
  }
});

sendtoCleanupToggle.addEventListener("change", async () => {
  const next = sendtoCleanupToggle.checked;
  sendtoCleanupToggle.disabled = true;
  integrationStatus.textContent = "";
  try {
    sendtoCleanupToggle.checked = await integrationApi.setSendToCleanup(next);
  } catch (error) {
    sendtoCleanupToggle.checked = !next;
    showIntegrationError(error, "settings.startup_save_failed");
  } finally {
    sendtoCleanupToggle.disabled = !portableMode;
  }
});

backupExportBtn.addEventListener("click", async () => {
  backupExportBtn.disabled = true;
  backupImportBtn.disabled = true;
  integrationStatus.textContent = "";
  try {
    const summary = await backupApi.exportAll();
    if (summary) {
      showIntegrationMessage("settings.backup_exported", {
        profiles: summary.profiles_count,
        watches: summary.watches_count,
        path: summary.path,
      });
    }
  } catch (error) {
    showIntegrationError(error, "backup.export_failed");
  } finally {
    backupExportBtn.disabled = false;
    backupImportBtn.disabled = false;
  }
});

backupImportBtn.addEventListener("click", async () => {
  backupExportBtn.disabled = true;
  backupImportBtn.disabled = true;
  integrationStatus.textContent = "";
  try {
    const summary = await backupApi.importAll();
    if (!summary) return;
    await update(summary.language ?? undefined);
    await Promise.all([
      loadStartupSettings(),
      loadIntegrationSettings(),
      loadFloatingTarget(),
      loadRules(),
      refreshReviewBadge(),
    ]);
    loadWatches("watches");
    if (summary.watches_skipped > 0) {
      showIntegrationMessage("settings.backup_restored_with_skipped", {
        profiles: summary.profiles_count,
        watches: summary.watches_restored,
        skipped: summary.watches_skipped,
      });
    } else {
      showIntegrationMessage("settings.backup_restored", {
        profiles: summary.profiles_count,
        watches: summary.watches_restored,
      });
    }
  } catch (error) {
    showIntegrationError(error, "backup.restore_failed");
  } finally {
    backupExportBtn.disabled = false;
    backupImportBtn.disabled = false;
  }
});

// External files and URLs must never navigate the settings WebView away.
function preventDropNavigation(event: DragEvent) {
  event.preventDefault();
  if (event.dataTransfer) event.dataTransfer.dropEffect = "none";
}
window.addEventListener("dragover", preventDropNavigation);
window.addEventListener("drop", preventDropNavigation);

function render(locale: Locale, choices: LocaleMeta[]) {
  renderedLocale = locale;
  const t = translator(locale);
  document.documentElement.lang = locale.meta.code;
  document.title = t("settings.title", { app: t("app.name") });
  document.querySelector("h1")!.textContent = t("app.name");
  document.querySelector("#tagline")!.textContent = t("app.tagline");
  nav.setAttribute("aria-label", t("nav.label"));
  for (const tab of tabs) {
    tab.querySelector(".nav-label")!.textContent = t(`nav.${tab.id.slice(5)}`);
  }
  updatePageTitle(locale);
  renderReviewBadge(locale);

  const infoLabel = t("settings.info_tip");
  document.querySelector("#general-heading")!.textContent = t("settings.general_title");
  document.querySelector("#theme-label")!.textContent = t("settings.theme");
  setTooltip("theme-hint", infoLabel, t("settings.theme_hint"));
  themeGroup.setAttribute("aria-label", t("settings.theme"));
  for (const card of themeCards) {
    const mode = normalizeTheme(card.dataset.themeCard);
    const label = t(`settings.theme_${mode}`);
    card.querySelector(".preview-option-label")!.textContent = label;
    card.setAttribute("aria-label", label);
  }
  for (const button of themeButtons) {
    const mode = normalizeTheme(button.dataset.themeOption);
    const label = t(`settings.theme_${mode}`);
    button.querySelector(".theme-btn-label")!.textContent = label;
    button.title = label;
    button.setAttribute("aria-label", label);
  }
  syncThemeControls(themeMode);

  document.querySelector("label[for=autostart-toggle]")!.textContent = t("settings.autostart");
  setTooltip("autostart-hint", infoLabel, t("settings.autostart_hint"));
  document.querySelector("label[for=start-hidden-toggle]")!.textContent = t("settings.start_hidden");
  setTooltip("start-hidden-hint", infoLabel, t("settings.start_hidden_hint"));

  document.querySelector("#integration-heading")!.textContent = t("settings.integration_title");
  document.querySelector("label[for=sendto-toggle]")!.textContent = t("settings.sendto");
  setTooltip("sendto-hint", infoLabel, t("settings.sendto_hint"));
  document.querySelector("label[for=sendto-cleanup-toggle]")!.textContent = t("settings.sendto_cleanup_on_exit");
  setTooltip("sendto-cleanup-hint", infoLabel, t("settings.sendto_cleanup_hint"));
  sendtoPortableNote.textContent = t("settings.sendto_portable_only");
  document.querySelector("#backup-title")!.textContent = t("settings.backup_title");
  setTooltip("backup-hint", infoLabel, t("settings.backup_hint"));
  backupExportBtn.textContent = t("settings.backup_export");
  backupImportBtn.textContent = t("settings.backup_import");

  renderWatches(
    locale,
    (run) => show("history", run),
    (count) => {
      reviewCount = count;
      renderReviewBadge(renderedLocale);
    },
  );
  renderHistory(locale);
  document.querySelector("label[for=language]")!.textContent = t("settings.language");
  setTooltip("hint", infoLabel, t("settings.hint"));
  refresh.textContent = t("settings.refresh");
  language.replaceChildren(
    ...choices.map(({ code, native_name }) => {
      const option = new Option(native_name, code);
      option.lang = code;
      return option;
    }),
  );
  language.value = locale.meta.code;
  renderFloatingTarget(locale);
  renderDropPreviews(locale, (pattern) => {
    show("rules");
    openQuickRuleForPattern(pattern);
  });
  renderRules(locale);
}

async function update(code?: string) {
  language.disabled = refresh.disabled = true;
  status.textContent = "";
  try {
    const choices = await listLocales();
    const locale = await loadLocale(code);
    render(locale, choices);
    if (current && !code) {
      status.textContent = translator(locale)("settings.refreshed", { count: choices.length });
    }
    current = locale;
  } catch (error) {
    if (current) {
      language.value = current.meta.code;
      status.textContent = translator(current)(error === "settings.save_failed" ? error : "settings.unavailable");
    } else {
      // IPC failed on first load. Keep the retry action usable offline.
      const messages: Record<string, string> = {};
      function collect(value: object, prefix = "") {
        for (const [key, child] of Object.entries(value)) {
          if (typeof child === "string") messages[prefix + key] = child;
          else if (typeof child === "object" && child !== null) collect(child, `${prefix}${key}.`);
        }
      }
      collect(builtin);
      render({ meta: builtin._meta, messages }, [builtin._meta]);
      status.textContent = builtin.settings.unavailable;
    }
  } finally {
    language.disabled = !current;
    refresh.disabled = false;
  }
}

language.addEventListener("change", () => void update(language.value));
refresh.addEventListener("click", () => void update());
void update();
void loadStartupSettings();
void loadIntegrationSettings();
void loadFloatingTarget();
void loadPendingDropPreviews();
void loadRules();
void refreshReviewBadge();
