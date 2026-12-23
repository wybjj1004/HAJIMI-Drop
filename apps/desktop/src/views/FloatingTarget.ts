import { invoke } from "@tauri-apps/api/core";
import { pickImageFile } from "../api/dialogs";
import { getProfiles } from "../api/profiles";
import type { Locale } from "../i18n/index";
import { translator } from "../i18n/index";
import {
  browseImagePath,
  FLOATING_SIZE_DEFAULT,
  nextRadioIndex,
  normalizeFloatingSize,
  normalizeFloatingStyle,
  normalizeProfileImages,
  pruneProfileImages,
  resolveScopedImage,
  syncRadioCards,
  syncTooltip,
  updateScopedImage,
  type FloatingSettingsPayload,
  type FloatingSize,
  type FloatingStyle,
} from "./preferencesHelpers";

type RawFloatingSettings = {
  image: string | null;
  opacity: number;
  always_preview: boolean;
  position: [number, number] | null;
  style?: FloatingStyle;
  size?: FloatingSize | string;
  wheel_switch_profile?: boolean;
  lock_position?: boolean;
  auto_hide_edge?: boolean;
  profile_images?: Record<string, string>;
};

const styleGroup = document.querySelector<HTMLElement>("#floating-style-cards")!;
const styleCards = [...styleGroup.querySelectorAll<HTMLButtonElement>("button[data-floating-style]")];
const sizeGroup = document.querySelector<HTMLElement>("#floating-size-group")!;
const sizeButtons = [...sizeGroup.querySelectorAll<HTMLButtonElement>("button[data-floating-size]")];
// 修改点(Step 1): 新增悬浮框自由调节滑块与实时像素读数元素引用。
const sizeRange = document.querySelector<HTMLInputElement>("#floating-size-range")!;
const sizeValue = document.querySelector<HTMLElement>("#floating-size-value")!;
const imageScope = document.querySelector<HTMLSelectElement>("#floating-image-scope")!;
const image = document.querySelector<HTMLInputElement>("#floating-image")!;
const browseImage = document.querySelector<HTMLButtonElement>("#browse-floating-image")!;
const opacity = document.querySelector<HTMLInputElement>("#floating-opacity")!;
const opacityValue = document.querySelector<HTMLElement>("#floating-opacity-value")!;
const previewSetting = document.querySelector<HTMLInputElement>("#always-preview")!;
const wheelSwitch = document.querySelector<HTMLInputElement>("#wheel-switch-profile")!;
const lockPosition = document.querySelector<HTMLInputElement>("#lock-position")!;
const autoHideEdge = document.querySelector<HTMLInputElement>("#auto-hide-edge")!;
const status = document.querySelector<HTMLElement>("#floating-status")!;

let locale: Locale | undefined;
let selectedStyle: FloatingStyle = "glass";
let selectedSize: FloatingSize = FLOATING_SIZE_DEFAULT;
let globalImagePath = "";
let profileImageMap: Record<string, string> = {};
let availableProfiles: [string, string][] = [];
let profilesLoaded = false;
let hydrated = false;
let previewTimer: ReturnType<typeof setTimeout> | undefined;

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

// 修改点(Step 1): 统一同步快捷预设按钮高亮、滑块值与实时像素读数（非预设值时按钮全部取消高亮但保持首项可 Tab 聚焦）。
function syncSizeControls(size: FloatingSize) {
  selectedSize = normalizeFloatingSize(size);
  sizeRange.value = String(selectedSize);
  sizeValue.textContent = `${selectedSize} px`;
  const hasMatch = sizeButtons.some(
    (button) => normalizeFloatingSize(button.dataset.floatingSize) === selectedSize,
  );
  for (const [index, button] of sizeButtons.entries()) {
    const matched = normalizeFloatingSize(button.dataset.floatingSize) === selectedSize;
    button.setAttribute("aria-checked", String(matched));
    button.tabIndex = hasMatch ? (matched ? 0 : -1) : index === 0 ? 0 : -1;
  }
}

function syncOpacityValue() {
  opacityValue.textContent = `${opacity.value}%`;
}

function syncImageInputForScope() {
  image.value = resolveScopedImage(imageScope.value, globalImagePath, profileImageMap);
}

