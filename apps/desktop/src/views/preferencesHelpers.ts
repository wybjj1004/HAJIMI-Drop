import type { BackupRestoreSummary } from "../api/dialogs.ts";
import type { TranslateFn } from "./viewFormat.ts";

export type FloatingStyle = "glass" | "fluent_dark" | "fluent_light" | "classic";
export type FloatingSize = "small" | "medium" | "large";

export const FLOATING_STYLES: readonly FloatingStyle[] = [
  "glass",
  "fluent_dark",
  "fluent_light",
  "classic",
];

export const FLOATING_SIZES: readonly FloatingSize[] = ["small", "medium", "large"];

export type FloatingSettingsPayload = {
  image: string | null;
  opacity: number;
  always_preview: boolean;
  position: [number, number] | null;
  style: FloatingStyle;
  size: FloatingSize;
  wheel_switch_profile: boolean;
  lock_position: boolean;
  auto_hide_edge: boolean;
  profile_images: Record<string, string>;
};

export type RadioCardTarget = {
  value: string;
  setChecked(checked: boolean): void;
  setTabIndex(value: number): void;
};

export type TooltipTarget = {
  setText(text: string): void;
  setTriggerLabel(label: string, tooltip: string): void;
};

export function normalizeFloatingStyle(value: unknown): FloatingStyle {
  return typeof value === "string" && (FLOATING_STYLES as readonly string[]).includes(value)
    ? (value as FloatingStyle)
    : "glass";
}

export function normalizeFloatingSize(value: unknown): FloatingSize {
  return typeof value === "string" && (FLOATING_SIZES as readonly string[]).includes(value)
    ? (value as FloatingSize)
    : "medium";
}

export function resolveScopedImage(
  scope: string,
  globalImage: string,
  profileImages: Readonly<Record<string, string>>,
): string {
  return scope ? (profileImages[scope] ?? "") : globalImage;
}

export function updateScopedImage(
  scope: string,
  nextPath: string,
  globalImage: string,
  profileImages: Readonly<Record<string, string>>,
): { globalImage: string; profileImages: Record<string, string> } {
  const cleaned = nextPath.trim();
  const nextProfileImages: Record<string, string> = { ...profileImages };
  if (!scope) {
    return { globalImage: cleaned, profileImages: nextProfileImages };
  }
  if (cleaned) {
    nextProfileImages[scope] = cleaned;
  } else {
    delete nextProfileImages[scope];
  }
  return { globalImage, profileImages: nextProfileImages };
}

export function normalizeProfileImages(value: unknown): Record<string, string> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return {};
  }
  const result: Record<string, string> = {};
  for (const [key, entry] of Object.entries(value)) {
    const id = key.trim();
    if (id && typeof entry === "string" && entry.trim().length > 0) {
      result[id] = entry.trim();
    }
  }
  return result;
}

export function pruneProfileImages(
  value: unknown,
  availableProfiles: ReadonlyArray<readonly [string, string]>,
): Record<string, string> {
  const normalized = normalizeProfileImages(value);
  const validIds = new Set(availableProfiles.map(([id]) => id));
  const result: Record<string, string> = {};
  for (const [id, imagePath] of Object.entries(normalized)) {
    if (validIds.has(id)) {
      result[id] = imagePath;
    }
  }
  return result;
}

export function formatBackupRestoreMessage(summary: BackupRestoreSummary, t: TranslateFn): string {
  const params: Record<string, unknown> = {
    profiles: summary.profiles_count,
    watches: summary.watches_restored,
    skipped: summary.watches_skipped,
    downgraded: summary.watches_downgraded,
  };
  if (summary.watches_skipped > 0 && summary.watches_downgraded > 0) {
    return t("settings.backup_restored_skipped_and_downgraded", params);
  }
  if (summary.watches_downgraded > 0) {
    return t("settings.backup_restored_downgraded", params);
  }
  if (summary.watches_skipped > 0) {
    return t("settings.backup_restored_with_skipped", params);
  }
  return t("settings.backup_restored", params);
}

export function syncRadioCards(cards: readonly RadioCardTarget[], selected: string): void {
  const matched = cards.some((card) => card.value === selected);
  cards.forEach((card, index) => {
    const active = matched ? card.value === selected : index === 0;
    card.setChecked(active);
    card.setTabIndex(active ? 0 : -1);
  });
}

export function nextRadioIndex(current: number, length: number, key: string): number | null {
  if (length <= 0) return null;
  switch (key) {
    case "ArrowRight":
    case "ArrowDown":
      return (current + 1) % length;
    case "ArrowLeft":
    case "ArrowUp":
      return (current - 1 + length) % length;
    case "Home":
      return 0;
    case "End":
      return length - 1;
    default:
      return null;
  }
}

export function syncTooltip(target: TooltipTarget, infoLabel: string, hintText: string): void {
  target.setText(hintText);
  target.setTriggerLabel(infoLabel, hintText);
}

export async function browseImagePath(
  currentPath: string,
  pick: (initialDir?: string | null) => Promise<string | null>,
): Promise<{ path: string; updated: boolean }> {
  const chosen = await pick(currentPath.trim() || null);
  if (typeof chosen === "string" && chosen.trim().length > 0) {
    return { path: chosen, updated: true };
  }
  return { path: currentPath, updated: false };
}
