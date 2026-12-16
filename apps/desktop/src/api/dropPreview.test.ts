import assert from "node:assert/strict";
import { test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import {
  canApprovePlan,
  createPreviewController,
  dropPreviewApi,
  type DropExecutionResult,
  type DropPreview,
} from "./index.ts";

const preview: DropPreview = {
  id: "old",
  chains: [
    { chain_index: 0, source: "safe.txt", selected_by_default: true, requires_high_risk_approval: false, risks: [], matches: [], steps: [] as never[] },
    { chain_index: 1, source: "unsafe.pdf.exe", selected_by_default: false, requires_high_risk_approval: true, risks: [], matches: [], steps: [{ rule_id: "r", action: "action.rename", from: "unsafe.pdf.exe", to: "sorted.exe", status: "planned", conflict: false, conflict_policy: null, within_plan: false, reason: null, warning_details: [] }] },
  ],
};
preview.chains[0].steps = [{ rule_id: "r", action: "action.rename", from: "safe.txt", to: "sorted.txt", status: "planned", conflict: false, conflict_policy: null, within_plan: false, reason: null, warning_details: [] }];

const result: DropExecutionResult = {
  id: "old", run_id: 7, uncertain: false, cleanup_failures: 0,
  chains: [
    { chain_index: 0, source: "safe.txt", selected: true, status: "stale", steps: [{ from: "safe.txt", to: "sorted.txt", status: "stale", message: { key: "watch.execution_stale", params: { count: 1 } }, committed: false }] },
    { chain_index: 1, source: "unsafe.pdf.exe", selected: true, status: "conflict", steps: [{ from: "unsafe.pdf.exe", to: "sorted.exe", status: "conflict", message: { key: "watch.execution_conflict", params: {} }, committed: false }] },
  ],
};

function fakeApi(overrides: Partial<typeof dropPreviewApi> = {}): typeof dropPreviewApi {
  return {
    ...dropPreviewApi,
    subscribe: async () => {},
    dismissResult: async () => {},
    ...overrides,
  };
}

test("a denied event subscription still restores pending plans and recent results", async () => {
  const calls: string[] = [];
  const recorded = { ...result, id: "completed" };
  const controller = createPreviewController(fakeApi({
    subscribe: async () => { calls.push("listen"); throw new Error("event listen denied"); },
    list: async () => { calls.push("pending"); return [preview]; },
    recent: async () => { calls.push("recent"); return [recorded]; },
  }));
  await controller.load();
  assert.deepEqual(calls, ["listen", "pending", "recent"]);
  assert.deepEqual(controller.snapshot().pending, [preview]);
  assert.deepEqual(controller.snapshot().outcomes, [recorded]);
});

test("an older pending snapshot and duplicate events preserve new plans and explicit choices", async () => {
  const next = { ...preview, id: "new" };
  let deliver!: (plan: DropPreview) => void;
  let signalListStarted!: () => void;
  const listStarted = new Promise<void>((resolve) => { signalListStarted = resolve; });
  let finishList!: (plans: DropPreview[]) => void;
  const controller = createPreviewController(fakeApi({
    subscribe: async (receive) => { deliver = receive; },
    list: () => new Promise((resolve) => { finishList = resolve; signalListStarted(); }),
    recent: async () => [],
  }));
  controller.receive(preview);
  const loading = controller.load();
  await listStarted;
  deliver(next);
  for (const plan of [preview, next]) {
    controller.setSelected(plan.id, plan.chains[0], false);
    controller.setSelected(plan.id, plan.chains[1], true);
    controller.setRiskApproved(plan.id, plan.chains[1], true);
    deliver(plan);
  }
  finishList([preview]);
  await loading;
  assert.deepEqual(controller.snapshot().pending, [preview, next]);
  for (const plan of [preview, next]) {
    assert.equal(controller.isSelected(plan.id, plan.chains[0]), false);
    assert.equal(controller.isSelected(plan.id, plan.chains[1]), true);
    assert.equal(controller.isRiskApproved(plan.id, plan.chains[1]), true);
  }
});

test("a late pending list cannot restore a dismissed unknown approval", async () => {
  let approvals = 0;
  const controller = createPreviewController(fakeApi({
    list: async () => {
      controller.receive(preview);
      await controller.approve(preview.id);
      controller.dismissResult(preview.id);
      return [preview];
    },
    approve: async () => { approvals++; throw new Error("response lost"); },
    recent: async () => [],
  }));
  await controller.load();
  assert.deepEqual(controller.snapshot().pending, []);
  await controller.approve(preview.id);
  assert.equal(approvals, 1);
});

test("selecting safe chains revokes approval even after the risky chain is reselected", async () => {
  const risky = preview.chains[1];
  let submitted: number[] | undefined;
  const controller = createPreviewController(fakeApi({
    approve: async (_id, _selection, approvals) => { submitted = approvals; throw "drop.approval_required"; },
  }));
  controller.receive(preview);
  controller.setSelected(preview.id, risky, true);
  controller.setRiskApproved(preview.id, risky, true);
  controller.selectSafe(preview.id);
  assert.equal(controller.isSelected(preview.id, risky), false);
  controller.setSelected(preview.id, risky, true);
  assert.equal(controller.isRiskApproved(preview.id, risky), false);
  await controller.approve(preview.id);
  assert.deepEqual(submitted, []);
  assert.equal(controller.snapshot().error, "drop.approval_required");
});

test("defaults low-risk only and serializes separate high-risk approval", async () => {
  let submitted: unknown[] = [];
  const controller = createPreviewController(fakeApi({
    approve: async (...args) => { submitted = args; return result; },
  }));
  controller.receive(preview);
  assert.equal(controller.isSelected("old", preview.chains[0]), true);
  assert.equal(controller.isSelected("old", preview.chains[1]), false);
  assert.equal(controller.isRiskApproved("old", preview.chains[1]), false);
  controller.setSelected("old", preview.chains[1], true);
  assert.equal(controller.isRiskApproved("old", preview.chains[1]), false);
  controller.setRiskApproved("old", preview.chains[1], true);
  await controller.approve("old");
  assert.deepEqual(submitted, ["old", [0, 1], [1]]);
  assert.equal(controller.snapshot().pending.length, 0);
  assert.equal(controller.snapshot().outcomes[0], result);
  assert.equal(result.chains[0].status, "stale");
  assert.equal(result.chains[1].steps[0].status, "conflict");
});

test("refresh replaces the ID and clears every checkbox for fresh approval", async () => {
  const fresh = { ...preview, id: "fresh" };
  let approvedId = "";
  const controller = createPreviewController(fakeApi({
    refresh: async (id) => { assert.equal(id, "old"); return fresh; },
    approve: async (id) => { approvedId = id; return result; },
  }));
  controller.receive(preview);
  await controller.refresh("old");
  assert.deepEqual(controller.snapshot().pending.map(({ id }) => id), ["fresh"]);
  assert.equal(controller.isSelected("fresh", fresh.chains[0]), false);
  assert.equal(controller.isSelected("fresh", fresh.chains[1]), false);
  await controller.approve("fresh");
  assert.equal(approvedId, "fresh");
});

test("structured execution uncertainty is retained and never replayed", async () => {
  let approvals = 0;
  const uncertain = { ...result, run_id: null, uncertain: true };
  const controller = createPreviewController(fakeApi({
    approve: async () => { approvals++; return uncertain; },
  }));
  controller.receive(preview);
  await controller.approve("old");
  const outcome = controller.snapshot().outcomes[0];
  assert.equal(outcome, uncertain);
  if ("unknown" in outcome) assert.fail("structured result was replaced by an unknown outcome");
  assert.equal(outcome.run_id, null);
  assert.equal(outcome.uncertain, true);
  assert.equal(approvals, 1);
  await controller.checkResult("old");
  assert.equal(approvals, 1);
});

test("a lost approval response becomes a no-replay tombstone that can be queried", async () => {
  let approvals = 0;
  let resultChecks = 0;
  const controller = createPreviewController(fakeApi({
    approve: async () => { approvals++; throw new Error("response lost"); },
    result: async () => { resultChecks++; return result; },
  }));
  controller.receive(preview);
  await controller.approve("old");
  assert.deepEqual(controller.snapshot().pending, []);
  assert.equal("unknown" in controller.snapshot().outcomes[0], true);
  await controller.checkResult("old");
  assert.equal(controller.snapshot().outcomes[0], result);
  assert.equal(approvals, 1);
  assert.equal(resultChecks, 1);
});

test("reopening the preview surface restores host-pending plans and recent structured results", async () => {
  const controller = createPreviewController(fakeApi({
    list: async () => [preview],
    recent: async () => [result],
  }));
  await controller.load();
  assert.deepEqual(controller.snapshot().pending.map(({ id }) => id), ["old"]);
  assert.deepEqual(controller.snapshot().outcomes, [result]);
  assert.equal(controller.isSelected("old", preview.chains[0]), true);
});

test("reject removes the plan and refresh failures cannot keep a stale approval control", async () => {
  let rejected = "";
  const controller = createPreviewController(fakeApi({
    reject: async (id) => { rejected = id; },
    list: async () => [],
    refresh: async () => { throw "drop.planning_failed"; },
  }));
  controller.receive(preview);
  await controller.reject("old");
  assert.equal(rejected, "old");
  controller.receive(preview);
  await controller.refresh("old");
  assert.deepEqual(controller.snapshot().pending, []);
  assert.equal(controller.snapshot().error, "drop.planning_failed");
});

test("dropPreviewApi.dismissResult invokes dismiss_drop_execution_result with exact id payload", async (context) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  context.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });

  const calls: Array<[string, unknown]> = [];
  mockIPC((command, payload) => {
    calls.push([command, payload]);
    return null;
  });

  await dropPreviewApi.dismissResult("plan-42");
  assert.deepEqual(calls, [["dismiss_drop_execution_result", { id: "plan-42" }]]);
});

