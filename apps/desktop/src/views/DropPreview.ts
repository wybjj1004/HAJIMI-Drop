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
import { badge, banner, icon, node, pathFlow, pathLabel } from "./panel";
import {
  extractUnmatchedPattern,
  formatByteSize,
  formatLocalTimestamp,
  formatLocalizedMessage,
  statusTone,
} from "./viewFormat";

const controller = createPreviewController(undefined, renderSnapshot);
// The basket IPC reply and host event can deliver the same plan in either order.
export const receiveDropPreview = controller.receive;
let locale: Locale | undefined;
let initialized = false;
let onCreateRule: ((pattern: string) => void) | undefined;

function actionButton(
  label: string,
  action: () => void | Promise<void>,
  options: { disabled?: boolean; primary?: boolean; cls?: string } = {},
) {
  const base = options.primary ? "primary" : "secondary";
  const control = node("button", label, options.cls ? `${base} ${options.cls}` : base);
  control.type = "button";
  control.disabled = options.disabled ?? false;
  control.addEventListener("click", () => void action());
  return control;
}

function checkbox(
  id: string,
  label: string | HTMLElement,
  checked: boolean,
  disabled: boolean,
  onChange: (value: boolean) => void,
) {
  const wrapper = node("label", "", "check preview-check");
  const input = node("input");
  input.id = id;
  input.type = "checkbox";
  input.checked = checked;
  input.disabled = disabled;
  input.addEventListener("change", () => onChange(input.checked));
  wrapper.append(input, typeof label === "string" ? node("span", label) : label);
  return wrapper;
}

function detailLine(label: string, message: LocalizedMessage, activeLocale: Locale, tone?: "caution" | "error") {
  const row = node("p", "", tone ? "preview-note preview-note-warn" : "preview-note");
  if (tone) row.dataset.tone = tone;
  row.append(node("strong", `${label}: `), document.createTextNode(formatLocalizedMessage(activeLocale, message)));
  return row;
}

export function renderStep(step: DropPreviewStep, activeLocale: Locale) {
  const t = translator(activeLocale);
  const block = node("li", "", "preview-step");
  if (step.conflict) block.dataset.conflict = "true";

  const head = node("div", "", "preview-step-head");
  head.append(
    node("strong", t(step.action)),
    badge(t(`status.${step.status}`), statusTone(step.status)),
  );
  if (step.output?.kind === "local_multi") {
    head.append(badge(t("settings.preview_output_multi", { count: step.output.value.length }), "accent"));
  } else if (step.output?.kind === "batch_aggregate") {
    head.append(badge(t("settings.preview_output_batch"), "accent"));
  } else if (step.output?.kind === "remote_target") {
    // 修改点(S6-04): 为远程加密传输步骤渲染专属远程目标徽章
    head.append(badge(t("settings.preview_output_remote"), "accent"));
  } else if (step.output?.kind === "side_effect_only") {
    head.append(badge(t("settings.preview_output_side_effect"), "neutral"));
  }
  if (step.conflict) {
    head.append(badge(t("settings.preview_conflict"), "error"));
  }
  block.append(head);

  if (step.output?.kind === "local_multi") {
    const first = step.output.value[0] ?? step.to;
    block.append(pathFlow(step.from, first, t("settings.preview_no_destination")));
    if (step.output.value.length > 0) {
      const details = node("details", "", "preview-output-list");
      details.append(node("summary", t("settings.preview_output_multi_list", { count: step.output.value.length })));
      const ul = node("ul", "", "preview-output-paths");
      for (const outPath of step.output.value) {
        ul.append(node("li", outPath, "mono-text"));
      }
      details.append(ul);
      block.append(details);
    }
  } else if (step.output?.kind === "batch_aggregate") {
    block.append(pathFlow(step.from, step.output.value || step.to, t("settings.preview_no_destination")));
  } else if (step.output?.kind === "remote_target") {
    // 修改点(S6-04): 渲染脱敏后的远程 URI 目标，确保不回退为“无目标”
    block.append(pathFlow(step.from, step.output.value, t("settings.preview_no_destination")));
  } else if (step.output?.kind === "side_effect_only") {
    block.append(pathFlow(step.from, null, t("settings.preview_output_side_effect")));
  } else {
    block.append(
      pathFlow(
        step.from,
        step.to,
        t("settings.preview_no_destination"),
      ),
    );
  }

  if (step.conflict) {
    const policy = step.conflict_policy
      ? t(`conflict_policy.${step.conflict_policy}`)
      : t("settings.preview_conflict");
    const detail = `${t("settings.preview_conflict")}: ${policy}${step.within_plan ? ` · ${t("settings.preview_conflict_within_plan")}` : ""}`;
    block.append(banner("warning", detail, step.within_plan ? "caution" : "error"));
  }
  if (step.reason) {
    block.append(detailLine(t("settings.preview_reason"), step.reason, activeLocale));
  }
  for (const warning of step.warning_details) {
    block.append(detailLine(t("settings.preview_warning"), warning, activeLocale, "caution"));
  }
  return block;
}

