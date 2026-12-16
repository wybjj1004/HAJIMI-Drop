import { invoke } from "@tauri-apps/api/core";
import { pickImageFile } from "../api/dialogs";
import type { Locale } from "../i18n/index";
import { translator } from "../i18n/index";
import {
  browseImagePath,
  nextRadioIndex,
  normalizeFloatingStyle,
  syncRadioCards,
  syncTooltip,
  type FloatingStyle,
} from "./preferencesHelpers";

type FloatingSettings = {
  image: string | null;
  opacity: number;
  always_preview: boolean;
  position: [number, number] | null;
  style?: FloatingStyle;
};

const styleGroup = document.querySelector<HTMLElement>("#floating-style-cards")!;
const styleCards = [...styleGroup.querySelectorAll<HTMLButtonElement>("button[data-floating-style]")];
const image = document.querySelector<HTMLInputElement>("#floating-image")!;
const browseImage = document.querySelector<HTMLButtonElement>("#browse-floating-image")!;
const opacity = document.querySelector<HTMLInputElement>("#floating-opacity")!;
const opacityValue = document.querySelector<HTMLElement>("#floating-opacity-value")!;
const previewSetting = document.querySelector<HTMLInputElement>("#always-preview")!;
const status = document.querySelector<HTMLElement>("#floating-status")!;
let locale: Locale | undefined;
let selectedStyle: FloatingStyle = "glass";

function setTooltip(id: string, infoLabel: string, hintText: string) {
  const popover = document.getElementById(id);
  const trigger = document.querySelector<HTMLButtonElement>(`button[data-tip-for="${id}"]`);
  if (!popover || !trigger) return;
  syncTooltip(
    {
      setText: (text) => {
        popover.textContent = text;
      },
      setTriggerLabel: (label, tooltip) => {
        trigger.setAttribute("aria-label", label);
        trigger.title = tooltip;
      },
    },
    infoLabel,
    hintText,
  );
}

function syncStyleCards(style: FloatingStyle) {
  selectedStyle = normalizeFloatingStyle(style);
  syncRadioCards(
    styleCards.map((card) => ({
      value: normalizeFloatingStyle(card.dataset.floatingStyle),
      setChecked: (checked) => card.setAttribute("aria-checked", String(checked)),
      setTabIndex: (value) => {
        card.tabIndex = value;
      },
    })),
    selectedStyle,
  );
}

function syncOpacityValue() {
  opacityValue.textContent = `${opacity.value}%`;
}

for (const [index, card] of styleCards.entries()) {
  card.addEventListener("click", () => {
    syncStyleCards(normalizeFloatingStyle(card.dataset.floatingStyle));
  });
  card.addEventListener("keydown", (event) => {
    const next = nextRadioIndex(index, styleCards.length, event.key);
    if (next === null) return;
    event.preventDefault();
    const target = styleCards[next];
    syncStyleCards(normalizeFloatingStyle(target.dataset.floatingStyle));
    target.focus();
  });
}

browseImage.addEventListener("click", async () => {
  browseImage.disabled = true;
  status.textContent = "";
  try {
    const result = await browseImagePath(image.value, pickImageFile);
    if (result.updated) {
      image.value = result.path;
    }
  } catch (error) {
    if (locale) {
      status.textContent = translator(locale)(
        typeof error === "string" && error.length > 0 ? error : "settings.dialog_unavailable",
      );
    }
  } finally {
    browseImage.disabled = false;
  }
});

opacity.addEventListener("input", syncOpacityValue);
syncStyleCards(selectedStyle);
syncOpacityValue();

export function renderFloatingTarget(next: Locale) {
  locale = next;
  const t = translator(locale);
  const infoLabel = t("settings.info_tip");
  document.querySelector("#floating-heading")!.textContent = t("settings.floating_title");
  document.querySelector("#floating-style-label")!.textContent = t("settings.floating_style");
  setTooltip("floating-style-hint", infoLabel, t("settings.floating_style_hint"));
  for (const card of styleCards) {
    const style = normalizeFloatingStyle(card.dataset.floatingStyle);
    const label = t(`settings.floating_style_${style}`);
    card.querySelector(".preview-option-label")!.textContent = label;
    card.setAttribute("aria-label", label);
  }
  syncStyleCards(selectedStyle);
  document.querySelector("label[for=floating-image]")!.textContent = t("settings.floating_image");
  setTooltip("floating-image-hint", infoLabel, t("settings.floating_image_hint"));
  browseImage.textContent = t("settings.browse");
  document.querySelector("label[for=floating-opacity]")!.textContent = t("settings.floating_opacity");
  setTooltip("floating-opacity-hint", infoLabel, t("settings.floating_opacity_hint"));
  document.querySelector("label[for=always-preview]")!.textContent = t("settings.always_preview");
  setTooltip("always-preview-hint", infoLabel, t("settings.always_preview_hint"));
  setTooltip("floating-save-hint", infoLabel, t("settings.floating_save_hint"));
  document.querySelector("#save-floating")!.textContent = t("settings.floating_save");
  syncOpacityValue();
}

export async function loadFloatingTarget() {
  try {
    const value = await invoke<FloatingSettings>("get_floating_settings");
    syncStyleCards(normalizeFloatingStyle(value.style));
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
  const style = normalizeFloatingStyle(selectedStyle);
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
