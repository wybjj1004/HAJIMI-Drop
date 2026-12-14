import type { Locale } from "../i18n/index";
import { translator } from "../i18n/index";
import {
  createPreviewController,
  type DropExecutionResult,
  type DropPreview,
  type DropPreviewChain,
  type DropPreviewStep,
  type LocalizedMessage,
  type PreviewOutcome,
  type PreviewSnapshot,
} from "../api";

const controller = createPreviewController(undefined, renderSnapshot);
let locale: Locale | undefined;
let initialized = false;

function text(tag: string, value: string, className?: string): HTMLElement {
  const element = document.createElement(tag);
  element.textContent = value;
  if (className) element.className = className;
  return element;
}

function translatedMessage(message: LocalizedMessage, t: ReturnType<typeof translator>) {
  return t(message.key, message.params);
}

function button(label: string, action: () => void | Promise<void>, disabled = false) {
  const control = document.createElement("button");
  control.type = "button";
  control.textContent = label;
  control.disabled = disabled;
  control.addEventListener("click", () => void action());
  return control;
}

function checkbox(label: string, checked: boolean, disabled: boolean, onChange: (value: boolean) => void) {
  const wrapper = document.createElement("label");
  wrapper.className = "check preview-check";
  const input = document.createElement("input");
  input.type = "checkbox";
  input.checked = checked;
  input.disabled = disabled;
  input.addEventListener("change", () => onChange(input.checked));
  wrapper.append(input, text("span", label));
  return wrapper;
}

function appendMessage(parent: HTMLElement, label: string, message: LocalizedMessage, t: ReturnType<typeof translator>) {
  const row = document.createElement("p");
  row.append(text("strong", `${label}: `), document.createTextNode(translatedMessage(message, t)));
  parent.append(row);
}

export function renderStep(step: DropPreviewStep, t: ReturnType<typeof translator>) {
  const block = text("li", "", step.conflict ? "preview-step risk" : "preview-step");
  block.append(text("strong", t(step.action)), text("span", ` · ${t(`status.${step.status}`)}`));
  block.append(text("p", step.to
    ? `${step.from} → ${t("settings.preview_destination")}: ${step.to}`
    : `${step.from} → ${t("settings.preview_no_destination")}`));
  if (step.conflict) {
    const conflict = step.conflict_policy ? t(`conflict_policy.${step.conflict_policy}`) : t("settings.preview_conflict");
    block.append(text("p", `${t("settings.preview_conflict")}: ${conflict}${step.within_plan ? ` · ${t("settings.preview_conflict_within_plan")}` : ""}`, "risk"));
  }
  if (step.reason) appendMessage(block, t("settings.preview_reason"), step.reason, t);
  step.warning_details.forEach((warning) => appendMessage(block, t("settings.preview_warning"), warning, t));
  return block;
}

function renderChain(
  plan: DropPreview,
  chain: DropPreviewChain,
  index: number,
  snapshot: PreviewSnapshot,
  t: ReturnType<typeof translator>,
) {
  const host = document.createElement("section");
  host.className = "preview-chain";
  const chosen = controller.isSelected(plan.id, chain);
  const locked = snapshot.busyId === plan.id;
  const list = document.createElement("ol");
  for (const step of chain.steps) list.append(renderStep(step, t));
  host.replaceChildren(
    checkbox(`${t("settings.preview_select_chain")} · ${chain.source}`, chosen, locked || !chain.steps.length,
      (value) => controller.setSelected(plan.id, chain, value)),
    ...chain.matches.map((match) => {
      const section = document.createElement("div");
      section.className = "preview-detail";
      section.append(text("strong", `${t("settings.preview_match")}: ${match.name} (${match.rule_id})`));
      appendMessage(section, t("settings.preview_reason"), match.reason, t);
      return section;
    }),
    ...(chain.steps.length ? [list] : [text("p", t("settings.preview_no_actions"))]),
    ...chain.risks.map((risk) => text("p", translatedMessage(risk, t), "risk")),
    ...(chain.requires_high_risk_approval ? [
      text("p", t("settings.preview_high_risk"), "risk"),
      checkbox(t("settings.preview_approve_risk"), controller.isRiskApproved(plan.id, chain), locked || !chosen,
        (value) => controller.setRiskApproved(plan.id, chain, value)),
    ] : []),
  );
  const key = `${plan.id}:${index}`;
  host.dataset.chain = key;
  return host;
}

