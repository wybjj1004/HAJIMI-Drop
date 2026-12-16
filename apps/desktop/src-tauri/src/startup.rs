//! Startup preferences (Windows HKCU autostart + start-hidden-to-tray) and native Win32
//! folder/image picker Tauri commands.
#![allow(unsafe_code)] // Atomic MoveFileExW persistence is confined to save_startup_config_unlocked.

use crate::{
    i18n::{Language, Locale},
    paths::{entry, DataPaths},
};
use hajimi_platform::{
    windows::WindowsPlatform,
    windows_dialogs::{self, DialogFilter},
    AutostartProvider,
};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{Runtime, State, WebviewWindow};
use windows_sys::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

pub const STARTUP_FILE: &str = "startup.json";
const AUTOSTART_NAME: &str = "HAJIMI-Drop";
const IMAGE_FILTER_SPEC: &str = "*.bmp;*.png;*.jpg;*.jpeg;*.ico";
const BMP_FILTER_SPEC: &str = "*.bmp";

static STARTUP_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StartupConfig {
    pub start_hidden: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupSettings {
    pub autostart: bool,
    pub start_hidden: bool,
}

pub fn load_startup_config(path: &Path) -> io::Result<StartupConfig> {
    if entry(path)?.is_some_and(|meta| !meta.is_file()) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    match fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(StartupConfig::default()),
        Err(err) => Err(err),
    }
}

pub fn save_startup_config(path: &Path, config: &StartupConfig) -> io::Result<()> {
    let _guard = STARTUP_LOCK
        .lock()
        .map_err(|_| io::Error::other("startup settings lock poisoned"))?;
    save_startup_config_unlocked(path, config)
}

fn save_startup_config_unlocked(path: &Path, config: &StartupConfig) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    if !entry(parent)?.is_some_and(|meta| meta.is_dir())
        || entry(path)?.is_some_and(|meta| !meta.is_file())
    {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let bytes = serde_json::to_vec(config).map_err(io::Error::other)?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = result {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    let temp_wide: Vec<u16> = temp.as_os_str().encode_wide().chain([0]).collect();
    let path_wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: both UTF-16 buffers are NUL-terminated and live for the duration of MoveFileExW.
    if unsafe {
        MoveFileExW(
            temp_wide.as_ptr(),
            path_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        let err = io::Error::last_os_error();
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    Ok(())
}

/// Returns whether the floating drop target should be shown immediately when installed at startup.
/// Defaults to `true` when `startup.json` is absent or unreadable so legacy/probe runs stay visible.
pub fn initial_floating_visible(path: &Path) -> bool {
    !load_startup_config(path).unwrap_or_default().start_hidden
}

pub(crate) fn read_startup_settings(
    path: &Path,
    provider: &dyn AutostartProvider,
) -> Result<StartupSettings, &'static str> {
    let config = load_startup_config(path).map_err(|_| "settings.unavailable")?;
    let autostart = provider
        .autostart_enabled()
        .map_err(|_| "settings.autostart_read_failed")?;
    Ok(StartupSettings {
        autostart,
        start_hidden: config.start_hidden,
    })
}

pub(crate) fn update_autostart(
    provider: &mut dyn AutostartProvider,
    enabled: bool,
) -> Result<bool, &'static str> {
    provider
        .set_autostart_enabled(enabled)
        .map_err(|_| "settings.autostart_save_failed")?;
    Ok(enabled)
}

pub(crate) fn update_start_hidden(path: &Path, enabled: bool) -> Result<bool, &'static str> {
    save_startup_config(
        path,
        &StartupConfig {
            start_hidden: enabled,
        },
    )
    .map_err(|_| "settings.startup_save_failed")?;
    Ok(enabled)
}

fn current_platform() -> Result<WindowsPlatform, &'static str> {
    let exe = env::current_exe().map_err(|_| "settings.autostart_read_failed")?;
    WindowsPlatform::new(AUTOSTART_NAME, &exe, &[]).map_err(|_| "settings.autostart_read_failed")
}

pub(crate) fn image_dialog_filters(locale: &Locale) -> Vec<DialogFilter> {
    vec![
        DialogFilter::new(
            locale.text("settings.dialog_image_filter"),
            IMAGE_FILTER_SPEC,
        ),
        DialogFilter::new(locale.text("settings.dialog_bmp_filter"), BMP_FILTER_SPEC),
    ]
}

pub(crate) fn dialog_path_to_string(path: Option<PathBuf>) -> Result<Option<String>, String> {
    match path {
        None => Ok(None),
        Some(value) => value
            .into_os_string()
            .into_string()
            .map(Some)
            .map_err(|_| "settings.dialog_path_unrepresentable".to_owned()),
    }
}

