import assert from "node:assert/strict";
import { test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import {
  action,
  condition,
  decodeFile,
  encode,
  loadProfileEditorWithDraft,
  move,
  newRule,
  parse,
  PROFILE_DRAFT_KEY,
  ProfileEditor,
  writeProfileDraft,
  type DraftStorage,
} from "./profiles.ts";

const saved = {
  profiles: [["z", "Docs"], ["a", "Other"]] as [string, string][],
  path: "profile.json",
  json: '{"schema_version":1,"id":"z","name":"Docs","rules":[]}',
};

test("moving rules preserves filter, continuation, and action order across serialization", () => {
  const profile = parse(saved.json);
  const a = newRule(profile, "A");
  profile.rules.push(a);
  const b = newRule(profile, "B");
  profile.rules.push(b);
  assert.notEqual(a.id, b.id);
  assert.equal(a.continue_matching, false);
  b.continue_matching = true;
  b.filter_mode = "none";
  b.conditions = [condition("path_glob"), condition("size")];
  b.actions = [action("rename"), action("copy"), action("move")];
  move(profile.rules, 1, 0);
  const result = parse(encode(profile));
  assert.deepEqual(result.rules.map((r) => r.name), ["B", "A"]);
  assert.equal(result.rules[0].filter_mode, "none");
  assert.equal(result.rules[0].continue_matching, true);
  assert.deepEqual(result.rules[0].actions.map((a) => a.type), ["rename", "copy", "move"]);
  assert.equal(result.rules[0].actions[1].continue_with, "original");
  assert.equal(action("delete").permanent, false);
});

test("handwritten integer bounds, opaque actions, lists and line breaks survive editing", () => {
  const raw =
    '{"schema_version":1,"name":"P","id":"p","rules":[{"enabled":false,"id":"x","name":"X","conditions":[{"type":"size","bytes":18446744073709551615},{"type":"extension","values":["a,b"," c "]},{"type":"text_contains","value":"one\\r\\ntwo"}],"actions":[{"type":"future","options":{"epoch":-9223372036854775808}}]}]}';
  const p = parse(raw);
  p.name = "edit";
  assert.equal(encode(p), raw.replace('"P"', '"edit"'));
  assert.equal(encode(parse(encode(p))), encode(p));
});

test("discard is explicit and a dirty draft blocks selection, replacement and late IPC", async (t) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  t.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });
  const calls: string[] = [];
  mockIPC((cmd, args) => {
    calls.push(cmd);
    if (cmd === "save_profile") {
      assert.equal((args as { expected: string }).expected, saved.json);
      throw { key: "rules.changed", params: {} };
    }
    return saved;
  });
  const editor = new ProfileEditor(saved);
  editor.draft!.name = "unsaved";
  const recovered = new ProfileEditor(saved, editor.backup());
  assert.equal(recovered.draft!.name, "unsaved");
  await assert.rejects(editor.select("a"));
  await assert.rejects(editor.preview("x", true));
  assert.throws(() => editor.create("Other"));
  await assert.rejects(editor.save());
  assert.deepEqual(calls, ["save_profile", "get_profiles"]);
  assert.equal(editor.draft!.name, "unsaved");
  editor.discard();
  assert.equal(editor.conflict, false);
  assert.equal(editor.draft!.name, "Docs");
  await editor.select("a");
  assert.deepEqual(calls, ["save_profile", "get_profiles", "select_profile"]);
});

test("an empty catalog can create its first profile and export the saved snapshot", async (t) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  t.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });
  const editor = new ProfileEditor({ json: null, profiles: [], path: null });
  assert.equal(editor.dirty, false);
  editor.create("Docs");
  mockIPC((cmd, payload) => {
    if (cmd === "save_profile") {
      assert.equal((payload as { expected: null }).expected, null);
      return saved;
    }
    assert.equal(cmd, "export_profile");
    assert.deepEqual(payload, { expected: saved.json });
    return "export-1.json";
  });
  await editor.save();
  assert.equal(await editor.export(), "export-1.json");
});

