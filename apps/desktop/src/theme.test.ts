import assert from "node:assert/strict";
import { test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import {
  applyThemeToDocument,
  loadTheme,
  normalizeTheme,
  saveTheme,
  setTheme,
  syncWindowTheme,
  THEME_STORAGE_KEY,
} from "./theme.ts";

function memoryStorage() {
  const map = new Map<string, string>();
  return {
    map,
    getItem: (key: string) => map.get(key) ?? null,
    setItem: (key: string, value: string) => {
      map.set(key, value);
    },
  };
}

test("normalizeTheme accepts system/dark/light and falls back to system", () => {
  assert.equal(normalizeTheme("system"), "system");
  assert.equal(normalizeTheme("dark"), "dark");
  assert.equal(normalizeTheme("light"), "light");
  for (const invalid of [null, undefined, "", "DARK", "auto", 42, {}]) {
    assert.equal(normalizeTheme(invalid), "system");
  }
});

test("loadTheme and saveTheme round-trip and tolerate unavailable storage", () => {
  const storage = memoryStorage();
  assert.equal(loadTheme(storage), "system");
  assert.equal(saveTheme("dark", storage), true);
  assert.equal(storage.map.get(THEME_STORAGE_KEY), "dark");
  assert.equal(loadTheme(storage), "dark");

  storage.map.set(THEME_STORAGE_KEY, "corrupted");
  assert.equal(loadTheme(storage), "system");

  const broken = {
    getItem: () => {
      throw new Error("denied");
    },
    setItem: () => {
      throw new Error("denied");
    },
  };
  assert.equal(loadTheme(broken), "system");
  assert.equal(saveTheme("light", broken), false);
});

test("applyThemeToDocument updates data-theme without inline styles", () => {
  const attrs = new Map<string, string>();
  const target = {
    setAttribute: (name: string, value: string) => {
      attrs.set(name, value);
    },
  };
  assert.equal(applyThemeToDocument("light", target), "light");
  assert.equal(attrs.get("data-theme"), "light");
  assert.equal(applyThemeToDocument("unknown", target), "system");
  assert.equal(attrs.get("data-theme"), "system");
});

test("syncWindowTheme invokes set_window_theme and swallows IPC errors", async (context) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  context.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });
  const calls: unknown[] = [];
  mockIPC((command, payload) => {
    calls.push([command, payload]);
    if (command === "set_window_theme") {
      const { theme } = payload as { theme: string };
      if (theme === "dark") return null;
      throw new Error("offline");
    }
    throw new Error("unexpected");
  });
  assert.equal(await syncWindowTheme("dark"), true);
  assert.equal(await syncWindowTheme("light"), false);
  assert.deepEqual(calls, [
    ["set_window_theme", { theme: "dark" }],
    ["set_window_theme", { theme: "light" }],
  ]);
});

test("setTheme applies attribute, persists mode, and syncs native window theme", async () => {
  const storage = memoryStorage();
  const attrs = new Map<string, string>();
  const synced: string[] = [];
  const mode = await setTheme("dark", {
    storage,
    root: { setAttribute: (k, v) => void attrs.set(k, v) },
    send: async (command, args) => {
      assert.equal(command, "set_window_theme");
      synced.push(args.theme);
    },
  });
  assert.equal(mode, "dark");
  assert.equal(attrs.get("data-theme"), "dark");
  assert.equal(storage.map.get(THEME_STORAGE_KEY), "dark");
  assert.deepEqual(synced, ["dark"]);
});
