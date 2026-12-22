import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export {
  backupApi,
  integrationApi,
  pickExecutableFile,
  pickFolder,
  pickImageFile,
  secretRefApi,
  startupApi,
  updaterApi,
  type BackupExportSummary,
  type BackupRestoreSummary,
  type IntegrationSettings,
  type StagedInstallerSummary,
  type StartupSettings,
  type UpdateCheckResult,
  type UpdateManifest,
  type UpdateMode,
  type UpdaterInfo,
  type VerifiedInstaller,
} from "./dialogs.ts";

export type LocalizedMessage = { key: string; params: Record<string, unknown> };
export type PlanOutput =
  | { kind: "local_file"; value: string }
  | { kind: "local_multi"; value: string[] }
  | { kind: "batch_aggregate"; value: string }
  | { kind: "side_effect_only" }
  | { kind: "remote_target"; value: string };
export type DropPreviewStep = {
  rule_id: string;
  action: string;
  from: string;
  to: string | null;
  output?: PlanOutput;
  status: string;
  conflict: boolean;
  conflict_policy: string | null;
  within_plan: boolean;
  reason: LocalizedMessage | null;
  warning_details: LocalizedMessage[];
};
export type DropPreviewChain = {
  chain_index: number;
  source: string;
  source_size?: number | null;
  source_modified_ms?: number | null;
  selected_by_default: boolean;
  requires_high_risk_approval: boolean;
  risks: LocalizedMessage[];
  matches: { rule_id: string; name: string; reason: LocalizedMessage }[];
  steps: DropPreviewStep[];
};
export type DropPreview = { id: string; chains: DropPreviewChain[] };
export type DropExecutionStep = {
  from: string;
  to: string | null;
  status: string;
  message: LocalizedMessage;
  committed: boolean;
};
export type DropExecutionChain = {
  chain_index: number;
  source: string;
  selected: boolean;
  status: string;
  steps: DropExecutionStep[];
};
export type DropExecutionResult = {
  id: string;
  run_id: number | null;
  uncertain: boolean;
  cleanup_failures: number;
  chains: DropExecutionChain[];
};
export type PreviewOutcome = DropExecutionResult | { id: string; unknown: true };

export const dropPreviewApi = {
  async subscribe(receive: (plan: DropPreview) => void) {
    await listen<DropPreview>("drop-preview", ({ payload }) => receive(payload));
  },
  list: () => invoke<DropPreview[]>("get_pending_drop_previews"),
  refresh: (id: string) => invoke<DropPreview>("refresh_drop_preview", { id }),
  approve: (id: string, selectedIds: number[], approvedHighRiskIds: number[]) =>
    invoke<DropExecutionResult>("approve_drop_preview", { id, selectedIds, approvedHighRiskIds }),
  reject: (id: string) => invoke<void>("reject_drop_preview", { id }),
  result: (id: string) => invoke<DropExecutionResult | null>("get_drop_execution_result", { id }),
  recent: () => invoke<DropExecutionResult[]>("get_recent_drop_execution_results"),
  dismissResult: (id: string) => invoke<void>("dismiss_drop_execution_result", { id }),
};

export function canApprovePlan(
  plan: DropPreview,
  selectedIds: ReadonlySet<number>,
  approvedHighRiskIds: ReadonlySet<number>,
): boolean {
  const chosenChains = plan.chains.filter(
    (chain) => chain.steps.length > 0 && selectedIds.has(chain.chain_index),
  );
  if (chosenChains.length === 0) return false;
  return chosenChains.every(
    (chain) => !chain.requires_high_risk_approval || approvedHighRiskIds.has(chain.chain_index),
  );
}

export type PreviewSnapshot = {
  pending: DropPreview[];
  outcomes: PreviewOutcome[];
  error?: string;
  busyId?: string;
};