test("previewing or cancelling an INI cannot save it, confirmation creates a separate copy", async (t) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  t.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });
  const calls: string[] = [];
  mockIPC((cmd, args) => {
    calls.push(cmd);
    if (cmd === "preview_profile_import") {
      assert.deepEqual(args, { legacy: true, text: "[A]" });
      return {
        json: saved.json,
        warnings: [{ entry_index: 0, message: { key: "legacy_import.review_required", params: {} } }],
      };
    }
    const body = args as { json: string; create: boolean };
    assert.equal(body.create, true);
    assert.notEqual(parse(body.json).id, "z");
    return { ...saved, json: body.json };
  });
  const e = new ProfileEditor(saved);
  await e.preview("[A]", true);
  assert.equal(e.importing?.warnings.length, 1);
  e.discard();
  await e.preview("[A]", true);
  assert.deepEqual(calls, ["preview_profile_import", "preview_profile_import"]);
  await e.save();
  assert.equal(calls.at(-1), "save_profile");
  assert.equal(e.dirty, false);
});

test("file decoding supports UTF-16 BOM legacy files and rejects corrupt UTF-8", () => {
  assert.equal(decodeFile(Uint8Array.of(255, 254, 91, 0, 45, 78, 93, 0)), "[中]");
  assert.throws(() => decodeFile(Uint8Array.of(255, 254, 0)));
  assert.throws(() => decodeFile(Uint8Array.of(255, 255)));
});

test("stale autosave recovery forks the draft instead of replacing a newer profile", () => {
  const editor = new ProfileEditor(saved);
  editor.draft!.name = "old changes";
  const backup = editor.backup();
  const restoredState = { ...saved, json: saved.json!.replace("Docs", "replacement") };
  const restored = new ProfileEditor(restoredState, backup);
  assert.equal(restored.creating, true);
  assert.notEqual(restored.draft!.id, "z");
  assert.equal(restored.draft!.name, "old changes");
  restored.discard();
  assert.equal(restored.draft!.name, "replacement");
});

test("both languages label every rule control, condition, action and migration warning", async () => {
  const { readFileSync } = await import("node:fs");
  for (const code of ["en-US", "zh-CN"]) {
    const locale = JSON.parse(readFileSync(new URL(`../../../../locales/${code}.json`, import.meta.url), "utf8"));
    for (
      const key of [
        "title",
        "profile",
        "new_profile",
        "save",
        "discard",
        "export",
        "import_result",
        "import_confirm",
        "import_cancel",
        "import_legacy",
        "import_json",
        "draft_conflict",
        "fork_draft",
        "placeholder_help",
        "rule_add",
        "rule_remove",
        "rule_up",
        "rule_down",
        "condition_add",
        "condition_remove",
        "action_add",
        "action_remove",
        "target_kind",
        "filter_mode",
        "continue_matching",
        "enabled",
        "conditions",
        "actions",
        "rule_name",
        "rule_id",
        "profile_name",
        "profile_id",
        "dirty_warning",
      ]
    ) assert.equal(typeof locale.rules[key], "string", `${code}:${key}`);
    for (
      const key of [
        "name_glob",
        "name_regex",
        "extension",
        "path_glob",
        "size",
        "date",
        "attribute",
        "hash_sha256",
        "text_contains",
        "exif",
        "audio_tag",
      ]
    ) assert.ok(locale.rules.condition[key], `${code}:condition:${key}`);
    for (
      const key of [
        "wire_variant_and_priority_require_review",
        "unsupported_field",
        "unknown_state",
        "unsupported_rules",
        "unsupported_or_missing_rules",
        "unsafe_unknown_or_incomplete_action",
        "legacy_rc4_crypto_unsupported",
        "high_risk_action_requires_review",
        "import_disabled_pending_review",
        "profile_metadata_not_imported",
      ]
    ) assert.ok(locale.rules.import[key], `${code}:import:${key}`);
    for (
      const key of [
        "move",
        "copy",
        "rename",
        "delete_trash",
        "delete_permanent",
        "ignore",
        "compress",
        "extract",
        "encrypt",
        "decrypt",
        "split",
        "join",
        "create_shortcut",
        "copy_to_clipboard",
        "change_properties",
        "print",
        "open_with",
        "create_list",
        "create_playlist",
        "create_gallery",
        "unsupported",
      ]
    ) assert.ok(locale.action[key], `${code}:action:${key}`);
  }
});

