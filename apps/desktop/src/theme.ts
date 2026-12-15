import { invoke } from "@tauri-apps/api/core";

export type ThemeMode = "system" | "dark" | "light";
export const THEME_MODES: readonly ThemeMode[] = ["system", "dark", "light"];
export const THEME_STORAGE_KEY = "hajimi.theme.v1";

export type ThemeStorage = Pick<Storage, "getItem" | "setItem">;
export type ThemeTarget = { setAttribute(name: string, value: string): void };
export type ThemeSender = (command: string, args: { theme: ThemeMode }) => Promise<unknown>;

export function normalizeTheme(value: unknown): ThemeMode {
  return value === "dark" || value === "light" || value === "system" ? value : "system";
}

export function loadTheme(storage?: ThemeStorage | null): ThemeMode {
  try {
    const store = storage === undefined ? globalThis.localStorage : storage;
    return normalizeTheme(store?.getItem(THEME_STORAGE_KEY));
  } catch {
    return "system";
  }
}

export function saveTheme(mode: ThemeMode, storage?: ThemeStorage | null): boolean {
  try {
    const store = storage === undefined ? globalThis.localStorage : storage;
    store?.setItem(THEME_STORAGE_KEY, normalizeTheme(mode));
    return true;
  } catch {
    return false;
  }
}

export function applyThemeToDocument(mode: unknown, root?: ThemeTarget | null): ThemeMode {
  const normalized = normalizeTheme(mode);
  const target = root === undefined ? globalThis.document?.documentElement : root;
  target?.setAttribute("data-theme", normalized);
  return normalized;
}

export async function syncWindowTheme(
  mode: unknown,
  send: ThemeSender = (command, args) => invoke(command, args),
): Promise<boolean> {
  try {
    await send("set_window_theme", { theme: normalizeTheme(mode) });
    return true;
  } catch {
    return false;
  }
}

export async function setTheme(
  mode: unknown,
  deps?: { storage?: ThemeStorage | null; root?: ThemeTarget | null; send?: ThemeSender },
): Promise<ThemeMode> {
  const normalized = applyThemeToDocument(mode, deps?.root);
  saveTheme(normalized, deps?.storage);
  await syncWindowTheme(normalized, deps?.send);
  return normalized;
}
