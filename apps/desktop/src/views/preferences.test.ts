import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { pickFolder, pickImageFile, startupApi } from "../api/dialogs.ts";
import {
  browseImagePath,
  FLOATING_STYLES,
  nextRadioIndex,
  normalizeFloatingStyle,
  syncRadioCards,
  syncTooltip,
} from "./preferencesHelpers.ts";

function collectKeys(value: unknown, prefix = ""): string[] {
  if (typeof value !== "object" || value === null) return [];
  const keys: string[] = [];
  for (const [k, v] of Object.entries(value)) {
    const full = prefix ? `${prefix}.${k}` : k;
    if (typeof v === "object" && v !== null) {
      keys.push(...collectKeys(v, full));
    } else {
      keys.push(full);
    }
  }
  return keys.sort();
}

test("normalizeFloatingStyle accepts all 4 Win32 styles and defaults to glass", () => {
  for (const style of FLOATING_STYLES) {
    assert.equal(normalizeFloatingStyle(style), style);
  }
  for (const invalid of [null, undefined, "", "GLASS", "unknown", 123]) {
    assert.equal(normalizeFloatingStyle(invalid), "glass");
  }
});

test("syncRadioCards updates checked state and roving tabindex for theme and floating style cards", () => {
  const cards = ["system", "light", "dark"].map((value) => ({
    value,
    checked: false,
    tabIndex: -1,
    setChecked(next: boolean) {
      this.checked = next;
    },
    setTabIndex(next: number) {
      this.tabIndex = next;
    },
  }));

  syncRadioCards(cards, "dark");
  assert.deepEqual(
    cards.map((c) => [c.value, c.checked, c.tabIndex]),
    [
      ["system", false, -1],
      ["light", false, -1],
      ["dark", true, 0],
    ],
  );

  syncRadioCards(cards, "missing");
  assert.deepEqual(
    cards.map((c) => [c.value, c.checked, c.tabIndex]),
    [
      ["system", true, 0],
      ["light", false, -1],
      ["dark", false, -1],
    ],
  );
});

test("nextRadioIndex wraps arrow keys and supports Home/End", () => {
  assert.equal(nextRadioIndex(0, 4, "ArrowRight"), 1);
  assert.equal(nextRadioIndex(3, 4, "ArrowDown"), 0);
  assert.equal(nextRadioIndex(0, 4, "ArrowLeft"), 3);
  assert.equal(nextRadioIndex(2, 4, "ArrowUp"), 1);
  assert.equal(nextRadioIndex(2, 4, "Home"), 0);
  assert.equal(nextRadioIndex(1, 4, "End"), 3);
  assert.equal(nextRadioIndex(1, 4, "Enter"), null);
  assert.equal(nextRadioIndex(0, 0, "ArrowRight"), null);
});

test("syncTooltip binds popover text and accessible trigger labels", () => {
  let popover = "";
  let ariaLabel = "";
  let title = "";
  syncTooltip(
    {
      setText: (text) => {
        popover = text;
      },
      setTriggerLabel: (label, tip) => {
        ariaLabel = label;
        title = tip;
      },
    },
    "查看说明",
    "选择深色、浅色，或跟随 Windows 系统主题。",
  );
  assert.equal(popover, "选择深色、浅色，或跟随 Windows 系统主题。");
  assert.equal(ariaLabel, "查看说明");
  assert.equal(title, "选择深色、浅色，或跟随 Windows 系统主题。");
});

test("dialog and startup IPC helpers invoke exact Tauri command names", async (context) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  context.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });

  const calls: Array<[string, unknown]> = [];
  mockIPC((command, payload) => {
    calls.push([command, payload]);
    if (command === "pick_folder") {
      const { initialDir } = payload as { initialDir: string | null };
      return initialDir ? `${initialDir}\\Picked` : null;
    }
    if (command === "pick_image_file") {
      return "C:\\Assets\\drop.bmp";
    }
    if (command === "get_startup_settings") {
      return { autostart: true, start_hidden: false };
    }
    if (command === "set_autostart") {
      return (payload as { enabled: boolean }).enabled;
    }
    if (command === "set_start_hidden") {
      return (payload as { enabled: boolean }).enabled;
    }
    throw new Error(`unexpected command: ${command}`);
  });

  assert.equal(await pickFolder("  C:\\Inbox  "), "C:\\Inbox\\Picked");
  assert.equal(await pickFolder("   "), null);
  assert.equal(await pickImageFile(null), "C:\\Assets\\drop.bmp");
  assert.deepEqual(await startupApi.get(), { autostart: true, start_hidden: false });
  assert.equal(await startupApi.setAutostart(false), false);
  assert.equal(await startupApi.setStartHidden(true), true);

  assert.deepEqual(calls, [
    ["pick_folder", { initialDir: "C:\\Inbox" }],
    ["pick_folder", { initialDir: null }],
    ["pick_image_file", { initialDir: null }],
    ["get_startup_settings", {}],
    ["set_autostart", { enabled: false }],
    ["set_start_hidden", { enabled: true }],
  ]);
});

test("browseImagePath updates only when user selects a file and preserves value on cancel", async () => {
  const chosen = await browseImagePath("C:\\Old\\a.bmp", async (initial) => {
    assert.equal(initial, "C:\\Old\\a.bmp");
    return "C:\\New\\target.bmp";
  });
  assert.deepEqual(chosen, { path: "C:\\New\\target.bmp", updated: true });

  const cancelled = await browseImagePath("C:\\Old\\a.bmp", async () => null);
  assert.deepEqual(cancelled, { path: "C:\\Old\\a.bmp", updated: false });
});

test("zh-CN and en-US locale catalogs have identical keys and index.html stays CSP-clean", () => {
  const repoRoot = path.resolve(import.meta.dirname, "../../../..");
  const zh = JSON.parse(fs.readFileSync(path.join(repoRoot, "locales/zh-CN.json"), "utf8"));
  const en = JSON.parse(fs.readFileSync(path.join(repoRoot, "locales/en-US.json"), "utf8"));
  const zhKeys = collectKeys(zh);
  const enKeys = collectKeys(en);
  assert.deepEqual(zhKeys, enKeys);

  for (const required of [
    "settings.browse",
    "settings.info_tip",
    "settings.autostart",
    "settings.autostart_hint",
    "settings.start_hidden",
    "settings.start_hidden_hint",
    "settings.dialog_pick_folder",
    "settings.dialog_pick_image",
    "settings.dialog_image_filter",
  ]) {
    assert.ok(zhKeys.includes(required), `missing locale key: ${required}`);
  }

  const html = fs.readFileSync(path.join(repoRoot, "apps/desktop/index.html"), "utf8");
  assert.equal(/\sstyle\s*=/i.test(html), false, "index.html must not contain inline style attributes");
  assert.equal(/<style[\s>]/i.test(html), false, "index.html must not contain inline <style> tags");
  assert.equal(/\son[a-z]+\s*=/i.test(html), false, "index.html must not contain inline event handlers");
});
