import assert from "node:assert/strict";
import { test } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { checkSecret, createVaultController, masterPasswordError, vaultAction, type VaultStatus } from "./vault.ts";

const system: VaultStatus = { portable_mode: true, state: "system", error_key: null };
const installed: VaultStatus = { ...system, portable_mode: false };
const locked: VaultStatus = { ...system, state: "locked" };
const unlocked: VaultStatus = { ...system, state: "unlocked" };
const broken: VaultStatus = { ...system, state: "error", error_key: "vault.missing" };

function host(handler: Parameters<typeof mockIPC>[0]) {
  Object.defineProperty(globalThis, "window", { configurable: true, value: {} });
  mockIPC(handler);
}
test.afterEach(() => {
  if (typeof window !== "undefined") clearMocks();
  Reflect.deleteProperty(globalThis, "window");
});

test("installed, unknown and broken stores cannot be initialized or unlocked", async () => {
  const calls: string[] = [];
  let route = installed;
  host((cmd) => { calls.push(cmd); return route; });
  const vault = createVaultController();
  for (const status of [null, installed, broken]) {
    if (status) {
      route = status;
      await vault.refresh();
    }
    assert.equal(vaultAction(vault.snapshot.status), status === installed ? null : "retry");
    await vault.change("create", "test");
    await vault.change("unlock", "test");
    await vault.change("lock");
  }
  assert.deepEqual(calls, ["get_vault_status", "get_vault_status"]);
});

test("only explicit portable commands switch routes; master password is exact and never in snapshots", async () => {
  const raw = "  合成\u0301  ";
  const calls: string[] = [];
  const safePayloads: boolean[] = [];
  host((cmd, args) => {
    calls.push(cmd);
    const input = args as Record<string, unknown>;
    safePayloads.push(cmd === "create_vault" || cmd === "unlock_vault"
      ? Object.keys(input).length === 1 && input.masterPassword === raw
      : Object.keys(input).length === 0);
    return cmd === "get_vault_status" ? system : cmd === "lock_vault" ? locked : unlocked;
  });
  const vault = createVaultController((s) => assert(!JSON.stringify(s).includes(raw)));
  await vault.refresh();
  assert.equal(vaultAction(vault.snapshot.status), "create");
  await vault.change("create", raw);
  assert.equal(vaultAction(vault.snapshot.status), "lock");
  await vault.change("create", raw);
  await vault.change("lock");
  assert.equal(vaultAction(vault.snapshot.status), "unlock");
  await vault.change("unlock", raw);
  assert.deepEqual(calls, ["get_vault_status", "create_vault", "lock_vault", "unlock_vault"]);
  assert(safePayloads.every(Boolean));
});

test("UTF-8 limits and confirmation are checked without trimming or normalization", () => {
  assert.equal(masterPasswordError(""), "vault.password_length");
  assert.equal(masterPasswordError(" ", " "), null);
  assert.equal(masterPasswordError(" a", "a"), "vault_ui.mismatch");
  assert.equal(masterPasswordError("é", "e\u0301"), "vault_ui.mismatch");
  assert.equal(masterPasswordError("密".repeat(341) + "1"), null);
  assert.equal(masterPasswordError("密".repeat(341) + "12"), "vault.password_length");
});

test("an unlock in progress absorbs refreshes and blocks duplicate submissions", async () => {
  let finish!: (status: VaultStatus) => void;
  const pending = new Promise<VaultStatus>((resolve) => { finish = resolve; });
  const calls: string[] = [];
  host((cmd) => {
    calls.push(cmd);
    return cmd === "get_vault_status" ? locked : pending;
  });
  const vault = createVaultController();
  await vault.refresh();
  const first = vault.change("unlock", "test");
  const second = vault.change("unlock", "test");
  const refresh = vault.refresh();
  assert.equal(vault.snapshot.busy, "unlock");
  finish(unlocked);
  await Promise.all([first, second, refresh]);
  assert.deepEqual(calls, ["get_vault_status", "unlock_vault"]);
  assert.deepEqual(vault.snapshot, { status: unlocked, busy: null, errorKey: null });
});

test("authentication failure rechecks status, permits retry and never replays the password", async () => {
  const calls: string[] = [];
  let reject = true;
  host((cmd) => {
    calls.push(cmd);
    if (cmd === "get_vault_status") return locked;
    if (reject) throw { key: "vault.authentication", params: { detail: "not-for-ui" } };
    return unlocked;
  });
  const vault = createVaultController();
  await vault.refresh();
  await vault.change("unlock", "test");
  assert.deepEqual(vault.snapshot, { status: locked, busy: null, errorKey: "vault.authentication" });
  reject = false;
  await vault.change("unlock", "test");
  assert.deepEqual(vault.snapshot, { status: unlocked, busy: null, errorKey: null });
  assert.deepEqual(calls, ["get_vault_status", "unlock_vault", "get_vault_status", "unlock_vault"]);
});

test("interrupted creation cannot leave a create button; an error status is not success", async () => {
  for (const rejected of [true, false]) {
    let status = system;
    host((cmd) => {
      if (cmd === "get_vault_status") return status;
      status = broken;
      if (rejected) throw { key: "untrusted-detail", params: {} };
      return broken;
    });
    const vault = createVaultController();
    await vault.refresh();
    await vault.change("create", "test");
    assert.equal(vaultAction(vault.snapshot.status), "retry");
    assert.equal(vault.snapshot.errorKey, "vault.missing");
  }
});

test("failed reads clear a previous route without displaying untrusted error content", async () => {
  let fail = false;
  host(() => {
    if (fail) throw { key: "vault.untrusted-detail", params: {} };
    return unlocked;
  });
  const vault = createVaultController();
  await vault.refresh();
  fail = true;
  await vault.refresh();
  assert.deepEqual(vault.snapshot, { status: null, busy: null, errorKey: "crypto.store_unavailable" });
});

test("failure to publish the marker reports write recovery, not a fictitious lost backup", async () => {
  let status = system;
  host((cmd) => {
    if (cmd === "get_vault_status") return status;
    status = { ...broken, error_key: "vault.marker_invalid" };
    throw { key: "vault.marker_failed", params: {} };
  });
  const vault = createVaultController();
  await vault.refresh();
  await vault.change("create", "test");
  assert.equal(vaultAction(vault.snapshot.status), "retry");
  assert.equal(vault.snapshot.errorKey, "vault.marker_failed");
});

test("rule checks distinguish blocked, invalid, missing and stored without reading a locked vault", async () => {
  const refs: string[] = [];
  host((cmd, params) => {
    const ref = (params as { secretRef: string }).secretRef;
    refs.push(`${cmd}:${ref}`);
    if (ref === "denied") throw { key: "platform.operation_failed", params: {} };
    if (ref === "changed") throw { key: "vault.locked", params: {} };
    return ref === "present";
  });
  assert.equal(await checkSecret(locked, "present"), "locked");
  assert.equal(await checkSecret(broken, "present"), "unavailable");
  assert.equal(await checkSecret(null, "present"), "unavailable");
  assert.equal(await checkSecret(system, "invalid!"), "invalid");
  assert.equal(await checkSecret(installed, "present"), "saved");
  assert.equal(await checkSecret(system, "absent"), "missing");
  assert.equal(await checkSecret(unlocked, "denied"), "unavailable");
  assert.equal(await checkSecret(unlocked, "changed"), "locked");
  assert.deepEqual(refs, ["present", "absent", "denied", "changed"].map((r) => `has_secret_ref:${r}`));
});
