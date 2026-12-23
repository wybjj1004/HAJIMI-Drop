import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import {
  backupApi,
  integrationApi,
  pickExecutableFile,
  pickFolder,
  pickImageFile,
  secretRefApi,
  startupApi,
  updaterApi,
} from "../api/dialogs.ts";
import {
  applyStagedInstaller,
  browseImagePath,
  buildUpdaterCardModel,
  createUpdaterUiState,
  failUpdaterLaunch,
  FLOATING_SIZES,
  FLOATING_STYLES,
  formatBackupRestoreMessage,
  nextRadioIndex,
  normalizeFloatingSize,
  normalizeFloatingStyle,
  normalizeProfileImages,
  pruneProfileImages,
  reconcileUpdaterCheck,
  reconcileUpdaterInfo,
  resolveScopedImage,
  syncRadioCards,
  syncTooltip,
  updateScopedImage,
} from "./preferencesHelpers.ts";
import { translator } from "../i18n/index.ts";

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

test("normalizeFloatingSize accepts free numeric sizes, legacy names, clamps range, and defaults to 104", () => {
  // 修改点(Step 1): 覆盖 36..=160 自由数值、边界钳位与旧版字符串预设兼容。
  for (const size of FLOATING_SIZES) {
    assert.equal(normalizeFloatingSize(size), size);
    assert.equal(normalizeFloatingSize(String(size)), size);
  }
  assert.equal(normalizeFloatingSize("mini"), 48);
  assert.equal(normalizeFloatingSize("compact"), 64);
  assert.equal(normalizeFloatingSize("small"), 84);
  assert.equal(normalizeFloatingSize("medium"), 104);
  assert.equal(normalizeFloatingSize("large"), 128);
  assert.equal(normalizeFloatingSize(12), 36);
  assert.equal(normalizeFloatingSize(52), 52);
  assert.equal(normalizeFloatingSize(999), 160);
  for (const invalid of [null, undefined, "", "LARGE", "xl", Number.NaN]) {
    assert.equal(normalizeFloatingSize(invalid), 104);
  }
});

test("per-profile icon scope helpers resolve, update, clear, and normalize entries", () => {
  const initial = normalizeProfileImages({
    photos: "  C:\\Icons\\photos.png ",
    "": "C:\\Icons\\ignored.bmp",
    empty: "   ",
    bad: 42,
  });
  assert.deepEqual(initial, { photos: "C:\\Icons\\photos.png" });
  assert.deepEqual(normalizeProfileImages(null), {});
  assert.deepEqual(normalizeProfileImages(["nope"]), {});

  assert.equal(resolveScopedImage("", "C:\\Icons\\global.ico", initial), "C:\\Icons\\global.ico");
  assert.equal(resolveScopedImage("photos", "C:\\Icons\\global.ico", initial), "C:\\Icons\\photos.png");
  assert.equal(resolveScopedImage("docs", "C:\\Icons\\global.ico", initial), "");

  const setProfile = updateScopedImage("docs", " C:\\Icons\\docs.jpg ", "C:\\Icons\\global.ico", initial);
  assert.equal(setProfile.globalImage, "C:\\Icons\\global.ico");
  assert.deepEqual(setProfile.profileImages, {
    photos: "C:\\Icons\\photos.png",
    docs: "C:\\Icons\\docs.jpg",
  });

  const cleared = updateScopedImage("photos", "   ", setProfile.globalImage, setProfile.profileImages);
  assert.deepEqual(cleared.profileImages, { docs: "C:\\Icons\\docs.jpg" });

  const updatedGlobal = updateScopedImage("", " C:\\Icons\\new.png ", cleared.globalImage, cleared.profileImages);
  assert.equal(updatedGlobal.globalImage, "C:\\Icons\\new.png");
  assert.deepEqual(updatedGlobal.profileImages, { docs: "C:\\Icons\\docs.jpg" });
});