for (const resolution of ["discard", "fork"]) {
  test(`conflict survives repeated WebView recreation until ${resolution}`, async (t) => {
    Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
    t.after(() => {
      clearMocks();
      Reflect.deleteProperty(globalThis, "window");
    });
    const newer = { ...saved, json: saved.json.replace("Docs", "Remote") };
    const writes: { expected: string; create: boolean; json: string }[] = [];
    mockIPC((cmd, args) => {
      if (cmd === "get_profiles") return newer;
      if (cmd === "preview_profile_import") return { json: saved.json, warnings: [] };
      assert.equal(cmd, "save_profile");
      writes.push(args as typeof writes[number]);
      if (writes.length === 1) throw { key: "rules.changed", params: {} };
      return { ...newer, json: writes[1].json };
    });
    let editor = new ProfileEditor(saved);
    editor.draft!.name = "Local";
    await assert.rejects(editor.save());
    for (let i = 0; i < 3; i++) {
      editor = new ProfileEditor(newer, editor.backup());
      assert.equal(editor.conflict, true);
      await assert.rejects(editor.save(), /rules.conflict/);
      assert.equal(writes.length, 1);
    }
    if (resolution === "discard") {
      editor.discard();
      assert.equal(editor.draft!.name, "Remote");
      assert.equal(editor.conflict, false);
      editor.draft!.name = "fresh";
    } else editor.forkDraft();
    await editor.save();
    assert.equal(writes[1].expected, newer.json);
    assert.equal(writes[1].create, resolution === "fork");
    const submitted = parse(writes[1].json);
    assert.equal(submitted.name, resolution === "fork" ? "Local" : "fresh");
    assert.equal(submitted.id === "z", resolution === "discard");
    await editor.preview("[A]", true);
    assert.ok(editor.importing);
  });
}

test("save conflict refreshes the base without discarding draft until explicit fork", async (t) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  t.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });
  const changed = { ...saved, json: saved.json!.replace("Docs", "changed") };
  const calls: string[] = [];
  mockIPC((cmd, args) => {
    calls.push(cmd);
    if (cmd === "save_profile" && calls.filter((v) => v === "save_profile").length === 1) {
      throw { key: "rules.changed", params: {} };
    }
    if (cmd === "get_profiles") return changed;
    if (cmd === "select_profile") return { ...changed, json: changed.json!.replace("changed", "Other") };
    if (cmd === "save_profile") return { ...saved, json: (args as { json: string }).json };
    throw new Error(cmd);
  });
  const editor = new ProfileEditor(saved);
  editor.draft!.name = "valuable local draft";
  await assert.rejects(editor.save());
  assert.equal(editor.state.json, changed.json);
  assert.equal(editor.draft!.name, "valuable local draft");
  await assert.rejects(editor.save(), /rules.conflict/);
  editor.forkDraft();
  assert.equal(editor.creating, true);
  assert.notEqual(editor.draft!.id, "z");
  await editor.save();
  assert.deepEqual(calls, ["save_profile", "get_profiles", "save_profile"]);
});

test("an edited import preview restores its warnings and still requires confirmation", async (t) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  t.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });
  mockIPC((cmd) => {
    assert.equal(cmd, "preview_profile_import");
    return {
      json: saved.json,
      warnings: [{
        entry_index: 0,
        message: { key: "legacy_import.review_required", params: { reason: "unknown_state" } },
      }],
    };
  });
  const editor = new ProfileEditor(saved);
  await editor.preview("[A]", true);
  editor.draft!.name = "edited";
  const restored = new ProfileEditor(saved, editor.backup());
  assert.equal(restored.draft!.name, "edited");
  assert.deepEqual(restored.importing, editor.importing);
  restored.discard();
  assert.equal(restored.backup(), null);
});

