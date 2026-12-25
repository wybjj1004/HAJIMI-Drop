import { listen } from "@tauri-apps/api/event";
import { isWatchesDirty, loadWatches, renderWatches } from "./views/WatchesView";
import { loadHistory, refreshHistoryIfLoaded, renderHistory } from "./views/HistoryView";
// 修改点(S7-01 + S7-02): 引入精确去重清理器与轻量暂存篮视图
import { renderDedup } from "./views/DedupView";
import { loadBasket, renderBasket } from "./views/BasketView";
import { renderVault, vault } from "./views/VaultView";
import builtin from "../../../locales/zh-CN.json";
import { listLocales, loadLocale, type Locale, type LocaleMeta, translator } from "./i18n";
import { backupApi, integrationApi, startupApi, updaterApi } from "./api/dialogs";
import type { LocalizedMessage } from "./api";
import { operations } from "./api/operations";
import { loadFloatingTarget, refreshFloatingProfiles, renderFloatingTarget } from "./views/FloatingTarget";
import { loadPendingDropPreviews, receiveDropPreview, renderDropPreviews } from "./views/DropPreview";
import { clearRulesDraft, isRulesDirty, loadRules, openQuickRuleForPattern, renderRules } from "./views/RulesView";
import {
  applyStagedInstaller,
  buildUpdaterCardModel,
  createUpdaterUiState,
  failUpdaterLaunch,
  formatBackupRestoreMessage,
  nextRadioIndex,
  reconcileUpdaterCheck,
  reconcileUpdaterInfo,
  syncRadioCards,
  syncTooltip,
  type UpdaterUiState,
} from "./views/preferencesHelpers";
import { formatLocalizedMessage } from "./views/viewFormat";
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
const updaterVersionBadge = document.querySelector<HTMLElement>("#updater-version-badge")!;
const updaterModeBadge = document.querySelector<HTMLElement>("#updater-mode-badge")!;
const updaterSigBadge = document.querySelector<HTMLElement>("#updater-sig-badge")!;
const updaterCheckBtn = document.querySelector<HTMLButtonElement>("#updater-check-btn")!;
const updaterStatus = document.querySelector<HTMLElement>("#updater-status")!;
const updaterDetails = document.querySelector<HTMLElement>("#updater-details")!;
const updaterPortableBox = document.querySelector<HTMLElement>("#updater-portable-box")!;
const updaterPortableUrl = document.querySelector<HTMLElement>("#updater-portable-url")!;
const updaterPortableSha = document.querySelector<HTMLElement>("#updater-portable-sha")!;
const updaterInstalledBox = document.querySelector<HTMLElement>("#updater-installed-box")!;
const updaterInstallerSha = document.querySelector<HTMLElement>("#updater-installer-sha")!;
const updaterDownloadBtn = document.querySelector<HTMLButtonElement>("#updater-download-btn")!;
const updaterLaunchBtn = document.querySelector<HTMLButtonElement>("#updater-launch-btn")!;
const updaterLaunchConfirm = document.querySelector<HTMLElement>("#updater-launch-confirm")!;
const updaterLaunchConfirmBtn = document.querySelector<HTMLButtonElement>("#updater-launch-confirm-btn")!;
const updaterLaunchCancelBtn = document.querySelector<HTMLButtonElement>("#updater-launch-cancel-btn")!;
const nav = document.querySelector<HTMLElement>("#main-nav")!;
const tabs = [...document.querySelectorAll<HTMLButtonElement>(".sections button")];
const pageTitle = document.querySelector<HTMLElement>("#page-title")!;
const reviewBadge = document.querySelector<HTMLElement>("#review-badge")!;
const basketBadge = document.querySelector<HTMLElement>("#basket-badge")!;
const status = document.querySelector("#status")!;

let current: Locale | undefined;
let renderedLocale: Locale | undefined;
let activePage = "rules";
let reviewCount = 0;
let basketCount = 0;
let portableMode = false;
let updaterState: UpdaterUiState = createUpdaterUiState();
let updaterInfoRequest = 0;
let importingBackup = false;
let updaterErrorMessage: LocalizedMessage | null = null;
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