function sanitizeProfileImages(): Record<string, string> {
  profileImageMap = profilesLoaded
    ? pruneProfileImages(profileImageMap, availableProfiles)
    : normalizeProfileImages(profileImageMap);
  return profileImageMap;
}

function renderScopeOptions() {
  sanitizeProfileImages();
  const previous = imageScope.value;
  const t = locale ? translator(locale) : undefined;
  const globalLabel = t ? t("settings.floating_image_scope_global") : "";
  const options: HTMLOptionElement[] = [new Option(globalLabel, "")];
  for (const [id, name] of availableProfiles) {
    const label = t ? t("settings.floating_image_scope_profile", { name }) : name;
    options.push(new Option(label, id));
  }
  imageScope.replaceChildren(...options);
  imageScope.value = availableProfiles.some(([id]) => id === previous) ? previous : "";
  syncImageInputForScope();
}

function buildPayload(): FloatingSettingsPayload {
  const style = normalizeFloatingStyle(selectedStyle);
  const size = normalizeFloatingSize(selectedSize);
  selectedStyle = style;
  selectedSize = size;
  return {
    image: globalImagePath.trim() || null,
    opacity: Number(opacity.value),
    always_preview: previewSetting.checked,
    position: null,
    style,
    size,
    wheel_switch_profile: wheelSwitch.checked,
    lock_position: lockPosition.checked,
    auto_hide_edge: autoHideEdge.checked,
    profile_images: { ...sanitizeProfileImages() },
  };
}

function sendLivePreview() {
  if (!hydrated) return;
  const settings = buildPayload();
  void invoke("preview_floating_settings", { settings }).catch(() => {
    /* Live preview is best-effort; explicit Save reports authoritative errors. */
  });
}

function scheduleLivePreview(immediate = false) {
  if (!hydrated) return;
  if (previewTimer !== undefined) {
    clearTimeout(previewTimer);
    previewTimer = undefined;
  }
  if (immediate) {
    sendLivePreview();
    return;
  }
  previewTimer = setTimeout(() => {
    previewTimer = undefined;
    sendLivePreview();
  }, 45);
}

for (const [index, card] of styleCards.entries()) {
  card.addEventListener("click", () => {
    syncStyleCards(normalizeFloatingStyle(card.dataset.floatingStyle));
    scheduleLivePreview(true);
  });
  card.addEventListener("keydown", (event) => {
    const next = nextRadioIndex(index, styleCards.length, event.key);
    if (next === null) return;
    event.preventDefault();
    const target = styleCards[next];
    syncStyleCards(normalizeFloatingStyle(target.dataset.floatingStyle));
    target.focus();
    scheduleLivePreview(true);
  });
}

for (const [index, button] of sizeButtons.entries()) {
  button.addEventListener("click", () => {
    syncSizeControls(normalizeFloatingSize(button.dataset.floatingSize));
    scheduleLivePreview(true);
  });
  button.addEventListener("keydown", (event) => {
    const next = nextRadioIndex(index, sizeButtons.length, event.key);
    if (next === null) return;
    event.preventDefault();
    const target = sizeButtons[next];
    syncSizeControls(normalizeFloatingSize(target.dataset.floatingSize));
    target.focus();
    scheduleLivePreview(true);
  });
}

// 修改点(Step 1): 拖动滑块时实时预览悬浮框尺寸。
sizeRange.addEventListener("input", () => {
  syncSizeControls(normalizeFloatingSize(sizeRange.value));
  scheduleLivePreview(false);
});

imageScope.addEventListener("change", () => {
  syncImageInputForScope();
});

image.addEventListener("input", () => {
  const updated = updateScopedImage(imageScope.value, image.value, globalImagePath, profileImageMap);
  globalImagePath = updated.globalImage;
  profileImageMap = updated.profileImages;
  scheduleLivePreview(false);
});