test("preview fields and nested validation errors use the active locale", async () => {
  const { readFileSync } = await import("node:fs");
  const { profileText } = await import("./profileText.ts");
  for (const code of ["zh-CN", "en-US"]) {
    const locale = JSON.parse(readFileSync(new URL(`../../../../locales/${code}.json`, import.meta.url), "utf8"));
    const text = profileText((key, params = {}) => {
      const label = key.split(".").reduce((obj, k) => obj[k], locale);
      assert.equal(typeof label, "string", key);
      return label.replace(/\{(\w+)\}/g, (_: string, k: string) => String(params[k]));
    });
    const { actions, conditions } = await import("./profiles.ts");
    for (const item of [...actions.map(action), ...conditions.map(condition)]) {
      assert.doesNotMatch(text.fields(item), /undefined|rules\./);
    }
    const template = "{name}_%Unknown%.jpg";
    assert.ok(text.fields({ ...action("rename"), template }).includes(template));
    const message = text.message({
      key: "evaluator.rule_invalid",
      params: {
        rule_index: 2,
        condition_index: 0,
        condition_type: "name_regex",
        error_key: "matcher.regex_invalid",
      },
    });
    assert.match(message, /3/);
    assert.match(message, /1/);
    assert.doesNotMatch(message, /name_regex|matcher\.|undefined/);
    assert.equal(
      text.message({ key: "legacy_import.review_required", params: { reason: "unsupported_field" } }),
      locale.rules.import.unsupported_field,
    );
  }
});

function memoryStorage(initial: Record<string, string> = {}): DraftStorage & { data: Map<string, string> } {
  const data = new Map<string, string>(Object.entries(initial));
  return {
    data,
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => {
      data.set(key, value);
    },
    removeItem: (key) => {
      data.delete(key);
    },
  };
}

test("corrupt JSON or invalid schema in profile draft storage self-heals without breaking Rules", () => {
  const corruptPayloads = [
    "{broken-json",
    "{}",
    JSON.stringify({ draft: "null", creating: false }),
    JSON.stringify({ draft: JSON.stringify({ id: "z", name: "Docs", rules: "not-an-array" }) }),
    JSON.stringify({ draft: saved.json, importing: "bad-shape" }),
  ];

  for (const payload of corruptPayloads) {
    const storage = memoryStorage({ [PROFILE_DRAFT_KEY]: payload });
    const loaded = loadProfileEditorWithDraft(saved, storage);
    assert.equal(loaded.healedCorruptDraft, true, payload);
    assert.equal(loaded.restored, false, payload);
    assert.equal(loaded.storageFailed, false, payload);
    assert.equal(loaded.editor.conflict, false, payload);
    assert.equal(loaded.editor.dirty, false, payload);
    assert.equal(loaded.editor.draft?.name, "Docs", payload);
    assert.equal(storage.data.has(PROFILE_DRAFT_KEY), false, payload);
  }

  // Unavailable localStorage fails safely without throwing.
  const brokenStorage: DraftStorage = {
    getItem() {
      throw new Error("denied");
    },
    setItem() {
      throw new Error("denied");
    },
    removeItem() {
      throw new Error("denied");
    },
  };
  const fallback = loadProfileEditorWithDraft(saved, brokenStorage);
  assert.equal(fallback.storageFailed, true);
  assert.equal(fallback.editor.draft?.name, "Docs");
  assert.equal(writeProfileDraft(brokenStorage, "x"), false);
});