function renderPlan(plan: DropPreview, snapshot: PreviewSnapshot, t: ReturnType<typeof translator>) {
  const card = text("article", "", "preview-card");
  const heading = document.createElement("header");
  heading.append(text("h3", t("settings.preview_plan")));
  heading.append(button(t("settings.preview_refresh"), () => controller.refresh(plan.id), snapshot.busyId !== undefined));
  heading.append(button(t("settings.preview_close"), () => controller.reject(plan.id), snapshot.busyId !== undefined));
  card.append(heading, text("p", t("settings.preview_description")));
  const total = plan.chains.length;
  const chosen = plan.chains.filter((chain) => controller.isSelected(plan.id, chain)).length;
  card.append(text("p", t("settings.preview_selected_count", { selected: chosen, total }), "preview-count"));
  plan.chains.forEach((chain, index) => card.append(renderChain(plan, chain, index, snapshot, t)));
  if (snapshot.error) card.append(text("p", t(snapshot.error), "risk"));
  const actions = text("div", "", "preview-actions");
  actions.append(button(t("settings.preview_select_all"), () => controller.selectSafe(plan.id), snapshot.busyId !== undefined));
  actions.append(button(t("settings.preview_approve"), () => controller.approve(plan.id), snapshot.busyId !== undefined));
  card.append(actions);
  return card;
}

export function renderResult(outcome: PreviewOutcome, t: ReturnType<typeof translator>, done?: () => void) {
  const card = text("article", "", "preview-card preview-result");
  if ("unknown" in outcome) {
    card.append(text("h3", t("settings.preview_outcome_unknown"), "risk"));
    const actions = text("div", "", "preview-actions");
    actions.append(button(t("settings.preview_check_result"), () => controller.checkResult(outcome.id)));
    actions.append(button(t("settings.preview_done"), () => controller.dismissResult(outcome.id)));
    card.append(actions);
    return card;
  }
  const result: DropExecutionResult = outcome;
  card.append(text("h3", result.run_id === null
    ? t("settings.preview_result_unknown")
    : t("settings.preview_result_title", { run_id: result.run_id })));
  if (result.uncertain) card.append(text("p", t("settings.preview_result_uncertain"), "risk"));
  if (result.cleanup_failures) card.append(text("p", t("settings.preview_cleanup_warning", { count: result.cleanup_failures }), "risk"));
  for (const chain of result.chains) {
    const section = text("section", "", "preview-chain");
    section.append(text("strong", `${chain.source} · ${t(`status.${chain.status}`)}`));
    for (const step of chain.steps) {
      const line = text("p", `${step.from} → ${step.to ?? t(`status.${step.status}`)} · ${t(`status.${step.status}`)}`,
        ["stale", "conflict", "failed", "uncertain"].includes(step.status) ? "risk" : undefined);
      if (step.message?.key && step.message.key !== `status.${step.status}`) {
        line.append(text("span", ` · ${translatedMessage(step.message, t)}`));
      }
      if (step.committed) line.append(text("span", ` · ${t("settings.preview_committed")}`));
      section.append(line);
    }
    card.append(section);
  }
  card.append(button(t("settings.preview_done"), done ?? (() => controller.dismissResult(result.id))));
  return card;
}

function renderSnapshot(snapshot: PreviewSnapshot) {
  if (!locale) return;
  const dialog = document.querySelector<HTMLDialogElement>("#drop-preview")!;
  const list = document.querySelector<HTMLElement>("#preview-items")!;
  const status = document.querySelector<HTMLElement>("#preview-status")!;
  const t = translator(locale);
  document.querySelector("#preview-heading")!.textContent = t("settings.preview_title");
  status.textContent = snapshot.error
    ? t(snapshot.error)
    : snapshot.pending.length
      ? t("settings.preview_waiting_decision")
      : snapshot.outcomes.length
        ? ""
        : t("settings.preview_empty");
  list.replaceChildren();
  snapshot.pending.forEach((plan) => list.append(renderPlan(plan, snapshot, t)));
  snapshot.outcomes.forEach((outcome) => list.append(renderResult(outcome, t)));
  if ((snapshot.pending.length || snapshot.outcomes.length) && !dialog.open) dialog.showModal();
  if (!snapshot.pending.length && !snapshot.outcomes.length && dialog.open) dialog.close();
}

export function renderDropPreviews(next: Locale) {
  locale = next;
  const t = translator(locale);
  document.querySelector("#preview-heading")!.textContent = t("settings.preview_title");
  document.querySelector("#preview-status")!.textContent = t("settings.preview_waiting_decision");
  document.querySelector<HTMLDialogElement>("#drop-preview")!.setAttribute("aria-label", t("settings.preview_title"));
  renderSnapshot(controller.snapshot());
}

export async function loadPendingDropPreviews() {
  if (!initialized) {
    initialized = true;
    document.querySelector<HTMLDialogElement>("#drop-preview")!.addEventListener("cancel", (event) => {
      event.preventDefault();
      if (controller.snapshot().pending.length) void controller.rejectAll();
      else controller.snapshot().outcomes.forEach((outcome) => controller.dismissResult(outcome.id));
    });
  }
  await controller.load();
}
