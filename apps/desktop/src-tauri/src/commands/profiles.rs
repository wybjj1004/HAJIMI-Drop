//! Only numeric slots in the local index are trusted. User IDs are never file names.
use super::*;
use hajimi_core::CoreError;
use std::io::Write;

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    schema_version: u32,
    selected: String,
    slots: Vec<u32>,
}

#[derive(PartialEq)]
pub(super) struct Catalog {
    index: Option<Index>,
    files: HashMap<String, PathBuf>,
    pub(super) profiles: HashMap<String, Profile>,
}

fn read_profile(path: &Path) -> io::Result<Option<Profile>> {
    let Some(text) = read_config(path)? else {
        return Ok(None);
    };
    let profile = Profile::from_json(&text).map_err(io::Error::other)?;
    validate_identity(&profile).map_err(|_| invalid())?;
    Ok(Some(profile))
}

pub(crate) fn validate_profile_identity(profile: &Profile) -> Result<(), &'static str> {
    validate_identity(profile)
}

fn validate_identity(profile: &Profile) -> Result<(), &'static str> {
    let mut ids = HashSet::new();
    let valid = |s: &str| !s.trim().is_empty() && !s.contains('\0');
    if !valid(&profile.id) || !valid(&profile.name) {
        return Err("cli.invalid_profile");
    }
    if profile.rules.iter().any(|rule| {
        !valid(&rule.id) || !valid(&rule.name) || !ids.insert(&rule.id) || rule.actions.is_empty()
    }) {
        return Err("cli.invalid_rule");
    }
    Ok(())
}

impl Catalog {
    pub(super) fn load(paths: &DataPaths) -> io::Result<Self> {
        let mut profiles = HashMap::new();
        let mut files = HashMap::new();
        let base = read_profile(&paths.profile)?;
        let index = match read_config(&paths.root.join("profiles.json"))? {
            Some(text) => Some(serde_json::from_str::<Index>(&text)?),
            None => base.as_ref().map(|p| Index {
                schema_version: 1,
                selected: p.id.clone(),
                slots: vec![],
            }),
        };
        if let Some(index) = &index {
            let base = base.ok_or_else(invalid)?;
            files.insert(base.id.clone(), paths.profile.clone());
            profiles.insert(base.id.clone(), base);
            for slot in &index.slots {
                let path = paths.root.join(format!("profile-{slot}.json"));
                let profile = read_profile(&path)?.ok_or_else(invalid)?;
                files.insert(profile.id.clone(), path);
                if profiles.insert(profile.id.clone(), profile).is_some() {
                    return Err(invalid());
                }
            }
            if index.schema_version != 1 || !profiles.contains_key(&index.selected) {
                return Err(invalid());
            }
        }
        Ok(Self {
            index,
            files,
            profiles,
        })
    }

    pub(super) fn selected(&self) -> Option<&str> {
        self.index.as_ref().map(|i| i.selected.as_str())
    }

    pub(super) fn trusted(&self, paths: &DataPaths, id: &str, path: &Path) -> bool {
        if !self.files.get(id).is_some_and(|p| p == path) {
            return false;
        }
        // The original CLI entry point is independent of the optional slot index.
        if path == paths.profile {
            return read_profile(path).ok().flatten().as_ref() == self.profiles.get(id);
        }
        Self::load(paths).is_ok_and(|disk| {
            disk.files.get(id) == self.files.get(id)
                && disk.profiles.get(id) == self.profiles.get(id)
        })
    }

    pub(super) fn current(&self, paths: &DataPaths) -> bool {
        Self::load(paths).as_ref().is_ok_and(|disk| disk == self)
    }
}

pub type ProfileMenuSnapshot = (Vec<(String, String)>, Option<String>);

#[derive(serde::Serialize)]
pub struct ProfileState {
    profiles: Vec<(String, String)>,
    path: Option<PathBuf>,
    // Pass the document as text so 64-bit integers survive Tauri's JS boundary.
    pub(super) json: Option<String>,
}