test("backup restore clears profile draft and prevents stale draft conflict overwrite", () => {
  const storage = memoryStorage();
  const original = new ProfileEditor(saved);
  original.draft!.name = "Stale Unsaved Local Edit";
  assert.equal(writeProfileDraft(storage, original.backup()), true);
  assert.ok(storage.data.has(PROFILE_DRAFT_KEY));

  const restoredFromBackup = {
    ...saved,
    json: saved.json.replace("Docs", "Freshly Restored From Backup"),
  };

  // Without discardDraft, the stale draft would jump into conflict mode.
  const withoutDiscard = loadProfileEditorWithDraft(restoredFromBackup, memoryStorage({
    [PROFILE_DRAFT_KEY]: storage.data.get(PROFILE_DRAFT_KEY)!,
  }));
  assert.equal(withoutDiscard.editor.conflict, true);

  // With discardDraft (used by backup restore), storage is cleared and restored catalog loads cleanly.
  const loaded = loadProfileEditorWithDraft(restoredFromBackup, storage, { discardDraft: true });
  assert.equal(loaded.restored, false);
  assert.equal(loaded.editor.conflict, false);
  assert.equal(loaded.editor.dirty, false);
  assert.equal(loaded.editor.draft?.name, "Freshly Restored From Backup");
  assert.equal(storage.data.has(PROFILE_DRAFT_KEY), false);
});

test("M2 action factories enforce safe defaults and preserve 64-bit integer bounds on split/change_properties", () => {
  assert.equal(action("encrypt").delete_source, false);
  assert.equal(action("decrypt").delete_source, false);
  assert.equal(action("split").delete_source, false);
  assert.equal(action("split").conflict_policy, "skip");
  assert.equal(action("split").chunk_bytes, 10_485_760);
  assert.equal(action("join").delete_parts, false);
  assert.equal(action("copy_to_clipboard").mode, "paths");
  assert.equal(action("create_list").format, "txt");
  assert.equal(action("create_playlist").format, "m3u8");
  assert.equal(condition("audio_tag").tag, "artist");

  const profile = parse(saved.json);
  const rule = newRule(profile, "M2");
  rule.conditions = [condition("audio_tag")];
  rule.actions = [
    { ...action("split"), destination_dir: "D:\\Parts", chunk_bytes: "18446744073709551615" },
    { ...action("change_properties"), read_only: true, hidden: null, modified_unix_seconds: "-9223372036854775808" },
    { ...action("change_properties"), read_only: null, hidden: false, modified_unix_seconds: "   " },
  ];
  profile.rules.push(rule);

  const encoded = encode(profile);
  assert.match(encoded, /"chunk_bytes":18446744073709551615/);
  assert.match(encoded, /"modified_unix_seconds":-9223372036854775808/);
  assert.match(encoded, /"modified_unix_seconds":null/);

  const reparsed = parse(encoded);
  assert.equal(reparsed.rules[0].actions[0].chunk_bytes, 18446744073709551615n);
  assert.equal(reparsed.rules[0].actions[1].modified_unix_seconds, -9223372036854775808n);
  assert.equal(reparsed.rules[0].actions[2].modified_unix_seconds, null);

  rule.actions = [{ ...action("split"), chunk_bytes: "-1" }];
  assert.throws(() => encode(profile), /rules\.integer/);
});

