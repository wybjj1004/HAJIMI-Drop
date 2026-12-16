//! One-click full backup & restore of profiles, watches, floating settings, startup preferences,
//! and display language. Never auto-enables OS autostart/SendTo or executes any rules on restore.
#![allow(unsafe_code)] // Atomic MoveFileExW export write is confined to write_backup_file.

use crate::{
    commands::{profiles::validate_profile_identity, Host},
    drop_window::{self, FloatingSettings},
    i18n::{self, Language, Locale},
    lifecycle::DesktopHost,
    paths::{entry, DataPaths},
    startup::{self, StartupConfig, STARTUP_FILE},
};
use hajimi_core::{planner::Planner, watcher::WatchFolder, Profile};
use hajimi_platform::windows_dialogs::{self, DialogFilter};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::Write,
    os::windows::ffi::OsStrExt,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Runtime, State, WebviewWindow};
use windows_sys::Win32::Storage::FileSystem::{
    MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};

pub const BACKUP_SCHEMA_VERSION: u32 = 1;
pub const MAX_BACKUP_BYTES: u64 = 16 * 1024 * 1024;
const DEFAULT_BACKUP_FILENAME: &str = "hajimi-drop-backup.json";
const BACKUP_EXTENSION: &str = "json";
const BACKUP_FILTER_SPEC: &str = "*.json";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupBundle {
    pub schema_version: u32,
    pub exported_at_ms: i64,
    pub selected_profile_id: Option<String>,
    pub profiles: Vec<Profile>,
    pub floating: FloatingSettings,
    pub startup: StartupConfig,
    pub language: Option<String>,
    pub watches: Vec<WatchFolder>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupExportSummary {
    pub path: String,
    pub profiles_count: usize,
    pub watches_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRestoreSummary {
    pub profiles_count: usize,
    pub watches_restored: usize,
    pub watches_skipped: usize,
    pub language: Option<String>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub(crate) fn backup_dialog_filters(locale: &Locale) -> Vec<DialogFilter> {
    vec![DialogFilter::new(
        locale.text("settings.dialog_backup_filter"),
        BACKUP_FILTER_SPEC,
    )]
}

/// Collect a consistent snapshot of all profiles, settings, locale preference, and watched folders.
pub fn build_backup_bundle(host: &Host, paths: &DataPaths) -> Result<BackupBundle, &'static str> {
    let (profiles, selected_profile_id) = host.all_profiles_snapshot();
    let watches = host.watches_snapshot();
    let floating = drop_window::load_settings(&paths.root.join("floating.json"))
        .map_err(|_| "backup.export_failed")?;
    let startup = startup::load_startup_config(&paths.root.join(STARTUP_FILE))
        .map_err(|_| "backup.export_failed")?;
    let language = i18n::saved_code(paths);
    Ok(BackupBundle {
        schema_version: BACKUP_SCHEMA_VERSION,
        exported_at_ms: now_ms(),
        selected_profile_id,
        profiles,
        floating,
        startup,
        language,
        watches,
    })
}

/// Atomically serialize and write `bundle` to `target` using temp file + `MoveFileExW`.
pub fn write_backup_file(
    target: &Path,
    bundle: &BackupBundle,
) -> Result<BackupExportSummary, &'static str> {
    if !target.is_absolute() {
        return Err("backup.export_failed");
    }
    let parent = target.parent().ok_or("backup.export_failed")?;
    if !entry(parent)
        .map_err(|_| "backup.export_failed")?
        .is_some_and(|meta| meta.is_dir())
        || entry(target)
            .map_err(|_| "backup.export_failed")?
            .is_some_and(|meta| !meta.is_file())
    {
        return Err("backup.export_failed");
    }
    let path_str = target
        .to_str()
        .ok_or("settings.dialog_path_unrepresentable")?
        .to_owned();
    let bytes = serde_json::to_vec_pretty(bundle).map_err(|_| "backup.export_failed")?;
    let temp = parent.join(format!(
        ".hajimi-backup-{}-{}.tmp",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|_| "backup.export_failed")?;
    let written = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if written.is_err() {
        let _ = fs::remove_file(&temp);
        return Err("backup.export_failed");
    }
    let temp_wide: Vec<u16> = temp.as_os_str().encode_wide().chain([0]).collect();
    let target_wide: Vec<u16> = target.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: both NUL-terminated UTF-16 paths remain alive through MoveFileExW.
    if unsafe {
        MoveFileExW(
            temp_wide.as_ptr(),
            target_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        let _ = fs::remove_file(&temp);
        return Err("backup.export_failed");
    }
    Ok(BackupExportSummary {
        path: path_str,
        profiles_count: bundle.profiles.len(),
        watches_count: bundle.watches.len(),
    })
}

/// Strictly parse and validate a backup bundle BEFORE touching any on-disk state.
pub fn validate_backup_bundle(bytes: &[u8]) -> Result<BackupBundle, &'static str> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_BACKUP_BYTES {
        return Err("backup.invalid_file");
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "backup.invalid_file")?;
    let text = text.trim_start_matches('\u{feff}');
    let raw: serde_json::Value = serde_json::from_str(text).map_err(|_| "backup.invalid_file")?;
    let version = raw
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .ok_or("backup.invalid_file")?;
    if version != u64::from(BACKUP_SCHEMA_VERSION) {
        return Err("backup.unsupported_version");
    }
    let mut bundle: BackupBundle =
        serde_json::from_value(raw).map_err(|_| "backup.invalid_file")?;
    if bundle.profiles.len() > 1024 {
        return Err("backup.invalid_profile");
    }
    let mut seen_ids = HashSet::with_capacity(bundle.profiles.len());
    for profile in &bundle.profiles {
        validate_profile_identity(profile).map_err(|_| "backup.invalid_profile")?;
        Planner::validate_profile(profile).map_err(|_| "backup.invalid_profile")?;
        if !seen_ids.insert(profile.id.as_str()) {
            return Err("backup.invalid_profile");
        }
    }
    bundle.floating.opacity = bundle.floating.opacity.clamp(20, 100);
    if bundle
        .floating
        .image
        .as_ref()
        .is_some_and(|p| p.as_os_str().is_empty())
    {
        bundle.floating.image = None;
    }
    bundle
        .floating
        .profile_images
        .retain(|id, path| !id.trim().is_empty() && !path.as_os_str().is_empty());
    Ok(bundle)
}

/// Validate and restore a full backup bundle from `source`.
/// Rejects corrupt/invalid bundles before modifying any file on disk.
/// Never auto-enables OS autostart/SendTo or executes any rules.
pub fn restore_backup_file(
    host: &mut Host,
    paths: &DataPaths,
    language: Option<&Language>,
    source: &Path,
) -> Result<BackupRestoreSummary, &'static str> {
    if !source.is_absolute() {
        return Err("backup.invalid_file");
    }
    let Some(meta) = entry(source).map_err(|_| "backup.invalid_file")? else {
        return Err("backup.invalid_file");
    };
    if !meta.is_file() || meta.len() > MAX_BACKUP_BYTES {
        return Err("backup.invalid_file");
    }
    let bytes = fs::read(source).map_err(|_| "backup.invalid_file")?;
    let bundle = validate_backup_bundle(&bytes)?;

    let (profiles_count, watches_restored, watches_skipped) = host.replace_catalog_and_watches(
        bundle.profiles,
        bundle.selected_profile_id,
        bundle.watches,
    )?;

    drop_window::save_settings(&paths.root.join("floating.json"), &bundle.floating)
        .map_err(|_| "backup.restore_failed")?;
    startup::save_startup_config(&paths.root.join(STARTUP_FILE), &bundle.startup)
        .map_err(|_| "backup.restore_failed")?;

    let applied_language = bundle
        .language
        .as_deref()
        .and_then(|code| i18n::apply_restored_code(paths, language, code));

    Ok(BackupRestoreSummary {
        profiles_count,
        watches_restored,
        watches_skipped,
        language: applied_language,
    })
}

