//! One-click full backup & restore of profiles, watches, floating settings, startup preferences,
//! and display language. Never auto-enables OS autostart/SendTo or executes any rules on restore.

use crate::{
    atomic_io::write_atomic_replace,
    commands::{
        profiles::{validate_profile_identity, MAX_BACKUP_PROFILES, MAX_BACKUP_WATCHES},
        Host,
    },
    drop_window::{self, FloatingSettings},
    i18n::{self, Language, Locale},
    lifecycle::DesktopHost,
    paths::{entry, is_unsafe_local_path, DataPaths},
    startup::{self, StartupConfig, STARTUP_FILE},
};
use hajimi_core::{planner::Planner, watcher::WatchFolder, Profile};
use hajimi_platform::windows_dialogs::{self, DialogFilter};
use serde::{
    de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
    Deserialize, Deserializer, Serialize,
};
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::{
    collections::HashSet,
    fmt, fs,
    io::Read,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Runtime, State, WebviewWindow};

pub const BACKUP_SCHEMA_VERSION: u32 = 1;
pub const MAX_BACKUP_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_BACKUP_PROFILE_IMAGES: usize = 256;
const DEFAULT_BACKUP_FILENAME: &str = "hajimi-drop-backup.json";
const BACKUP_EXTENSION: &str = "json";
const BACKUP_FILTER_SPEC: &str = "*.json";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupBundle {
    pub schema_version: u32,
    pub exported_at_ms: i64,
    #[serde(default)]
    pub selected_profile_id: Option<String>,
    #[serde(default)]
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub floating: FloatingSettings,
    #[serde(default)]
    pub startup: StartupConfig,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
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
    pub watches_downgraded: usize,
    pub language: Option<String>,
}

/// Wrapper `Deserializer` that forwards single-pass deserialization to `BackupBundle` while
/// rejecting duplicate JSON object keys at EVERY nesting level (including `BTreeMap` maps and
/// nested `Profile`/`Rule`/`ActionSpec`/`FloatingSettings` structs).
struct UniqueKeyDeserializer<D>(D);

struct UniqueKeySeed<S>(S);

impl<'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for UniqueKeySeed<S> {
    type Value = S::Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.0.deserialize(UniqueKeyDeserializer(deserializer))
    }
}

struct UniqueKeyVisitor<V>(V);

struct UniqueKeyMapAccess<A> {
    access: A,
    seen: HashSet<String>,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for UniqueKeyMapAccess<A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        let Some(raw_key) = self.access.next_key::<String>()? else {
            return Ok(None);
        };
        if !self.seen.insert(raw_key.clone()) {
            return Err(de::Error::custom("duplicate JSON object key"));
        }
        let key_de: de::value::StringDeserializer<A::Error> =
            de::IntoDeserializer::into_deserializer(raw_key);
        seed.deserialize(key_de).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        self.access.next_value_seed(UniqueKeySeed(seed))
    }
}

struct UniqueKeySeqAccess<A>(A);

impl<'de, A: SeqAccess<'de>> SeqAccess<'de> for UniqueKeySeqAccess<A> {
    type Error = A::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        self.0.next_element_seed(UniqueKeySeed(seed))
    }

    fn size_hint(&self) -> Option<usize> {
        self.0.size_hint()
    }
}

struct UniqueKeyEnumAccess<A>(A);

impl<'de, A: de::EnumAccess<'de>> de::EnumAccess<'de> for UniqueKeyEnumAccess<A> {
    type Error = A::Error;
    type Variant = UniqueKeyVariantAccess<A::Variant>;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), Self::Error> {
        let (val, variant) = self.0.variant_seed(UniqueKeySeed(seed))?;
        Ok((val, UniqueKeyVariantAccess(variant)))
    }
}

struct UniqueKeyVariantAccess<A>(A);

impl<'de, A: de::VariantAccess<'de>> de::VariantAccess<'de> for UniqueKeyVariantAccess<A> {
    type Error = A::Error;

    fn unit_variant(self) -> Result<(), Self::Error> {
        self.0.unit_variant()
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, Self::Error> {
        self.0.newtype_variant_seed(UniqueKeySeed(seed))
    }

    fn tuple_variant<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0.tuple_variant(len, UniqueKeyVisitor(visitor))
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0.struct_variant(fields, UniqueKeyVisitor(visitor))
    }
}

