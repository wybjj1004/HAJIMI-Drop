import type {
  BackupRestoreSummary,
  StagedInstallerSummary,
  UpdateCheckResult,
  UpdateMode,
  UpdaterInfo,
  VerifiedInstaller,
} from "../api/dialogs.ts";
import type { TranslateFn } from "./viewFormat.ts";

export type FloatingStyle = "glass" | "fluent_dark" | "fluent_light" | "classic";
// 修改点(Step 1 悬浮框自由调节尺寸): 尺寸改为 36..=160 逻辑像素数值，同时兼容旧版 small/medium/large 字符串。
export type FloatingSize = number;

export const FLOATING_STYLES: readonly FloatingStyle[] = [
  "glass",
  "fluent_dark",
  "fluent_light",
  "classic",
];

export const FLOATING_SIZE_MIN = 36;
export const FLOATING_SIZE_MAX = 160;
export const FLOATING_SIZE_DEFAULT = 104;
export const FLOATING_SIZES: readonly FloatingSize[] = [48, 64, 84, 104, 128];

const LEGACY_FLOATING_SIZES: Readonly<Record<string, FloatingSize>> = {
  mini: 48,
  compact: 64,
  small: 84,
  medium: 104,
  large: 128,
};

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
  if (typeof value === "number" && Number.isFinite(value)) {
    return Math.min(FLOATING_SIZE_MAX, Math.max(FLOATING_SIZE_MIN, Math.round(value)));
  }
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (trimmed in LEGACY_FLOATING_SIZES) {
      return LEGACY_FLOATING_SIZES[trimmed];
    }
    if (/^\d+$/.test(trimmed)) {
      const parsed = Number(trimmed);
      if (Number.isFinite(parsed)) {
        return Math.min(FLOATING_SIZE_MAX, Math.max(FLOATING_SIZE_MIN, Math.round(parsed)));
      }
    }
  }
  return FLOATING_SIZE_DEFAULT;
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

export type UpdaterUiState = {
  info: UpdaterInfo | null;
  checkResult: UpdateCheckResult | null;
  staged: StagedInstallerSummary | null;
  checking: boolean;
  downloading: boolean;
  launching: boolean;
  confirmLaunch: boolean;
  errorKey: string | null;
};

export type UpdaterCardModel = {
  versionLabel: string;
  modeKey: "settings.updater_mode_portable" | "settings.updater_mode_installed";
  canCheck: boolean;
  canDownload: boolean;
  canLaunch: boolean;
  showPortableManual: boolean;
  portableUrl: string | null;
  portableSha256: string | null;
  installerSha256: string | null;
  signatureVerified: boolean;
  statusKey: string;
  statusParams: Record<string, unknown>;
};

export function createUpdaterUiState(info: UpdaterInfo | null = null): UpdaterUiState {
  return {
    info,
    checkResult: null,
    staged: info?.staged_installer ?? null,
    checking: false,
    downloading: false,
    launching: false,
    confirmLaunch: false,
    errorKey: null,
  };
}

export function applyStagedInstaller(
  state: UpdaterUiState,
  verified: VerifiedInstaller,
): UpdaterUiState {
  return {
    ...state,
    staged: {
      version: verified.version,
      sha256: verified.sha256,
      size_bytes: verified.size_bytes,
    },
    confirmLaunch: false,
    errorKey: null,
  };
}

export function reconcileUpdaterInfo(state: UpdaterUiState, info: UpdaterInfo): UpdaterUiState {
  return { ...state, info, staged: info.staged_installer };
}

export function reconcileUpdaterCheck(state: UpdaterUiState, result: UpdateCheckResult): UpdaterUiState {
  return {
    ...state,
    checking: false,
    checkResult: result,
    staged: result.update_available && result.manifest?.installer_sha256 === state.staged?.sha256
      ? state.staged
      : null,
    errorKey: null,
  };
}

export function failUpdaterLaunch(state: UpdaterUiState): UpdaterUiState {
  return { ...state, launching: false, staged: null, confirmLaunch: false };
}

export function buildUpdaterCardModel(state: UpdaterUiState): UpdaterCardModel {
  const mode: UpdateMode = state.checkResult?.mode ?? state.info?.mode ?? "installed";
  const version = state.checkResult?.current_version ?? state.info?.current_version ?? "";
  const busy = state.checking || state.downloading || state.launching;
  const manifest = state.checkResult?.manifest ?? null;
  const available = Boolean(state.checkResult?.update_available && manifest);
  const isPortable = mode === "portable";

  let statusKey = "settings.updater_idle";
  let statusParams: Record<string, unknown> = {};
  if (state.checking) {
    statusKey = "settings.updater_checking";
  } else if (state.downloading) {
    statusKey = "settings.updater_downloading";
  } else if (state.launching) {
    statusKey = "settings.updater_launching";
  } else if (state.errorKey) {
    statusKey = state.errorKey;
  } else if (state.staged && !isPortable) {
    statusKey = "settings.updater_staged_ready";
    statusParams = { version: state.staged.version };
  } else if (state.checkResult) {
    if (available && manifest) {
      statusKey = isPortable ? "settings.updater_available_portable" : "settings.updater_available_installed";
      statusParams = { version: manifest.version, published: manifest.published_at };
    } else {
      statusKey = "settings.updater_up_to_date";
      statusParams = { version };
    }
  }

  return {
    versionLabel: version ? `v${version}` : "",
    modeKey: isPortable ? "settings.updater_mode_portable" : "settings.updater_mode_installed",
    canCheck: !busy,
    canDownload: !busy && !isPortable && available && !state.staged,
    canLaunch: !busy && !isPortable && state.staged !== null,
    showPortableManual: isPortable && available && manifest !== null,
    portableUrl: isPortable && available && manifest ? manifest.portable_url : null,
    portableSha256: isPortable && available && manifest ? manifest.portable_sha256 : null,
    installerSha256: state.staged?.sha256 ?? (!isPortable && available && manifest ? manifest.installer_sha256 : null),
    signatureVerified: Boolean(state.checkResult?.signature_verified),
    statusKey,
    statusParams,
  };
}
