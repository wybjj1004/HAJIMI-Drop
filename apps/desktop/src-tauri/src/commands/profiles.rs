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

impl Host {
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
