import { test } from "node:test";
import assert from "node:assert/strict";
import { newFolder, historyFilter, ReviewSession, undoHint } from "./operations.ts";

test("new watches default to auto, never opt into recursion", () => {
  // 修改点(Step 2): 新建监控目录默认采用 auto 模式且仍默认不开启递归子目录。
  const w = newFolder("docs");
  assert.equal(w.mode, "auto");
  assert.equal(w.recursive, false);
  assert.equal(w.profile_id, "docs");
});
test("history uses local half-open times and literal filename, exact rule and run", () => {
  const start = "2026-12-14T01:02";
  const q = historyFilter("a%_", "r", start, "", 12, 50);
  assert.deepEqual(q, { filename: "a%_", rule: "r", from: new Date(start).getTime(), to: null, run: 12, offset: 50 });
  // 修改点(Step 5): 验证状态分组筛选（未匹配与忽略 / 失败）仅在非 all 时附带 status_group。
  const obs = historyFilter("", "", "", "", null, 0, "unmatched_ignored");
  assert.deepEqual(obs, { filename: null, rule: null, from: null, to: null, run: null, offset: 0, status_group: "unmatched_ignored" });
  assert.throws(() => historyFilter("", "", start, start, null, 0));
});
// 修改点(历史页移植): 验证日期筛选闭区间转半开区间、同一天合法、倒置报错，以及统一搜索词与 Started 折叠参数。
test("history date filters support inclusive local dates, reject reversed or invalid dates, and pass display options", () => {
  const sameDay = historyFilter("", "", "2026-12-14", "2026-12-14", null, 0, "all", {
    query: "  合同.pdf ",
    collapseStarted: true,
  });
  assert.deepEqual(sameDay, {
    filename: null,
    rule: null,
    from: new Date(2026, 11, 14, 0, 0, 0, 0).getTime(),
    to: new Date(2026, 11, 15, 0, 0, 0, 0).getTime(),
    run: null,
    offset: 0,
    query: "合同.pdf",
    collapse_started: true,
  });
  const blankQuery = historyFilter("", "", "", "", null, 0, "failed", { query: "   ", collapseStarted: true });
  assert.deepEqual(blankQuery, {
    filename: null,
    rule: null,
    from: null,
    to: null,
    run: null,
    offset: 0,
    status_group: "failed",
    collapse_started: true,
  });
  assert.throws(() => historyFilter("", "", "2026-12-15", "2026-12-14", null, 0));
  assert.throws(() => historyFilter("", "", "2026-02-30", "", null, 0));
});
test("only reversible verified results allow undo and trash has separate guidance", () => {
  assert.equal(undoHint({ undo_state: "available" }), null);
  assert.equal(undoHint({ undo_state: "recovery_required" }), "undo.recovery_required");
  assert.equal(undoHint({ undo_state: "already_undone" }), "undo.already_requested");
  assert.equal(undoHint({ undo_state: "trash_recovery" }), "journal.trash");
  assert.equal(undoHint({ undo_state: "not_supported" }), "undo.not_supported");
  assert.equal(undoHint({ undo_state: "undo_entry" }), "");
  assert.equal(undoHint({ undo_state: "not_applied" }), "");
});
test("risk requires a fresh choice and second approval, lost response permits lookup only", async () => {
  let calls = 0;
  const session = new ReviewSession();
  session.open(2, "token", true);
  assert.equal(session.ready(), false);
  session.choose(true);
  assert.equal(session.ready(), false);
  session.risk = true;
  session.choose(false);
  assert.equal(session.risk, false);
  session.choose(true);
  session.risk = true;
  const submit = () => session.approve(async args => {
    assert.deepEqual(args, {id: 2, token: "token", highRisk: true});
    calls++;
    throw Error("response lost");
  });
  await Promise.allSettled([submit(), submit()]);
  assert.equal(session.token, "");
  assert.equal(session.ready(), false);
  await submit();
  assert.equal(calls, 1);
  session.open(3, "new", true);
  assert.equal(session.risk, false);
});

test("recover A and B independently after closing, no replay while lookup is unavailable", async () => {
  const data = new Map<string,string>();
  const storage = {getItem: (k: string) => data.get(k) ?? null, setItem: (k:string,v:string) => data.set(k,v), removeItem: (k:string) => data.delete(k)};
  const { ReviewLookups } = await import("./operations.ts");
  let recovery = new ReviewLookups(storage);
  recovery.begin(1);
  assert.equal(recovery.has(2),false);
  recovery.begin(2);
  recovery = new ReviewLookups(storage);
  assert.deepEqual(recovery.ids(),[1,2]);
  await assert.rejects(recovery.check(2, async () => {throw Error("offline");}));
  await recovery.check(1,async () => ({decision:"approved",run_id:9,uncertain:true}));
  assert.deepEqual(recovery.ids(),[1,2]);
  await recovery.check(2,async () => ({decision:null,run_id:null,uncertain:false}));
  assert.deepEqual(recovery.ids(),[1]);
  recovery.begin(2);
  await recovery.check(2,async () => ({decision:"rejected",run_id:null,uncertain:false}));
  recovery = new ReviewLookups(storage);
  assert.deepEqual(recovery.ids(),[1]);
  await recovery.check(1,async () => ({decision:"approved",run_id:9,uncertain:false}));
  assert.deepEqual(new ReviewLookups(storage).ids(),[]);
});