// 修改点(S6-04): 验证 upload / send_mail 动作工厂默认值、端口归一化与 host_key_sha256 处理
test("M3 network action factories default to encrypted protocols and validate port bounds", () => {
  const up = action("upload");
  assert.equal(up.protocol, "sftp");
  assert.equal(up.port, 22);
  assert.equal(up.tls_cert_sha256, null);
  assert.equal(up.overwrite, false);
  const mail = action("send_mail");
  assert.equal(mail.security, "smtps");
  assert.equal(mail.port, 465);
  assert.equal(mail.attach_source, true);

  const profile = parse(saved.json);
  const rule = newRule(profile, "M3");
  rule.actions = [
    {
      ...up,
      protocol: "ftps_explicit",
      host: "nas.example.com",
      port: "21",
      username: "u",
      remote_path: "~/out/{filename}",
      secret_ref: "k1",
      host_key_sha256: "   ",
      tls_cert_sha256: "  SHA256:abc123  ",
    },
    {
      ...up,
      protocol: "sftp",
      host: "nas.example.com",
      port: "22",
      username: "u",
      remote_path: "/out/{filename}",
      secret_ref: "k1",
      host_key_sha256: "  SHA256:sshkey  ",
      tls_cert_sha256: "SHA256:should-clear",
    },
    {
      ...mail,
      security: "starttls",
      host: "smtp.example.com",
      port: "587",
      username: "u@example.com",
      from: "u@example.com",
      to: ["a@example.com"],
      subject: "Hi",
      body: "Body",
      secret_ref: "k2",
    },
  ];
  profile.rules.push(rule);
  const encoded = encode(profile);
  const reparsed = parse(encoded);
  assert.equal(reparsed.rules[0].actions[0].port, 21);
  assert.equal(reparsed.rules[0].actions[0].host_key_sha256, null);
  assert.equal(reparsed.rules[0].actions[0].tls_cert_sha256, "SHA256:abc123");
  assert.equal(reparsed.rules[0].actions[1].host_key_sha256, "SHA256:sshkey");
  assert.equal(reparsed.rules[0].actions[1].tls_cert_sha256, null);
  assert.equal(reparsed.rules[0].actions[2].port, 587);

  // FTPS 空白 tls_cert_sha256 应规范化为 null
  rule.actions = [{ ...up, protocol: "ftps_implicit", port: "990", tls_cert_sha256: "   " }];
  assert.equal(parse(encode(profile)).rules[0].actions[0].tls_cert_sha256, null);

  rule.actions = [{ ...up, port: "70000" }];
  assert.throws(() => encode(profile), /rules\.integer/);
});

// 修改点(内置预设): 验证 create() 可携带预置规则与自定义前缀并完整走新建/克隆/脏检查生命周期
test("create supports pre-populated built-in preset rules without aliasing input", () => {
  const editor = new ProfileEditor({ json: null, profiles: [["builtin-preset-1", "Old"]], path: null });
  const seed = newRule({ schema_version: 1, id: "tmp", name: "tmp", rules: [] }, "Images");
  editor.create("Built-in", { idPrefix: "builtin-preset", rules: [seed] });
  assert.equal(editor.creating, true);
  assert.equal(editor.dirty, true);
  assert.equal(editor.draft!.id, "builtin-preset-2");
  assert.equal(editor.draft!.rules.length, 1);
  assert.notEqual(editor.draft!.rules[0], seed);
  seed.name = "Mutated";
  assert.equal(editor.draft!.rules[0].name, "Images");
  assert.throws(() => editor.create("Blocked while dirty"));
  editor.discard();
  assert.equal(editor.draft, undefined);
  assert.equal(editor.creating, false);
});

// 修改点(安全删除配置): 测试先行覆盖 ProfileEditor.remove() 的切换、空集、脏草稿拦截、过期冲突、引用冲突与并发编辑保护
test("remove deletes active profile, switches to next or empty state, and blocks when unavailable", async (t) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  t.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });
  const remaining = {
    profiles: [["a", "Other"]] as [string, string][],
    path: "profile-1.json",
    json: '{"schema_version":1,"id":"a","name":"Other","rules":[]}',
  };
  const empty = { profiles: [] as [string, string][], path: null, json: null };
  const payloads: Array<{ id: string; expected: string | null }> = [];
  mockIPC((cmd, args) => {
    assert.equal(cmd, "delete_profile");
    const body = args as { id: string; expected: string | null };
    payloads.push(body);
    return payloads.length === 1 ? remaining : empty;
  });

  const editor = new ProfileEditor(saved);
  await editor.remove();
  assert.deepEqual(payloads[0], { id: "z", expected: saved.json });
  assert.deepEqual(editor.state, remaining);
  assert.equal(editor.draft?.id, "a");
  assert.equal(editor.draft?.name, "Other");
  assert.equal(editor.dirty, false);
  assert.equal(editor.conflict, false);

  await editor.remove();
  assert.deepEqual(payloads[1], { id: "a", expected: remaining.json });
  assert.deepEqual(editor.state, empty);
  assert.equal(editor.draft, undefined);
  assert.equal(editor.dirty, false);
  assert.equal(editor.backup(), null);

  await assert.rejects(editor.remove(), /drop\.profile_unavailable/);
  assert.equal(payloads.length, 2);

  // 删除成空集后仍可正常新建配置
  editor.create("Fresh");
  assert.equal(editor.creating, true);
  assert.equal(parse(JSON.parse(editor.backup()!).draft).name, "Fresh");
});