#[derive(serde::Serialize)]
pub struct ImportPreview {
    json: String,
    warnings: Vec<Warning>,
}
#[derive(serde::Serialize)]
struct Warning {
    entry_index: Option<usize>,
    message: LocalizedMessage,
}

#[tauri::command(async)]
pub fn preview_profile_import(
    text: String,
    legacy: bool,
) -> Result<ImportPreview, LocalizedMessage> {
    let (profile, warnings) = if legacy {
        let imported = hajimi_core::import_legacy_dropit_ini(&text).map_err(|e| e.message)?;
        (
            imported.profile,
            imported
                .warnings
                .into_iter()
                .map(|w| Warning {
                    entry_index: w.entry_index,
                    message: w.message,
                })
                .collect(),
        )
    } else {
        (
            Profile::from_json(text.trim_start_matches('\u{feff}')).map_err(|e| e.message)?,
            vec![],
        )
    };
    validate_identity(&profile).map_err(LocalizedMessage::new)?;
    Ok(ImportPreview {
        json: profile.to_json().map_err(|e| e.message)?,
        warnings,
    })
}

fn write_error(_: io::Error) -> CoreError {
    LocalizedMessage::new("rules.write_failed").into()
}

#[allow(unsafe_code)]
fn move_new(tmp: &Path, path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_WRITE_THROUGH};

    let tmp: Vec<_> = tmp.as_os_str().encode_wide().chain([0]).collect();
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // No REPLACE_EXISTING or COPY_ALLOWED: the same-directory rename must win
    // the destination name itself. Both NUL-terminated paths live through the call.
    if unsafe { MoveFileExW(tmp.as_ptr(), path.as_ptr(), MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// Only clean up a temporary name we created and haven't already moved.
fn publish(path: &Path, text: &str, replace: bool) -> io::Result<()> {
    let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), now_ms()));
    let mut file = fs::File::create_new(&tmp)?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|_| file.sync_all());
    drop(file);
    let result = written.and_then(|_| {
        if replace {
            if !local_file(path)? {
                return Err(invalid());
            }
            fs::rename(&tmp, path)
        } else {
            move_new(&tmp, path)
        }
    });
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct CatalogRestoreOutcome {
    pub(crate) profiles_count: usize,
    pub(crate) watches_restored: usize,
    pub(crate) watches_skipped: usize,
    pub(crate) watches_downgraded: usize,
    pub(crate) restored_language: Option<String>,
}

pub(crate) const MAX_BACKUP_PROFILES: usize = 256;
pub(crate) const MAX_BACKUP_WATCHES: usize = 256;

struct FileBackup {
    path: PathBuf,
    original: Option<Vec<u8>>,
}

struct RestoreTransaction {
    backups: Vec<FileBackup>,
    created: Vec<PathBuf>,
    committed: bool,
}

impl RestoreTransaction {
    fn new() -> Self {
        Self {
            backups: Vec::new(),
            created: Vec::new(),
            committed: false,
        }
    }

    fn snapshot_existing(&mut self, path: &Path) -> io::Result<()> {
        if self.backups.iter().any(|entry| entry.path == path) {
            return Ok(());
        }
        let original = match entry(path)? {
            Some(meta) if meta.is_file() => Some(fs::read(path)?),
            Some(_) => return Err(invalid()),
            None => None,
        };
        self.backups.push(FileBackup {
            path: path.to_path_buf(),
            original,
        });
        Ok(())
    }

    fn track_created(&mut self, path: PathBuf) {
        self.created.push(path);
    }

    fn commit(&mut self) {
        self.committed = true;
    }

    fn rollback(&mut self) {
        if self.committed {
            return;
        }
        for path in self.created.drain(..).rev() {
            let _ = fs::remove_file(path);
        }
        for backup in self.backups.drain(..).rev() {
            match backup.original {
                Some(bytes) => {
                    let _ = publish_atomic_bytes(&backup.path, &bytes);
                }
                None => {
                    let _ = fs::remove_file(&backup.path);
                }
            }
        }
        self.committed = true;
    }
}

