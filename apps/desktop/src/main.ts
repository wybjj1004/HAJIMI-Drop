import { loadWatches, renderWatches } from "./views/WatchesView";
import { loadHistory, renderHistory } from "./views/HistoryView";
import builtin from "../../../locales/zh-CN.json";
import { listLocales, loadLocale, type Locale, type LocaleMeta, translator } from "./i18n";
import { loadFloatingTarget, renderFloatingTarget } from "./views/FloatingTarget";
import { loadPendingDropPreviews, renderDropPreviews } from "./views/DropPreview";
import { loadRules, renderRules } from "./views/RulesView";

const language = document.querySelector<HTMLSelectElement>("#language")!;
const refresh = document.querySelector<HTMLButtonElement>("#refresh-locales")!;
const tabs = [...document.querySelectorAll<HTMLButtonElement>(".sections button")];
function show(page: string, run?: number) {
  for (const tab of tabs) {
    const id = tab.getAttribute("aria-controls")!;
    document.getElementById(id)!.hidden = id !== page;
    tab.setAttribute("aria-pressed", String(id === page));
  }
  if (page === "watches" || page === "review") loadWatches(page);
  if (page === "history") loadHistory(run);
}
for (const tab of tabs) tab.onclick = () => show(tab.getAttribute("aria-controls")!);
// External files and URLs must never navigate the settings WebView away.
function preventDropNavigation(event: DragEvent) {
  event.preventDefault();
  if (event.dataTransfer) event.dataTransfer.dropEffect = "none";
}
window.addEventListener("dragover", preventDropNavigation);
window.addEventListener("drop", preventDropNavigation);
const status = document.querySelector("#status")!;
let current: Locale | undefined;

function render(locale: Locale, choices: LocaleMeta[]) {
  const t = translator(locale);
  document.documentElement.lang = locale.meta.code;
  document.title = t("settings.title", { app: t("app.name") });
  document.querySelector("h1")!.textContent = t("app.name");
  document.querySelector("#tagline")!.textContent = t("app.tagline");
  for (const tab of tabs) tab.textContent = t(`nav.${tab.id.slice(5)}`);
  renderWatches(locale, run => show("history", run));
  renderHistory(locale);
  document.querySelector("label[for=language]")!.textContent = t("settings.language");
  document.querySelector("#hint")!.textContent = t("settings.hint");
  refresh.textContent = t("settings.refresh");
  language.replaceChildren(...choices.map(({ code, native_name }) => {
    const option = new Option(native_name, code);
    option.lang = code;
    return option;
  }));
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
          else if (typeof child === "object") collect(child, `${prefix}${key}.`);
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