browseImage.addEventListener("click", async () => {
  browseImage.disabled = true;
  status.textContent = "";
  try {
    const result = await browseImagePath(image.value, pickImageFile);
    if (result.updated) {
      image.value = result.path;
      const updated = updateScopedImage(imageScope.value, result.path, globalImagePath, profileImageMap);
      globalImagePath = updated.globalImage;
      profileImageMap = updated.profileImages;
      scheduleLivePreview(true);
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

opacity.addEventListener("input", () => {
  syncOpacityValue();
  scheduleLivePreview(false);
});

for (const toggle of [previewSetting, wheelSwitch, lockPosition, autoHideEdge]) {
  toggle.addEventListener("change", () => scheduleLivePreview(true));
}

syncStyleCards(selectedStyle);
syncSizeControls(selectedSize);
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

  document.querySelector("#floating-size-label")!.textContent = t("settings.floating_size");
  setTooltip("floating-size-hint", infoLabel, t("settings.floating_size_hint"));
  for (const button of sizeButtons) {
    const key = button.dataset.floatingSizeKey ?? "medium";
    const label = t(`settings.floating_size_${key}`);
    button.textContent = label;
    button.setAttribute("aria-label", label);
  }
  syncSizeControls(selectedSize);

  document.querySelector("label[for=floating-image]")!.textContent = t("settings.floating_image");
  setTooltip("floating-image-hint", infoLabel, t("settings.floating_image_hint"));
  imageScope.setAttribute("aria-label", t("settings.floating_image_scope"));
  renderScopeOptions();
  browseImage.textContent = t("settings.browse");

  document.querySelector("label[for=floating-opacity]")!.textContent = t("settings.floating_opacity");
  setTooltip("floating-opacity-hint", infoLabel, t("settings.floating_opacity_hint"));
  document.querySelector("label[for=always-preview]")!.textContent = t("settings.always_preview");
  setTooltip("always-preview-hint", infoLabel, t("settings.always_preview_hint"));
  document.querySelector("label[for=wheel-switch-profile]")!.textContent = t("settings.floating_wheel_switch");
  setTooltip("wheel-switch-profile-hint", infoLabel, t("settings.floating_wheel_switch_hint"));
  document.querySelector("label[for=lock-position]")!.textContent = t("settings.floating_lock_position");
  setTooltip("lock-position-hint", infoLabel, t("settings.floating_lock_position_hint"));
  document.querySelector("label[for=auto-hide-edge]")!.textContent = t("settings.floating_auto_hide_edge");
  setTooltip("auto-hide-edge-hint", infoLabel, t("settings.floating_auto_hide_edge_hint"));
  setTooltip("floating-save-hint", infoLabel, t("settings.floating_save_hint"));
  document.querySelector("#save-floating")!.textContent = t("settings.floating_save");
  syncOpacityValue();
}

export async function refreshFloatingProfiles() {
  try {
    const state = await getProfiles();
    availableProfiles = state.profiles;
    profilesLoaded = true;
    sanitizeProfileImages();
    renderScopeOptions();
  } catch {
    /* Leave existing options intact when profile host is unavailable. */
  }
}

export async function loadFloatingTarget() {
  try {
    const value = await invoke<RawFloatingSettings>("get_floating_settings");
    syncStyleCards(normalizeFloatingStyle(value.style));
    syncSizeControls(normalizeFloatingSize(value.size));
    globalImagePath = value.image ?? "";
    profileImageMap = normalizeProfileImages(value.profile_images);
    sanitizeProfileImages();
    opacity.value = String(value.opacity);
    previewSetting.checked = value.always_preview;
    wheelSwitch.checked = value.wheel_switch_profile ?? true;
    lockPosition.checked = value.lock_position ?? false;
    autoHideEdge.checked = value.auto_hide_edge ?? false;
    syncOpacityValue();
    syncImageInputForScope();
  } catch {
    /* First launch remains editable; save reports any host error. */
  } finally {
    hydrated = true;
  }
  await refreshFloatingProfiles();
}

document.querySelector<HTMLFormElement>("#floating-settings")!.addEventListener("submit", async (event) => {
  event.preventDefault();
  status.textContent = "";
  if (!profilesLoaded) await refreshFloatingProfiles();
  const settings = buildPayload();
  try {
    await invoke("set_floating_settings", { settings });
    if (locale) status.textContent = translator(locale)("settings.floating_saved");
  } catch (error) {
    if (locale) {
      status.textContent = translator(locale)(typeof error === "string" ? error : "settings.save_failed");
    }
  }
});
