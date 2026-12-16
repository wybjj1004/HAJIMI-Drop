import { invoke } from "@tauri-apps/api/core";

export type StartupSettings = {
  autostart: boolean;
  start_hidden: boolean;
};

export function pickFolder(initialDir?: string | null): Promise<string | null> {
  return invoke<string | null>("pick_folder", {
    initialDir: initialDir?.trim() || null,
  });
}

export function pickImageFile(initialDir?: string | null): Promise<string | null> {
  return invoke<string | null>("pick_image_file", {
    initialDir: initialDir?.trim() || null,
  });
}

export const startupApi = {
  get: () => invoke<StartupSettings>("get_startup_settings"),
  setAutostart: (enabled: boolean) => invoke<boolean>("set_autostart", { enabled }),
  setStartHidden: (enabled: boolean) => invoke<boolean>("set_start_hidden", { enabled }),
};
