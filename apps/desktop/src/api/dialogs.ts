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

export function pickExecutableFile(initialDir?: string | null): Promise<string | null> {
  return invoke<string | null>("pick_executable_file", {
    initialDir: initialDir?.trim() || null,
  });
}

/** Secure secret-reference management. Intentionally exposes NO plaintext getter. */
export const secretRefApi = {
  has: (secretRef: string) => invoke<boolean>("has_secret_ref", { secretRef }),
  set: (secretRef: string, secret: string) => invoke<void>("set_secret_ref", { secretRef, secret }),
  delete: (secretRef: string) => invoke<void>("delete_secret_ref", { secretRef }),
};

// 修改点(Phase B1): 手动探测 SFTP/FTPS 端点指纹 IPC 封装（零凭据发送，仅由用户显式点击触发）
export type UploadProtocol = "sftp" | "ftps_explicit" | "ftps_implicit";

export type UploadProbeResponse = {
  fingerprint_sha256: string;
  system_ca_trusted: boolean | null;
};

export function probeUploadFingerprint(
  protocol: UploadProtocol,
  host: string,
  port: number,
): Promise<UploadProbeResponse> {
  return invoke<UploadProbeResponse>("probe_upload_fingerprint", { protocol, host, port });
}

export type UpdateMode = "installed" | "portable";

export type UpdateManifest = {
  schema_version: number;
  version: string;
  published_at: string;
  installer_url: string;
  installer_sha256: string;
  portable_url: string;
  portable_sha256: string;
  notes_url: string;
};

export type UpdateCheckResult = {
  current_version: string;
  mode: UpdateMode;
  update_available: boolean;
  manifest: UpdateManifest | null;
  signature_verified: boolean;
};

export type VerifiedInstaller = {
  version: string;
  path: string;
  sha256: string;
  size_bytes: number;
};

export type StagedInstallerSummary = {
  version: string;
  sha256: string;
  size_bytes: number;
};

export type UpdaterInfo = {
  current_version: string;
  mode: UpdateMode;
  manifest_url: string;
  staged_installer: StagedInstallerSummary | null;
};

/** Strictly manual updater IPC — never called automatically on startup or in background. */
export const updaterApi = {
  info: () => invoke<UpdaterInfo>("get_updater_info"),
  check: () => invoke<UpdateCheckResult>("check_for_updates"),
  download: () => invoke<VerifiedInstaller>("download_verified_installer"),
  launch: (expectedSha256: string) =>
    invoke<void>("launch_verified_installer", { expectedSha256 }),
};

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
