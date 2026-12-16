import assert from "node:assert/strict";
import { test } from "node:test";
import type { Folder } from "../api/operations.ts";
import type { Rule } from "../api/profiles.ts";
import {
  applyWatchMode,
  cancelIgnoreDrawer,
  createIgnoreDrawerState,
  extractUnmatchedPattern,
  formatByteSize,
  formatLocalTimestamp,
  pruneIgnoreDrawers,
  splitPath,
  statusTone,
  summarizeActions,
  summarizeCondition,
  summarizeConditions,
  summarizeRuleNatural,
  undoStatusCapsule,
  WATCH_MODES,
  watchModeTone,
} from "./viewFormat.ts";

const dict: Record<string, string> = {
  "rules.badge_all": "ALL",
  "rules.badge_any": "ANY",
  "rules.badge_none": "NONE",
  "rules.no_conditions": "No conditions",
  "rules.more_items": "+{count} more",
  "rules.enabled": "Enabled",
  "rules.disabled": "Disabled",
  "rules.condition.name_glob": "Name glob",
  "rules.condition.extension": "Extension",
  "rules.condition.size": "File size",
  "rules.condition.text_contains": "Text contains",
  "rules.condition.exif": "EXIF",
  "rules.enum.modified": "Modified",
  "rules.enum.hidden": "Hidden",
  "rules.summary_any_item": "All matching items",
  "rules.summary_action_with_target": "{action} to {target}",
};

const t = (key: string, params: Record<string, unknown> = {}) =>
  (dict[key] ?? key).replace(/\{(\w+)\}/g, (_, k) => String(params[k] ?? `{${k}}`));

const actionName = (kind: string, permanent = false) =>
  kind === "delete" ? (permanent ? "Delete Permanently" : "Recycle Bin") : kind.toUpperCase();

test("statusTone and watchModeTone map semantic states consistently", () => {
  assert.equal(statusTone("succeeded"), "ok");
  assert.equal(statusTone("success"), "ok");
  assert.equal(statusTone("stale"), "error");
  assert.equal(statusTone("conflict"), "error");
  assert.equal(statusTone("failed"), "error");
  assert.equal(statusTone("rejected"), "error");
  assert.equal(statusTone("uncertain"), "caution");
  assert.equal(statusTone("started"), "caution");
  assert.equal(statusTone("planned"), "accent");
  assert.equal(statusTone("skipped"), "neutral");

  assert.equal(watchModeTone("auto"), "ok");
  assert.equal(watchModeTone("review"), "accent");
  assert.equal(watchModeTone("paused"), "caution");
});

test("splitPath separates Windows and POSIX paths cleanly", () => {
  assert.deepEqual(splitPath("C:\\Users\\demo\\report.pdf"), {
    name: "report.pdf",
    dir: "C:\\Users\\demo\\",
  });
  assert.deepEqual(splitPath("/home/demo/archive/"), {
    name: "archive",
    dir: "/home/demo/",
  });
  assert.deepEqual(splitPath("single.txt"), { name: "single.txt", dir: "" });
});

test("summarizeConditions formats mode badge, key values, and overflow count", () => {
  const rule: Rule = {
    id: "r1",
    name: "Images",
    enabled: true,
    target_kind: "file",
    filter_mode: "any",
    conditions: [
      { type: "extension", values: ["jpg", ".png", "webp", "gif"] },
      { type: "size", comparison: "greater", bytes: 1024 },
      { type: "attribute", attribute: "hidden", value: false },
    ],
    actions: [{ type: "move", destination: "D:\\Photos\\{ext}\\{filename}" }],
    continue_matching: false,
  };
  const summary = summarizeConditions(rule, t);
  assert.equal(summary.modeTag, "ANY · 3");
  assert.equal(summary.detail, ".jpg, .png, .webp +1 more · File size > 1024 · +1 more");
  assert.equal(
    summarizeCondition({ type: "exif", tag: "Make", value: "Canon" }, t),
    "Make: Canon",
  );

  const empty = summarizeConditions({ ...rule, filter_mode: "all", conditions: [] }, t);
  assert.equal(empty.modeTag, "ALL · 0");
  assert.equal(empty.detail, "No conditions");
});

test("summarizeActions extracts action chain, target destination, and permanent-delete flag", () => {
  const moveRule: Rule = {
    id: "r1",
    name: "Sort",
    enabled: true,
    target_kind: "file",
    filter_mode: "all",
    conditions: [],
    actions: [
      { type: "rename", template: "{date:YYYY-MM-DD}-{filename}" },
      { type: "move", destination: "{parent}/{ext}/{filename}" },
    ],
    continue_matching: true,
  };
  assert.deepEqual(summarizeActions(moveRule, actionName), {
    label: "RENAME → MOVE",
    destination: "{parent}/{ext}/{filename}",
    permanentDelete: false,
  });

  const deleteRule: Rule = {
    ...moveRule,
    actions: [{ type: "delete", permanent: true }],
  };
  assert.deepEqual(summarizeActions(deleteRule, actionName), {
    label: "Delete Permanently",
    destination: undefined,
    permanentDelete: true,
  });
});

