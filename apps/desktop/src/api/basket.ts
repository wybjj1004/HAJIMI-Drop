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
};

export const basketApi = {
  get: () => invoke<BasketSnapshot>("get_basket"),
  setCollecting: (collecting: boolean) => invoke<BasketSnapshot>("set_basket_collecting", { collecting }),
  addPaths: (paths: string[]) => invoke<BasketSnapshot>("add_basket_paths", { paths }),
  removePath: (path: string) => invoke<BasketSnapshot>("remove_basket_path", { path }),
  clear: () => invoke<BasketSnapshot>("clear_basket"),
  flushToPreview: () => invoke<DropPreview>("flush_basket_to_preview"),
};