function renderChain(
  plan: DropPreview,
  chain: DropPreviewChain,
  index: number,
  snapshot: PreviewSnapshot,
  activeLocale: Locale,
) {
  const t = translator(activeLocale);
  const host = node("section", "", "preview-chain");
  const chosen = controller.isSelected(plan.id, chain);
  const locked = snapshot.busyId === plan.id;
  host.dataset.selected = String(chosen);
  if (chain.requires_high_risk_approval) host.dataset.risk = "high";

  const sourceWrap = node("span", "", "preview-chain-source");
  sourceWrap.append(
    node("span", t("settings.preview_select_chain"), "preview-chain-action-label"),
    pathLabel(chain.source),
  );

  const chainHead = node("div", "", "preview-chain-head");
  chainHead.append(
    checkbox(
      `preview-select-${plan.id}-${index}`,
      sourceWrap,
      chosen,
      locked || !chain.steps.length,
      (value) => controller.setSelected(plan.id, chain, value),
    ),
  );
  if (chain.requires_high_risk_approval) {
    chainHead.append(badge(t("settings.preview_high_risk"), "error"));
  }

  const children: HTMLElement[] = [chainHead];

  // Per-file metadata: full path, size, and local modified time
  const metaRow = node("div", "", "preview-file-meta");
  metaRow.append(node("code", chain.source, "preview-full-path"));
  const metaBadges = node("div", "", "preview-file-meta-badges");
  if (typeof chain.source_size === "number") {
    metaBadges.append(
      badge(
        `${t("settings.preview_file_size")}: ${formatByteSize(chain.source_size)}`,
        "neutral",
        "mono-badge",
      ),
    );
  }
  if (typeof chain.source_modified_ms === "number") {
    const formattedTime = formatLocalTimestamp(chain.source_modified_ms);
    if (formattedTime) {
      metaBadges.append(
        badge(
          `${t("settings.preview_file_modified")}: ${formattedTime}`,
          "neutral",
          "mono-badge",
        ),
      );
    }
  }
  if (metaBadges.childElementCount > 0) metaRow.append(metaBadges);
  children.push(metaRow);

  if (chain.matches.length) {
    const matches = node("div", "", "preview-matches");
    for (const match of chain.matches) {
      const section = node("div", "", "preview-detail");
      const matchHead = node("div", "", "preview-match-head");
      matchHead.append(
        badge(t("settings.preview_match"), "accent"),
        node("strong", match.name),
        badge(match.rule_id, "neutral", "mono-badge"),
      );
      section.append(matchHead, detailLine(t("settings.preview_reason"), match.reason, activeLocale));
      matches.append(section);
    }
    children.push(matches);
  }

  const unmatched = chain.matches.length === 0 || chain.steps.length === 0;
  if (chain.steps.length) {
    const list = node("ol", "", "preview-steps");
    for (const step of chain.steps) list.append(renderStep(step, activeLocale));
    children.push(list);
  }

  if (unmatched) {
    const pattern = extractUnmatchedPattern(chain.source);
    const unmatchedRow = node("div", "", "preview-unmatched-row");
    if (!chain.steps.length) {
      unmatchedRow.append(node("p", t("settings.preview_no_actions"), "muted-text"));
    }
    if (onCreateRule) {
      const createBtn = actionButton(
        t("settings.preview_create_rule", { pattern }),
        async () => {
          const dialog = document.querySelector<HTMLDialogElement>("#drop-preview");
          if (dialog?.open) dialog.close();
          onCreateRule?.(pattern);
          await controller.reject(plan.id);
          if (dialog?.open) dialog.close();
        },
        { disabled: locked, cls: "preview-create-rule-btn" },
      );
      unmatchedRow.append(createBtn);
    }
    children.push(unmatchedRow);
  }

  if (chain.requires_high_risk_approval || chain.risks.length) {
    const riskBox = node("div", "", "risk-confirm-box");
    const riskHead = node("div", "", "risk-confirm-head");
    riskHead.append(
      icon("shield", "banner-icon"),
      node("strong", t("settings.preview_high_risk")),
    );
    riskBox.append(riskHead);
    for (const risk of chain.risks) {
      riskBox.append(node("p", formatLocalizedMessage(activeLocale, risk), "risk-detail"));
    }
    if (chain.requires_high_risk_approval) {
      riskBox.append(
        checkbox(
          `preview-risk-${plan.id}-${index}`,
          t("settings.preview_approve_risk"),
          controller.isRiskApproved(plan.id, chain),
          locked || !chosen,
          (value) => controller.setRiskApproved(plan.id, chain, value),
        ),
      );
    }
    children.push(riskBox);
  }

  host.replaceChildren(...children);
  host.dataset.chain = `${plan.id}:${index}`;
  return host;
}

