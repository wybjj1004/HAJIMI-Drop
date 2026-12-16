export type FloatingStyle = "glass" | "fluent_dark" | "fluent_light" | "classic";

export const FLOATING_STYLES: readonly FloatingStyle[] = [
  "glass",
  "fluent_dark",
  "fluent_light",
  "classic",
];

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