test("pruneProfileImages strips deleted profile IDs and blank paths before render and save", () => {
  const available: [string, string][] = [
    ["work", "Work"],
    ["photos", "Photos"],
  ];
  const pruned = pruneProfileImages(
    {
      work: "  C:\\Icons\\work.png  ",
      deleted_profile: "C:\\Icons\\missing.png",
      photos: "   ",
      "": "C:\\Icons\\unnamed.png",
      replaced_profile: "C:\\Icons\\old.ico",
    },
    available,
  );
  assert.deepEqual(pruned, { work: "C:\\Icons\\work.png" });
  assert.deepEqual(pruneProfileImages({ stale: "C:\\gone.png" }, []), {});
});

test("formatBackupRestoreMessage formats downgraded automatic watch notice in both zh-CN and en-US", () => {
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
    const t = translator({ meta: raw._meta, messages: flatten(raw) });

    const plain = formatBackupRestoreMessage(
      { profiles_count: 2, watches_restored: 3, watches_skipped: 0, watches_downgraded: 0, language: code },
      t,
    );
    const downgraded = formatBackupRestoreMessage(
      { profiles_count: 2, watches_restored: 3, watches_skipped: 0, watches_downgraded: 2, language: code },
      t,
    );
    const both = formatBackupRestoreMessage(
      { profiles_count: 2, watches_restored: 1, watches_skipped: 4, watches_downgraded: 1, language: code },
      t,
    );

    for (const text of [plain, downgraded, both]) {
      assert.doesNotMatch(text, /\{[a-z_]+\}/i, `${code}: unreplaced placeholder in ${text}`);
      assert.doesNotMatch(text, /^settings\./, `${code}: missing locale key in ${text}`);
    }
    assert.notEqual(downgraded, plain);
    if (code === "zh-CN") {
      assert.match(downgraded, /降级为仅收集待确认/);
      assert.match(both, /跳过 4/);
      assert.match(both, /1 个自动执行/);
    } else {
      assert.match(downgraded, /downgraded to Review mode/i);
      assert.match(both, /4 missing or invalid/i);
      assert.match(both, /1 automatic watch/i);
    }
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
    if (command === "get_integration_settings") {
      return { sendto_enabled: true, sendto_cleanup_on_exit: false, portable_mode: true };
    }
    if (command === "set_sendto_enabled") {
      return (payload as { enabled: boolean }).enabled;
    }
    if (command === "set_sendto_cleanup_on_exit") {
      return (payload as { enabled: boolean }).enabled;
    }
    if (command === "export_full_backup") {
      return { path: "C:\\Backups\\hajimi.json", profiles_count: 2, watches_count: 1 };
    }
    if (command === "import_full_backup") {
      return {
        profiles_count: 2,
        watches_restored: 1,
        watches_skipped: 0,
        watches_downgraded: 1,
        language: "zh-CN",
      };
    }
    throw new Error(`unexpected command: ${command}`);
  });

  assert.equal(await pickFolder("  C:\\Inbox  "), "C:\\Inbox\\Picked");
  assert.equal(await pickFolder("   "), null);
  assert.equal(await pickImageFile(null), "C:\\Assets\\drop.bmp");
  assert.deepEqual(await startupApi.get(), { autostart: true, start_hidden: false });
  assert.equal(await startupApi.setAutostart(false), false);
  assert.equal(await startupApi.setStartHidden(true), true);
  assert.deepEqual(await integrationApi.get(), {
    sendto_enabled: true,
    sendto_cleanup_on_exit: false,
    portable_mode: true,
  });
  assert.equal(await integrationApi.setSendTo(false), false);
  assert.equal(await integrationApi.setSendToCleanup(true), true);
  assert.deepEqual(await backupApi.exportAll(), {
    path: "C:\\Backups\\hajimi.json",
    profiles_count: 2,
    watches_count: 1,
  });
  assert.deepEqual(await backupApi.importAll(), {
    profiles_count: 2,
    watches_restored: 1,
    watches_skipped: 0,
    watches_downgraded: 1,
    language: "zh-CN",
  });

  assert.deepEqual(calls, [
    ["pick_folder", { initialDir: "C:\\Inbox" }],
    ["pick_folder", { initialDir: null }],
    ["pick_image_file", { initialDir: null }],
    ["get_startup_settings", {}],
    ["set_autostart", { enabled: false }],
    ["set_start_hidden", { enabled: true }],
    ["get_integration_settings", {}],
    ["set_sendto_enabled", { enabled: false }],
    ["set_sendto_cleanup_on_exit", { enabled: true }],
    ["export_full_backup", {}],
    ["import_full_backup", {}],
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

  // Verify exact {placeholder} parity for every leaf string in both catalogs.
  const getLeaf = (obj: Record<string, unknown>, dotted: string): unknown =>
    dotted.split(".").reduce<unknown>((acc, part) => (acc as Record<string, unknown>)[part], obj);
  const placeholders = (text: string) => [...new Set(text.match(/\{[a-zA-Z0-9_]+\}/g) ?? [])].sort();
  for (const key of zhKeys) {
    if (key.startsWith("_meta.")) continue;
    const zhVal = getLeaf(zh, key);
    const enVal = getLeaf(en, key);
    assert.equal(typeof zhVal, "string", `zh-CN ${key} must be string`);
    assert.equal(typeof enVal, "string", `en-US ${key} must be string`);
    assert.deepEqual(
      placeholders(zhVal as string),
      placeholders(enVal as string),
      `placeholder mismatch for locale key ${key}`,
    );
  }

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
    "settings.floating_size",
    "settings.floating_size_hint",
    "settings.floating_size_small",
    "settings.floating_size_medium",
    "settings.floating_size_large",
    "settings.floating_image_scope",
    "settings.floating_image_scope_global",
    "settings.floating_image_scope_profile",
    "settings.floating_wheel_switch",
    "settings.floating_wheel_switch_hint",
    "settings.floating_lock_position",
    "settings.floating_lock_position_hint",
    "settings.floating_auto_hide_edge",
    "settings.floating_auto_hide_edge_hint",
    "watch.ctrl_drop_added",
    "watch.ctrl_drop_none",
    "watch.ctrl_drop_failed",
    "settings.integration_title",
    "settings.sendto",
    "settings.sendto_hint",
    "settings.sendto_cleanup_on_exit",
    "settings.sendto_cleanup_hint",
    "settings.sendto_portable_only",
    "settings.backup_title",
    "settings.backup_hint",
    "settings.backup_export",
    "settings.backup_import",
    "settings.backup_exported",
    "settings.backup_restored",
    "settings.backup_restored_with_skipped",
    "settings.backup_restored_downgraded",
    "settings.backup_restored_skipped_and_downgraded",
    "common.yes",
    "common.no",
    "settings.dialog_export_backup",
    "settings.dialog_import_backup",
    "settings.dialog_backup_filter",
    "monitor.browse_folder",
    "monitor.ignore_loading",
    "journal.date_range",
    "journal.undo_capsule_reversible",
    "journal.undo_capsule_undone",
    "journal.undo_capsule_trash",
    "journal.undo_capsule_recovery",
    "journal.undo_capsule_unsupported",
    "journal.undo_capsule_ineligible",
    "journal.undo_capsule_undo_entry",
    "backup.invalid_file",
    "backup.unsupported_version",
    "backup.invalid_profile",
    "backup.export_failed",
    "backup.restore_failed",
    "crypto.store_unavailable",
    "updater.no_staged_installer",
    "updater.launch_failed",
    "settings.dialog_pick_executable",
    "settings.dialog_exe_filter",
    "settings.preview_output_multi",
    "settings.preview_output_multi_list",
    "settings.preview_output_batch",
    "settings.preview_output_side_effect",
    "settings.updater_title",
    "settings.updater_check",
    "settings.updater_download",
    "settings.updater_launch",
    "rules.secret_dialog_title",
    "rules.placeholder_group_id3",
  ]) {
    assert.ok(zhKeys.includes(required), `missing locale key: ${required}`);
  }

  assert.equal(zh.rules.opaque_quick_hint, "主要动作属于保留的自定义动作，请展开高级选项编辑。");
  assert.equal(zh.rules.opaque_quick_hint.includes("主动作为"), false);

  const html = fs.readFileSync(path.join(repoRoot, "apps/desktop/index.html"), "utf8");
  assert.equal(/\sstyle\s*=/i.test(html), false, "index.html must not contain inline style attributes");
  assert.equal(/<style[\s>]/i.test(html), false, "index.html must not contain inline <style> tags");
  assert.equal(/\son[a-z]+\s*=/i.test(html), false, "index.html must not contain inline event handlers");

  // CSP static audit over all production frontend TypeScript sources.
  const srcDir = path.join(repoRoot, "apps/desktop/src");
  const walk = (dir: string): string[] =>
    fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
      const full = path.join(dir, entry.name);
      return entry.isDirectory() ? walk(full) : full.endsWith(".ts") && !full.endsWith(".test.ts") ? [full] : [];
    });
  for (const file of walk(srcDir)) {
    const content = fs.readFileSync(file, "utf8");
    assert.equal(
      /\b(?:innerHTML|outerHTML|insertAdjacentHTML|document\.write|eval\s*\(|new\s+Function)\b/i.test(content),
      false,
      `CSP/XSS hazard found in ${file}`,
    );
  }
});