function renderPlan(plan: DropPreview, snapshot: PreviewSnapshot, activeLocale: Locale) {
  const t = translator(activeLocale);
  const card = node("article", "", "preview-card");
  const total = plan.chains.length;
  const chosen = plan.chains.filter((chain) => controller.isSelected(plan.id, chain)).length;

  const heading = node("header", "", "preview-card-header");
  const titleGroup = node("div", "", "preview-card-title");
  titleGroup.append(
    node("h3", t("settings.preview_plan")),
    badge(
      t("settings.preview_selected_count", { selected: chosen, total }),
      chosen > 0 ? "accent" : "neutral",
      "preview-count",
    ),
  );
  const headActions = node("div", "", "preview-card-head-actions");
  headActions.append(
    actionButton(t("settings.preview_refresh"), () => controller.refresh(plan.id), {
      disabled: snapshot.busyId !== undefined,
    }),
    actionButton(t("settings.preview_close"), () => controller.reject(plan.id), {
      disabled: snapshot.busyId !== undefined,
      cls: "danger",
    }),
  );
  heading.append(titleGroup, headActions);

  card.append(heading, node("p", t("settings.preview_description"), "preview-subtitle"));
  plan.chains.forEach((chain, index) => card.append(renderChain(plan, chain, index, snapshot, activeLocale)));
  if (snapshot.error) card.append(banner("error", t(snapshot.error), "error"));

  const actions = node("div", "", "preview-actions");
  actions.append(
    actionButton(t("settings.preview_select_all"), () => controller.selectSafe(plan.id), {
      disabled: snapshot.busyId !== undefined,
    }),
    actionButton(t("settings.preview_approve"), () => controller.approve(plan.id), {
      disabled: !controller.canApprove(plan.id),
      primary: true,
    }),
  );
  card.append(actions);
  return card;
}

