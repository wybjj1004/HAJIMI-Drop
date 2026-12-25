// 修改点(S7-02): 轻量暂存篮视图（严格 CSP 纯 DOM 构造，跨目录攒批并一键生成统一预览）
import type { DropPreview, LocalizedMessage } from "../api";
import { basketApi, createBasketSync, type BasketSnapshot } from "../api/basket";
import { pickFolder } from "../api/dialogs";
import { type Locale, translator } from "../i18n";
import { badge, banner, button, group, node, pathLabel } from "./panel";
import { formatByteSize, formatLocalizedMessage } from "./viewFormat";

let snapshot: BasketSnapshot = { collecting: false, items: [], max_items: 500, last_add: null };
let view: ReturnType<typeof createView> | undefined;
let onCountChange: ((count: number) => void) | undefined;
let onPreviewCreated: ((preview: DropPreview) => void) | undefined;
let busy: "pick" | "flush" | "change" | undefined;
let errorMessage: LocalizedMessage | undefined;

function message(error: unknown, fallback: string): LocalizedMessage {
  // The native folder picker rejects with a locale key, not a LocalizedMessage.
  if (typeof error === "string" && view && Object.hasOwn(view.locale.messages, error)) {
    return { key: error, params: {} };
  }
  return error && typeof error === "object" && "key" in error
    ? error as LocalizedMessage
    : { key: fallback, params: {} };
}

const sync = createBasketSync(
  basketApi.get,
  (next) => {
    snapshot = next;
    errorMessage = undefined;
    onCountChange?.(next.items.length);
    if (!busy) render();
  },
  (error) => {
    errorMessage = message(error, "basket.load_failed");
    if (!busy) render();
  },
);

export const loadBasket = sync.load;

async function runMutation(
  kind: NonNullable<typeof busy>,
  task: () => Promise<BasketSnapshot | null>,
) {
  if (busy || !view) return;
  const previous = document.activeElement;
  busy = kind;
  errorMessage = undefined;
  updateControls();
  try {
    await sync.mutate(task);
  } catch (error) {
    const fallback = kind === "flush" ? "drop.planning_failed"
      : kind === "pick" ? "settings.dialog_unavailable" : "basket.load_failed";
    errorMessage = message(error, fallback);
  } finally {
    busy = undefined;
    render(previous);
  }
}

async function addFolder() {
  const picked = await pickFolder();
  return picked ? basketApi.addPaths([picked]) : null;
}

async function flushToPreview() {
  const preview = await basketApi.flushToPreview();
  onPreviewCreated?.(preview);
  return { ...snapshot, items: [], last_add: null };
}

function createView(host: HTMLElement, locale: Locale) {
  const t = translator(locale);
  const controls = node("div", "", "fluent-card");
  const toggleLabel = node("label", "", "check");
  const toggle = node("input");
  toggle.type = "checkbox";
  toggle.onchange = () => void runMutation("change", () => basketApi.setCollecting(toggle.checked));
  toggleLabel.append(toggle, node("span", t("basket.collecting_toggle")));
  const counter = badge("");
  const hint = node("p", "", "field-hint");
  const add = button(t("basket.add_folder"), () => void runMutation("pick", addFolder));
  const clear = button(t("basket.clear"), () => void runMutation("change", basketApi.clear));
  const flush = button(t("basket.flush_preview"), () => void runMutation("flush", flushToPreview), true);
  controls.append(group(toggleLabel, counter), hint, group(add, clear, flush));
  const notice = node("div");
  const status = node("p", "", "basket-status");
  status.setAttribute("role", "status");
  const list = node("div", "", "op-list");
  host.replaceChildren(controls, notice, status, list);
  return { host, locale, t, toggle, counter, hint, add, clear, flush, notice, status, list };
}

function updateControls() {
  if (!view) return;
  const { t, host, toggle, add, clear, flush, list, notice } = view;
  host.setAttribute("aria-busy", String(!!busy));
  toggle.disabled = add.disabled = !!busy;
  clear.disabled = flush.disabled = !!busy || !snapshot.items.length;
  add.textContent = t(busy === "pick" ? "basket.picking" : "basket.add_folder");
  flush.textContent = t(busy === "flush" ? "basket.flushing" : "basket.flush_preview");
  for (const control of list.querySelectorAll("button")) control.disabled = !!busy;
  notice.replaceChildren();
  if (errorMessage) {
    const text = formatLocalizedMessage(view.locale, errorMessage);
    const alert = banner("error", errorMessage.key === "drop.planning_failed"
      ? t("basket.preview_retry", { reason: text }) : text, "error");
    alert.setAttribute("role", "alert");
    notice.append(alert);
  }
}

function render(previous = document.activeElement) {
  if (!view) return;
  const { t, host, toggle, counter, hint, add, status, list } = view;
  const { items, collecting, max_items, last_add } = snapshot;
  const rowIndex = previous instanceof HTMLElement && list.contains(previous)
    ? Number(previous.dataset.index) : -1;
  toggle.checked = collecting;
  counter.textContent = t("basket.count_badge", { count: items.length, max: max_items });
  counter.dataset.tone = items.length ? "accent" : "neutral";
  hint.textContent = t(collecting ? "basket.collecting_on" : "basket.collecting_off");

  const feedback: string[] = [];
  if (last_add) {
    feedback.push(t("basket.last_add", last_add));
    if (last_add.skipped) feedback.push(t("basket.skipped_hint"));
    if (last_add.truncated) feedback.push(t("basket.full", { max: max_items }));
  }
  status.textContent = feedback.join(" ");
  list.replaceChildren();
  if (!items.length) {
    list.append(node("p", t(collecting ? "basket.empty_collecting" : "basket.empty_state"), "muted-text"));
  } else {
    list.append(node("p", t("basket.subtitle"), "field-hint"));
  }
  const removeButtons = items.map((item, index) => {
    const row = node("div", "", "op-row");
    const meta = badge(item.is_dir ? t("basket.dir_badge") : formatByteSize(item.size));
    const remove = button(t("basket.remove"), () =>
      void runMutation("change", () => basketApi.removePath(item.path)));
    remove.dataset.index = String(index);
    remove.setAttribute("aria-label", t("basket.remove_path", { path: item.path }));
    row.append(pathLabel(item.path), meta, remove);
    list.append(row);
    return remove;
  });
  updateControls();

  // Restore only the interrupted basket interaction, never a different page or dialog.
  if (rowIndex < 0 && !host.contains(previous)) return;
  const target = rowIndex >= 0 ? removeButtons[Math.min(rowIndex, items.length - 1)]
    : previous instanceof HTMLButtonElement && previous.disabled ? add : previous;
  const restore = () => {
    if (!host.hidden && document.activeElement === document.body) {
      (target instanceof HTMLElement ? target : add).focus();
    }
  };
  const dialog = document.querySelector<HTMLDialogElement>("#drop-preview");
  if (dialog?.open) dialog.addEventListener("close", restore, { once: true });
  else restore();
}

export function renderBasket(
  locale: Locale,
  countHandler?: (count: number) => void,
  previewHandler?: (preview: DropPreview) => void,
) {
  if (countHandler) onCountChange = countHandler;
  if (previewHandler) onPreviewCreated = previewHandler;
  const host = document.getElementById("basket");
  if (!host) return;
  view = createView(host, locale);
  onCountChange?.(snapshot.items.length);
  render();
}
