import { _meta, app, settings } from "../../../locales/zh-CN.json";
import { listLocales, loadLocale, translator, type Locale, type LocaleMeta } from "./i18n";
import { loadFloatingTarget, renderFloatingTarget } from "./views/FloatingTarget";
import { loadPendingDropPreviews, renderDropPreviews } from "./views/DropPreview";

const language = document.querySelector("select")!;
const refresh = document.querySelector("button")!;
const status = document.querySelector("#status")!;
let current: Locale | undefined;

function render(locale: Locale, choices: LocaleMeta[]) {
  const t = translator(locale);
  document.documentElement.lang = locale.meta.code;
  document.title = t("settings.title", { app: t("app.name") });
  document.querySelector("h1")!.textContent = t("app.name");
  document.querySelector("#tagline")!.textContent = t("app.tagline");
  document.querySelector("label")!.textContent = t("settings.language");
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
      const messages = Object.fromEntries([
        ...Object.entries(app).map(([key, value]) => [`app.${key}`, value]),
        ...Object.entries(settings).map(([key, value]) => [`settings.${key}`, value]),
      ]);
      render({ meta: _meta, messages }, [_meta]);
      status.textContent = settings.unavailable;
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
