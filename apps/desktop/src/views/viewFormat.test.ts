import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { test } from "node:test";
import type { Folder } from "../api/operations.ts";
import type { Rule } from "../api/profiles.ts";
import {
  hasUnsavedIgnoreEdits,
  shouldReloadWatches,
  applyWatchMode,
  cancelIgnoreDrawer,
  createIgnoreDrawerState,
  extractUnmatchedPattern,
  formatByteSize,
  formatHistoryTimestamp,
  formatLocalTimestamp,
  formatLocalizedMessage,
  historyDisplayStatus,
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
  "rules.condition.audio_tag": "Audio ID3 tag",
  "rules.enum.artist": "Artist",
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
  assert.equal(
    summarizeCondition({ type: "audio_tag", tag: "artist", value: "Daft Punk" }, t),
    "Artist: Daft Punk",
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
    highRisk: false,
  });

  const deleteRule: Rule = {
    ...moveRule,
    actions: [{ type: "delete", permanent: true }],
  };
  assert.deepEqual(summarizeActions(deleteRule, actionName), {
    label: "Delete Permanently",
    destination: undefined,
    permanentDelete: true,
    highRisk: true,
  });

  const splitRule: Rule = {
    ...moveRule,
    actions: [{ type: "split", destination_dir: "D:\\Parts", delete_source: true }],
  };
  assert.deepEqual(summarizeActions(splitRule, actionName), {
    label: "SPLIT",
    destination: "D:\\Parts",
    permanentDelete: false,
    highRisk: true,
  });

  const openWithRule: Rule = {
    ...moveRule,
    actions: [{ type: "open_with", executable: "C:\\Tools\\viewer.exe" }],
  };
  assert.deepEqual(summarizeActions(openWithRule, actionName), {
    label: "OPEN_WITH",
    destination: "C:\\Tools\\viewer.exe",
    permanentDelete: false,
    highRisk: true,
  });

  const printRule: Rule = {
    ...moveRule,
    actions: [{ type: "print" }],
  };
  assert.equal(summarizeActions(printRule, actionName).highRisk, true);
  // 修改点(A-P1-5 测试): 验证 upload 动作 ~/... 主目录相对路径在摘要中正确拼接分隔斜杠
  assert.deepEqual(
    summarizeActions(
      {
        ...moveRule,
        actions: [
          {
            type: "upload",
            protocol: "ftps_explicit",
            host: "nas.local",
            remote_path: "~/backup/{filename}",
          },
        ],
      },
      actionName,
    ),
    {
      label: "UPLOAD",
      destination: "ftps_explicit://nas.local/~/backup/{filename}",
      permanentDelete: false,
      highRisk: true,
    },
  );
  assert.equal(
    summarizeActions({ ...moveRule, actions: [{ type: "encrypt", destination: "D:\\Out\\{filename}.hajimi", delete_source: false }] }, actionName).highRisk,
    false,
  );
  // 修改点(S6-04): 验证 upload / send_mail 强制高危且产出脱敏远程摘要
  const uploadSummary = summarizeActions(
    {
      ...moveRule,
      actions: [{ type: "upload", protocol: "sftp", host: "nas.local", port: 22, remote_path: "/backup/{filename}" }],
    },
    actionName,
  );
  assert.equal(uploadSummary.highRisk, true);
  assert.equal(uploadSummary.destination, "sftp://nas.local/backup/{filename}");
  const mailSummary = summarizeActions(
    {
      ...moveRule,
      actions: [{ type: "send_mail", security: "smtps", host: "smtp.example.com", port: 465, to: ["a@example.com", "b@example.com"] }],
    },
    actionName,
  );
  assert.equal(mailSummary.highRisk, true);
  assert.equal(mailSummary.destination, "a@example.com (+1)");
  assert.equal(
    summarizeActions({ ...moveRule, actions: [{ type: "join", destination: "D:\\Out\\file.bin", delete_parts: true }] }, actionName).highRisk,
    true,
  );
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
  assert.equal(hasUnsavedIgnoreEdits([dirty]), true);
  assert.equal(hasUnsavedIgnoreEdits([initial]), false);
  assert.equal(hasUnsavedIgnoreEdits([{ ...initial, loaded: true, text: "*.new" }]), true);
  assert.equal(shouldReloadWatches(false, [initial]), true);
  assert.equal(shouldReloadWatches(true, []), false);
  assert.equal(shouldReloadWatches(false, [dirty]), false);
  assert.equal(shouldReloadWatches(false, [{ ...initial, loaded: true, text: "*.new" }]), false);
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