test("M2 secretRefApi, pickExecutableFile, and updaterApi invoke exact commands with zero plaintext secret getter", async (context) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  context.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });

  // Security invariant: frontend API never exposes any secret retrieval method.
  assert.equal("get" in secretRefApi, false);

  const calls: Array<[string, unknown]> = [];
  mockIPC((command, payload) => {
    calls.push([command, payload]);
    if (command === "pick_executable_file") return "C:\\Tools\\viewer.exe";
    if (command === "has_secret_ref") return true;
    if (command === "set_secret_ref") return null;
    if (command === "delete_secret_ref") return null;
    if (command === "get_updater_info") {
      return {
        current_version: "0.2.0",
        mode: "installed",
        manifest_url: "https://updates.example.com/latest.json",
        staged_installer: null,
      };
    }
    if (command === "check_for_updates") {
      return {
        current_version: "0.2.0",
        mode: "installed",
        update_available: true,
        signature_verified: true,
        manifest: {
          schema_version: 1,
          version: "0.3.0",
          published_at: "2026-12-17",
          installer_url: "https://updates.example.com/setup.exe",
          installer_sha256: "a".repeat(64),
          portable_url: "https://updates.example.com/portable.zip",
          portable_sha256: "b".repeat(64),
          notes_url: "https://updates.example.com/notes",
        },
      };
    }
    if (command === "download_verified_installer") {
      return {
        version: "0.3.0",
        path: "C:\\AppData\\updates\\hajimi-0.3.0.exe",
        sha256: "a".repeat(64),
        size_bytes: 1024,
      };
    }
    if (command === "launch_verified_installer") return null;
    throw new Error(`unexpected command: ${command}`);
  });

  assert.equal(await pickExecutableFile(" C:\\Tools "), "C:\\Tools\\viewer.exe");
  assert.equal(await secretRefApi.has("vault-1"), true);
  await secretRefApi.set("vault-1", "test-passphrase");
  await secretRefApi.delete("vault-1");
  const info = await updaterApi.info();
  assert.equal(info.mode, "installed");
  const checked = await updaterApi.check();
  assert.equal(checked.update_available, true);
  const staged = await updaterApi.download();
  assert.equal(staged.sha256, "a".repeat(64));
  await updaterApi.launch(staged.sha256);

  assert.deepEqual(
    calls.map(([cmd]) => cmd),
    [
      "pick_executable_file",
      "has_secret_ref",
      "set_secret_ref",
      "delete_secret_ref",
      "get_updater_info",
      "check_for_updates",
      "download_verified_installer",
      "launch_verified_installer",
    ],
  );
  const downloadCall = calls.find(([cmd]) => cmd === "download_verified_installer");
  assert.deepEqual(downloadCall?.[1], {}, "IPC download must not submit an untrusted manifest");
});