impl<'de, V: Visitor<'de>> Visitor<'de> for UniqueKeyVisitor<V> {
    type Value = V::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.expecting(formatter)
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        self.0.visit_bool(v)
    }
    fn visit_i8<E: de::Error>(self, v: i8) -> Result<Self::Value, E> {
        self.0.visit_i8(v)
    }
    fn visit_i16<E: de::Error>(self, v: i16) -> Result<Self::Value, E> {
        self.0.visit_i16(v)
    }
    fn visit_i32<E: de::Error>(self, v: i32) -> Result<Self::Value, E> {
        self.0.visit_i32(v)
    }
    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        self.0.visit_i64(v)
    }
    fn visit_u8<E: de::Error>(self, v: u8) -> Result<Self::Value, E> {
        self.0.visit_u8(v)
    }
    fn visit_u16<E: de::Error>(self, v: u16) -> Result<Self::Value, E> {
        self.0.visit_u16(v)
    }
    fn visit_u32<E: de::Error>(self, v: u32) -> Result<Self::Value, E> {
        self.0.visit_u32(v)
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        self.0.visit_u64(v)
    }
    fn visit_f32<E: de::Error>(self, v: f32) -> Result<Self::Value, E> {
        self.0.visit_f32(v)
    }
    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        self.0.visit_f64(v)
    }
    fn visit_char<E: de::Error>(self, v: char) -> Result<Self::Value, E> {
        self.0.visit_char(v)
    }
    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        self.0.visit_str(v)
    }
    fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
        self.0.visit_borrowed_str(v)
    }
    fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
        self.0.visit_string(v)
    }
    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
        self.0.visit_bytes(v)
    }
    fn visit_borrowed_bytes<E: de::Error>(self, v: &'de [u8]) -> Result<Self::Value, E> {
        self.0.visit_borrowed_bytes(v)
    }
    fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> {
        self.0.visit_byte_buf(v)
    }
    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        self.0.visit_none()
    }
    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.0.visit_some(UniqueKeyDeserializer(deserializer))
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        self.0.visit_unit()
    }
    fn visit_newtype_struct<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        self.0
            .visit_newtype_struct(UniqueKeyDeserializer(deserializer))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        self.0.visit_seq(UniqueKeySeqAccess(seq))
    }
    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        self.0.visit_map(UniqueKeyMapAccess {
            access: map,
            seen: HashSet::new(),
        })
    }
    fn visit_enum<A: de::EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        self.0.visit_enum(UniqueKeyEnumAccess(data))
    }
}

impl<'de, D: Deserializer<'de>> Deserializer<'de> for UniqueKeyDeserializer<D> {
    type Error = D::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_any(UniqueKeyVisitor(visitor))
    }
    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_bool(UniqueKeyVisitor(visitor))
    }
    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_i8(UniqueKeyVisitor(visitor))
    }
    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_i16(UniqueKeyVisitor(visitor))
    }
    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_i32(UniqueKeyVisitor(visitor))
    }
    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_i64(UniqueKeyVisitor(visitor))
    }
    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_u8(UniqueKeyVisitor(visitor))
    }
    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_u16(UniqueKeyVisitor(visitor))
    }
    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_u32(UniqueKeyVisitor(visitor))
    }
    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_u64(UniqueKeyVisitor(visitor))
    }
    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_f32(UniqueKeyVisitor(visitor))
    }
    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_f64(UniqueKeyVisitor(visitor))
    }
    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_char(UniqueKeyVisitor(visitor))
    }
    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_str(UniqueKeyVisitor(visitor))
    }
    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_string(UniqueKeyVisitor(visitor))
    }
    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_bytes(UniqueKeyVisitor(visitor))
    }
    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_byte_buf(UniqueKeyVisitor(visitor))
    }
    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_option(UniqueKeyVisitor(visitor))
    }
    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_unit(UniqueKeyVisitor(visitor))
    }
    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0
            .deserialize_unit_struct(name, UniqueKeyVisitor(visitor))
    }
    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0
            .deserialize_newtype_struct(name, UniqueKeyVisitor(visitor))
    }
    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_seq(UniqueKeyVisitor(visitor))
    }
    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0.deserialize_tuple(len, UniqueKeyVisitor(visitor))
    }
    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0
            .deserialize_tuple_struct(name, len, UniqueKeyVisitor(visitor))
    }
    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_map(UniqueKeyVisitor(visitor))
    }
    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0
            .deserialize_struct(name, fields, UniqueKeyVisitor(visitor))
    }
    fn deserialize_enum<V: Visitor<'de>>(
        self,
        name: &'static str,
        variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0
            .deserialize_enum(name, variants, UniqueKeyVisitor(visitor))
    }
    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_identifier(UniqueKeyVisitor(visitor))
    }
    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_ignored_any(UniqueKeyVisitor(visitor))
    }
}