test("undoStatusCapsule classifies all history row states authoritatively from backend undo_state", () => {
  assert.deepEqual(undoStatusCapsule({ undo_state: "available" }), {
    key: "journal.undo_capsule_reversible",
    tone: "ok",
    canUndo: true,
    needsRecovery: false,
  });
  assert.deepEqual(undoStatusCapsule({ undo_state: "already_undone" }), {
    key: "journal.undo_capsule_undone",
    tone: "neutral",
    canUndo: false,
    needsRecovery: false,
  });
  assert.deepEqual(undoStatusCapsule({ undo_state: "trash_recovery" }), {
    key: "journal.undo_capsule_trash",
    tone: "caution",
    canUndo: false,
    needsRecovery: false,
  });
  assert.deepEqual(undoStatusCapsule({ undo_state: "not_supported" }), {
    key: "journal.undo_capsule_unsupported",
    tone: "neutral",
    canUndo: false,
    needsRecovery: false,
  });
  assert.deepEqual(undoStatusCapsule({ undo_state: "recovery_required" }), {
    key: "journal.undo_capsule_recovery",
    tone: "error",
    canUndo: false,
    needsRecovery: true,
  });
  assert.deepEqual(undoStatusCapsule({ undo_state: "undo_entry" }), {
    key: "journal.undo_capsule_undo_entry",
    tone: "accent",
    canUndo: false,
    needsRecovery: false,
  });
  assert.deepEqual(undoStatusCapsule({ undo_state: "not_applied" }), {
    key: "journal.undo_capsule_ineligible",
    tone: "neutral",
    canUndo: false,
    needsRecovery: false,
  });
});

// 修改点(历史页移植): 验证未配对 Started 严格归类为待核验且保留后端 recovery_required 权威，以及当天/跨日紧凑时间格式。
test("historyDisplayStatus classifies unconfirmed started intents without claiming running and keeps recovery authority", () => {
  assert.deepEqual(
    historyDisplayStatus({ phase: "execution", status: "started", rule: "r1", undo_state: "recovery_required" }),
    {
      labelKey: "journal.status_unconfirmed",
      fallbackKey: "status.uncertain",
      tone: "caution",
      unconfirmedIntent: "execution",
      recoveryWarning: true,
    },
  );
  assert.deepEqual(
    historyDisplayStatus({ phase: "undo", status: "started", rule: "r1", undo_state: "recovery_required" }),
    {
      labelKey: "journal.status_undo_unconfirmed",
      fallbackKey: "status.uncertain",
      tone: "caution",
      unconfirmedIntent: "undo",
      recoveryWarning: true,
    },
  );
  assert.deepEqual(
    historyDisplayStatus({ phase: "execution", status: "succeeded", rule: "r1", undo_state: "recovery_required" }),
    {
      labelKey: "journal.undo_capsule_recovery",
      fallbackKey: "status.uncertain",
      tone: "caution",
      unconfirmedIntent: null,
      recoveryWarning: true,
    },
  );
  assert.deepEqual(
    historyDisplayStatus({ phase: "execution", status: "succeeded", rule: "r1", undo_state: "already_undone" }),
    {
      labelKey: "journal.undo_capsule_undone",
      fallbackKey: "status.succeeded",
      tone: "neutral",
      unconfirmedIntent: null,
      recoveryWarning: false,
    },
  );
  assert.deepEqual(
    historyDisplayStatus({ phase: "observation", status: "skipped", rule: "_ignored", undo_state: "not_applied" }),
    {
      labelKey: "journal.rule_ignored",
      fallbackKey: "journal.observation",
      tone: "neutral",
      unconfirmedIntent: null,
      recoveryWarning: false,
    },
  );
  assert.deepEqual(
    historyDisplayStatus({ phase: "execution", status: "failed", rule: "r1", undo_state: "not_applied" }),
    {
      labelKey: "status.failed",
      fallbackKey: "status.failed",
      tone: "error",
      unconfirmedIntent: null,
      recoveryWarning: false,
    },
  );

  const now = new Date(2026, 11, 23, 15, 0, 0).getTime();
  const sameDay = new Date(2026, 11, 23, 9, 5, 0).getTime();
  const prevDay = new Date(2026, 11, 22, 18, 41, 0).getTime();
  assert.equal(formatHistoryTimestamp(sameDay, "今天", now), "今天 09:05");
  assert.equal(formatHistoryTimestamp(prevDay, "今天", now), "2026-12-22 18:41");
  assert.equal(formatHistoryTimestamp(Number.NaN, "今天", now), "");
});

