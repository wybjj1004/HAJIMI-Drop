import assert from "node:assert/strict";
import { test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { listLocales, loadLocale, translator } from "./index.ts";

const meta = { code: "ja-JP", name: "Japanese", native_name: "日本語" };
const locale = {
  meta,
  messages: {
    "app.name": "<b>はじみ</b>",
    "settings.title": "{app} の設定",
    "test.params": "{n} {name} {active} {name} {missing} {constructor}",
    "test.json": "{value} {empty}",
  },
};

test("the title treats a translated app name as plain text", () => {
  const t = translator(locale);
  assert.equal(t("settings.title", { app: t("app.name") }), "<b>はじみ</b> の設定");
});

test("interpolates own parameters once and preserves missing tokens", () => {
  const t = translator(locale);
  const params = { n: 0, active: false, name: "{n} $&" };
  assert.equal(t("test.params", params), "0 {n} $& false {n} $& {missing} {constructor}");
  assert.equal(t("test.json", { value: [1, "a"], empty: null }), '[1,"a"] null');
  assert.equal(t("unknown"), "unknown");
  assert.equal(t("__proto__"), "__proto__");
});

test("uses the registered command names and reloads without resetting the choice", async (context) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  context.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });
  mockIPC((command, payload) => {
    if (command === "list_locales") return [meta];
    if (command === "load_locale") {
      const { code } = payload as { code?: string };
      if (code === undefined) return locale;
      if (code === "en-US") return { ...locale, meta: { ...meta, code } };
    }
    throw new Error("unavailable");
  });
  assert.deepEqual(await listLocales(), [meta]);
  assert.equal((await loadLocale()).meta.code, "ja-JP");
  assert.equal((await loadLocale("en-US")).meta.code, "en-US");
  await assert.rejects(loadLocale("missing"), /unavailable/);
});
