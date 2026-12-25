// 修改点(S7-01 测试): 验证去重默认勾选、最后一份原件保护守卫与 IPC 命令名
import assert from "node:assert/strict";
import { test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import {
  createDefaultDedupSelection,
  dedupApi,
  summarizeDedupSelection,
  toggleDedupSelection,
  type DedupReport,
} from "./dedup.ts";

const sampleReport: DedupReport = {
  scan_id: "scan-42",
  scanned_files: 5,
  skipped_entries: 1,
  truncated: false,
  total_duplicate_files: 3,
  total_reclaimable_bytes: 500,
  groups: [
    {
      sha256: "a".repeat(64),
      size: 200,
      reclaimable_bytes: 400,
      files: [
        { path: "D:\\Photos\\a.jpg", size: 200, modified_ms: 1000, recommended_keep: true },
        { path: "D:\\Photos\\a_copy1.jpg", size: 200, modified_ms: 2000, recommended_keep: false },
        { path: "D:\\Photos\\a_copy2.jpg", size: 200, modified_ms: 3000, recommended_keep: false },
      ],
    },
    {
      sha256: "b".repeat(64),
      size: 100,
      reclaimable_bytes: 100,
      files: [
        { path: "D:\\Docs\\orig.pdf", size: 100, modified_ms: 1000, recommended_keep: true },
        { path: "D:\\Docs\\dup.pdf", size: 100, modified_ms: 2000, recommended_keep: false },
      ],
    },
  ],
};

test("default dedup selection keeps recommended originals and blocks checking the last copy", () => {
  const initial = createDefaultDedupSelection(sampleReport);
  assert.deepEqual([...initial].sort(), [
    "D:\\Docs\\dup.pdf",
    "D:\\Photos\\a_copy1.jpg",
    "D:\\Photos\\a_copy2.jpg",
  ]);
  assert.deepEqual(summarizeDedupSelection(sampleReport, initial), {
    count: 3,
    bytes: 500,
    paths: ["D:\\Photos\\a_copy1.jpg", "D:\\Photos\\a_copy2.jpg", "D:\\Docs\\dup.pdf"],
  });

  // 试图勾选该组唯一未勾选的原件必须被拦截
  const blocked = toggleDedupSelection(sampleReport, initial, "D:\\Docs\\orig.pdf");
  assert.equal(blocked.blockedLastKeep, true);
  assert.equal(blocked.next.has("D:\\Docs\\orig.pdf"), false);

  // 先取消勾选副本，再勾选原件（改留副本）应允许
  const unchecked = toggleDedupSelection(sampleReport, initial, "D:\\Docs\\dup.pdf");
  assert.equal(unchecked.blockedLastKeep, false);
  const swapped = toggleDedupSelection(sampleReport, unchecked.next, "D:\\Docs\\orig.pdf");
  assert.equal(swapped.blockedLastKeep, false);
  assert.equal(swapped.next.has("D:\\Docs\\orig.pdf"), true);
  assert.equal(swapped.next.has("D:\\Docs\\dup.pdf"), false);

  // 兜底防御：就算外部强行构造全选集合，summarizeDedupSelection 也不会把整组提交清理
  const unsafeAll = new Set(["D:\\Docs\\orig.pdf", "D:\\Docs\\dup.pdf"]);
  assert.deepEqual(summarizeDedupSelection(sampleReport, unsafeAll), {
    count: 0,
    bytes: 0,
    paths: [],
  });
});

test("dedupApi invokes exact Tauri commands and payloads", async () => {
  (globalThis as { window?: unknown }).window ??= globalThis;
  const calls: Array<{ cmd: string; args: unknown }> = [];
  mockIPC((cmd, args) => {
    calls.push({ cmd, args });
    if (cmd === "cancel_dedup_scan") return;
    if (cmd === "scan_duplicates") return sampleReport;
    if (cmd === "trash_duplicates") {
      return { run_id: 7, trashed: 1, failed: 0, skipped: 0, reclaimed_bytes: 100 };
    }
    throw new Error(`unexpected command ${cmd}`);
  });
  try {
    const report = await dedupApi.scan(["D:\\Photos"], true, 1024);
    assert.equal(report.groups.length, 2);
    const summary = await dedupApi.trash(report.scan_id, ["D:\\Docs\\dup.pdf"]);
    assert.equal(summary.trashed, 1);
    await dedupApi.cancelScan();
    assert.deepEqual(calls, [
      { cmd: "scan_duplicates", args: { roots: ["D:\\Photos"], recursive: true, minBytes: 1024 } },
      { cmd: "trash_duplicates", args: { scanId: "scan-42", paths: ["D:\\Docs\\dup.pdf"] } },
      { cmd: "cancel_dedup_scan", args: {} },
    ]);
  } finally {
    clearMocks();
  }
});
