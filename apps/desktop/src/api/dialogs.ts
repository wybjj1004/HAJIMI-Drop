import { invoke } from "@tauri-apps/api/core";

export type StartupSettings = {
  autostart: boolean;
  start_hidden: boolean;
};

export type IntegrationSettings = {
  sendto_enabled: boolean;
  sendto_cleanup_on_exit: boolean;
  portable_mode: boolean;
};

export type BackupExportSummary = {
  path: string;
  profiles_count: number;
  watches_count: number;
};

export type BackupRestoreSummary = {
  profiles_count: number;
  watches_restored: number;
  watches_skipped: number;
  watches_downgraded: number;
  language: string | null;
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

export const integrationApi = {
  get: () => invoke<IntegrationSettings>("get_integration_settings"),
  setSendTo: (enabled: boolean) => invoke<boolean>("set_sendto_enabled", { enabled }),
  setSendToCleanup: (enabled: boolean) =>
    invoke<boolean>("set_sendto_cleanup_on_exit", { enabled }),
};

export const backupApi = {
  exportAll: () => invoke<BackupExportSummary | null>("export_full_backup"),
  importAll: () => invoke<BackupRestoreSummary | null>("import_full_backup"),
};