export function renderResult(outcome: PreviewOutcome, activeLocale: Locale, done?: () => void) {
  const t = translator(activeLocale);
  const card = node("article", "", "preview-card preview-result");
  if ("unknown" in outcome) {
    card.dataset.tone = "error";
    card.append(
      banner("warning", t("settings.preview_outcome_unknown"), "error"),
    );
    const actions = node("div", "", "preview-actions");
    actions.append(
      actionButton(t("settings.preview_check_result"), () => controller.checkResult(outcome.id), { primary: true }),
      actionButton(t("settings.preview_done"), () => controller.dismissResult(outcome.id)),
    );
    card.append(actions);
    return card;
  }

  const result: DropExecutionResult = outcome;
  const heading = node("header", "", "preview-card-header");
  heading.append(
    node(
      "h3",
      result.run_id === null
        ? t("settings.preview_result_unknown")
        : t("settings.preview_result_title", { run_id: result.run_id }),
    ),
  );
  card.append(heading);

  if (result.uncertain) {
    card.append(banner("warning", t("settings.preview_result_uncertain"), "error"));
  }
  if (result.cleanup_failures) {
    card.append(
      banner("warning", t("settings.preview_cleanup_warning", { count: result.cleanup_failures }), "caution"),
    );
  }

  for (const chain of result.chains) {
    const section = node("section", "", "preview-chain preview-result-chain");
    const chainHead = node("div", "", "preview-chain-head");
    chainHead.append(
      pathLabel(chain.source),
      badge(t(`status.${chain.status}`), statusTone(chain.status)),
    );
    section.append(chainHead);

    const stepList = node("div", "", "result-steps");
    for (const step of chain.steps) {
      const row = node("div", "", "result-step-row");
      const meta = node("div", "", "result-step-meta");
      meta.append(badge(t(`status.${step.status}`), statusTone(step.status)));
      if (step.committed) meta.append(badge(t("settings.preview_committed"), "ok"));
      if (step.message?.key && step.message.key !== `status.${step.status}`) {
        meta.append(node("span", formatLocalizedMessage(activeLocale, step.message), "result-step-msg"));
      }
      row.append(
        pathFlow(step.from, step.to, t(`status.${step.status}`)),
        meta,
      );
      stepList.append(row);
    }
    section.append(stepList);
    card.append(section);
  }

  const footer = node("div", "", "preview-actions");
  footer.append(
    actionButton(t("settings.preview_done"), done ?? (() => controller.dismissResult(result.id)), { primary: true }),
  );
  card.append(footer);
  return card;
}

function updateHeading(t: ReturnType<typeof translator>) {
  const heading = document.querySelector<HTMLElement>("#preview-heading")!;
  heading.replaceChildren(icon("preview", "dialog-head-icon"), node("span", t("settings.preview_title")));
}

function renderSnapshot(snapshot: PreviewSnapshot) {
  if (!locale) return;
  const dialog = document.querySelector<HTMLDialogElement>("#drop-preview")!;
  const list = document.querySelector<HTMLElement>("#preview-items")!;
  const status = document.querySelector<HTMLElement>("#preview-status")!;
  const t = translator(locale);
  updateHeading(t);
  status.textContent = snapshot.error
    ? t(snapshot.error)
    : snapshot.pending.length
      ? t("settings.preview_waiting_decision")
      : snapshot.outcomes.length
        ? ""
        : t("settings.preview_empty");
  // Selection changes synchronously rebuild the plan, including the focused checkbox.
  const active = document.activeElement;
  const focusedId = active instanceof HTMLInputElement && list.contains(active) ? active.id : "";
  list.replaceChildren();
  snapshot.pending.forEach((plan) => list.append(renderPlan(plan, snapshot, locale!)));
  snapshot.outcomes.forEach((outcome) => list.append(renderResult(outcome, locale!)));
  if (focusedId) document.getElementById(focusedId)?.focus({ preventScroll: true });
  if ((snapshot.pending.length || snapshot.outcomes.length) && !dialog.open) dialog.showModal();
  if (!snapshot.pending.length && !snapshot.outcomes.length && dialog.open) dialog.close();
}

export function renderDropPreviews(next: Locale, createRule?: (pattern: string) => void) {
  locale = next;
  if (createRule) onCreateRule = createRule;
  const t = translator(locale);
  updateHeading(t);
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
      else controller.snapshot().outcomes.forEach((outcome) => void controller.dismissResult(outcome.id));
    });
  }
  await controller.load();
}
