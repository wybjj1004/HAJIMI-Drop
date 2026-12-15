import assert from "node:assert/strict";
import { test } from "node:test";
import type { Rule } from "../api/profiles.ts";
import {
  splitPath,
  statusTone,
  summarizeActions,
  summarizeCondition,
  summarizeConditions,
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