test("formatLocalizedMessage translates reason keys, booleans, archive errors, and 1-based indices in zh-CN and en-US", () => {
  const repoRoot = path.resolve(import.meta.dirname, "../../../..");
  function flatten(value: object, prefix = "", out: Record<string, string> = {}) {
    for (const [k, v] of Object.entries(value)) {
      if (k === "_meta") continue;
      const full = prefix ? `${prefix}.${k}` : k;
      if (typeof v === "string") out[full] = v;
      else if (typeof v === "object" && v !== null) flatten(v, full, out);
    }
    return out;
  }

  for (const code of ["zh-CN", "en-US"] as const) {
    const raw = JSON.parse(fs.readFileSync(path.join(repoRoot, `locales/${code}.json`), "utf8"));
    const locale = { meta: raw._meta, messages: flatten(raw) };

    // 1-based condition_index (never "条件 0" or "Condition 0")
    const anyMatched = formatLocalizedMessage(locale, {
      key: "evaluator.any_matched",
      params: { condition_index: 0 },
    });
    assert.match(anyMatched, /1/);
    assert.doesNotMatch(anyMatched, /0/);

    // Template path validation reason
    const pathInvalid = formatLocalizedMessage(locale, {
      key: "template.path_invalid",
      params: { reason: "absolute_leaf_required" },
    });
    assert.doesNotMatch(pathInvalid, /absolute_leaf_required|rules\.validation/);

    // Planner rejection reason
    const overlap = formatLocalizedMessage(locale, {
      key: "planner.rejected",
      params: { reason: "source_target_overlap" },
    });
    assert.doesNotMatch(overlap, /source_target_overlap|planner\.reasons/);

    // Filesystem operation error with boolean committed flag (never raw "false" / "true")
    const fsErrFalse = formatLocalizedMessage(locale, {
      key: "fs.operation_failed",
      params: { reason: "permission_denied", committed: false },
    });
    assert.doesNotMatch(fsErrFalse, /permission_denied|false|true|fs\.reasons/i);
    assert.ok(fsErrFalse.includes(raw.common.no));

    const fsErrTrue = formatLocalizedMessage(locale, {
      key: "fs.operation_failed",
      params: { reason: "conflict", committed: true },
    });
    assert.doesNotMatch(fsErrTrue, /\b(false|true)\b|fs\.reasons/i);
    assert.ok(fsErrTrue.includes(raw.fs.reasons.conflict));
    assert.ok(fsErrTrue.includes(raw.common.yes));

    // Executor result reason
    const execResult = formatLocalizedMessage(locale, {
      key: "executor.result",
      params: { reason: "source_changed" },
    });
    assert.doesNotMatch(execResult, /source_changed|executor\.reasons/);

    // Ledger and platform errors
    const ledgerErr = formatLocalizedMessage(locale, {
      key: "ledger.operation_failed",
      params: { reason: "busy" },
    });
    assert.doesNotMatch(ledgerErr, /ledger\.reasons/);
    assert.ok(ledgerErr.includes(raw.ledger.reasons.busy));

    const platformErr = formatLocalizedMessage(locale, {
      key: "platform.operation_failed",
      params: { operation: "trash", reason: "unavailable" },
    });
    assert.doesNotMatch(platformErr, /platform\.operations|platform\.reasons/);
    assert.ok(platformErr.includes(raw.platform.operations.trash));
    assert.ok(platformErr.includes(raw.platform.reasons.unavailable));

    // Archive bomb key and template field translation
    const bomb = formatLocalizedMessage(locale, { key: "archive.bomb_suspected", params: {} });
    assert.equal(bomb, raw.archive.bomb_suspected);

    const sanitized = formatLocalizedMessage(locale, {
      key: "template.value_sanitized",
      params: { field: "filename" },
    });
    assert.ok(sanitized.includes(raw.rules.filename));

    // Missing params object handled safely
    assert.equal(
      formatLocalizedMessage(locale, { key: "journal.interval" }),
      raw.journal.interval,
    );

    // Unknown future reason never leaks "rules.validation." prefix
    const unknownReason = formatLocalizedMessage(locale, {
      key: "planner.rejected",
      params: { reason: "future_unknown_code" },
    });
    assert.doesNotMatch(unknownReason, /rules\.validation|planner\.reasons/);
    assert.ok(unknownReason.includes("future_unknown_code"));
  }
});
