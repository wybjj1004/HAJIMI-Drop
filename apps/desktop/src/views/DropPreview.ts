import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { Locale } from "../i18n/index";
import { translator } from "../i18n/index";

type DropPreviewStep = { from: string; to: string | null; status: string; conflict: boolean; warnings: string[] };
type DropPreviewChain = {
  chain_index: number;
  source: string;
  selected_by_default: boolean;
  requires_high_risk_approval: boolean;
  risks: string[];
  steps: DropPreviewStep[];
};
type DropPreview = { id: string; chains: DropPreviewChain[] };

const pending = new Map<string, DropPreview>();
let locale: Locale | undefined;

function text(tag: string, value: string, className?: string): HTMLElement {
  const element = document.createElement(tag);
  element.textContent = value;
  if (className) element.className = className;
  return element;
}

export function renderDropPreviews(next: Locale) {
  locale = next;
  const section = document.querySelector<HTMLElement>("#drop-preview")!;
  const list = document.querySelector<HTMLElement>("#preview-items")!;
  const message = document.querySelector<HTMLElement>("#preview-status")!;
  list.replaceChildren();
  if (pending.size === 0) { section.hidden = true; return; }
  const t = translator(locale);
  section.hidden = false;
  document.querySelector("#preview-heading")!.textContent = t("settings.preview_title");
  for (const plan of pending.values()) {
    const card = text("article", "", "preview-card");
    card.append(text("h3", t("settings.preview_plan")));
    for (const chain of plan.chains) {
      const chainCard = text("section", "", "preview-chain");
      chainCard.append(text("strong", chain.source));
      if (!chain.steps.length) chainCard.append(text("p", t("settings.preview_no_actions")));
      for (const step of chain.steps) {
        const target = step.to ?? t(`status.${step.status}`);
        const line = `${step.from} → ${target}${step.conflict ? ` · ${t("planner.review_required")}` : ""}`;
        chainCard.append(text("p", line, step.conflict ? "risk" : undefined));
        for (const warning of step.warnings) chainCard.append(text("p", t(warning), "risk"));
      }
      for (const risk of chain.risks) chainCard.append(text("p", t(risk), "risk"));
      if (chain.requires_high_risk_approval) {
        chainCard.append(text("p", t("settings.preview_high_risk"), "risk"));
      }
      card.append(chainCard);
    }
    list.append(card);
  }
  message.textContent = t("settings.preview_waiting");
}

export async function loadPendingDropPreviews() {
  // Subscribe before querying. The event gives immediate delivery; the query recovers previews
  // emitted before this WebView existed. Keying by ID collapses duplicate delivery.
  await listen<DropPreview>("drop-preview", ({ payload }) => {
    pending.set(payload.id, payload);
    if (locale) renderDropPreviews(locale);
  });
  try {
    const plans = await invoke<DropPreview[]>("get_pending_drop_previews");
    for (const plan of plans) pending.set(plan.id, plan);
  } catch {
    // Keep the event listener live; reopening settings queries the pending queue again.
  }
  if (locale) renderDropPreviews(locale);
}
