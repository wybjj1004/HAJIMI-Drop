// 修改点(S7-02 测试): 验证暂存篮全部 IPC 命令名与载荷结构
import assert from "node:assert/strict";
import { test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { basketApi, createBasketSync, type BasketSnapshot } from "./basket.ts";

const emptySnap: BasketSnapshot = { collecting: false, items: [], max_items: 500, last_add: null };
const fail = (error: unknown) => { throw error; };

test("a late basket read cannot undo a newer change", async () => {
  let finish!: (snap: BasketSnapshot) => void;
  const old = new Promise<BasketSnapshot>((resolve) => { finish = resolve; });
  const seen: BasketSnapshot[] = [];
  const sync = createBasketSync(() => old, (snap) => seen.push(snap), fail);
  const loading = sync.load();
  const enabled = { ...emptySnap, collecting: true };
  await sync.mutate(async () => enabled);
  finish(emptySnap);
  await loading;
  assert.deepEqual(seen, [enabled]);
});

test("drops during a mutation trigger one fresh read, even if the picker is cancelled", async () => {
  let cancel!: (value: null) => void;
  const picker = new Promise<null>((resolve) => { cancel = resolve; });
  const seen: BasketSnapshot[] = [];
  const added = { ...emptySnap, items: [{ path: "D:\\a.txt", is_dir: false, size: 4 }] };
  const sync = createBasketSync(async () => added, (snap) => seen.push(snap), fail);
  const picking = sync.mutate(() => picker);
  await sync.load();
  await sync.load();
  assert.deepEqual(seen, []);
  cancel(null);
  await picking;
  assert.deepEqual(seen, [added]);
});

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
