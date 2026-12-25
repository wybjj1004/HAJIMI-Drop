// 修改点(S7-02): 轻量暂存篮 IPC 封装
import { invoke } from "@tauri-apps/api/core";
import type { DropPreview } from "./index";

export type BasketItem = {
  path: string;
  is_dir: boolean;
  size: number;
};

export type BasketSnapshot = {
  collecting: boolean;
  items: BasketItem[];
  max_items: number;
  last_add: { added: number; duplicates: number; skipped: number; truncated: boolean } | null;
};

export const basketApi = {
  get: () => invoke<BasketSnapshot>("get_basket"),
  setCollecting: (collecting: boolean) => invoke<BasketSnapshot>("set_basket_collecting", { collecting }),
  addPaths: (paths: string[]) => invoke<BasketSnapshot>("add_basket_paths", { paths }),
  removePath: (path: string) => invoke<BasketSnapshot>("remove_basket_path", { path }),
  clear: () => invoke<BasketSnapshot>("clear_basket"),
  flushToPreview: () => invoke<DropPreview>("flush_basket_to_preview"),
};

// A host change event can arrive before the initiating IPC returns. Read once
// afterwards so a simultaneous floating drop is not lost to the command reply.
export function createBasketSync(
  read: () => Promise<BasketSnapshot>,
  apply: (snapshot: BasketSnapshot) => void,
  failed: (error: unknown) => void,
) {
  let generation = 0;
  let writing = false;
  let reload = false;

  async function load() {
    if (writing) {
      reload = true;
      return;
    }
    const id = ++generation;
    try {
      const next = await read();
      if (id !== generation) return;
      if (writing) reload = true;
      else apply(next);
    } catch (error) {
      if (id === generation && !writing) failed(error);
    }
  }

  async function mutate(task: () => Promise<BasketSnapshot | null>) {
    if (writing) return;
    writing = true;
    try {
      const next = await task();
      if (next) {
        ++generation;
        apply(next);
      }
    } finally {
      writing = false;
      if (reload) {
        reload = false;
        await load();
      }
    }
  }

  return { load, mutate };
}