test("buildUpdaterCardModel enforces offline-by-default idle state, Portable manual-only gating, and Installed staged launch", () => {
  const idle = buildUpdaterCardModel(
    createUpdaterUiState({
      current_version: "0.2.0",
      mode: "portable",
      manifest_url: "https://updates.example.com/latest.json",
      staged_installer: null,
    }),
  );
  assert.equal(idle.statusKey, "settings.updater_idle");
  assert.equal(idle.modeKey, "settings.updater_mode_portable");
  assert.equal(idle.canCheck, true);
  assert.equal(idle.canDownload, false);
  assert.equal(idle.canLaunch, false);

  const manifest = {
    schema_version: 1,
    version: "0.3.0",
    published_at: "2026-12-17",
    installer_url: "https://updates.example.com/setup.exe",
    installer_sha256: "a".repeat(64),
    portable_url: "https://updates.example.com/portable.zip",
    portable_sha256: "b".repeat(64),
    notes_url: "https://updates.example.com/notes",
  };

  // Portable mode NEVER allows download or launch, only displays manual URL + SHA-256.
  const portableAvailable = buildUpdaterCardModel({
    ...createUpdaterUiState(),
    checkResult: {
      current_version: "0.2.0",
      mode: "portable",
      update_available: true,
      signature_verified: true,
      manifest,
    },
  });
  assert.equal(portableAvailable.canDownload, false);
  assert.equal(portableAvailable.canLaunch, false);
  assert.equal(portableAvailable.showPortableManual, true);
  assert.equal(portableAvailable.portableUrl, manifest.portable_url);
  assert.equal(portableAvailable.portableSha256, manifest.portable_sha256);

  // Installed mode transitions: available -> download allowed -> staged -> launch allowed.
  const installedAvailableState = {
    ...createUpdaterUiState(),
    checkResult: {
      current_version: "0.2.0",
      mode: "installed" as const,
      update_available: true,
      signature_verified: true,
      manifest,
    },
  };
  const beforeDownload = buildUpdaterCardModel(installedAvailableState);
  assert.equal(beforeDownload.canDownload, true);
  assert.equal(beforeDownload.canLaunch, false);
  assert.equal(beforeDownload.showPortableManual, false);

  const afterDownload = buildUpdaterCardModel(
    applyStagedInstaller(installedAvailableState, {
      version: "0.3.0",
      path: "C:\\AppData\\updates\\setup.exe",
      sha256: manifest.installer_sha256,
      size_bytes: 2048,
    }),
  );
  assert.equal(afterDownload.canDownload, false);
  assert.equal(afterDownload.canLaunch, true);
  assert.equal(afterDownload.statusKey, "settings.updater_staged_ready");
  assert.equal(afterDownload.installerSha256, manifest.installer_sha256);
});
test("updater state clears stale installer on changed manifest and failed launch", () => {
  const state = createUpdaterUiState({ current_version:"0.1.0", mode:"installed", manifest_url:"https://updates.example.invalid", staged_installer:{version:"0.2.0",sha256:"a",size_bytes:1} });
  const info = reconcileUpdaterInfo(state, {...state.info!, staged_installer:null});
  assert.equal(info.staged, null);
  const result:any = {current_version:"0.1.0",mode:"installed",update_available:true,signature_verified:true,manifest:{installer_sha256:"b"}};
  assert.equal(reconcileUpdaterCheck(state,result).staged,null);
  assert.equal(failUpdaterLaunch(state).staged,null);
});
