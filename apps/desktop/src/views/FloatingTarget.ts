import { invoke } from "@tauri-apps/api/core";
import type { Locale } from "../i18n/index";
import { translator } from "../i18n/index";

type FloatingStyle = "glass" | "fluent_dark" | "fluent_light" | "classic";

const FLOATING_STYLES: readonly FloatingStyle[] = [
  "glass",
  "fluent_dark",
  "fluent_light",
  "classic",
];

type FloatingSettings = {
  image: string | null;
  opacity: number;
  always_preview: boolean;
  position: [number, number] | null;
  style?: FloatingStyle;
};

const styleSelect = document.querySelector<HTMLSelectElement>("#floating-style")!;
const image = document.querySelector<HTMLInputElement>("#floating-image")!;
const opacity = document.querySelector<HTMLInputElement>("#floating-opacity")!;
const opacityValue = document.querySelector<HTMLElement>("#floating-opacity-value")!;
const previewSetting = document.querySelector<HTMLInputElement>("#always-preview")!;
const status = document.querySelector<HTMLElement>("#floating-status")!;
let locale: Locale | undefined;
let selectedStyle: FloatingStyle = "glass";

function normalizeStyle(value: unknown): FloatingStyle {
  return typeof value === "string" && (FLOATING_STYLES as readonly string[]).includes(value)
    ? (value as FloatingStyle)
    : "glass";
}

function syncOpacityValue() {
  opacityValue.textContent = `${opacity.value}%`;
}

styleSelect.addEventListener("change", () => {
  selectedStyle = normalizeStyle(styleSelect.value);
});
opacity.addEventListener("input", syncOpacityValue);
syncOpacityValue();

export function renderFloatingTarget(next: Locale) {
  locale = next;
  const t = translator(locale);
  document.querySelector("#floating-heading")!.textContent = t("settings.floating_title");
  document.querySelector("label[for=floating-style]")!.textContent = t("settings.floating_style");
  document.querySelector("#floating-style-hint")!.textContent = t("settings.floating_style_hint");
  styleSelect.replaceChildren(
    ...FLOATING_STYLES.map((style) => new Option(t(`settings.floating_style_${style}`), style)),
  );
  styleSelect.value = selectedStyle;
  document.querySelector("label[for=floating-image]")!.textContent = t("settings.floating_image");
  document.querySelector("#floating-image-hint")!.textContent = t("settings.floating_image_hint");
  document.querySelector("label[for=floating-opacity]")!.textContent = t("settings.floating_opacity");
  document.querySelector("#floating-opacity-hint")!.textContent = t("settings.floating_opacity_hint");
  document.querySelector("label[for=always-preview]")!.textContent = t("settings.always_preview");
  document.querySelector("#always-preview-hint")!.textContent = t("settings.always_preview_hint");
  document.querySelector("#floating-save-hint")!.textContent = t("settings.floating_save_hint");
  document.querySelector("#save-floating")!.textContent = t("settings.floating_save");
  syncOpacityValue();
}

export async function loadFloatingTarget() {
  try {
    const value = await invoke<FloatingSettings>("get_floating_settings");
    selectedStyle = normalizeStyle(value.style);
    styleSelect.value = selectedStyle;
    image.value = value.image ?? "";
    opacity.value = String(value.opacity);
    previewSetting.checked = value.always_preview;
    syncOpacityValue();
  } catch {
    /* First launch remains editable; save reports any host error. */
  }
}

document.querySelector<HTMLFormElement>("#floating-settings")!.addEventListener("submit", async (event) => {
  event.preventDefault();
  status.textContent = "";
  const style = normalizeStyle(styleSelect.value || selectedStyle);
  selectedStyle = style;
  const settings: FloatingSettings = {
    image: image.value.trim() || null,
    opacity: Number(opacity.value),
    always_preview: previewSetting.checked,
    position: null,
    style,
  };
  try {
    await invoke("set_floating_settings", { settings });
    status.textContent = translator(locale!)("settings.floating_saved");
  } catch (error) {
    status.textContent = translator(locale!)(typeof error === "string" ? error : "settings.save_failed");
  }
});