fn normalize_initial_dir(input: Option<String>) -> Option<PathBuf> {
    input
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

#[tauri::command(async)]
pub fn get_startup_settings(paths: State<'_, DataPaths>) -> Result<StartupSettings, String> {
    let platform = current_platform().map_err(str::to_owned)?;
    read_startup_settings(&paths.root.join(STARTUP_FILE), &platform).map_err(str::to_owned)
}

#[tauri::command(async)]
pub fn set_autostart(enabled: bool) -> Result<bool, String> {
    let exe = env::current_exe().map_err(|_| "settings.autostart_save_failed".to_owned())?;
    let mut platform = WindowsPlatform::new(AUTOSTART_NAME, &exe, &[])
        .map_err(|_| "settings.autostart_save_failed".to_owned())?;
    update_autostart(&mut platform, enabled).map_err(str::to_owned)
}

#[tauri::command(async)]
pub fn set_start_hidden(paths: State<'_, DataPaths>, enabled: bool) -> Result<bool, String> {
    update_start_hidden(&paths.root.join(STARTUP_FILE), enabled).map_err(str::to_owned)
}

#[tauri::command(async)]
pub fn pick_folder<R: Runtime>(
    window: WebviewWindow<R>,
    language: State<'_, Language>,
    initial_dir: Option<String>,
) -> Result<Option<String>, String> {
    let owner = window.hwnd().ok().map(|h| h.0 as isize);
    let title = language
        .current()
        .text("settings.dialog_pick_folder")
        .to_owned();
    let initial = normalize_initial_dir(initial_dir);
    let picked = windows_dialogs::pick_folder(owner, initial.as_deref(), Some(&title))
        .map_err(|_| "settings.dialog_unavailable".to_owned())?;
    dialog_path_to_string(picked)
}

#[tauri::command(async)]
pub fn pick_image_file<R: Runtime>(
    window: WebviewWindow<R>,
    language: State<'_, Language>,
    initial_dir: Option<String>,
) -> Result<Option<String>, String> {
    let owner = window.hwnd().ok().map(|h| h.0 as isize);
    let locale = language.current();
    let title = locale.text("settings.dialog_pick_image").to_owned();
    let filters = image_dialog_filters(&locale);
    let initial = normalize_initial_dir(initial_dir);
    let picked = windows_dialogs::pick_file(owner, initial.as_deref(), Some(&title), &filters)
        .map_err(|_| "settings.dialog_unavailable".to_owned())?;
    dialog_path_to_string(picked)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hajimi_platform::{mock::MockPlatform, PlatformErrorKind, PlatformOperation};
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> io::Result<Self> {
            let root = std::env::current_exe()?.with_file_name(format!(
                "s45-startup-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            fs::create_dir(&root)?;
            Ok(Self(root))
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn startup_config_defaults_and_persists_atomically() -> io::Result<()> {
        let dir = TempDir::new("persist")?;
        let file = dir.0.join(STARTUP_FILE);

        assert_eq!(
            load_startup_config(&file)?,
            StartupConfig {
                start_hidden: false
            }
        );
        assert!(initial_floating_visible(&file));

        assert_eq!(update_start_hidden(&file, true), Ok(true));
        assert_eq!(
            load_startup_config(&file)?,
            StartupConfig { start_hidden: true }
        );
        assert!(!initial_floating_visible(&file));
        // No leftover temp file after atomic MoveFileExW replace.
        assert_eq!(fs::read_dir(&dir.0)?.count(), 1);

        assert_eq!(update_start_hidden(&file, false), Ok(false));
        assert_eq!(
            load_startup_config(&file)?,
            StartupConfig {
                start_hidden: false
            }
        );
        assert!(initial_floating_visible(&file));

        // Corrupt JSON fails load and initial_floating_visible safely defaults to visible.
        fs::write(&file, "{broken")?;
        assert!(load_startup_config(&file).is_err());
        assert!(initial_floating_visible(&file));
        Ok(())
    }

    #[test]
    fn startup_settings_delegate_to_autostart_provider_and_propagate_errors() -> io::Result<()> {
        let dir = TempDir::new("mock-autostart")?;
        let file = dir.0.join(STARTUP_FILE);
        let mut mock = MockPlatform::default();

        assert_eq!(
            read_startup_settings(&file, &mock),
            Ok(StartupSettings {
                autostart: false,
                start_hidden: false,
            })
        );

        assert_eq!(update_autostart(&mut mock, true), Ok(true));
        assert_eq!(update_start_hidden(&file, true), Ok(true));
        assert_eq!(
            read_startup_settings(&file, &mock),
            Ok(StartupSettings {
                autostart: true,
                start_hidden: true,
            })
        );

        mock.set_failure(
            PlatformOperation::AutostartWrite,
            Some(PlatformErrorKind::PermissionDenied),
        );
        assert_eq!(
            update_autostart(&mut mock, false),
            Err("settings.autostart_save_failed")
        );
        // Failed write preserves previous autostart state.
        assert_eq!(mock.autostart_enabled(), Ok(true));

        mock.set_failure(
            PlatformOperation::AutostartRead,
            Some(PlatformErrorKind::Unavailable),
        );
        assert_eq!(
            read_startup_settings(&file, &mock),
            Err("settings.autostart_read_failed")
        );
        Ok(())
    }

    #[test]
    fn image_dialog_filters_and_path_conversion_validate_inputs() {
        let filters = image_dialog_filters(&crate::i18n::ZH);
        assert_eq!(filters.len(), 2);
        assert_eq!(filters[0].spec, "*.bmp;*.png;*.jpg;*.jpeg;*.ico");
        assert_eq!(filters[1].spec, "*.bmp");
        assert!(!filters[0].name.is_empty());
        assert_eq!(
            filters[0].name,
            crate::i18n::ZH.text("settings.dialog_image_filter")
        );

        assert_eq!(dialog_path_to_string(None), Ok(None));
        assert_eq!(
            dialog_path_to_string(Some(PathBuf::from(r"C:\Images\drop.bmp"))),
            Ok(Some(r"C:\Images\drop.bmp".to_owned()))
        );
        let unpaired = PathBuf::from(OsString::from_wide(&[0xd801]));
        assert_eq!(
            dialog_path_to_string(Some(unpaired)),
            Err("settings.dialog_path_unrepresentable".to_owned())
        );

        assert_eq!(normalize_initial_dir(None), None);
        assert_eq!(normalize_initial_dir(Some("   ".into())), None);
        assert_eq!(
            normalize_initial_dir(Some(r"  C:\Inbox  ".into())),
            Some(PathBuf::from(r"C:\Inbox"))
        );
    }
}