test("dismissResult persists dismissal to host so reopening never resurrects old execution results", async () => {
  const hostRecent = new Map<string, DropExecutionResult>([[result.id, result]]);
  const dismissedIds: string[] = [];
  const api = fakeApi({
    list: async () => [],
    recent: async () => [...hostRecent.values()],
    dismissResult: async (id) => {
      dismissedIds.push(id);
      hostRecent.delete(id);
    },
  });

  const firstSession = createPreviewController(api);
  await firstSession.load();
  assert.deepEqual(firstSession.snapshot().outcomes, [result]);

  await firstSession.dismissResult(result.id);
  assert.deepEqual(dismissedIds, [result.id]);
  assert.deepEqual(firstSession.snapshot().outcomes, []);

  // Reopening Settings WebView creates a fresh controller and reloads from host.
  const reopenedSession = createPreviewController(api);
  await reopenedSession.load();
  assert.deepEqual(reopenedSession.snapshot().outcomes, []);
});

test("approval button eligibility requires >= 1 selected chain and explicit confirmation for every selected high-risk chain", () => {
  const multiPlan: DropPreview = {
    id: "multi",
    chains: [
      preview.chains[0],
      preview.chains[1],
      {
        chain_index: 2,
        source: "danger2.bat",
        selected_by_default: false,
        requires_high_risk_approval: true,
        risks: [],
        matches: [],
        steps: [
          {
            rule_id: "r2",
            action: "action.delete_permanent",
            from: "danger2.bat",
            to: null,
            status: "planned",
            conflict: false,
            conflict_policy: null,
            within_plan: false,
            reason: null,
            warning_details: [],
          },
        ],
      },
      {
        chain_index: 3,
        source: "unmatched.bin",
        selected_by_default: false,
        requires_high_risk_approval: false,
        risks: [],
        matches: [],
        steps: [],
      },
    ],
  };

  // Pure helper checks
  assert.equal(canApprovePlan(multiPlan, new Set(), new Set()), false);
  assert.equal(canApprovePlan(multiPlan, new Set([3]), new Set()), false);
  assert.equal(canApprovePlan(multiPlan, new Set([0]), new Set()), true);
  assert.equal(canApprovePlan(multiPlan, new Set([0, 1]), new Set()), false);
  assert.equal(canApprovePlan(multiPlan, new Set([0, 1]), new Set([1])), true);
  assert.equal(canApprovePlan(multiPlan, new Set([1, 2]), new Set([1])), false);
  assert.equal(canApprovePlan(multiPlan, new Set([1, 2]), new Set([1, 2])), true);

  // Live controller sync checks as checkboxes toggle
  const controller = createPreviewController(fakeApi());
  controller.receive(multiPlan);
  // Default selects safe chain 0 -> enabled
  assert.equal(controller.canApprove("multi"), true);

  // Unchecking chain 0 leaves 0 selected -> disabled
  controller.setSelected("multi", multiPlan.chains[0], false);
  assert.equal(controller.canApprove("multi"), false);

  // Selecting high-risk chain 1 without confirmation -> disabled
  controller.setSelected("multi", multiPlan.chains[1], true);
  assert.equal(controller.canApprove("multi"), false);

  // Checking high-risk confirmation for chain 1 -> enabled
  controller.setRiskApproved("multi", multiPlan.chains[1], true);
  assert.equal(controller.canApprove("multi"), true);

  // Selecting second high-risk chain 2 without confirming it -> disabled again
  controller.setSelected("multi", multiPlan.chains[2], true);
  assert.equal(controller.canApprove("multi"), false);

  // Confirming chain 2 -> enabled
  controller.setRiskApproved("multi", multiPlan.chains[2], true);
  assert.equal(controller.canApprove("multi"), true);

  // Unchecking confirmation on chain 1 -> disabled
  controller.setRiskApproved("multi", multiPlan.chains[1], false);
  assert.equal(controller.canApprove("multi"), false);
});
