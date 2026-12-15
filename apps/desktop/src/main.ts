import { loadWatches, renderWatches } from "./views/WatchesView";
import { loadHistory, renderHistory } from "./views/HistoryView";
import builtin from "../../../locales/zh-CN.json";
import { listLocales, loadLocale, type Locale, type LocaleMeta, translator } from "./i18n";
import { operations } from "./api/operations";
import { loadFloatingTarget, renderFloatingTarget } from "./views/FloatingTarget";
import { loadPendingDropPreviews, renderDropPreviews } from "./views/DropPreview";
import { loadRules, renderRules } from "./views/RulesView";
import {
  applyThemeToDocument,
  loadTheme,
  normalizeTheme,
  setTheme,
  syncWindowTheme,
  THEME_MODES,
  type ThemeMode,
} from "./theme";

const language = document.querySelector<HTMLSelectElement>("#language")!;
const refresh = document.querySelector<HTMLButtonElement>("#refresh-locales")!;
const themeSelect = document.querySelector<HTMLSelectElement>("#theme-mode")!;
const themeGroup = document.querySelector<HTMLElement>("#sidebar-theme")!;
const themeButtons = [...themeGroup.querySelectorAll<HTMLButtonElement>("button[data-theme-option]")];
const nav = document.querySelector<HTMLElement>("#main-nav")!;
const tabs = [...document.querySelectorAll<HTMLButtonElement>(".sections button")];
const pageTitle = document.querySelector<HTMLElement>("#page-title")!;
const reviewBadge = document.querySelector<HTMLElement>("#review-badge")!;
const status = document.querySelector("#status")!;

let current: Locale | undefined;
let renderedLocale: Locale | undefined;
let activePage = "rules";
let reviewCount = 0;
let themeMode: ThemeMode = applyThemeToDocument(loadTheme());

void syncWindowTheme(themeMode);

function syncThemeControls(mode: ThemeMode) {
  themeSelect.value = mode;
  for (const button of themeButtons) {
    button.setAttribute("aria-pressed", String(button.dataset.themeOption === mode));
  }
}

async function selectTheme(next: unknown) {
  themeMode = await setTheme(next);
  syncThemeControls(themeMode);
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
  void refreshReviewBadge();
}

for (const tab of tabs) {
  tab.onclick = () => show(tab.getAttribute("aria-controls")!);
}

themeSelect.addEventListener("change", () => void selectTheme(themeSelect.value));
for (const button of themeButtons) {
  button.addEventListener("click", () => void selectTheme(normalizeTheme(button.dataset.themeOption)));
}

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

  document.querySelector("#general-heading")!.textContent = t("settings.general_title");
  document.querySelector("label[for=theme-mode]")!.textContent = t("settings.theme");
  document.querySelector("#theme-hint")!.textContent = t("settings.theme_hint");
  themeGroup.setAttribute("aria-label", t("settings.theme"));
  themeSelect.replaceChildren(
    ...THEME_MODES.map((mode) => new Option(t(`settings.theme_${mode}`), mode)),
  );
  for (const button of themeButtons) {
    const mode = normalizeTheme(button.dataset.themeOption);
    const label = t(`settings.theme_${mode}`);
    button.querySelector(".theme-btn-label")!.textContent = label;
    button.title = label;
    button.setAttribute("aria-label", label);
  }
  syncThemeControls(themeMode);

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
  document.querySelector("#hint")!.textContent = t("settings.hint");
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
  renderDropPreviews(locale);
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
void loadFloatingTarget();
void loadPendingDropPreviews();
void loadRules();
void refreshReviewBadge();
