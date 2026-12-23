//! Only numeric slots in the local index are trusted. User IDs are never file names.
use super::*;
use crate::atomic_io::{write_atomic_create_new, write_atomic_replace};
use hajimi_core::CoreError;

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    schema_version: u32,
    // 修改点(安全删除配置): 允许空集时 selected 为 null，并记录 include_base 与 next_slot，
    // 确保删除原 profile.json 或历史槽位后绝不迁移/复用原路径，防止 CLI 误把新配置当成原配置。
    selected: Option<String>,
    slots: Vec<u32>,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    include_base: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next_slot: Option<u32>,
}

enum TargetKind {
    Base,
    Slot(u32),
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
        let index = match read_config(&paths.root.join("profiles.json"))? {
            Some(text) => Some(serde_json::from_str::<Index>(&text)?),
            None => read_profile(&paths.profile)?.map(|p| Index {
                schema_version: 1,
                selected: Some(p.id),
                slots: vec![],
                include_base: true,
                next_slot: None,
            }),
        };
        if let Some(index) = &index {
            // 修改点(安全删除配置): 校验 schema_version、next_slot 与重复/零号槽位；
            // 仅在 include_base 为 true 时加载 profile.json，include_base 为 false 时彻底忽略外部放回的 profile.json。
            if index.schema_version != 1 || index.next_slot == Some(0) {
                return Err(invalid());
            }
            if index.include_base {
                let base = read_profile(&paths.profile)?.ok_or_else(invalid)?;
                files.insert(base.id.clone(), paths.profile.clone());
                profiles.insert(base.id.clone(), base);
            }
            let mut seen_slots = HashSet::with_capacity(index.slots.len());
            for slot in &index.slots {
                if *slot == 0 || !seen_slots.insert(*slot) {
                    return Err(invalid());
                }
                let path = paths.root.join(format!("profile-{slot}.json"));
                let profile = read_profile(&path)?.ok_or_else(invalid)?;
                files.insert(profile.id.clone(), path);
                if profiles.insert(profile.id.clone(), profile).is_some() {
                    return Err(invalid());
                }
            }
            match &index.selected {
                Some(selected) if profiles.contains_key(selected) => {}
                None if profiles.is_empty() && !index.include_base => {}
                _ => return Err(invalid()),
            }
        }
        Ok(Self {
            index,
            files,
            profiles,
        })
    }

    pub(super) fn selected(&self) -> Option<&str> {
        self.index.as_ref().and_then(|i| i.selected.as_deref())
    }

    pub(super) fn trusted(&self, paths: &DataPaths, id: &str, path: &Path) -> bool {
        if !self.files.get(id).is_some_and(|p| p == path) {
            return false;
        }
        // The original CLI entry point is independent of the optional slot index.
        if path == paths.profile {
            // 修改点(安全删除配置): 若内存或磁盘索引已标记 include_base=false，立即拒绝将 profile.json 视为可信路径。
            if !self.index.as_ref().is_some_and(|i| i.include_base) {
                return false;
            }
            if let Ok(Some(text)) = read_config(&paths.root.join("profiles.json")) {
                if serde_json::from_str::<Index>(&text).is_ok_and(|disk| !disk.include_base) {
                    return false;
                }
            }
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

fn localized_count(key: &str, count: usize) -> LocalizedMessage {
    let mut message = LocalizedMessage::new(key);
    message
        .params
        .insert("count".into(), serde_json::Value::from(count));
    message
}

fn write_error(_: io::Error) -> CoreError {
    LocalizedMessage::new("rules.write_failed").into()
}

fn publish(path: &Path, text: &str, replace: bool) -> io::Result<()> {
    if replace {
        if !local_file(path)? {
            return Err(invalid());
        }
        write_atomic_replace(path, text.as_bytes())
    } else {
        write_atomic_create_new(path, text.as_bytes())
    }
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

fn publish_atomic_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_atomic_replace(path, bytes)
}

fn publish_atomic_overwrite(path: &Path, text: &str) -> io::Result<()> {
    write_atomic_replace(path, text.as_bytes())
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
                    selected: Some(selected),
                    slots: vec![],
                    include_base: true,
                    next_slot: None,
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
                .map(|idx| {
                    idx.slots
                        .iter()
                        .copied()
                        .max()
                        .unwrap_or(0)
                        .saturating_add(1)
                        .max(idx.next_slot.unwrap_or(1))
                })
                .unwrap_or(1);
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
                selected: Some(selected),
                slots: new_slots,
                include_base: true,
                next_slot: None,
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
        if index.selected.as_deref() != Some(id) {
            index.selected = Some(id.into());
            self.set_index(index)?;
            self.invalidate_previews();
        }
        self.profile_state()
    }

    // 修改点(安全删除配置): 统计 SQLite 待审队列中尚未决案且归属指定配置的条目数（分页遍历，遇存储异常失败关闭）。
    fn count_pending_reviews_for_profile(&self, profile_id: &str) -> Result<usize, CoreError> {
        const PAGE: u32 = 500;
        let mut offset = 0u64;
        let mut run_profiles: HashMap<i64, String> = HashMap::new();
        let mut count = 0usize;
        loop {
            let items = self
                .ledger
                .pending_reviews(PAGE, offset)
                .map_err(|e| e.message)?;
            let fetched = items.len();
            for item in items {
                let run_id = item.data.run_id;
                let owner = match run_profiles.get(&run_id) {
                    Some(id) => id.as_str(),
                    None => {
                        let run = self
                            .ledger
                            .run(run_id)
                            .map_err(|e| e.message)?
                            .ok_or_else(|| LocalizedMessage::new("queue.storage"))?;
                        run_profiles.insert(run_id, run.profile_id);
                        run_profiles[&run_id].as_str()
                    }
                };
                if owner == profile_id {
                    count += 1;
                }
            }
            if fetched < PAGE as usize {
                break;
            }
            offset = offset
                .checked_add(fetched as u64)
                .ok_or_else(|| LocalizedMessage::new("queue.storage"))?;
        }
        Ok(count)
    }

    // 修改点(安全删除配置): 安全删除当前选中配置。
    // - 校验 expected 快照、磁盘一致性与当前选中 ID；
    // - 拒绝任何监控目录（含暂停/降级）或待审队列未决项引用；
    // - 仅操作 Catalog 登记的受管路径，绝不从 ID 拼路径，拒绝重解析点/UNC/设备路径；
    // - 绝不把其他槽位迁移覆盖到 profile.json，且通过 include_base/next_slot 禁止后续复用已删路径；
    // - 使用 RestoreTransaction 原子写与失败回滚，支持切换到剩余配置或安全落入空集。
    pub fn delete_profile(
        &mut self,
        id: &str,
        expected: Option<&str>,
    ) -> Result<ProfileState, CoreError> {
        self.delete_profile_with_hook(id, expected, || Ok(()))
    }

    fn delete_profile_with_hook(
        &mut self,
        id: &str,
        expected: Option<&str>,
        after_writes_hook: impl FnOnce() -> Result<(), CoreError>,
    ) -> Result<ProfileState, CoreError> {
        let delete_error =
            |_: io::Error| CoreError::from(LocalizedMessage::new("rules.delete_failed"));

        self.check_expected(expected)?;
        let Some(selected_id) = self.config.catalog.selected() else {
            return Err(LocalizedMessage::new("drop.profile_unavailable").into());
        };
        if selected_id != id {
            return Err(LocalizedMessage::new("rules.changed").into());
        }

        // 校验监控配置文件磁盘一致性，并拒绝删除仍被任意监控目录引用的配置。
        let watches_path = self.paths.root.join("watches.json");
        let disk_watch_text = super::operations::read_text(&watches_path)
            .map_err(|_| LocalizedMessage::new("rules.changed"))?;
        if disk_watch_text != self.config.watch_text {
            return Err(LocalizedMessage::new("rules.changed").into());
        }
        let watch_refs = self
            .config
            .folders
            .iter()
            .filter(|folder| folder.profile_id == id)
            .count();
        if watch_refs > 0 {
            return Err(localized_count("rules.delete_in_use_watches", watch_refs).into());
        }

        // 拒绝删除仍有未决待审项引用的配置（已批准/已拒绝的历史审计项不阻断）。
        let review_refs = self.count_pending_reviews_for_profile(id)?;
        if review_refs > 0 {
            return Err(localized_count("rules.delete_in_use_reviews", review_refs).into());
        }

        let current_index = self
            .config
            .catalog
            .index
            .clone()
            .ok_or_else(|| LocalizedMessage::new("rules.changed"))?;
        let target_path = self
            .config
            .catalog
            .files
            .get(id)
            .cloned()
            .ok_or_else(|| LocalizedMessage::new("rules.changed"))?;

        // 严格映射回受管槽位或 base profile.json，禁止使用任何未登记/不可信路径。
        let target_kind = if target_path == self.paths.profile {
            if !current_index.include_base {
                return Err(LocalizedMessage::new("rules.changed").into());
            }
            TargetKind::Base
        } else {
            let slot = current_index
                .slots
                .iter()
                .copied()
                .find(|slot| self.paths.root.join(format!("profile-{slot}.json")) == target_path)
                .ok_or_else(|| LocalizedMessage::new("rules.changed"))?;
            TargetKind::Slot(slot)
        };

        let index_path = self.paths.root.join("profiles.json");
        if crate::paths::is_unsafe_local_path(&target_path)
            || crate::paths::is_unsafe_local_path(&index_path)
        {
            return Err(LocalizedMessage::new("rules.delete_failed").into());
        }
        if !local_file(&target_path).map_err(delete_error)? {
            return Err(LocalizedMessage::new("rules.changed").into());
        }
        let index_existed = local_file(&index_path).map_err(delete_error)?;

        let mut remaining_ids: Vec<String> = self
            .config
            .catalog
            .profiles
            .keys()
            .filter(|candidate| candidate.as_str() != id)
            .cloned()
            .collect();
        remaining_ids.sort();
        let next_selected = remaining_ids.into_iter().next();

        let mut next_index = current_index;
        let max_existing_slot = next_index.slots.iter().copied().max().unwrap_or(0);
        let mut min_next_slot = next_index.next_slot.unwrap_or(1).max(
            max_existing_slot
                .checked_add(1)
                .ok_or_else(|| LocalizedMessage::new("rules.delete_failed"))?,
        );
        match target_kind {
            TargetKind::Base => {
                next_index.include_base = false;
            }
            TargetKind::Slot(slot) => {
                next_index.slots.retain(|&s| s != slot);
                min_next_slot = min_next_slot.max(
                    slot.checked_add(1)
                        .ok_or_else(|| LocalizedMessage::new("rules.delete_failed"))?,
                );
            }
        }
        next_index.selected = next_selected;
        next_index.next_slot = Some(min_next_slot);
        let index_text = serde_json::to_string_pretty(&next_index)?;

        // 先对 profiles.json 与目标配置文件建立回滚快照（Drop 时按逆序先恢复目标文件再恢复/清理索引）。
        let mut tx = RestoreTransaction::new();
        tx.snapshot_existing(&index_path).map_err(delete_error)?;
        tx.snapshot_existing(&target_path).map_err(delete_error)?;

        // 先原子发布新索引，再二次校验目标文件身份并删除；任何步骤失败都会由 tx 自动回滚。
        publish(&index_path, &index_text, index_existed).map_err(delete_error)?;
        if !local_file(&target_path).map_err(delete_error)? {
            return Err(LocalizedMessage::new("rules.delete_failed").into());
        }
        fs::remove_file(&target_path).map_err(delete_error)?;
        after_writes_hook()?;

        let reloaded =
            Catalog::load(&self.paths).map_err(|_| LocalizedMessage::new("rules.delete_failed"))?;
        if reloaded.index.as_ref() != Some(&next_index) || reloaded.profiles.contains_key(id) {
            return Err(LocalizedMessage::new("rules.delete_failed").into());
        }

        tx.commit();
        self.config.catalog = reloaded;
        self.invalidate_previews();
        self.review = None;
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
                // 修改点(安全删除配置): 新槽位从 next_slot 起步，避免复用已删除槽位路径导致 CLI 误匹配。
                let mut slot = index.next_slot.unwrap_or(1);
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
                index.selected = Some(id.clone());
                if index.next_slot.is_some() {
                    index.next_slot = Some(
                        slot.checked_add(1)
                            .ok_or_else(|| LocalizedMessage::new("rules.write_failed"))?,
                    );
                }
                // Commit the index last. A failed publication leaves only an untrusted
                // orphan, which is skipped on the next creation and never auto-loaded.
                publish(&path, &text, false).map_err(write_error)?;
                self.set_index(index)?;
                path
            } else {
                publish(&self.paths.profile, &text, false).map_err(write_error)?;
                self.config.catalog.index = Some(Index {
                    schema_version: 1,
                    selected: Some(id.clone()),
                    slots: vec![],
                    include_base: true,
                    next_slot: None,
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
        let profile_id = id.clone();
        self.config.catalog.files.insert(profile_id.clone(), path);
        self.config
            .catalog
            .profiles
            .insert(profile_id.clone(), profile);
        self.invalidate_previews();
        // 修改点(Step 2 目录监控根因修复): 规则修改/保存后，自动重武装绑定该配置集的非暂停监控目录。
        self.rearm_profile_watches(&profile_id);
        self.profile_state()
    }

    // 修改点(Step 2): 查找绑定指定配置集的非暂停监控目录，清理缓存屏蔽并触发立即重扫。
    fn rearm_profile_watches(&mut self, profile_id: &str) {
        let mut folder_ids = HashSet::new();
        let mut folder_paths = Vec::new();
        for folder in &self.config.folders {
            if folder.profile_id == profile_id && folder.mode != hajimi_core::MonitorMode::Paused {
                folder_ids.insert(folder.id.clone());
                folder_paths.push(folder.path.clone());
            }
        }
        self.rearm_watch_folders(&folder_ids, &folder_paths);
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
        // 修改点(Step 2): 跨配置集复制规则后，同步重扫绑定目标配置集的监控目录。
        self.rearm_profile_watches(target_profile_id);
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
        crate::atomic_io::publish_temp(&staged, &target, false)?;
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

    // 修改点(安全删除配置): 测试删除原 base profile.json、槽位不复用、空集支持以及重开一致性。
    #[test]
    fn delete_profile_base_switches_without_reusing_profile_json_and_supports_empty_set(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = Scratch::new()?;
        let data = dir.0.join("data");
        fs::create_dir(&data)?;
        let paths = DataPaths::new(crate::paths::Mode::Portable, data)?;
        let mut host = Host::open(paths.clone())?;

        let first = host.save_profile(
            r#"{"schema_version":1,"id":"docs","name":"Docs","rules":[]}"#,
            true,
            None,
        )?;
        let second = host.save_profile(
            r#"{"schema_version":1,"id":"photos","name":"Photos","rules":[]}"#,
            true,
            first.json.as_deref(),
        )?;
        let slot1 = paths.root.join("profile-1.json");
        let slot1_bytes = fs::read(&slot1)?;

        // 切回 base profile.json ("docs") 并删除它：必须删除 profile.json 且绝不迁移 profile-1.json。
        let active_docs = host.select_profile("docs", second.json.as_deref())?;
        let after_base_delete = host.delete_profile("docs", active_docs.json.as_deref())?;
        assert!(!paths.profile.exists());
        assert_eq!(fs::read(&slot1)?, slot1_bytes);
        assert_eq!(after_base_delete.path.as_deref(), Some(slot1.as_path()));
        assert_eq!(
            after_base_delete.profiles,
            vec![("photos".into(), "Photos".into())]
        );
        assert_eq!(host.config.catalog.selected(), Some("photos"));

        // 重开后仍保持 photos 选中且 profile.json 缺失合法。
        drop(host);
        let mut host = Host::open(paths.clone())?;
        assert_eq!(host.config.catalog.selected(), Some("photos"));

        // 即使外部在原 profile.json 放回伪造文件，也不得被加载或信任。
        fs::write(
            &paths.profile,
            r#"{"schema_version":1,"id":"rogue","name":"Rogue","rules":[]}"#,
        )?;
        assert!(!host.config.catalog.trusted(&paths, "rogue", &paths.profile));
        assert!(!host
            .config
            .catalog
            .trusted(&paths, "photos", &paths.profile));
        let reloaded_disk = Catalog::load(&paths)?;
        assert!(!reloaded_disk.profiles.contains_key("rogue"));
        fs::remove_file(&paths.profile)?;

        // 新建配置必须分配新槽位 profile-2.json，不能复用原 profile.json。
        let current = host.profile_state()?;
        let third = host.save_profile(
            r#"{"schema_version":1,"id":"music","name":"Music","rules":[]}"#,
            true,
            current.json.as_deref(),
        )?;
        let slot2 = paths.root.join("profile-2.json");
        assert!(!paths.profile.exists());
        assert!(slot2.is_file());
        assert_eq!(third.path.as_deref(), Some(slot2.as_path()));

        // 连续删空全部配置 -> 安全支持空集，重开仍为空集且再次删除返回 profile_unavailable。
        let after_music = host.delete_profile("music", third.json.as_deref())?;
        assert!(!slot2.exists());
        assert_eq!(host.config.catalog.selected(), Some("photos"));
        let empty = host.delete_profile("photos", after_music.json.as_deref())?;
        assert!(!slot1.exists());
        assert!(empty.profiles.is_empty());
        assert!(empty.path.is_none());
        assert!(empty.json.is_none());
        assert_eq!(
            host.delete_profile("photos", None)
                .err()
                .map(|e| e.message.key),
            Some("drop.profile_unavailable".into())
        );

        drop(host);
        let mut reopened = Host::open(paths.clone())?;
        let state = reopened.editor_state()?;
        assert!(state.json.is_none());
        assert!(state.profiles.is_empty());

        // 空集后再新建配置，分配 profile-3.json，绝不复用已删除的 profile.json / profile-1 / profile-2。
        let fresh = reopened.save_profile(
            r#"{"schema_version":1,"id":"fresh","name":"Fresh","rules":[]}"#,
            true,
            None,
        )?;
        assert!(!paths.profile.exists());
        assert!(!slot1.exists());
        assert!(!slot2.exists());
        assert_eq!(
            fresh.path.as_deref(),
            Some(paths.root.join("profile-3.json").as_path())
        );
        Ok(())
    }

    // 修改点(安全删除配置): 验证提交后失败能原子回滚 profiles.json 与目标配置文件，不破坏原状态。
    #[test]
    fn delete_profile_rolls_back_atomically_on_post_write_failure(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = Scratch::new()?;
        let data = dir.0.join("data");
        fs::create_dir(&data)?;
        let paths = DataPaths::new(crate::paths::Mode::Portable, data)?;
        let mut host = Host::open(paths.clone())?;

        // 1. 单配置模式（尚未生成 profiles.json）失败回滚：恢复 profile.json 并移除新建的 profiles.json。
        let first = host.save_profile(
            r#"{"schema_version":1,"id":"docs","name":"Docs","rules":[]}"#,
            true,
            None,
        )?;
        let index_path = paths.root.join("profiles.json");
        assert!(!index_path.exists());
        let base_bytes = fs::read(&paths.profile)?;

        let err = host
            .delete_profile_with_hook("docs", first.json.as_deref(), || {
                Err(LocalizedMessage::new("rules.delete_failed").into())
            })
            .err()
            .ok_or("expected rollback error")?;
        assert_eq!(err.message.key, "rules.delete_failed");
        assert!(!index_path.exists());
        assert_eq!(fs::read(&paths.profile)?, base_bytes);
        assert_eq!(host.config.catalog.selected(), Some("docs"));

        // 2. 多配置模式（已有 profiles.json）失败回滚：两份文件均逐字节复原。
        let second = host.save_profile(
            r#"{"schema_version":1,"id":"photos","name":"Photos","rules":[]}"#,
            true,
            first.json.as_deref(),
        )?;
        let slot1 = paths.root.join("profile-1.json");
        let before_index = fs::read(&index_path)?;
        let before_slot1 = fs::read(&slot1)?;

        let err2 = host
            .delete_profile_with_hook("photos", second.json.as_deref(), || {
                Err(LocalizedMessage::new("rules.delete_failed").into())
            })
            .err()
            .ok_or("expected rollback error")?;
        assert_eq!(err2.message.key, "rules.delete_failed");
        assert_eq!(fs::read(&index_path)?, before_index);
        assert_eq!(fs::read(&slot1)?, before_slot1);
        assert_eq!(host.config.catalog.selected(), Some("photos"));
        drop(host);
        let reopened = Host::open(paths)?;
        assert_eq!(reopened.config.catalog.selected(), Some("photos"));
        assert_eq!(reopened.config.catalog.profiles.len(), 2);
        Ok(())
    }

    // 修改点(安全删除配置): 验证过期 expected、错配 id、路径遍历 ID 隔离、不可信重解析点拦截。
    #[test]
    fn delete_profile_rejects_stale_wrong_id_and_untrusted_paths(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = Scratch::new()?;
        let data = dir.0.join("data");
        fs::create_dir(&data)?;
        let outside = dir.0.join("outside.json");
        fs::write(&outside, b"do-not-touch")?;
        let paths = DataPaths::new(crate::paths::Mode::Portable, data)?;
        let mut host = Host::open(paths.clone())?;

        // 包含 ../ 字符的 ID 绝不会拼作路径，删除只移除受管 profile.json，外部文件毫发无损。
        let nested = host.save_profile(
            r#"{"schema_version":1,"id":"../outside","name":"Nested","rules":[]}"#,
            true,
            None,
        )?;
        let second = host.save_profile(
            r#"{"schema_version":1,"id":"safe","name":"Safe","rules":[]}"#,
            true,
            nested.json.as_deref(),
        )?;

        // 过期 expected 拒绝
        assert_eq!(
            host.delete_profile("safe", nested.json.as_deref())
                .err()
                .map(|e| e.message.key),
            Some("rules.changed".into())
        );
        // id 与当前选中不一致拒绝
        assert_eq!(
            host.delete_profile("../outside", second.json.as_deref())
                .err()
                .map(|e| e.message.key),
            Some("rules.changed".into())
        );

        // 切到 ../outside 并正常删除，仅删除 data/profile.json，outside.json 完好无损。
        let selected_nested = host.select_profile("../outside", second.json.as_deref())?;
        host.delete_profile("../outside", selected_nested.json.as_deref())?;
        assert!(!paths.profile.exists());
        assert_eq!(fs::read(&outside)?, b"do-not-touch");

        // 外部修改磁盘后立即拒绝删除
        let active_safe = host.profile_state()?;
        let slot1 = paths.root.join("profile-1.json");
        fs::write(
            &slot1,
            r#"{"schema_version":1,"id":"safe","name":"Edited Externally","rules":[]}"#,
        )?;
        assert_eq!(
            host.delete_profile("safe", active_safe.json.as_deref())
                .err()
                .map(|e| e.message.key),
            Some("rules.changed".into())
        );
        assert!(slot1.is_file());

        // 外部篡改 watches.json 后立即拒绝删除（防止绕过监控引用检查）
        let refreshed = host.editor_state()?;
        let watches_path = paths.root.join("watches.json");
        fs::write(
            &watches_path,
            r#"{"schema_version":1,"folders":[{"id":"w1","path":"C:\\Inbox","profile_id":"safe","mode":"paused","recursive":false}]}"#,
        )?;
        assert_eq!(
            host.delete_profile("safe", refreshed.json.as_deref())
                .err()
                .map(|e| e.message.key),
            Some("rules.changed".into())
        );
        assert!(slot1.is_file());
        fs::remove_file(&watches_path)?;

        // profiles.json 若被替换为目录（非受管普通文件），拒绝删除且保留配置
        let index_path = paths.root.join("profiles.json");
        let saved_index = fs::read(&index_path)?;
        fs::remove_file(&index_path)?;
        fs::create_dir(&index_path)?;
        assert_eq!(
            host.delete_profile("safe", refreshed.json.as_deref())
                .err()
                .map(|e| e.message.key),
            Some("rules.changed".into())
        );
        assert!(slot1.is_file());
        fs::remove_dir(&index_path)?;
        fs::write(&index_path, saved_index)?;
        Ok(())
    }
}