function renderUpdaterCard(locale?: Locale) {
  const active = locale ?? renderedLocale ?? current;
  if (!active) return;
  const t = translator(active);
  const model = buildUpdaterCardModel(updaterState);

  document.querySelector("#updater-heading")!.textContent = t("settings.updater_title");
  document.querySelector("#updater-title")!.textContent = t("settings.updater_card_title");
  document.querySelector("#updater-offline-note")!.textContent = t("settings.updater_offline_note");
  document.querySelector("#updater-portable-hint")!.textContent = t("settings.updater_portable_hint");
  document.querySelector("#updater-portable-url-label")!.textContent = t("settings.updater_portable_url");
  document.querySelector("#updater-portable-sha-label")!.textContent = t("settings.updater_sha256");
  document.querySelector("#updater-installer-sha-label")!.textContent = t("settings.updater_sha256");
  document.querySelector("#updater-launch-confirm-text")!.textContent = t("settings.updater_launch_confirm_prompt");

  updaterVersionBadge.textContent = model.versionLabel || "—";
  updaterModeBadge.textContent = t(model.modeKey);
  updaterSigBadge.textContent = t("settings.updater_sig_verified");
  updaterSigBadge.hidden = !model.signatureVerified;

  updaterCheckBtn.textContent = t(updaterState.checking ? "settings.updater_checking" : "settings.updater_check");
  updaterCheckBtn.disabled = !model.canCheck;

  updaterStatus.textContent = updaterErrorMessage
    ? formatLocalizedMessage(active, updaterErrorMessage)
    : t(model.statusKey, model.statusParams);

  const showInstalled = !model.showPortableManual && (model.canDownload || model.canLaunch);
  updaterDetails.hidden = !model.showPortableManual && !showInstalled;

  updaterPortableBox.hidden = !model.showPortableManual;
  updaterPortableUrl.textContent = model.portableUrl ?? "";
  updaterPortableSha.textContent = model.portableSha256 ?? "";

  updaterInstalledBox.hidden = !showInstalled;
  updaterInstallerSha.textContent = model.installerSha256 ?? "";

  updaterDownloadBtn.textContent = t(
    updaterState.downloading ? "settings.updater_downloading" : "settings.updater_download",
  );
  updaterDownloadBtn.hidden = !model.canDownload && !updaterState.downloading;
  updaterDownloadBtn.disabled = !model.canDownload;

  updaterLaunchBtn.textContent = t("settings.updater_launch");
  updaterLaunchBtn.hidden = !model.canLaunch || updaterState.confirmLaunch;
  updaterLaunchBtn.disabled = !model.canLaunch;

  updaterLaunchConfirm.hidden = !model.canLaunch || !updaterState.confirmLaunch;
  updaterLaunchConfirmBtn.textContent = t("settings.updater_launch_confirm");
  updaterLaunchConfirmBtn.disabled = updaterState.launching;
  updaterLaunchCancelBtn.textContent = t("rules.cancel");
  updaterLaunchCancelBtn.disabled = updaterState.launching;
}

async function loadUpdaterInfo() {
  // Strictly offline local metadata read; never contacts the network.
  const request = ++updaterInfoRequest;
  try {
    const info = await updaterApi.info();
    if (request === updaterInfoRequest) updaterState = reconcileUpdaterInfo(updaterState, info);
  } catch {
    // Keep UI functional even if updater metadata command is unavailable.
  }
  renderUpdaterCard();
}

