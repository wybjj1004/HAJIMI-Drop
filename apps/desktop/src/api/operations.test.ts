import { test } from "node:test";
import assert from "node:assert/strict";
import { newFolder, historyFilter, ReviewSession, undoHint } from "./operations.ts";

test("new watches default to review, never opt into recursion", () => {
  const w = newFolder("docs");
  assert.equal(w.mode, "review");
  assert.equal(w.recursive, false);
  assert.equal(w.profile_id, "docs");
});
test("history uses local half-open times and literal filename, exact rule and run", () => {
  const start = "2026-12-14T01:02";
  const q = historyFilter("a%_", "r", start, "", 12, 50);
  assert.deepEqual(q, { filename: "a%_", rule: "r", from: new Date(start).getTime(), to: null, run: 12, offset: 50 });
  assert.throws(() => historyFilter("", "", start, start, null, 0));
});
test("only reversible verified results allow undo and trash has separate guidance", () => {
  const row = { action: "action.copy", phase: "execution", status: "succeeded", uncertain: false, claimed: false, committed: true };
  assert.equal(undoHint(row), null);
  assert.equal(undoHint({...row, uncertain: true}), "undo.recovery_required");
  assert.equal(undoHint({...row, claimed: true}), "undo.already_requested");
  assert.equal(undoHint({...row, action: "action.delete_trash"}), "journal.trash");
  for (const action of ["action.delete_permanent", "action.compress", "action.extract"]) assert.equal(undoHint({...row, action}), "undo.not_supported");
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
