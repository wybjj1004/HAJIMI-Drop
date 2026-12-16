use crate::paths::{entry, DataPaths};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read, Write},
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        LazyLock, Mutex,
    },
};
use tauri::{Runtime, State, WebviewWindow};

const MAX_PACK: u64 = 1024 * 1024;
const PREFERENCE: &str = "language.txt";
const UNAVAILABLE: &str = "settings.unavailable";
const SAVE_FAILED: &str = "settings.save_failed";
static SAVE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Deserialize, Serialize)]
pub struct Meta {
    code: String,
    name: String,
    native_name: String,
}

#[derive(Clone, Serialize)]
pub struct Locale {
    meta: Meta,
    messages: BTreeMap<String, String>,
}

impl Locale {
    fn with_fallback(mut self, fallback: &Self) -> Self {
        for (key, value) in &fallback.messages {
            if !self.messages.contains_key(key) {
                self.messages.insert(key.clone(), value.clone());
            }
        }
        self
    }

    pub fn text<'a>(&'a self, key: &'a str) -> &'a str {
        self.messages.get(key).map_or(key, String::as_str)
    }

    pub fn title(&self) -> String {
        self.text("settings.title")
            .replace("{app}", self.text("app.name"))
    }
}

pub struct Language(Mutex<Locale>);

impl Language {
    pub fn new(paths: &DataPaths) -> Self {
        Self(Mutex::new(preferred(paths)))
    }