function captureUpdaterError(error: unknown, fallbackKey: string) {
  if (typeof error === "object" && error && "key" in error) {
    const msg = error as LocalizedMessage;
    updaterErrorMessage = msg;
    updaterState = { ...updaterState, errorKey: msg.key };
    return;
  }
  const key = typeof error === "string" && error.length > 0 ? error : fallbackKey;
  updaterErrorMessage = null;
  updaterState = { ...updaterState, errorKey: key };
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

function renderBasketBadge(locale?: Locale) {
  if (basketCount <= 0) {
    basketBadge.hidden = true;
    basketBadge.textContent = "";
    basketBadge.removeAttribute("aria-label");
    return;
  }
  const label = basketCount > 99 ? "99+" : String(basketCount);
  basketBadge.textContent = label;
  basketBadge.hidden = false;
  if (locale) {
    basketBadge.setAttribute("aria-label", translator(locale)("nav.basket_count", { count: label }));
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
  if ((page === "watches" && !isWatchesDirty()) || page === "review") loadWatches(page);
  if (page === "basket") void loadBasket();
  if (page === "history") loadHistory(run);
  if (page === "preferences") {
    void vault.refresh();
    void refreshFloatingProfiles();
    void loadIntegrationSettings();
    void loadUpdaterInfo();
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
  importingBackup = true;
  try {
    const summary = await backupApi.importAll();
    if (!summary) return;
    clearRulesDraft();
    await update(summary.language ?? undefined);
    await Promise.all([
      loadStartupSettings(),
      loadIntegrationSettings(),
      loadFloatingTarget(),
      loadRules({ discardDraft: true }),
      loadWatches("watches"),
      loadWatches("review"),
      loadHistory(),
      loadPendingDropPreviews(),
      refreshReviewBadge(),
    ]);
    const locale = renderedLocale ?? current;
    if (locale) {
      integrationStatus.textContent = formatBackupRestoreMessage(summary, translator(locale));
    }
  } catch (error) {
    showIntegrationError(error, "backup.restore_failed");
  } finally {
    importingBackup = false;
    backupExportBtn.disabled = false;
    backupImportBtn.disabled = false;
  }
});

updaterCheckBtn.addEventListener("click", async () => {
  ++updaterInfoRequest;
  updaterErrorMessage = null;
  updaterState = {
    ...updaterState,
    checking: true,
    confirmLaunch: false,
    errorKey: null,
  };
  renderUpdaterCard();
  try {
    const result = await updaterApi.check();
    updaterState = reconcileUpdaterCheck(updaterState, result);
  } catch (error) {
    updaterState = { ...updaterState, checking: false };
    captureUpdaterError(error, "updater.network_error");
  }
  renderUpdaterCard();
});

updaterDownloadBtn.addEventListener("click", async () => {
  if (!updaterState.checkResult?.manifest) return;
  ++updaterInfoRequest;
  updaterErrorMessage = null;
  updaterState = {
    ...updaterState,
    downloading: true,
    confirmLaunch: false,
    errorKey: null,
  };
  renderUpdaterCard();
  try {
    const verified = await updaterApi.download();
    updaterState = applyStagedInstaller({ ...updaterState, downloading: false }, verified);
  } catch (error) {
    updaterState = { ...updaterState, downloading: false };
    captureUpdaterError(error, "updater.network_error");
  }
  renderUpdaterCard();
});

updaterLaunchBtn.addEventListener("click", () => {
  if (!updaterState.staged) return;
  updaterState = { ...updaterState, confirmLaunch: true };
  renderUpdaterCard();
});

updaterLaunchCancelBtn.addEventListener("click", () => {
  updaterState = { ...updaterState, confirmLaunch: false };
  renderUpdaterCard();
});

updaterLaunchConfirmBtn.addEventListener("click", async () => {
  const staged = updaterState.staged;
  if (!staged) return;
  ++updaterInfoRequest;
  updaterErrorMessage = null;
  updaterState = { ...updaterState, launching: true, errorKey: null };
  renderUpdaterCard();
  try {
    await updaterApi.launch(staged.sha256);
    updaterState = {
      ...updaterState,
      launching: false,
      staged: null,
      confirmLaunch: false,
      errorKey: "settings.updater_launched",
    };
  } catch (error) {
    updaterState = failUpdaterLaunch(updaterState);
    captureUpdaterError(error, "updater.launch_failed");
    await loadUpdaterInfo();
  }
  renderUpdaterCard();
});

async function subscribeHostStateSync() {
  try {
    await listen<{ kind?: string }>("host-state-changed", ({ payload }) => {
      const kind = payload?.kind;
      if (kind === "profiles") {
        if (!isRulesDirty()) void loadRules();
        void refreshFloatingProfiles();
        if (activePage === "watches" && !isWatchesDirty()) void loadWatches("watches");
      } else if (kind === "watches") {
        if (activePage === "watches" && !isWatchesDirty()) void loadWatches("watches");
      } else if (kind === "reviews") {
        void refreshReviewBadge();
        if (activePage === "review") void loadWatches("review");
      } else if (kind === "basket") {
        // 修改点(S7-02): 悬浮框拖入或暂存篮变更时实时刷新计数徽章与列表
        void loadBasket();
      } else if (kind === "history") {
        // 修改点(Step 5): 后台执行/未匹配/忽略记录写入后，若停留在历史页则自动刷新。
        if (activePage === "history") void refreshHistoryIfLoaded();
      } else if (kind === "floating") {
        // 修改点(Step 1): 悬浮框现场 Ctrl+滚轮缩放落盘后同步刷新设置页尺寸滑块。
        void loadFloatingTarget();
      } else if (kind === "backup") {
        if (importingBackup) return;
        if (!isRulesDirty()) void loadRules();
        void loadStartupSettings();
        void loadIntegrationSettings();
        void loadFloatingTarget();
        if ((activePage === "watches" && !isWatchesDirty()) || activePage === "review") void loadWatches(activePage);
        void refreshReviewBadge();
      }
    });
  } catch {
    // Event subscription may be unavailable in non-Tauri preview harnesses.
  }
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
  renderBasketBadge(locale);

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
  renderVault(t);
  renderUpdaterCard(locale);

  renderWatches(
    locale,
    (run) => show("history", run),
    (count) => {
      reviewCount = count;
      renderReviewBadge(renderedLocale);
    },
  );
  renderHistory(locale);
  renderDedup(locale, (run) => show("history", run));
  renderBasket(
    locale,
    (count) => {
      basketCount = count;
      renderBasketBadge(renderedLocale);
    },
    receiveDropPreview,
  );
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
void loadBasket();
void loadUpdaterInfo();
void subscribeHostStateSync();
