import { createVaultController, masterPasswordError, vaultAction } from "../api/vault";
import { banner, button, field, group, node } from "./panel";
import type { TranslateFn } from "./viewFormat";

const card = document.querySelector<HTMLElement>("#vault-settings")!;
const action = card.querySelector<HTMLButtonElement>("#vault-action")!;
const backup = card.querySelector<HTMLDetailsElement>("#vault-backup")!;
let translate: TranslateFn;
export const vault = createVaultController(() => { if (translate) renderVault(translate); });

export function renderVault(t: TranslateFn) {
  translate = t;
  const { status, busy, errorKey } = vault.snapshot;
  const next = vaultAction(status);
  const state = status?.state;
  const store = !status ? "unknown" : state === "system" ? "system" : "portable";
  card.querySelector("#vault-heading")!.textContent = t("vault_ui.heading");
  card.querySelector("#vault-store")!.textContent = t(`vault_ui.${store}`);
  const badge = card.querySelector<HTMLElement>("#vault-status")!;
  badge.hidden = !busy && (!state || state === "system");
  badge.textContent = badge.hidden ? "" : t(`vault_ui.${busy ? "busy" : state}`);
  badge.dataset.tone = busy ? "neutral" : state === "unlocked" ? "ok" : state === "error" ? "error" : "caution";
  const hint = state === "system" ? (status?.portable_mode ? "optional" : "installed") : state;
  card.querySelector("#vault-hint")!.textContent = hint ? t(`vault_ui.${hint}_hint`) : "";
  const error = card.querySelector<HTMLElement>("#vault-error")!;
  error.hidden = !errorKey;
  error.textContent = errorKey ? t(errorKey) : "";
  backup.hidden = store !== "portable";
  backup.querySelector("summary")!.textContent = t("vault_ui.backup");
  backup.querySelector("p")!.textContent = t("vault_ui.recover");
  if (state === "error") backup.open = errorKey !== "vault.marker_failed";
  action.hidden = next === null;
  action.textContent = next ? t(`vault_ui.${next}`) : "";
  action.className = next === "unlock" ? "primary" : "secondary";
  action.disabled = !!busy;
}

action.onclick = async () => {
  const next = vaultAction(vault.snapshot.status);
  if (!next || vault.snapshot.busy) return;
  if (next === "lock" || next === "retry") {
    await (next === "lock" ? vault.change("lock") : vault.refresh());
    if (document.activeElement === document.body) action.focus();
  } else {
    openVaultDialog(next, action);
  }
};

export function passwordInput() {
  const input = node("input");
  input.type = "password";
  input.autocomplete = "new-password";
  input.spellcheck = false;
  return input;
}

// Keep the password out of forms, rule drafts and async state. Both entry points
// use the same modal; unlocking from an editor never navigates away from it.
export function openVaultDialog(operation: "create" | "unlock", returnTo: HTMLElement, updated?: () => void) {
  if (vault.snapshot.busy || vaultAction(vault.snapshot.status) !== operation) return;
  const t = translate;
  const create = operation === "create";
  const dialog = node("dialog", "", "secret-dialog vault-dialog");
  const title = node("h3", t(`vault_ui.${operation}_title`));
  title.id = "vault-dialog-title";
  dialog.setAttribute("aria-labelledby", title.id);
  const hint = node("p", t(create ? "vault_ui.create_hint" : "vault_ui.unlock_hint"));
  hint.id = "vault-dialog-hint";
  dialog.setAttribute("aria-describedby", hint.id);
  const master = passwordInput();
  const confirmation = passwordInput();
  const accept = node("input");
  accept.type = "checkbox";
  const notice = node("p", "", "secret-dialog-status");
  notice.setAttribute("role", "status");
  const cancel = button(t("rules.cancel"), () => dialog.close());
  const submit = button(title.textContent!, send, true);
  const clear = () => { master.value = confirmation.value = ""; };
  const busy = (working: boolean) => {
    master.disabled = confirmation.disabled = accept.disabled = cancel.disabled = working;
    submit.disabled = working || (create && !accept.checked);
  };
  function report(key: string) {
    notice.dataset.tone = "error";
    notice.textContent = t(key);
    master.focus();
  }
  function send() {
    if (submit.disabled || vault.snapshot.busy) return;
    const problem = masterPasswordError(master.value, create ? confirmation.value : undefined);
    if (problem) {
      clear();
      report(problem);
      return;
    }
    busy(true);
    notice.dataset.tone = "neutral";
    notice.textContent = t("vault_ui.busy");
    const request = vault.change(operation, master.value);
    clear();
    void request.then(() => {
      const { status, errorKey } = vault.snapshot;
      if (vaultAction(status) === operation && dialog.open) {
        busy(false);
        report(errorKey ?? "vault.unavailable");
        return;
      }
      updated?.();
      dialog.close();
    });
  }
  dialog.append(title, hint);
  if (create) dialog.append(banner("warning", t("vault_ui.warning")));
  dialog.append(field(t("vault_ui.master"), master));
  if (create) {
    const label = node("label", "", "check");
    label.append(accept, node("span", t("vault_ui.accept")));
    accept.onchange = () => busy(false);
    dialog.append(field(t("vault_ui.confirm"), confirmation), label);
  }
  dialog.append(notice, group(cancel, submit));
  dialog.onkeydown = (event) => {
    if (event.key === "Escape" && vault.snapshot.busy) event.preventDefault();
    if (event.key === "Enter" && !event.isComposing && (event.target === master || event.target === confirmation)) {
      event.preventDefault();
      if (create && event.target === master) confirmation.focus();
      else if (create && !accept.checked) accept.focus();
      else send();
    }
  };
  dialog.oncancel = (event) => { if (vault.snapshot.busy) event.preventDefault(); };
  dialog.onclose = () => {
    clear();
    dialog.remove();
    returnTo.focus();
  };
  busy(false);
  document.body.append(dialog);
  dialog.showModal();
  master.focus();
}