    pub fn current(&self) -> Locale {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn builtin(source: &str) -> Locale {
    fn collect(node: &Value, key: &str, messages: &mut BTreeMap<String, String>) {
        match node {
            Value::Object(map) => {
                for (name, value) in map {
                    collect(value, &format!("{key}.{name}"), messages);
                }
            }
            Value::String(s) => {
                messages.insert(key.into(), s.clone());
            }
            _ => panic!("invalid builtin locale: {key}"),
        }
    }
    let mut root: serde_json::Map<String, Value> =
        serde_json::from_str(source).unwrap_or_else(|e| panic!("invalid builtin locale: {e}"));
    let meta = serde_json::from_value(root.remove("_meta").unwrap_or_default())
        .unwrap_or_else(|e| panic!("invalid builtin metadata: {e}"));
    let mut messages = BTreeMap::new();
    for (name, value) in root {
        collect(&value, &name, &mut messages);
    }
    Locale { meta, messages }
}

pub static ZH: LazyLock<Locale> =
    LazyLock::new(|| builtin(include_str!("../../../../locales/zh-CN.json")));
static EN: LazyLock<Locale> =
    LazyLock::new(|| builtin(include_str!("../../../../locales/en-US.json")).with_fallback(&ZH));

fn read(path: &Path, limit: u64) -> Option<String> {
    let metadata = entry(path).ok()??;
    if !metadata.is_file() || metadata.len() > limit {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let mut text = String::new();
    options
        .open(path)
        .ok()?
        .take(limit + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= limit).then_some(text)
}

fn metadata(pack: &Value) -> Option<Meta> {
    let raw = pack.get("_meta")?;
    let meta: Meta = serde_json::from_value(raw.clone()).ok()?;
    let mut parts = meta.code.split('-');
    let lang = parts.next()?;
    let label =
        |s: &str| !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control);
    if raw.get("schema_version").is_some_and(|v| v != 1)
        || !label(&meta.name)
        || !label(&meta.native_name)
        || meta.code.len() > 64
        || !(2..=8).contains(&lang.len())
        || !lang.bytes().all(|b| b.is_ascii_alphabetic())
        || !parts
            .all(|s| (1..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        || meta.code.eq_ignore_ascii_case(&ZH.meta.code)
        || meta.code.eq_ignore_ascii_case(&EN.meta.code)
    {
        return None;
    }
    Some(meta)
}

fn directory(path: &Path) -> bool {
    entry(path).ok().flatten().is_some_and(|m| m.is_dir())
}

// Only enumerated direct children can be opened. An IPC code is never a path.
fn packs(paths: &DataPaths) -> impl Iterator<Item = (Meta, Value)> {
    let mut files = Vec::new();
    if directory(&paths.root) && directory(&paths.locales) {
        if let Ok(entries) = fs::read_dir(&paths.locales) {
            for item in entries.flatten() {
                let path = item.path();
                if path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("json"))
                {
                    files.push(path);
                }
            }
        }
    }
    files.sort();
    files.into_iter().filter_map(|path| {
        let text = read(&path, MAX_PACK)?;
        let pack = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
        Some((metadata(&pack)?, pack))
    })
}

fn parameters(text: &str) -> Option<Vec<&str>> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some((prefix, token)) = rest.split_once('{') {
        let (name, suffix) = token.split_once('}')?;
        if prefix.contains('}')
            || name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return None;
        }
        names.push(name);
        rest = suffix;
    }
    names.sort_unstable();
    (!rest.contains('}')).then_some(names)
}

fn resolve(paths: &DataPaths, code: &str) -> Option<Locale> {
    if code == ZH.meta.code {
        return Some(ZH.clone());
    }
    if code == EN.meta.code {
        return Some(EN.clone());
    }
    let (meta, pack) = packs(paths).find(|(m, _)| m.code == code)?;
    let mut result = EN.clone();
    result.meta = meta;
    for (key, fallback) in &mut result.messages {
        let translated = key
            .split('.')
            .try_fold(&pack, |v, part| v.get(part))
            .and_then(Value::as_str);
        if let Some(s) = translated.filter(|s| {
            !s.trim().is_empty() && !s.contains('\0') && parameters(s) == parameters(fallback)
        }) {
            *fallback = s.to_owned();
        }
    }
    Some(result)
}

fn preferred(paths: &DataPaths) -> Locale {
    // A temporarily missing pack should not erase the user's choice.
    if directory(&paths.root) {
        if let Some(locale) =
            read(&paths.root.join(PREFERENCE), 64).and_then(|code| resolve(paths, code.trim()))
        {
            return locale;
        }
    }
    ZH.clone()
}

fn save(paths: &DataPaths, code: &str) -> io::Result<()> {
    let path = paths.root.join(PREFERENCE);
    if !entry(&paths.root)?.is_some_and(|m| m.is_dir())
        || entry(&path)?.is_some_and(|m| !m.is_file())
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let tmp = paths.root.join(format!(
        ".language-{}-{}.tmp",
        std::process::id(),
        SAVE_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::File::create_new(&tmp)?;
    let result = file.write_all(code.as_bytes());
    drop(file);
    result
        .and_then(|_| fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = fs::remove_file(tmp);
        })
}

#[cfg(windows)]
pub(crate) fn saved_code(paths: &DataPaths) -> Option<String> {
    if !directory(&paths.root) {
        return None;
    }
    read(&paths.root.join(PREFERENCE), 64)
        .map(|raw| raw.trim().to_owned())
        .filter(|code| !code.is_empty())
}

#[cfg(windows)]
pub(crate) fn resolve_restored_code(paths: &DataPaths, code: &str) -> Option<String> {
    resolve(paths, code.trim()).map(|locale| locale.meta.code)
}

#[cfg(windows)]
pub(crate) fn save_restored_code(paths: &DataPaths, code: &str) -> io::Result<()> {
    save(paths, code)
}

#[cfg(windows)]
pub(crate) fn sync_language_state(paths: &DataPaths, language: Option<&Language>, code: &str) {
    if let Some(state) = language {
        if let Some(resolved) = resolve(paths, code.trim()) {
            if let Ok(mut current) = state.0.lock() {
                *current = resolved;
            }
        }
    }
}

#[tauri::command(async)]
pub fn list_locales(paths: State<'_, DataPaths>) -> Vec<Meta> {
    let mut locales = vec![ZH.meta.clone(), EN.meta.clone()];
    for (meta, _) in packs(&paths) {
        if !locales.iter().any(|m| m.code == meta.code) {
            locales.push(meta);
        }
    }
    locales
}

#[tauri::command(async)]
pub fn load_locale<R: Runtime>(
    window: WebviewWindow<R>,
    paths: State<'_, DataPaths>,
    language: State<'_, Language>,
    code: Option<String>,
) -> Result<Locale, &'static str> {
    let next = match &code {
        Some(code) => resolve(&paths, code).ok_or(UNAVAILABLE)?,
        None => preferred(&paths),
    };
    if code.is_some() && save(&paths, &next.meta.code).is_err() {
        return Err(SAVE_FAILED);
    }
    let next_title = next.title();
    let prev = {
        let mut current = language.0.lock().map_err(|_| UNAVAILABLE)?;
        std::mem::replace(&mut *current, next.clone())
    };
    // Never hold `language.0` across `window.set_title(...)` (synchronous Win32 main-thread hop).
    if window.set_title(&next_title).is_err() {
        if let Ok(mut current) = language.0.lock() {
            *current = prev;
        }
        return Err(UNAVAILABLE);
    }
    #[cfg(windows)]
    let _ = window.run_on_main_thread(crate::tray::refresh_tooltip);
    Ok(next)
}

#[cfg(test)]
mod tests;
