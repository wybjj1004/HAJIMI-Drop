// 修改点(S7-02): 轻量暂存篮视图（严格 CSP 纯 DOM 构造，跨目录攒批并一键生成统一预览）
import type { LocalizedMessage } from "../api";
import { basketApi, type BasketSnapshot } from "../api/basket";
import { pickFolder } from "../api/dialogs";
import { type Locale, translator } from "../i18n";
import { badge, banner, button, group, node, pathLabel } from "./panel";
import { formatByteSize, formatLocalizedMessage } from "./viewFormat";

let activeLocale: Locale | undefined;
let onCountChange: ((count: number) => void) | undefined;
let onPreviewCreated: (() => void) | undefined;
let snapshot: BasketSnapshot = { collecting: false, items: [], max_items: 500 };
let busy = false;
let flushing = false;
let notice: { tone: "accent" | "caution" | "error"; text: string } | null = null;
let loadSeq = 0;

function formatError(error: unknown, fallbackKey: string): string {
  if (!activeLocale) return fallbackKey;
  if (error && typeof error === "object" && "key" in error) {
    return formatLocalizedMessage(activeLocale, error as LocalizedMessage);
  }
  return translator(activeLocale)(fallbackKey);
}

function applySnapshot(next: BasketSnapshot) {
  snapshot = next;
  onCountChange?.(next.items.length);
  render();
}

export async function loadBasket() {
  const seq = ++loadSeq;
  try {
    const next = await basketApi.get();
    if (seq !== loadSeq) return;
    applySnapshot(next);
  } catch (error) {
    if (seq !== loadSeq) return;
    notice = { tone: "error", text: formatError(error, "basket.load_failed") };
    render();
  }
}

async function runMutation(task: () => Promise<BasketSnapshot>) {
  if (busy || flushing) return;
  busy = true;
  notice = null;
  render();
  try {
    const next = await task();
    applySnapshot(next);
  } catch (error) {
    notice = { tone: "error", text: formatError(error, "basket.load_failed") };
  } finally {
    busy = false;
    render();
  }
}

async function addFolder() {
  if (busy || flushing) return;
  try {
    const picked = await pickFolder();
    if (!picked) return;
    await runMutation(() => basketApi.addPaths([picked]));
  } catch (error) {
    notice = { tone: "error", text: formatError(error, "settings.dialog_unavailable") };
    render();
  }
}

async function flushToPreview() {
  if (busy || flushing || !activeLocale) return;
  const t = translator(activeLocale);
  if (snapshot.items.length === 0) {
    notice = { tone: "caution", text: t("basket.empty") };
    render();
    return;
  }
  flushing = true;
  notice = null;
  render();
  try {
    await basketApi.flushToPreview();
    snapshot = { ...snapshot, items: [] };
    onCountChange?.(0);
    notice = { tone: "accent", text: t("basket.flushed") };
    onPreviewCreated?.();
  } catch (error) {
    notice = { tone: "error", text: formatError(error, "drop.planning_failed") };
  } finally {
    flushing = false;
    render();
  }
}

function render() {
  const host = document.getElementById("basket");
  if (!host || !activeLocale) return;
  const t = translator(activeLocale);
  host.replaceChildren();

  host.append(node("p", t("basket.subtitle"), "field-hint"));

  const controls = node("div", "", "op-card");
  const toggleLabel = node("label", "", "check-inline");
  const toggle = document.createElement("input");
  toggle.type = "checkbox";
  toggle.checked = snapshot.collecting;
  toggle.disabled = busy || flushing;
  toggle.onchange = () => {
    const next = toggle.checked;
    void runMutation(() => basketApi.setCollecting(next));
  };
  toggleLabel.append(toggle, node("span", t("basket.collecting_toggle")));

  const addBtn = button(t("basket.add_folder"), () => void addFolder(), false);
  addBtn.disabled = busy || flushing;
  const clearBtn = button(t("basket.clear"), () => void runMutation(() => basketApi.clear()), false);
  clearBtn.disabled = busy || flushing || snapshot.items.length === 0;
  const flushBtn = button(
    t(flushing ? "basket.flushing" : "basket.flush_preview"),
    () => void flushToPreview(),
    true,
  );
  flushBtn.disabled = busy || flushing || snapshot.items.length === 0;

  controls.append(
    group(
      toggleLabel,
      badge(t("basket.count_badge", { count: snapshot.items.length, max: snapshot.max_items }), snapshot.items.length > 0 ? "accent" : "neutral"),
    ),
    node("p", t(snapshot.collecting ? "basket.collecting_on" : "basket.collecting_off"), "field-hint"),
    group(addBtn, clearBtn, flushBtn),
  );
  host.append(controls);

  if (notice) {
    const glyph = notice.tone === "error" ? "error" : notice.tone === "caution" ? "warning" : "ok";
    host.append(banner(glyph, notice.text, notice.tone));
  }

  if (snapshot.items.length === 0) {
    host.append(node("p", t("basket.empty_state"), "empty-state"));
    return;
  }

  const card = node("div", "", "op-card");
  const list = node("div", "", "op-list");
  for (const item of snapshot.items) {
    const rowEl = node("div", "", "op-row");
    const metaBadge = item.is_dir
      ? badge(t("basket.dir_badge"), "neutral")
      : badge(formatByteSize(item.size), "neutral");
    const removeBtn = button(t("basket.remove"), () => void runMutation(() => basketApi.removePath(item.path)));
    removeBtn.disabled = busy || flushing;
    rowEl.append(metaBadge, pathLabel(item.path), removeBtn);
    list.append(rowEl);
  }
  card.append(list);
  host.append(card);
}

export function renderBasket(
  locale: Locale,
  countHandler?: (count: number) => void,
  previewHandler?: () => void,
) {
  activeLocale = locale;
  if (countHandler) onCountChange = countHandler;
  if (previewHandler) onPreviewCreated = previewHandler;
  render();
}