impl Drop for RestoreTransaction {
    fn drop(&mut self) {
        self.rollback();
    }
}

#[allow(unsafe_code)]
fn publish_atomic_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    if entry(path)?.is_some_and(|meta| !meta.is_file()) {
        return Err(invalid());
    }
    let tmp = path.with_extension(format!(
        "{}.{}.restore.tmp",
        std::process::id(),
        NEXT_PREVIEW.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut file = fs::File::create_new(&tmp)?;
    let written = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    if let Err(err) = written {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    let tmp_wide: Vec<_> = tmp.as_os_str().encode_wide().chain([0]).collect();
    let path_wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: both NUL-terminated UTF-16 paths remain alive through MoveFileExW.
    if unsafe {
        MoveFileExW(
            tmp_wide.as_ptr(),
            path_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        let err = io::Error::last_os_error();
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

fn publish_atomic_overwrite(path: &Path, text: &str) -> io::Result<()> {
    publish_atomic_bytes(path, text.as_bytes())
}

impl Host {
    pub fn profile_ids(&self) -> HashSet<String> {
        self.config.catalog.profiles.keys().cloned().collect()
    }

    // Read the actual disk version on startup and after a stale editor write.
    // A changed set of IDs needs the watch-binding checks of the full reload.
    pub fn editor_state(&mut self) -> Result<ProfileState, CoreError> {
        let disk =
            Catalog::load(&self.paths).map_err(|_| LocalizedMessage::new("rules.load_failed"))?;
        if disk != self.config.catalog {
            if self
                .config
                .catalog
                .profiles
                .keys()
                .all(|id| disk.profiles.contains_key(id))
            {
                self.invalidate_previews();
                self.config.catalog = disk;
            } else if !matches!(
                self.request(Request::ReloadConfig {}, &mut Notices::default()),
                Response::Reloaded {}
            ) {
                return Err(LocalizedMessage::new("rules.load_failed").into());
            }
        }
        self.profile_state()
    }

    pub fn all_profiles_snapshot(&self) -> (Vec<Profile>, Option<String>) {
        let catalog = &self.config.catalog;
        let mut profiles: Vec<Profile> = catalog.profiles.values().cloned().collect();
        profiles.sort_by(|a, b| a.id.cmp(&b.id));
        (profiles, catalog.selected().map(str::to_owned))
    }

    /// Transactionally replace the on-disk profile catalog, watches, floating/startup settings,
    /// and language preference from a validated backup bundle.
    ///
    /// - Unconditionally downgrades every restored `MonitorMode::Auto` watch folder to
    ///   `MonitorMode::Review` so restore never triggers automatic rule execution.
    /// - Snapshots all touched files before mutation and rolls back every file in reverse order
    ///   on any write/reload error, deleting old `profile-*.json` slots only after 100% success.
    pub(crate) fn replace_full_backup_state(
        &mut self,
        bundle: crate::backup::BackupBundle,
    ) -> std::result::Result<CatalogRestoreOutcome, &'static str> {
        self.replace_full_backup_state_with_hook(bundle, || Ok(()))
    }

    pub(crate) fn replace_full_backup_state_with_hook(
        &mut self,
        bundle: crate::backup::BackupBundle,
        after_writes_hook: impl FnOnce() -> Result<(), &'static str>,
    ) -> std::result::Result<CatalogRestoreOutcome, &'static str> {
        let crate::backup::BackupBundle {
            profiles,
            selected_profile_id,
            watches,
            floating,
            startup,
            language,
            ..
        } = bundle;
        let floating = &floating;
        let startup = &startup;
        let language_code = language.as_deref();
        if profiles.len() > MAX_BACKUP_PROFILES {
            return Err("backup.invalid_profile");
        }
        if watches.len() > MAX_BACKUP_WATCHES {
            return Err("backup.invalid_file");
        }
        let mut seen_profiles = HashSet::with_capacity(profiles.len());
        let mut serialized_profiles = Vec::with_capacity(profiles.len());
        for profile in &profiles {
            validate_identity(profile).map_err(|_| "backup.invalid_profile")?;
            Planner::validate_profile(profile).map_err(|_| "backup.invalid_profile")?;
            if !seen_profiles.insert(profile.id.as_str()) {
                return Err("backup.invalid_profile");
            }
            let text = profile.to_json().map_err(|_| "backup.invalid_profile")?;
            serialized_profiles.push(text);
        }

        // Filter watches safely: missing, protected, reparse, or unbound folders are skipped.
        // P0-02: unconditionally downgrade every restored Auto watch folder to Review.
        let fs_platform = WindowsFs::new();
        let mut valid_watches = Vec::new();
        let mut watch_ids = HashSet::new();
        let mut watch_roots = HashSet::new();
        let mut skipped = 0usize;
        let mut downgraded = 0usize;
        for mut folder in watches {
            let ok = !folder.id.trim().is_empty()
                && seen_profiles.contains(folder.profile_id.as_str())
                && folder.path.is_absolute()
                && !hajimi_platform::is_unsafe_external_path(&folder.path)
                && folder.path.to_str().is_some()
                && !self.config.scheduler.is_protected(&folder.path)
                && fs_platform
                    .inspect(&folder.path)
                    .is_ok_and(|node| node.kind == NodeKind::Directory)
                && watch_ids.insert(folder.id.clone())
                && watch_roots.insert(normalize_components(&folder.path));
            if ok {
                if folder.mode == hajimi_core::MonitorMode::Auto {
                    folder.mode = hajimi_core::MonitorMode::Review;
                    downgraded += 1;
                }
                valid_watches.push(folder);
            } else {
                skipped += 1;
            }
        }

        let watches_json = serde_json::to_string_pretty(&Watches {
            schema_version: 1,
            folders: valid_watches.clone(),
        })
        .map_err(|_| "backup.restore_failed")?;
        if watches_json.len() > 1_048_576 {
            return Err("backup.restore_failed");
        }

        // Pre-validate candidate catalog + watches + `.dropitignore` BEFORE writing any file.
        let candidate_catalog = {
            let mut map = HashMap::with_capacity(profiles.len());
            let mut files = HashMap::with_capacity(profiles.len());
            for profile in &profiles {
                files.insert(profile.id.clone(), self.paths.profile.clone());
                map.insert(profile.id.clone(), profile.clone());
            }
            let index = if profiles.is_empty() {
                None
            } else {
                let selected = selected_profile_id
                    .as_deref()
                    .filter(|id| seen_profiles.contains(id))
                    .unwrap_or(&profiles[0].id)
                    .to_owned();
                Some(Index {
                    schema_version: 1,
                    selected,
                    slots: vec![],
                })
            };
            Catalog {
                index,
                files,
                profiles: map,
            }
        };
        let _prevalidated = Config::prepare(
            &self.paths,
            true,
            candidate_catalog,
            Some(watches_json.clone()),
            None,
            true,
        )
        .map_err(|_| "backup.restore_failed")?;

        let floating_path = self.paths.root.join("floating.json");
        let startup_path = self.paths.root.join(crate::startup::STARTUP_FILE);
        let language_path = self.paths.root.join("language.txt");
        let index_path = self.paths.root.join("profiles.json");
        let watches_path = self.paths.root.join("watches.json");

        // Validate target file paths are regular files (not directories/reparse points) before mutating.
        for path in [
            &self.paths.profile,
            &index_path,
            &watches_path,
            &floating_path,
            &startup_path,
            &language_path,
        ] {
            if entry(path)
                .map_err(|_| "backup.restore_failed")?
                .is_some_and(|meta| !meta.is_file())
            {
                return Err("backup.restore_failed");
            }
        }

        let resolved_language =
            language_code.and_then(|code| crate::i18n::resolve_restored_code(&self.paths, code));

        let old_slot_files: Vec<PathBuf> = self
            .config
            .catalog
            .files
            .values()
            .filter(|p| **p != self.paths.profile)
            .cloned()
            .collect();

        // Snapshot all existing files we may overwrite or remove so any failure rolls back cleanly.
        let mut tx = RestoreTransaction::new();
        for path in [
            &self.paths.profile,
            &index_path,
            &watches_path,
            &floating_path,
            &startup_path,
        ] {
            tx.snapshot_existing(path)
                .map_err(|_| "backup.restore_failed")?;
        }
        if resolved_language.is_some() {
            tx.snapshot_existing(&language_path)
                .map_err(|_| "backup.restore_failed")?;
        }
        for old in &old_slot_files {
            tx.snapshot_existing(old)
                .map_err(|_| "backup.restore_failed")?;
        }

        if profiles.is_empty() {
            for file in [&index_path, &self.paths.profile] {
                if entry(file)
                    .map_err(|_| "backup.restore_failed")?
                    .is_some_and(|m| m.is_file())
                {
                    fs::remove_file(file).map_err(|_| "backup.restore_failed")?;
                }
            }
        } else {
            let selected = selected_profile_id
                .filter(|id| seen_profiles.contains(id.as_str()))
                .unwrap_or_else(|| profiles[0].id.clone());

            // Allocate fresh slots for profiles[1..] so writing them never clobbers the live index.
            let mut next_slot = self
                .config
                .catalog
                .index
                .as_ref()
                .and_then(|idx| idx.slots.iter().copied().max())
                .unwrap_or(0)
                .saturating_add(1);
            let mut new_slots = Vec::with_capacity(profiles.len().saturating_sub(1));
            for text in serialized_profiles.iter().skip(1) {
                let slot = loop {
                    let candidate = self.paths.root.join(format!("profile-{next_slot}.json"));
                    if entry(&candidate)
                        .map_err(|_| "backup.restore_failed")?
                        .is_none()
                    {
                        break next_slot;
                    }
                    next_slot = next_slot.checked_add(1).ok_or("backup.restore_failed")?;
                };
                let slot_path = self.paths.root.join(format!("profile-{slot}.json"));
                publish(&slot_path, text, false).map_err(|_| "backup.restore_failed")?;
                tx.track_created(slot_path);
                new_slots.push(slot);
                next_slot = slot.saturating_add(1);
            }

            publish_atomic_overwrite(&self.paths.profile, &serialized_profiles[0])
                .map_err(|_| "backup.restore_failed")?;
            let index = Index {
                schema_version: 1,
                selected,
                slots: new_slots,
            };
            let index_text =
                serde_json::to_string_pretty(&index).map_err(|_| "backup.restore_failed")?;
            publish_atomic_overwrite(&index_path, &index_text)
                .map_err(|_| "backup.restore_failed")?;
        }

        publish_atomic_overwrite(&watches_path, &watches_json)
            .map_err(|_| "backup.restore_failed")?;
        crate::drop_window::save_settings(&floating_path, floating)
            .map_err(|_| "backup.restore_failed")?;
        crate::startup::save_startup_config(&startup_path, startup)
            .map_err(|_| "backup.restore_failed")?;
        if let Some(code) = resolved_language.as_deref() {
            crate::i18n::save_restored_code(&self.paths, code)
                .map_err(|_| "backup.restore_failed")?;
        }

        after_writes_hook()?;

        let mut next =
            Config::load(&self.paths, self.paused).map_err(|_| "backup.restore_failed")?;
        next.engine.inherit_suppressions(&mut self.config.engine);
        self.invalidate_previews();
        self.review = None;
        self.config = next;
        // Commit transaction only after all disk writes and Config::load succeeded.
        // Do NOT call `engine.rescan(...)` on restore and all Auto folders were downgraded to Review.
        tx.commit();

        // Only after commit remove obsolete `profile-*.json` slots from the previous catalog.
        for old in old_slot_files {
            let _ = fs::remove_file(old);
        }

        Ok(CatalogRestoreOutcome {
            profiles_count: profiles.len(),
            watches_restored: valid_watches.len(),
            watches_skipped: skipped,
            watches_downgraded: downgraded,
            restored_language: resolved_language,
        })
    }

    pub fn profile_menu_snapshot(&self) -> ProfileMenuSnapshot {
        let catalog = &self.config.catalog;
        let mut profiles: Vec<_> = catalog
            .profiles
            .values()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        profiles.sort();
        (profiles, catalog.selected().map(str::to_owned))
    }

    pub fn switch_profile(&mut self, id: &str) -> Result<ProfileState, CoreError> {
        let state = self.editor_state()?;
        self.select_profile(id, state.json.as_deref())
    }

    pub fn profile_state(&self) -> Result<ProfileState, CoreError> {
        let catalog = &self.config.catalog;
        let mut profiles: Vec<_> = catalog
            .profiles
            .values()
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect();
        profiles.sort();
        let selected = catalog.selected();
        Ok(ProfileState {
            profiles,
            path: selected.map(|id| catalog.files[id].clone()),
            json: selected
                .map(|id| catalog.profiles[id].to_json())
                .transpose()?,
        })
    }

    fn check_expected(&self, expected: Option<&str>) -> Result<(), CoreError> {
        if self.profile_state()?.json.as_deref() != expected
            || !self.config.catalog.current(&self.paths)
        {
            return Err(LocalizedMessage::new("rules.changed").into());
        }
        Ok(())
    }

    fn set_index(&mut self, index: Index) -> Result<(), CoreError> {
        let path = self.paths.root.join("profiles.json");
        let replace = local_file(&path).map_err(write_error)?;
        publish(&path, &serde_json::to_string_pretty(&index)?, replace).map_err(write_error)?;
        self.config.catalog.index = Some(index);
        Ok(())
    }

    pub fn select_profile(
        &mut self,
        id: &str,
        expected: Option<&str>,
    ) -> Result<ProfileState, CoreError> {
        self.check_expected(expected)?;
        let catalog = &self.config.catalog;
        let mut index = catalog
            .index
            .clone()
            .filter(|_| catalog.profiles.contains_key(id))
            .ok_or_else(|| LocalizedMessage::new("rules.changed"))?;
        if index.selected != id {
            index.selected = id.into();
            self.set_index(index)?;
            self.invalidate_previews();
        }
        self.profile_state()
    }

    pub fn save_profile(
        &mut self,
        json: &str,
        create: bool,
        expected: Option<&str>,
    ) -> Result<ProfileState, CoreError> {
        let profile = Profile::from_json(json)?;
        validate_identity(&profile).map_err(LocalizedMessage::new)?;
        Planner::validate_profile(&profile)?;
        let text = profile.to_json()?;
        self.check_expected(expected)?;
        let id = &profile.id;
        let catalog = &self.config.catalog;
        let path = if create {
            if catalog.profiles.contains_key(id) {
                return Err(LocalizedMessage::new("rules.duplicate").into());
            }
            if let Some(mut index) = catalog.index.clone() {
                let mut slot = 1u32;
                let path = loop {
                    let path = self.paths.root.join(format!("profile-{slot}.json"));
                    if entry(&path).map_err(write_error)?.is_none() {
                        break path;
                    }
                    slot = slot
                        .checked_add(1)
                        .ok_or_else(|| LocalizedMessage::new("rules.write_failed"))?;
                };
                index.slots.push(slot);
                index.selected = id.clone();
                // Commit the index last. A failed publication leaves only an untrusted
                // orphan, which is skipped on the next creation and never auto-loaded.
                publish(&path, &text, false).map_err(write_error)?;
                self.set_index(index)?;
                path
            } else {
                publish(&self.paths.profile, &text, false).map_err(write_error)?;
                self.config.catalog.index = Some(Index {
                    schema_version: 1,
                    selected: id.clone(),
                    slots: vec![],
                });
                self.paths.profile.clone()
            }
        } else {
            if catalog.selected() != Some(id) {
                return Err(LocalizedMessage::new("rules.changed").into());
            }
            let path = catalog.files[id].clone();
            publish(&path, &text, true).map_err(write_error)?;
            path
        };
        self.config.catalog.files.insert(id.clone(), path);
        self.config.catalog.profiles.insert(id.clone(), profile);
        self.invalidate_previews();
        self.profile_state()
    }

    pub fn copy_rule_to_profile(
        &mut self,
        target_profile_id: &str,
        rule_json: &str,
    ) -> Result<String, CoreError> {
        let mut rule: hajimi_core::Rule = serde_json::from_str(rule_json)
            .map_err(|_| LocalizedMessage::new("cli.invalid_rule"))?;
        let valid = |s: &str| !s.trim().is_empty() && !s.contains('\0');
        if !valid(&rule.id) || !valid(&rule.name) || rule.actions.is_empty() {
            return Err(LocalizedMessage::new("cli.invalid_rule").into());
        }
        if !self.config.catalog.current(&self.paths) {
            return Err(LocalizedMessage::new("rules.changed").into());
        }
        let mut target = self
            .config
            .catalog
            .profiles
            .get(target_profile_id)
            .cloned()
            .ok_or_else(|| LocalizedMessage::new("drop.profile_unavailable"))?;
        let path = self
            .config
            .catalog
            .files
            .get(target_profile_id)
            .cloned()
            .ok_or_else(|| LocalizedMessage::new("drop.profile_unavailable"))?;
        let existing: HashSet<String> = target.rules.iter().map(|r| r.id.clone()).collect();
        if existing.contains(&rule.id) {
            let base = rule.id.clone();
            let mut n = 2u32;
            loop {
                let candidate = format!("{base}-{n}");
                if !existing.contains(&candidate) {
                    rule.id = candidate;
                    break;
                }
                n = n
                    .checked_add(1)
                    .ok_or_else(|| LocalizedMessage::new("rules.write_failed"))?;
            }
        }
        let assigned_id = rule.id.clone();
        target.rules.push(rule);
        validate_identity(&target).map_err(LocalizedMessage::new)?;
        Planner::validate_profile(&target)?;
        let text = target.to_json()?;
        publish(&path, &text, true).map_err(write_error)?;
        self.config
            .catalog
            .profiles
            .insert(target_profile_id.to_owned(), target);
        if self.config.catalog.selected() == Some(target_profile_id) {
            self.invalidate_previews();
        }
        Ok(assigned_id)
    }

    pub fn export_profile(&self, expected: Option<&str>) -> Result<PathBuf, CoreError> {
        self.check_expected(expected)?;
        let text = expected.ok_or_else(|| LocalizedMessage::new("drop.profile_unavailable"))?;
        let time = now_ms();
        for n in 0..100 {
            let path = self.paths.root.join(format!("export-{time}-{n}.json"));
            match publish(&path, text, false) {
                Ok(()) => return Ok(path),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(write_error(err)),
            }
        }
        Err(LocalizedMessage::new("rules.write_failed").into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> io::Result<Self> {
            let root = env::current_exe()?.with_file_name(format!(
                "s406-publish-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            fs::create_dir(&root)?;
            Ok(Self(root))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn publish_new_keeps_existing_files_and_cleans_its_own_temps() -> io::Result<()> {
        let dir = Scratch::new()?;
        let other = dir.0.join("other.tmp");
        fs::write(&other, "keep")?;
        let target = dir.0.join("配置 1.json");
        let full = format!(r#"{{"name":"{}"}}"#, "样本".repeat(16384));
        publish(&target, &full, false)?;
        assert_eq!(fs::read_dir(&dir.0)?.count(), 2);
        assert_eq!(fs::read_to_string(&target)?, full);
        assert_eq!(
            publish(&target, "replacement", false)
                .err()
                .map(|e| e.kind()),
            Some(io::ErrorKind::AlreadyExists)
        );
        assert_eq!(fs::read_to_string(&target)?, full);
        assert_eq!(fs::read_to_string(other)?, "keep");
        assert_eq!(fs::read_dir(&dir.0)?.count(), 2);
        Ok(())
    }

    #[test]
    fn publish_move_consumes_the_staged_name_in_one_operation() -> io::Result<()> {
        let dir = Scratch::new()?;
        let staged = dir.0.join("stage.tmp");
        let target = dir.0.join("profiles.json");
        fs::write(&staged, "ready")?;
        move_new(&staged, &target)?;
        assert!(!staged.try_exists()?);
        assert_eq!(fs::read_to_string(target)?, "ready");
        Ok(())
    }

    #[test]
    fn copy_rule_to_profile_appends_validates_deduplicates_and_keeps_active_profile(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = Scratch::new()?;
        let data = dir.0.join("data");
        fs::create_dir(&data)?;
        let paths = DataPaths::new(crate::paths::Mode::Portable, data)?;
        let mut host = Host::open(paths.clone())?;

        let first = host.save_profile(
            r#"{"schema_version":1,"id":"work","name":"Work","rules":[{"id":"r1","name":"Docs","enabled":true,"target_kind":"file","filter_mode":"all","conditions":[{"type":"name_glob","pattern":"*.pdf","case_sensitive":false}],"actions":[{"type":"ignore","on_error":"stop"}],"continue_matching":false}]}"#,
            true,
            None,
        )?;
        let second = host.save_profile(
            r#"{"schema_version":1,"id":"photos","name":"Photos","rules":[{"id":"r1","name":"Existing","enabled":true,"target_kind":"file","filter_mode":"all","conditions":[{"type":"name_glob","pattern":"*.jpg","case_sensitive":false}],"actions":[{"type":"ignore","on_error":"stop"}],"continue_matching":false}]}"#,
            true,
            first.json.as_deref(),
        )?;
        let active_before = host.select_profile("work", second.json.as_deref())?;

        let rule_json = r#"{"id":"r1","name":"Copied rule","enabled":true,"target_kind":"file","filter_mode":"all","conditions":[{"type":"name_glob","pattern":"*.jpg; *.png; /thumb_*","case_sensitive":false}],"actions":[{"type":"move","destination":"C:\\Sorted\\Photos\\{modified:YYYY-MM}\\{filename}","conflict_policy":"rename_new","on_error":"stop"}],"continue_matching":false}"#;
        let assigned = host.copy_rule_to_profile("photos", rule_json)?;
        assert_eq!(assigned, "r1-2");
        assert_eq!(host.config.catalog.selected(), Some("work"));
        assert_eq!(host.profile_state()?.json, active_before.json);

        // Saving the active profile with its prior expected snapshot still succeeds.
        host.save_profile(
            r#"{"schema_version":1,"id":"work","name":"Work Renamed","rules":[]}"#,
            false,
            active_before.json.as_deref(),
        )?;

        // Invalid rule and missing target profile are rejected cleanly.
        assert!(host.copy_rule_to_profile("missing", rule_json).is_err());
        assert!(host
            .copy_rule_to_profile("photos", r#"{"id":"bad","name":"Bad","actions":[]}"#)
            .is_err());
        assert!(host
            .copy_rule_to_profile(
                "photos",
                r#"{"id":"bad2","name":"Bad","enabled":true,"target_kind":"file","filter_mode":"all","conditions":[],"actions":[{"type":"move","destination":"relative/path.txt","conflict_policy":"rename_new","on_error":"stop"}]}"#,
            )
            .is_err());

        // Persisted target profile reloads with both rules intact.
        let reopened = Host::open(paths)?;
        let photos = &reopened.config.catalog.profiles["photos"];
        assert_eq!(photos.rules.len(), 2);
        assert_eq!(photos.rules[0].id, "r1");
        assert_eq!(photos.rules[1].id, "r1-2");
        assert_eq!(photos.rules[1].name, "Copied rule");
        Ok(())
    }
}
