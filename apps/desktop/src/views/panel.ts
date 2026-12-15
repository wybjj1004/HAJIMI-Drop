import type { LocalizedMessage } from "../api";
import { splitPath, type Tone } from "./viewFormat";

export function node<K extends keyof HTMLElementTagNameMap>(tag: K, value = "", style = "") {
  const el = document.createElement(tag);
  el.textContent = value;
  el.className = style;
  return el;
}

export function icon(glyph: string, cls = "") {
  const el = node("span", "", cls ? `icon ${cls}` : "icon");
  el.dataset.glyph = glyph;
  el.setAttribute("aria-hidden", "true");
  return el;
}

export function badge(label: string, tone: Tone = "neutral", cls = "") {
  const el = node("span", label, cls ? `badge ${cls}` : "badge");
  el.dataset.tone = tone;
  return el;
}

export function banner(glyph: string, text: string, tone: "error" | "caution" | "accent" = "caution") {
  const el = node("div", "", "alert-banner");
  el.dataset.tone = tone;
  el.append(icon(glyph, "banner-icon"), node("span", text));
  return el;
}

export function pathLabel(fullPath: string) {
  const { name, dir } = splitPath(fullPath);
  const el = node("span", "", "path-label");
  el.append(node("strong", name, "path-leaf"));
  if (dir) el.append(node("span", dir, "path-dir"));
  return el;
}

export function pathFlow(from: string, to?: string | null, emptyTo?: string) {
  const el = node("div", "", "path-flow");
  el.append(node("code", from, "path-code path-from"));
  if (to !== undefined) {
    if (to) {
      el.append(node("span", "→", "path-arrow"), node("code", to, "path-code path-to"));
    } else if (emptyTo) {
      el.append(node("span", "→", "path-arrow"), node("span", emptyTo, "path-empty"));
    }
  }
  return el;
}

export function button(label: string, run: () => void, primary = false, cls = "") {
  const base = primary ? "primary" : "secondary";
  const el = node("button", label, cls ? `${base} ${cls}` : base);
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
  return error && typeof error === "object" && "key" in error
    ? error as LocalizedMessage
    : { key: "settings.unavailable", params: {} };
}
