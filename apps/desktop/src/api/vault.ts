import { invoke } from "@tauri-apps/api/core";
import { secretRefApi } from "./dialogs.ts";

export type VaultStatus = {
  portable_mode: boolean;
  state: "system" | "locked" | "unlocked" | "error";
  error_key: string | null;
};
type Change = "create" | "unlock" | "lock";
type Snapshot = { status: VaultStatus | null; busy: Change | "check" | null; errorKey: string | null };

const readStatus = () => invoke<VaultStatus>("get_vault_status");
const unavailable = "crypto.store_unavailable";
// Translator returns unknown keys literally. Never render an IPC exception or its parameters.
const vaultErrors = new Set([
  "vault.portable_only", "vault.not_enabled", "vault.already_enabled", "vault.already_unlocked",
  "vault.locked", "vault.password_length", "vault.authentication", "vault.format", "vault.changed",
  "vault.missing", "vault.marker_invalid", "vault.marker_failed", "vault.unavailable",
]);

export function credentialError(error: unknown, fallback: string) {
  const key = error && typeof error === "object" && "key" in error ? error.key : null;
  return typeof key === "string" && (vaultErrors.has(key) || key === unavailable || key === "action.secret_ref_invalid")
    ? key : fallback;
}

export function vaultAction(status: VaultStatus | null): Change | "retry" | null {
  if (!status || status.state === "error") return "retry";
  if (!status.portable_mode) return null;
  switch (status.state) {
    case "system": return "create";
    case "locked": return "unlock";
    case "unlocked": return "lock";
  }
}

export function masterPasswordError(value: string, confirmation?: string) {
  if (!value || value.length > 1024 || new TextEncoder().encode(value).length > 1024) return "vault.password_length";
  return confirmation !== undefined && confirmation !== value ? "vault_ui.mismatch" : null;
}

export function createVaultController(changed: (state: Snapshot) => void = () => {}) {
  let snapshot: Snapshot = { status: null, busy: null, errorKey: null };
  let pending: Promise<void> | undefined;

  // Settings and the rule editor share one route. A read during a change must
  // wait for that result, never republish a pre-lock snapshot.
  async function settle(operation: NonNullable<Snapshot["busy"]>, result: Promise<VaultStatus>) {
    let status: VaultStatus | null;
    let errorKey: string | null = null;
    try {
      status = await result;
    } catch (error) {
      errorKey = credentialError(error, unavailable);
      // Creation may have published the enable marker before failing.
      status = operation === "check" ? null : await readStatus().catch(() => null);
    }
    if (status?.state === "error" && errorKey !== "vault.marker_failed") {
      errorKey = credentialError({ key: status.error_key }, "vault.unavailable");
    }
    pending = undefined;
    snapshot = { status, errorKey, busy: null };
    changed(snapshot);
  }

  function start(operation: NonNullable<Snapshot["busy"]>, result: Promise<VaultStatus>) {
    snapshot = { ...snapshot, busy: operation, errorKey: null };
    pending = settle(operation, result);
    changed(snapshot);
    return pending;
  }

  return {
    get snapshot() { return snapshot; },
    refresh: () => pending ?? start("check", readStatus()),
    change(operation: Change, masterPassword?: string) {
      if (pending || vaultAction(snapshot.status) !== operation) return Promise.resolve();
      if (operation === "lock") return start(operation, invoke<VaultStatus>("lock_vault"));
      const command = operation === "create" ? "create_vault" : "unlock_vault";
      return start(operation, invoke<VaultStatus>(command, { masterPassword }));
    },
  };
}

export async function checkSecret(status: VaultStatus | null, ref: string) {
  if (!status || status.state === "error") return "unavailable";
  if (status.state === "locked") return "locked";
  if (!/^[A-Za-z0-9._-]{1,128}$/.test(ref)) return "invalid";
  try {
    const present = await secretRefApi.has(ref);
    return present === true ? "saved" : present === false ? "missing" : "unavailable";
  } catch (error) {
    switch (credentialError(error, unavailable)) {
      case "vault.locked": return "locked";
      case "action.secret_ref_invalid": return "invalid";
      default: return "unavailable";
    }
  }
}