#[tauri::command(async)]
pub fn export_full_backup<R: Runtime>(
    window: WebviewWindow<R>,
    paths: State<'_, DataPaths>,
    language: State<'_, Language>,
    host: State<'_, DesktopHost>,
) -> Result<Option<BackupExportSummary>, String> {
    let owner = window.hwnd().ok().map(|h| h.0 as isize);
    let locale = language.current();
    let title = locale.text("settings.dialog_export_backup").to_owned();
    let filters = backup_dialog_filters(&locale);
    let Some(target) = windows_dialogs::pick_save_file(
        owner,
        None,
        Some(&title),
        Some(DEFAULT_BACKUP_FILENAME),
        Some(BACKUP_EXTENSION),
        &filters,
    )
    .map_err(|_| "settings.dialog_unavailable".to_owned())?
    else {
        return Ok(None);
    };

    let bundle = host
        .with_host_ref(|h| build_backup_bundle(h, &paths))
        .map_err(str::to_owned)?;
    let summary = write_backup_file(&target, &bundle).map_err(str::to_owned)?;
    Ok(Some(summary))
}

#[tauri::command(async)]
pub fn import_full_backup<R: Runtime>(
    app: AppHandle<R>,
    window: WebviewWindow<R>,
    paths: State<'_, DataPaths>,
    language: State<'_, Language>,
    host: State<'_, DesktopHost>,
) -> Result<Option<BackupRestoreSummary>, String> {
    let owner = window.hwnd().ok().map(|h| h.0 as isize);
    let locale = language.current();
    let title = locale.text("settings.dialog_import_backup").to_owned();
    let filters = backup_dialog_filters(&locale);
    let Some(source) = windows_dialogs::pick_file(owner, None, Some(&title), &filters)
        .map_err(|_| "settings.dialog_unavailable".to_owned())?
    else {
        return Ok(None);
    };

    let summary = host
        .with_host_mut_key(|h| restore_backup_file(h, &paths, Some(&language), &source))
        .map_err(str::to_owned)?;

    drop_window::reload_saved_settings(&app);
    drop_window::sync_active_profile(&app);
    if summary.language.is_some() {
        let updated = language.current();
        let _ = window.set_title(&updated.title());
        let _ = window.run_on_main_thread(crate::tray::refresh_tooltip);
    }
    Ok(Some(summary))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        drop_window::{FloatingSize, FloatingStyle},
        paths::Mode,
    };
    use hajimi_core::MonitorMode;
    use std::path::PathBuf;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> std::io::Result<Self> {
            let root = std::env::current_exe()?.with_file_name(format!(
                "s45-backup-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            fs::create_dir_all(&root)?;
            Ok(Self(root))
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn make_paths(root: PathBuf) -> std::io::Result<DataPaths> {
        fs::create_dir_all(&root)?;
        DataPaths::new(Mode::Portable, root)
    }

    #[test]
    fn full_backup_roundtrip_restores_profiles_settings_language_and_skips_missing_watches(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("roundtrip")?;
        let src_data = make_paths(dir.0.join("src-data"))?;
        let dst_data = make_paths(dir.0.join("dst-data"))?;
        let watch_existing = dir.0.join("InboxExisting");
        let watch_to_delete = dir.0.join("InboxDeletedLater");
        fs::create_dir_all(&watch_existing)?;
        fs::create_dir_all(&watch_to_delete)?;

        // Seed source host with 2 profiles, 2 watches, custom floating/startup/language settings.
        let mut src_host = Host::open(src_data.clone())?;
        let first = src_host.save_profile(
            r#"{"schema_version":1,"id":"work","name":"Work","rules":[{"id":"r1","name":"Docs","enabled":true,"target_kind":"file","filter_mode":"all","conditions":[{"type":"name_glob","pattern":"*.pdf","case_sensitive":false}],"actions":[{"type":"ignore","on_error":"stop"}],"continue_matching":false}]}"#,
            true,
            None,
        )?;
        let first_json = serde_json::to_value(&first)?["json"]
            .as_str()
            .ok_or("first json")?
            .to_owned();
        let _second = src_host.save_profile(
            r#"{"schema_version":1,"id":"photos","name":"Photos","rules":[]}"#,
            true,
            Some(&first_json),
        )?;
        src_host.save_watches(
            vec![],
            vec![
                WatchFolder {
                    id: "existing".into(),
                    path: watch_existing.clone(),
                    profile_id: "work".into(),
                    mode: MonitorMode::Review,
                    recursive: false,
                },
                WatchFolder {
                    id: "gone".into(),
                    path: watch_to_delete.clone(),
                    profile_id: "photos".into(),
                    mode: MonitorMode::Auto,
                    recursive: true,
                },
            ],
        )?;
        let custom_floating = FloatingSettings {
            opacity: 72,
            always_preview: true,
            style: FloatingStyle::FluentDark,
            size: FloatingSize::Large,
            wheel_switch_profile: false,
            lock_position: true,
            auto_hide_edge: true,
            ..FloatingSettings::default()
        };
        drop_window::save_settings(&src_data.root.join("floating.json"), &custom_floating)?;
        let custom_startup = StartupConfig {
            start_hidden: true,
            sendto_cleanup_on_exit: true,
        };
        startup::save_startup_config(&src_data.root.join(STARTUP_FILE), &custom_startup)?;
        assert_eq!(
            i18n::apply_restored_code(&src_data, None, "en-US"),
            Some("en-US".into())
        );

        let backup_file = dir.0.join("full-backup.json");
        let bundle = build_backup_bundle(&src_host, &src_data).map_err(std::io::Error::other)?;
        let exported = write_backup_file(&backup_file, &bundle).map_err(std::io::Error::other)?;
        assert_eq!(exported.profiles_count, 2);
        assert_eq!(exported.watches_count, 2);
        assert!(backup_file.is_file());

        // Simulate restoring on another machine where `watch_to_delete` no longer exists.
        fs::remove_dir_all(&watch_to_delete)?;
        let mut dst_host = Host::open(dst_data.clone())?;
        let dst_lang = Language::new(&dst_data);
        let restored = restore_backup_file(&mut dst_host, &dst_data, Some(&dst_lang), &backup_file)
            .map_err(std::io::Error::other)?;
        assert_eq!(
            restored,
            BackupRestoreSummary {
                profiles_count: 2,
                watches_restored: 1,
                watches_skipped: 1,
                language: Some("en-US".into()),
            }
        );

        // Verify persisted state after reopening destination host.
        let reopened = Host::open(dst_data.clone())?;
        let (profiles, selected) = reopened.all_profiles_snapshot();
        assert_eq!(profiles.len(), 2);
        assert_eq!(selected.as_deref(), Some("photos"));
        let watches = reopened.watches_snapshot();
        assert_eq!(watches.len(), 1);
        assert_eq!(watches[0].id, "existing");
        assert_eq!(watches[0].path, watch_existing);
        assert_eq!(
            drop_window::load_settings(&dst_data.root.join("floating.json"))?,
            custom_floating
        );
        assert_eq!(
            startup::load_startup_config(&dst_data.root.join(STARTUP_FILE))?,
            custom_startup
        );
        assert_eq!(i18n::saved_code(&dst_data).as_deref(), Some("en-US"));
        assert_eq!(dst_lang.current().text("app.name"), "HAJIMI-Drop");
        Ok(())
    }

    #[test]
    fn corrupt_or_invalid_backup_is_rejected_without_mutating_existing_state(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("reject-invalid")?;
        let data = make_paths(dir.0.join("data"))?;
        let mut host = Host::open(data.clone())?;
        host.save_profile(
            r#"{"schema_version":1,"id":"keep","name":"Keep Me","rules":[]}"#,
            true,
            None,
        )?;
        let before_floating = FloatingSettings {
            opacity: 65,
            ..FloatingSettings::default()
        };
        drop_window::save_settings(&data.root.join("floating.json"), &before_floating)?;

        // 1. Corrupt JSON
        let corrupt = dir.0.join("corrupt.json");
        fs::write(&corrupt, "{not json")?;
        assert_eq!(
            restore_backup_file(&mut host, &data, None, &corrupt),
            Err("backup.invalid_file")
        );

        // 2. Unsupported schema version
        let future = dir.0.join("v99.json");
        fs::write(
            &future,
            r#"{"schema_version":99,"exported_at_ms":0,"selected_profile_id":null,"profiles":[],"floating":{},"startup":{},"language":null,"watches":[]}"#,
        )?;
        assert_eq!(
            restore_backup_file(&mut host, &data, None, &future),
            Err("backup.unsupported_version")
        );

        // 3. Invalid profile rule destination (relative path fails Planner::validate_profile)
        let bad_profile = dir.0.join("bad-profile.json");
        fs::write(
            &bad_profile,
            r#"{"schema_version":1,"exported_at_ms":0,"selected_profile_id":"bad","profiles":[{"schema_version":1,"id":"bad","name":"Bad","rules":[{"id":"r1","name":"Rel","enabled":true,"target_kind":"file","filter_mode":"all","conditions":[],"actions":[{"type":"move","destination":"relative/path.txt","conflict_policy":"rename_new","on_error":"stop"}],"continue_matching":false}]}],"floating":{"opacity":99},"startup":{"start_hidden":true},"language":"en-US","watches":[]}"#,
        )?;
        assert_eq!(
            restore_backup_file(&mut host, &data, None, &bad_profile),
            Err("backup.invalid_profile")
        );

        // Existing profile, floating settings, startup, and language remain completely untouched.
        let (profiles, selected) = host.all_profiles_snapshot();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "keep");
        assert_eq!(selected.as_deref(), Some("keep"));
        assert_eq!(
            drop_window::load_settings(&data.root.join("floating.json"))?,
            before_floating
        );
        assert_eq!(
            startup::load_startup_config(&data.root.join(STARTUP_FILE))?,
            StartupConfig::default()
        );
        assert_eq!(i18n::saved_code(&data), None);
        Ok(())
    }
}