test("summarizeRuleNatural produces readable single-line rule sentences", () => {
  const photoRule: Rule = {
    id: "r1",
    name: "Photos",
    enabled: true,
    target_kind: "file",
    filter_mode: "all",
    conditions: [{ type: "name_glob", pattern: "*.jpg; *.png" }],
    actions: [{ type: "move", destination: "D:\\Photos\\{modified:YYYY-MM}" }],
    continue_matching: false,
  };
  assert.equal(
    summarizeRuleNatural(photoRule, t, actionName),
    "Photos · *.jpg; *.png → MOVE to D:\\Photos\\{modified:YYYY-MM}",
  );
  const noCond: Rule = {
    ...photoRule,
    conditions: [],
    actions: [{ type: "delete", permanent: false }],
  };
  assert.equal(
    summarizeRuleNatural(noCond, t, actionName),
    "Photos · All matching items → Recycle Bin",
  );
});

test("formatByteSize, formatLocalTimestamp, and extractUnmatchedPattern handle edge cases", () => {
  assert.equal(formatByteSize(0), "0 B");
  assert.equal(formatByteSize(512), "512 B");
  assert.equal(formatByteSize(1536), "1.5 KB");
  assert.equal(formatByteSize(1_488_978), "1.42 MB");
  assert.equal(formatByteSize(-10), "0 B");

  const ts = formatLocalTimestamp(Date.UTC(2026, 11, 16, 8, 30));
  assert.match(ts, /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/);
  assert.equal(formatLocalTimestamp(Number.NaN), "");

  assert.equal(extractUnmatchedPattern("C:\\Inbox\\Quarterly.PDF"), "*.pdf");
  assert.equal(extractUnmatchedPattern("C:\\Inbox\\archive.tar.gz"), "*.gz");
  assert.equal(extractUnmatchedPattern("C:\\Inbox\\README"), "README");
  assert.equal(extractUnmatchedPattern("C:\\Inbox\\.gitignore"), ".gitignore");
  assert.equal(extractUnmatchedPattern("C:\\Inbox\\trailing."), "trailing.");
});

test("applyWatchMode updates only target folder mode and returns null on no-op", () => {
  assert.deepEqual(WATCH_MODES, ["auto", "review", "paused"]);
  const folders: Folder[] = [
    { id: "w1", path: "C:\\Inbox", profile_id: "default", mode: "review", recursive: false },
    { id: "w2", path: "C:\\Photos", profile_id: "photos", mode: "paused", recursive: true },
  ];
  assert.equal(applyWatchMode(folders, "w1", "review"), null);
  assert.equal(applyWatchMode(folders, "missing", "auto"), null);

  const updated = applyWatchMode(folders, "w1", "auto");
  assert.ok(updated);
  assert.equal(updated[0].mode, "auto");
  assert.equal(updated[1].mode, "paused");
  assert.equal(folders[0].mode, "review");
});

test("ignore drawer state helpers reset unsaved edits on cancel and prune removed folders", () => {
  const initial = createIgnoreDrawerState();
  assert.deepEqual(initial, { open: false, loaded: false, loading: false, before: null, text: "" });

  const dirty = {
    open: true,
    loaded: true,
    loading: false,
    before: "*.tmp\n",
    text: "*.tmp\n*.bak\n",
    error: new Error("boom"),
  };
  const cancelled = cancelIgnoreDrawer(dirty);
  assert.equal(cancelled.open, false);
  assert.equal(cancelled.text, "*.tmp\n");
  assert.equal(cancelled.error, undefined);

  const drawers = new Map([
    ["keep", dirty],
    ["gone", createIgnoreDrawerState()],
  ]);
  pruneIgnoreDrawers(drawers, [
    { id: "keep", path: "C:\\Keep", profile_id: "p", mode: "review", recursive: false },
  ]);
  assert.deepEqual([...drawers.keys()], ["keep"]);
});

test("undoStatusCapsule classifies all history row states without fabricating undoability", () => {
  const base = {
    action: "action.move",
    phase: "execution",
    status: "succeeded",
    committed: true,
    uncertain: false,
    claimed: false,
  };
  assert.deepEqual(undoStatusCapsule(base), {
    key: "journal.undo_capsule_reversible",
    tone: "ok",
    canUndo: true,
    needsRecovery: false,
  });
  assert.deepEqual(undoStatusCapsule({ ...base, action: "action.copy" }).canUndo, true);
  assert.deepEqual(undoStatusCapsule({ ...base, action: "action.rename" }).canUndo, true);
  assert.deepEqual(undoStatusCapsule({ ...base, claimed: true }), {
    key: "journal.undo_capsule_undone",
    tone: "neutral",
    canUndo: false,
    needsRecovery: false,
  });
  assert.deepEqual(undoStatusCapsule({ ...base, action: "action.delete_trash" }), {
    key: "journal.undo_capsule_trash",
    tone: "caution",
    canUndo: false,
    needsRecovery: false,
  });
  assert.deepEqual(undoStatusCapsule({ ...base, action: "action.delete_permanent" }), {
    key: "journal.undo_capsule_unsupported",
    tone: "neutral",
    canUndo: false,
    needsRecovery: false,
  });
  assert.deepEqual(undoStatusCapsule({ ...base, uncertain: true }), {
    key: "journal.undo_capsule_recovery",
    tone: "error",
    canUndo: false,
    needsRecovery: true,
  });
  assert.deepEqual(undoStatusCapsule({ ...base, phase: "undo" }), {
    key: "journal.undo_capsule_undo_entry",
    tone: "accent",
    canUndo: false,
    needsRecovery: false,
  });
  assert.deepEqual(undoStatusCapsule({ ...base, status: "failed", committed: false }), {
    key: "journal.undo_capsule_ineligible",
    tone: "neutral",
    canUndo: false,
    needsRecovery: false,
  });
});
