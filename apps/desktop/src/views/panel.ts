import type { LocalizedMessage } from "../api";
export function node<K extends keyof HTMLElementTagNameMap>(tag: K, value = "", style = "") {
  const el = document.createElement(tag);
  el.textContent = value;
  el.className = style;
  return el;
}
export function button(label: string, run: () => void, primary = false) {
  const el = node("button", label, primary ? "" : "secondary");
  el.type = "button";
  el.onclick = run;
  return el;
}
export function group(...items: HTMLElement[]) {
  const el = node("div", "", "rule-row");
  el.append(...items);
  return el;
}
export function field(label: string, child: HTMLElement) {
  const el = node("label", label, "rule-field");
  el.append(child);
  return el;
}
export function check(label: string, value: boolean, change: (v: boolean) => void, disabled = false) {
  const input = node("input");
  input.type = "checkbox";
  input.checked = value;
  input.disabled = disabled;
  input.onchange = () => change(input.checked);
  const el = node("label", "", "check");
  el.append(input, node("span", label));
  return el;
}
export function message(error: unknown): LocalizedMessage {
  return error && typeof error === "object" && "key" in error ? error as LocalizedMessage : {key: "settings.unavailable", params: {}};
}