test("remove refuses dirty draft, creating draft, import preview, and conflict without IPC", async (t) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  t.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });
  const calls: string[] = [];
  mockIPC((cmd) => {
    calls.push(cmd);
    if (cmd === "preview_profile_import") return { json: saved.json, warnings: [] };
    throw new Error(`unexpected ipc: ${cmd}`);
  });

  const dirty = new ProfileEditor(saved);
  dirty.draft!.name = "Unsaved";
  await assert.rejects(dirty.remove(), /rules\.dirty/);

  const creating = new ProfileEditor(saved);
  creating.create("New");
  await assert.rejects(creating.remove(), /rules\.dirty/);

  const importing = new ProfileEditor(saved);
  await importing.preview("[A]", true);
  await assert.rejects(importing.remove(), /rules\.dirty/);

  assert.deepEqual(calls, ["preview_profile_import"]);
});

test("remove captures stale rules.changed conflicts and keeps state clean on reference rejections", async (t) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  t.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });
  const newer = { ...saved, json: saved.json.replace("Docs", "Remote") };
  const calls: string[] = [];
  let mode: "watches" | "reviews" | "changed" = "watches";
  mockIPC((cmd) => {
    calls.push(cmd);
    if (cmd === "get_profiles") return newer;
    if (cmd === "delete_profile") {
      if (mode === "watches") throw { key: "rules.delete_in_use_watches", params: { count: 2 } };
      if (mode === "reviews") throw { key: "rules.delete_in_use_reviews", params: { count: 1 } };
      throw { key: "rules.changed", params: {} };
    }
    throw new Error(`unexpected ipc: ${cmd}`);
  });

  const editor = new ProfileEditor(saved);
  await assert.rejects(editor.remove(), (err: unknown) => (err as { key?: string })?.key === "rules.delete_in_use_watches");
  assert.equal(editor.conflict, false);
  assert.equal(editor.dirty, false);
  assert.equal(editor.state.json, saved.json);

  mode = "reviews";
  await assert.rejects(editor.remove(), (err: unknown) => (err as { key?: string })?.key === "rules.delete_in_use_reviews");
  assert.equal(editor.conflict, false);
  assert.equal(editor.dirty, false);

  mode = "changed";
  await assert.rejects(editor.remove(), (err: unknown) => (err as { key?: string })?.key === "rules.changed");
  assert.equal(editor.conflict, true);
  assert.equal(editor.state.json, newer.json);
  assert.equal(editor.draft?.name, "Docs");
  await assert.rejects(editor.remove(), /rules\.conflict/);
  assert.deepEqual(calls, ["delete_profile", "delete_profile", "delete_profile", "get_profiles"]);
});

test("remove preserves mid-flight local edits as conflict while syncing committed backend state", async (t) => {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  t.after(() => {
    clearMocks();
    Reflect.deleteProperty(globalThis, "window");
  });
  const remaining = {
    profiles: [["a", "Other"]] as [string, string][],
    path: "profile-1.json",
    json: '{"schema_version":1,"id":"a","name":"Other","rules":[]}',
  };
  let editor!: ProfileEditor;
  mockIPC((cmd) => {
    assert.equal(cmd, "delete_profile");
    editor.draft!.name = "Edited During IPC";
    return remaining;
  });

  editor = new ProfileEditor(saved);
  await assert.rejects(editor.remove(), /rules\.dirty/);
  assert.deepEqual(editor.state, remaining);
  assert.equal(editor.conflict, true);
  assert.equal(editor.draft?.name, "Edited During IPC");
});