export function createPreviewController(
  api: typeof dropPreviewApi = dropPreviewApi,
  changed: (snapshot: PreviewSnapshot) => void = () => {},
) {
  const pending = new Map<string, DropPreview>();
  const outcomes = new Map<string, PreviewOutcome>();
  const selected = new Map<string, Set<number>>();
  const approved = new Map<string, Set<number>>();
  const freshlyRefreshed = new Set<string>();
  const activeLists = new Set<Set<string>>();
  const activeOutcomeLists = new Set<Set<string>>();
  const dismissedOutcomes = new Set<string>();
  let subscribed = false;
  let error: string | undefined;
  let busyId: string | undefined;

  function emit() {
    changed({ pending: [...pending.values()], outcomes: [...outcomes.values()], error, busyId });
  }
  function defaults(plan: DropPreview) {
    const ids = plan.chains
      .filter((chain) => !chain.requires_high_risk_approval && chain.steps.length > 0 && chain.selected_by_default)
      .map((chain) => chain.chain_index);
    selected.set(plan.id, new Set(freshlyRefreshed.has(plan.id) ? [] : ids));
    approved.set(plan.id, new Set());
  }
  function add(plan: DropPreview, refreshed = false) {
    for (const changedIds of activeLists) changedIds.add(plan.id);
    if (refreshed) freshlyRefreshed.add(plan.id);
    pending.set(plan.id, plan);
    defaults(plan);
  }
  function remove(id: string) {
    for (const changedIds of activeLists) changedIds.add(id);
    pending.delete(id);
    selected.delete(id);
    approved.delete(id);
    freshlyRefreshed.delete(id);
  }
  async function reconcile(requireFreshApproval = false) {
    // An older host snapshot cannot undo a live drop, refresh or dismissal.
    const changedIds = new Set<string>();
    activeLists.add(changedIds);
    let plans: DropPreview[];
    try {
      plans = await api.list();
    } finally {
      activeLists.delete(changedIds);
    }
    const ids = new Set(plans.map(({ id }) => id));
    for (const plan of plans) {
      if (!changedIds.has(plan.id) && !pending.has(plan.id) && !outcomes.has(plan.id)) add(plan, requireFreshApproval);
    }
    for (const id of pending.keys()) if (!changedIds.has(id) && !ids.has(id)) remove(id);
  }
  function receive(plan: DropPreview) {
    if (outcomes.has(plan.id)) return;
    if (pending.has(plan.id)) {
      for (const changedIds of activeLists) changedIds.add(plan.id);
      return;
    }
    add(plan);
    emit();
  }

  return {
    snapshot: (): PreviewSnapshot => ({ pending: [...pending.values()], outcomes: [...outcomes.values()], error, busyId }),
    async load() {
      error = undefined;
      if (!subscribed) {
        subscribed = true;
        try { await api.subscribe(receive); } catch { subscribed = false; }
      }
      try { await reconcile(); } catch { /* The host event listener may still deliver a preview. */ }
      try {
        const changedOutcomeIds = new Set<string>();
        activeOutcomeLists.add(changedOutcomeIds);
        let recentResults: DropExecutionResult[];
        try {
          recentResults = await api.recent();
        } finally {
          activeOutcomeLists.delete(changedOutcomeIds);
        }
        const recentIds = new Set(recentResults.map(({ id }) => id));
        for (const result of recentResults) {
          if (!dismissedOutcomes.has(result.id) && !changedOutcomeIds.has(result.id)) {
            outcomes.set(result.id, result);
          }
        }
        for (const [id, entry] of outcomes.entries()) {
          if (!("unknown" in entry) && !changedOutcomeIds.has(id) && !recentIds.has(id)) {
            outcomes.delete(id);
          }
        }
      } catch { /* Preview controls remain usable if result recovery is temporarily unavailable. */ }
      emit();
    },
    receive,
    isSelected(id: string, chain: DropPreviewChain) {
      return selected.get(id)?.has(chain.chain_index) ?? false;
    },
    isRiskApproved(id: string, chain: DropPreviewChain) {
      return approved.get(id)?.has(chain.chain_index) ?? false;
    },
    canApprove(id: string) {
      const plan = pending.get(id);
      if (!plan || busyId !== undefined) return false;
      return canApprovePlan(
        plan,
        selected.get(id) ?? new Set<number>(),
        approved.get(id) ?? new Set<number>(),
      );
    },
    setSelected(id: string, chain: DropPreviewChain, value: boolean) {
      const choices = selected.get(id);
      if (!choices || !chain.steps.length) return;
      if (!value) approved.get(id)?.delete(chain.chain_index);
      value ? choices.add(chain.chain_index) : choices.delete(chain.chain_index);
      error = undefined;
      emit();
    },
    selectSafe(id: string) {
      const plan = pending.get(id);
      if (!plan) return;
      approved.get(id)?.clear();
      selected.set(id, new Set(plan.chains
        .filter((chain) => !chain.requires_high_risk_approval && chain.steps.length > 0)
        .map((chain) => chain.chain_index)));
      error = undefined;
      emit();
    },
    setRiskApproved(id: string, chain: DropPreviewChain, value: boolean) {
      if (!chain.requires_high_risk_approval || !selected.get(id)?.has(chain.chain_index)) return;
      const approvals = approved.get(id);
      value ? approvals?.add(chain.chain_index) : approvals?.delete(chain.chain_index);
      error = undefined;
      emit();
    },
    async refresh(id: string) {
      if (!pending.has(id) || busyId) return;
      error = undefined;
      busyId = id;
      emit();
      try {
        const next = await api.refresh(id);
        remove(id);
        add(next, true);
      } catch (reason) {
        error = typeof reason === "string" ? reason : "drop.planning_failed";
        try { await reconcile(true); } catch { /* Keep the old ID disabled rather than replay it. */ }
        if (error !== "ipc.busy" || !pending.has(id)) remove(id);
      } finally {
        busyId = undefined;
        emit();
      }
    },
    async reject(id: string) {
      if (!pending.has(id) || busyId) return;
      busyId = id;
      error = undefined;
      emit();
      try {
        await api.reject(id);
        remove(id);
      } catch (reason) {
        error = typeof reason === "string" ? reason : "drop.preview_unavailable";
        if (error === "drop.preview_unavailable") remove(id);
      } finally {
        busyId = undefined;
        emit();
      }
    },
    async approve(id: string) {
      const plan = pending.get(id);
      if (!plan || busyId) return;
      const ids = selected.get(id) ?? new Set<number>();
      const approvals = approved.get(id) ?? new Set<number>();
      const selectedIds = plan.chains.filter((chain) => ids.has(chain.chain_index)).map((chain) => chain.chain_index);
      const approvedHighRiskIds = plan.chains
        .filter((chain) => ids.has(chain.chain_index) && chain.requires_high_risk_approval && approvals.has(chain.chain_index))
        .map((chain) => chain.chain_index);
      error = undefined;
      busyId = id;
      emit();
      try {
        const result = await api.approve(id, selectedIds, approvedHighRiskIds);
        remove(id);
        dismissedOutcomes.delete(id);
        for (const changedIds of activeOutcomeLists) changedIds.add(id);
        outcomes.set(id, result);
      } catch (reason) {
        const key = typeof reason === "string" ? reason : "";
        if (key === "drop.selection_required" || key === "drop.approval_required" || key === "ipc.busy") {
          error = key;
        } else if (key === "drop.profile_changed" || key === "drop.preview_unavailable") {
          remove(id);
          error = "drop.preview_unavailable";
        } else {
          // Approval may have crossed the host boundary. Keep a tombstone and never replay it.
          remove(id);
          dismissedOutcomes.delete(id);
          for (const changedIds of activeOutcomeLists) changedIds.add(id);
          outcomes.set(id, { id, unknown: true });
          error = "settings.preview_outcome_unknown";
        }
      } finally {
        busyId = undefined;
        emit();
      }
    },
    async checkResult(id: string) {
      if (!outcomes.has(id)) return;
      try {
        const result = await api.result(id);
        if (result) {
          for (const changedIds of activeOutcomeLists) changedIds.add(id);
          outcomes.set(id, result);
        }
      } catch { /* A result lookup is read-only. Preserve the no-replay tombstone. */ }
      emit();
    },
    async dismissResult(id: string) {
      dismissedOutcomes.add(id);
      for (const changedIds of activeOutcomeLists) changedIds.add(id);
      outcomes.delete(id);
      emit();
      try {
        await api.dismissResult(id);
      } catch { /* Local dismissal already applied; best-effort backend cache eviction. */ }
    },
    async rejectAll() {
      for (const id of [...pending.keys()]) await this.reject(id);
    },
  };
}
