// 修改点(S7-02 测试): 验证暂存篮全部 IPC 命令名与载荷结构
import assert from "node:assert/strict";
import { test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { basketApi, type BasketSnapshot } from "./basket.ts";

const emptySnap: BasketSnapshot = { collecting: false, items: [], max_items: 500 };

test("basketApi invokes exact Tauri commands and payloads", async () => {
  (globalThis as { window?: unknown }).window ??= globalThis;
  const calls: Array<{ cmd: string; args: unknown }> = [];
  mockIPC((cmd, args) => {
    calls.push({ cmd, args });
    if (cmd === "flush_basket_to_preview") {
      return {
        id: "drop-1",
        profile_id: "main",
        profile_name: "Main",
        chains: [],
      };
    }
    return { ...emptySnap, collecting: cmd === "set_basket_collecting" };
  });
  try {
    await basketApi.get();
    await basketApi.setCollecting(true);
    await basketApi.addPaths(["D:\\A\\1.txt"]);
    await basketApi.removePath("D:\\A\\1.txt");
    await basketApi.clear();
    const preview = await basketApi.flushToPreview();
    assert.equal(preview.id, "drop-1");
    assert.deepEqual(calls, [
      { cmd: "get_basket", args: {} },
      { cmd: "set_basket_collecting", args: { collecting: true } },
      { cmd: "add_basket_paths", args: { paths: ["D:\\A\\1.txt"] } },
      { cmd: "remove_basket_path", args: { path: "D:\\A\\1.txt" } },
      { cmd: "clear_basket", args: {} },
      { cmd: "flush_basket_to_preview", args: {} },
    ]);
  } finally {
    clearMocks();
  }
});