/// Strictly deserialize a JSON string in a single pass, rejecting duplicate keys at any level.
fn deserialize_strict_json<'de, T: Deserialize<'de>>(
    text: &'de str,
) -> Result<T, serde_json::Error> {
    let mut de = serde_json::Deserializer::from_str(text);
    let value = T::deserialize(UniqueKeyDeserializer(&mut de))?;
    de.end()?;
    Ok(value)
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

/// Atomically serialize and write `bundle` to `target` using shared `atomic_io`.
pub fn write_backup_file(
    target: &Path,
    bundle: &BackupBundle,
) -> Result<BackupExportSummary, &'static str> {
    if !target.is_absolute() || hajimi_platform::vault_paths::is_reserved_name(target) {
        return Err("backup.export_failed");
    }
    let path_str = target
        .to_str()
        .ok_or("settings.dialog_path_unrepresentable")?
        .to_owned();
    let bytes = serde_json::to_vec_pretty(bundle).map_err(|_| "backup.export_failed")?;
    write_atomic_replace(target, &bytes).map_err(|_| "backup.export_failed")?;
    Ok(BackupExportSummary {
        path: path_str,
        profiles_count: bundle.profiles.len(),
        watches_count: bundle.watches.len(),
    })
}

/// Strictly parse and validate a backup bundle BEFORE touching any on-disk state.
/// Uses single-pass strongly-typed deserialization rejecting duplicate JSON object keys at any
/// nesting depth, enforcing collection caps, and blocking UNC/device/reparse-point image paths.
pub fn validate_backup_bundle(bytes: &[u8]) -> Result<BackupBundle, &'static str> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_BACKUP_BYTES {
        return Err("backup.invalid_file");
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "backup.invalid_file")?;
    let text = text.trim_start_matches('\u{feff}');
    let mut bundle: BackupBundle =
        deserialize_strict_json(text).map_err(|_| "backup.invalid_file")?;
    if bundle.schema_version != BACKUP_SCHEMA_VERSION {
        return Err("backup.unsupported_version");
    }
    if bundle.profiles.len() > MAX_BACKUP_PROFILES {
        return Err("backup.invalid_profile");
    }
    if bundle.watches.len() > MAX_BACKUP_WATCHES
        || bundle.floating.profile_images.len() > MAX_BACKUP_PROFILE_IMAGES
    {
        return Err("backup.invalid_file");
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
    if let Some(image) = bundle.floating.image.as_deref() {
        if is_unsafe_local_path(image) {
            return Err("backup.invalid_file");
        }
    }
    bundle
        .floating
        .profile_images
        .retain(|id, path| !id.trim().is_empty() && !path.as_os_str().is_empty());
    if bundle
        .floating
        .profile_images
        .values()
        .any(|path| is_unsafe_local_path(path))
    {
        return Err("backup.invalid_file");
    }
    // Prune stale profile_images keys not matching any profile in the bundle.
    bundle
        .floating
        .profile_images
        .retain(|id, _| seen_ids.contains(id.as_str()));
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
    if !source.is_absolute()
        || is_unsafe_local_path(source)
        || hajimi_platform::vault_paths::is_reserved_name(source)
    {
        return Err("backup.invalid_file");
    }
    let Some(meta) = entry(source).map_err(|_| "backup.invalid_file")? else {
        return Err("backup.invalid_file");
    };
    if !meta.is_file() || meta.len() > MAX_BACKUP_BYTES {
        return Err("backup.invalid_file");
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options.open(source).map_err(|_| "backup.invalid_file")?;
    let opened = file.metadata().map_err(|_| "backup.invalid_file")?;
    if !opened.is_file() || opened.len() > MAX_BACKUP_BYTES {
        return Err("backup.invalid_file");
    }
    #[cfg(windows)]
    if opened.file_attributes()
        & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
        != 0
    {
        return Err("backup.invalid_file");
    }
    let mut bytes = Vec::new();
    file.take(MAX_BACKUP_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "backup.invalid_file")?;
    if bytes.len() as u64 > MAX_BACKUP_BYTES {
        return Err("backup.invalid_file");
    }
    let bundle = validate_backup_bundle(&bytes)?;

    let outcome = host.replace_full_backup_state(bundle)?;

    if let Some(code) = outcome.restored_language.as_deref() {
        i18n::sync_language_state(paths, language, code);
    }

    Ok(BackupRestoreSummary {
        profiles_count: outcome.profiles_count,
        watches_restored: outcome.watches_restored,
        watches_skipped: outcome.watches_skipped,
        watches_downgraded: outcome.watches_downgraded,
        language: outcome.restored_language,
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
        .with_host_mut_key(|h| restore_backup_file(h, &paths, None, &source))
        .map_err(str::to_owned)?;

    // Acquire `language.0` ONLY after the `Host` lock has been released (prevents lock-order inversion).
    if let Some(code) = summary.language.as_deref() {
        i18n::sync_language_state(&paths, Some(&language), code);
    }

    drop_window::reload_saved_settings(&app);
    drop_window::sync_active_profile(&app);
    crate::lifecycle::emit_host_state_changed(&app, "backup");
    if summary.language.is_some() {
        let title = language.current().title();
        let _ = window.set_title(&title);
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
    fn vault_files_are_not_backup_export_targets() -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("vault")?;
        let paths = make_paths(dir.0.join("data"))?;
        let host = Host::open(paths.clone())?;
        let bundle = build_backup_bundle(&host, &paths)?;
        for name in ["credentials.hjvault", "Credentials.HjVault.ENABLED"] {
            let path = paths.root.join(name);
            fs::write(&path, b"fixture")?;
            assert!(write_backup_file(&path, &bundle).is_err());
            assert_eq!(fs::read(&path)?, b"fixture");
        }
        Ok(())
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
            // 修改点(Step 1): 适配 FloatingSize 数值预设常量。
            size: FloatingSize::LARGE,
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
        i18n::save_restored_code(&src_data, "en-US")?;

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
                watches_downgraded: 0,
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

        let oversized = dir.0.join("oversized.json");
        fs::File::create(&oversized)?.set_len(MAX_BACKUP_BYTES + 1)?;
        assert_eq!(
            restore_backup_file(&mut host, &data, None, &oversized),
            Err("backup.invalid_file")
        );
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

    #[test]
    fn restore_backup_downgrades_auto_watches_to_review_and_never_auto_executes(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("p0-02-auto-downgrade")?;
        let data = make_paths(dir.0.join("data"))?;
        let inbox = dir.0.join("inbox");
        let dest = dir.0.join("dest");
        fs::create_dir_all(&inbox)?;
        fs::create_dir_all(&dest)?;
        let source_file = inbox.join("invoice.txt");
        fs::write(&source_file, b"untouched-payload")?;

        let dest_str = dest.to_string_lossy().replace('\\', "/");
        let inbox_str = inbox.to_string_lossy().replace('\\', "/");
        let backup_json = format!(
            r#"{{
                "schema_version": 1,
                "exported_at_ms": 1,
                "selected_profile_id": "auto-move",
                "profiles": [{{
                    "schema_version": 1,
                    "id": "auto-move",
                    "name": "Auto Move",
                    "rules": [{{
                        "id": "r1",
                        "name": "Move txt",
                        "enabled": true,
                        "target_kind": "file",
                        "filter_mode": "all",
                        "conditions": [],
                        "actions": [{{
                            "type": "move",
                            "destination": "{dest_str}/{{filename}}",
                            "conflict_policy": "rename_new",
                            "on_error": "stop"
                        }}],
                        "continue_matching": false
                    }}]
                }}],
                "floating": {{}},
                "startup": {{}},
                "language": null,
                "watches": [{{
                    "id": "w-auto",
                    "path": "{inbox_str}",
                    "profile_id": "auto-move",
                    "mode": "auto",
                    "recursive": false
                }}]
            }}"#
        );
        let backup_file = dir.0.join("auto-backup.json");
        fs::write(&backup_file, backup_json)?;

        let mut host = Host::open(data.clone())?;
        let summary = restore_backup_file(&mut host, &data, None, &backup_file)
            .map_err(std::io::Error::other)?;
        assert_eq!(summary.watches_restored, 1);
        assert_eq!(summary.watches_downgraded, 1);

        // Restored watches.json must contain ZERO MonitorMode::Auto entries.
        let watches = host.watches_snapshot();
        assert_eq!(watches.len(), 1);
        assert_eq!(watches[0].mode, MonitorMode::Review);
        let raw_watches = fs::read_to_string(data.root.join("watches.json"))?;
        assert!(
            !raw_watches.contains("\"auto\""),
            "raw watches: {raw_watches}"
        );

        // Polling ticks must NEVER auto-execute the move rule on existing inbox files.
        let mut notes = crate::commands::Notices::default();
        for _ in 0..3 {
            host.tick(false, &mut notes);
        }
        assert!(source_file.is_file(), "source file must remain untouched");
        assert!(!dest.join("invoice.txt").exists(), "dest must stay empty");
        Ok(())
    }

    #[test]
    fn restore_backup_rolls_back_all_files_byte_for_byte_on_failure(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = TempDir::new("p0-03-rollback")?;
        let data = make_paths(dir.0.join("data"))?;
        let existing_watch = dir.0.join("watch-keep");
        let bad_ignore_watch = dir.0.join("watch-bad-ignore");
        fs::create_dir_all(&existing_watch)?;
        fs::create_dir_all(&bad_ignore_watch)?;

        // Seed multi-profile catalog + watches + floating + startup + language.
        let mut host = Host::open(data.clone())?;
        host.save_profile(
            r#"{"schema_version":1,"id":"alpha","name":"Alpha","rules":[]}"#,
            true,
            None,
        )?;
        let expected = serde_json::to_value(host.editor_state()?)?["json"]
            .as_str()
            .map(str::to_owned);
        host.save_profile(
            r#"{"schema_version":1,"id":"beta","name":"Beta","rules":[]}"#,
            true,
            expected.as_deref(),
        )?;
        host.save_watches(
            vec![],
            vec![WatchFolder {
                id: "keep-w".into(),
                path: existing_watch.clone(),
                profile_id: "alpha".into(),
                mode: MonitorMode::Review,
                recursive: false,
            }],
        )?;
        let before_floating = FloatingSettings {
            opacity: 63,
            position: Some((123, 456)),
            ..FloatingSettings::default()
        };
        drop_window::save_settings(&data.root.join("floating.json"), &before_floating)?;
        let before_startup = StartupConfig {
            start_hidden: true,
            sendto_cleanup_on_exit: false,
        };
        startup::save_startup_config(&data.root.join(STARTUP_FILE), &before_startup)?;
        i18n::save_restored_code(&data, "zh-CN")?;

        let tracked = [
            data.profile.clone(),
            data.root.join("profile-1.json"),
            data.root.join("profiles.json"),
            data.root.join("watches.json"),
            data.root.join("floating.json"),
            data.root.join(STARTUP_FILE),
            data.root.join("language.txt"),
        ];
        let before_bytes: Vec<(PathBuf, Vec<u8>)> = tracked
            .iter()
            .map(|p| Ok::<_, std::io::Error>((p.clone(), fs::read(p)?)))
            .collect::<Result<_, _>>()?;

        // Case A: simulate write/reload failure AFTER multi-file writes complete.
        let replacement_profiles: Vec<hajimi_core::Profile> = vec![
            hajimi_core::Profile::from_json(
                r#"{"schema_version":1,"id":"new1","name":"New 1","rules":[]}"#,
            )?,
            hajimi_core::Profile::from_json(
                r#"{"schema_version":1,"id":"new2","name":"New 2","rules":[]}"#,
            )?,
            hajimi_core::Profile::from_json(
                r#"{"schema_version":1,"id":"new3","name":"New 3","rules":[]}"#,
            )?,
        ];
        let replacement_floating = FloatingSettings {
            opacity: 99,
            ..FloatingSettings::default()
        };
        let replacement_startup = StartupConfig {
            start_hidden: false,
            sendto_cleanup_on_exit: true,
        };
        let replacement_bundle = BackupBundle {
            schema_version: BACKUP_SCHEMA_VERSION,
            exported_at_ms: 0,
            selected_profile_id: Some("new2".into()),
            profiles: replacement_profiles,
            floating: replacement_floating,
            startup: replacement_startup,
            language: Some("en-US".into()),
            watches: vec![],
        };
        let err = host.replace_full_backup_state_with_hook(replacement_bundle, || {
            Err("backup.restore_failed")
        });
        assert_eq!(err, Err("backup.restore_failed"));

        // Every original file must be byte-for-byte identical and no orphan profile-*.json left.
        for (path, expected_bytes) in &before_bytes {
            assert_eq!(
                fs::read(path)?,
                *expected_bytes,
                "rollback mismatch on {}",
                path.display()
            );
        }
        assert!(
            !data.root.join("profile-2.json").exists()
                && !data.root.join("profile-3.json").exists(),
            "newly staged profile slots must be cleaned up on rollback"
        );

        // Case B: unreadable/oversized/non-file .dropitignore in restored watch fails pre-validation with zero mutation.
        fs::create_dir(bad_ignore_watch.join(".dropitignore"))?;
        let bad_watch_str = bad_ignore_watch.to_string_lossy().replace('\\', "/");
        let bad_ignore_backup = dir.0.join("bad-ignore-backup.json");
        fs::write(
            &bad_ignore_backup,
            format!(
                r#"{{
                    "schema_version": 1,
                    "exported_at_ms": 2,
                    "selected_profile_id": "new1",
                    "profiles": [{{"schema_version":1,"id":"new1","name":"New 1","rules":[]}}],
                    "floating": {{"opacity": 44}},
                    "startup": {{"start_hidden": false}},
                    "language": "en-US",
                    "watches": [{{"id":"bad","path":"{bad_watch_str}","profile_id":"new1","mode":"review","recursive":false}}]
                }}"#
            ),
        )?;
        assert_eq!(
            restore_backup_file(&mut host, &data, None, &bad_ignore_backup),
            Err("backup.restore_failed")
        );
        for (path, expected_bytes) in &before_bytes {
            assert_eq!(fs::read(path)?, *expected_bytes);
        }
        // Reopening Host succeeds cleanly with the original catalog intact.
        drop(host);
        let reopened = Host::open(data)?;
        let (profiles, selected) = reopened.all_profiles_snapshot();
        assert_eq!(profiles.len(), 2);
        assert_eq!(selected.as_deref(), Some("beta"));
        Ok(())
    }

    #[test]
    fn validate_backup_rejects_duplicate_json_keys_and_oversized_collections() {
        // 1. Duplicate top-level key
        let dup_top = br#"{"schema_version":1,"exported_at_ms":0,"language":"zh-CN","language":"en-US","profiles":[],"watches":[]}"#;
        assert_eq!(validate_backup_bundle(dup_top), Err("backup.invalid_file"));

        // 2. Duplicate nested key inside floating
        let dup_floating = br#"{"schema_version":1,"exported_at_ms":0,"floating":{"opacity":50,"opacity":90},"profiles":[],"watches":[]}"#;
        assert_eq!(
            validate_backup_bundle(dup_floating),
            Err("backup.invalid_file")
        );

        // 3. Duplicate key inside floating.profile_images map
        let dup_map = br#"{"schema_version":1,"exported_at_ms":0,"floating":{"profile_images":{"a":"C:/a.png","a":"C:/b.png"}},"profiles":[],"watches":[]}"#;
        assert_eq!(validate_backup_bundle(dup_map), Err("backup.invalid_file"));

        // 4. Duplicate nested key inside a profile object
        let dup_profile = br#"{"schema_version":1,"exported_at_ms":0,"profiles":[{"schema_version":1,"id":"a","id":"b","name":"A","rules":[]}],"watches":[]}"#;
        assert_eq!(
            validate_backup_bundle(dup_profile),
            Err("backup.invalid_file")
        );

        // 5. profiles.len() > 256
        let too_many_profiles: Vec<serde_json::Value> = (0..257)
            .map(|i| {
                serde_json::json!({
                    "schema_version": 1,
                    "id": format!("p{i}"),
                    "name": format!("P{i}"),
                    "rules": []
                })
            })
            .collect();
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "exported_at_ms": 0,
            "profiles": too_many_profiles,
            "watches": []
        }))
        .unwrap_or_default();
        assert_eq!(
            validate_backup_bundle(&bytes),
            Err("backup.invalid_profile")
        );

        // 6. watches.len() > 256
        let too_many_watches: Vec<serde_json::Value> = (0..257)
            .map(|i| {
                serde_json::json!({
                    "id": format!("w{i}"),
                    "path": format!("C:/Watch/{i}"),
                    "profile_id": "p0",
                    "mode": "review",
                    "recursive": false
                })
            })
            .collect();
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "exported_at_ms": 0,
            "profiles": [],
            "watches": too_many_watches
        }))
        .unwrap_or_default();
        assert_eq!(validate_backup_bundle(&bytes), Err("backup.invalid_file"));

        // 7. floating.profile_images.len() > 256
        let mut too_many_images = serde_json::Map::new();
        for i in 0..257 {
            too_many_images.insert(
                format!("p{i}"),
                serde_json::json!(format!("C:/img/{i}.png")),
            );
        }
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "exported_at_ms": 0,
            "profiles": [],
            "floating": { "profile_images": too_many_images },
            "watches": []
        }))
        .unwrap_or_default();
        assert_eq!(validate_backup_bundle(&bytes), Err("backup.invalid_file"));
    }

    #[test]
    fn backup_rejects_unc_device_and_reparse_image_paths() -> Result<(), Box<dyn std::error::Error>>
    {
        for bad in [
            r"\\attacker.example\share\icon.png",
            "//attacker.example/share/icon.png",
            r"\/attacker.example/share/icon.png",
            r"/\attacker.example/share/icon.png",
            r"\\?\C:\icon.png",
            r"\\.\C:\icon.png",
            r"\??\C:\icon.png",
        ] {
            let bytes = serde_json::to_vec(&serde_json::json!({
                "schema_version": 1,
                "exported_at_ms": 0,
                "profiles": [],
                "floating": { "image": bad },
                "watches": []
            }))?;
            assert_eq!(
                validate_backup_bundle(&bytes),
                Err("backup.invalid_file"),
                "expected floating.image `{bad}` to be rejected"
            );

            let bytes_map = serde_json::to_vec(&serde_json::json!({
                "schema_version": 1,
                "exported_at_ms": 0,
                "profiles": [{"schema_version":1,"id":"p1","name":"P1","rules":[]}],
                "floating": { "profile_images": { "p1": bad } },
                "watches": []
            }))?;
            assert_eq!(
                validate_backup_bundle(&bytes_map),
                Err("backup.invalid_file"),
                "expected profile_images `{bad}` to be rejected"
            );
        }

        // Real Windows directory junction in image ancestor path must also be rejected.
        let dir = TempDir::new("p1-02b-junction")?;
        let real_dir = dir.0.join("real");
        let link_dir = dir.0.join("link");
        fs::create_dir_all(&real_dir)?;
        let img = real_dir.join("icon.png");
        fs::write(&img, b"placeholder")?;
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link_dir)
            .arg(&real_dir)
            .status()?;
        assert!(status.success(), "mklink /J must succeed");
        let via_junction = link_dir.join("icon.png");
        let bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "exported_at_ms": 0,
            "profiles": [],
            "floating": { "image": via_junction },
            "watches": []
        }))?;
        let check = validate_backup_bundle(&bytes);
        let _ = fs::remove_dir(&link_dir);
        assert_eq!(check, Err("backup.invalid_file"));
        Ok(())
    }
}
