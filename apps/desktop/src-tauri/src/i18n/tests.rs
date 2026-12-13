use crate::paths::{DataPaths, Mode};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, io};
use tauri::{ipc::CallbackFn, test, webview::InvokeRequest, Manager, WebviewWindowBuilder};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn signature(value: &Value) -> BTreeMap<String, Vec<String>> {
    fn visit(path: &str, v: &Value, keys: &mut BTreeMap<String, Vec<String>>) {
        match v {
            Value::Object(map) if !map.is_empty() => {
                for (key, child) in map {
                    assert!(!key.is_empty() && !key.contains('.'));
                    let key = if path.is_empty() {
                        key.clone()
                    } else {
                        format!("{path}.{key}")
                    };
                    visit(&key, child, keys);
                }
            }
            Value::String(s) if !s.trim().is_empty() => {
                let mut names = Vec::new();
                for part in s.split('{').skip(1) {
                    let Some((name, _)) = part.split_once('}') else {
                        panic!("{path}")
                    };
                    assert!(
                        !name.is_empty()
                            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                        "{path}"
                    );
                    names.push(name.to_owned());
                }
                assert_eq!(names.len(), s.matches('}').count(), "{path}");
                names.sort();
                keys.insert(path.to_owned(), names);
            }
            Value::Number(n) if path == "_meta.schema_version" && n.as_u64() == Some(1) => {
                keys.insert(path.to_owned(), vec![]);
            }
            _ => panic!("invalid locale entry: {path}"),
        }
    }
    let mut keys = BTreeMap::new();
    visit("", value, &mut keys);
    keys
}

#[test]
fn all_builtin_keys_and_named_parameters_match() -> Result {
    let zh: Value = serde_json::from_str(include_str!("../../../../../locales/zh-CN.json"))?;
    let en: Value = serde_json::from_str(include_str!("../../../../../locales/en-US.json"))?;
    assert_eq!(zh["_meta"]["code"], "zh-CN");
    assert_eq!(en["_meta"]["code"], "en-US");
    let keys = signature(&zh);
    assert_eq!(keys, signature(&en));
    assert_eq!(keys.get("settings.title"), Some(&vec!["app".into()]));
    Ok(())
}

struct Fixture(std::path::PathBuf);

impl Fixture {
    fn new() -> io::Result<Self> {
        let root = std::env::current_exe()?.with_file_name(format!(
            "s4-02-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&root)?;
        Ok(Self(root))
    }

    fn paths(&self) -> DataPaths {
        let root = self.0.clone();
        DataPaths {
            mode: Mode::Portable,
            locales: root.join("locales"),
            history: root.join("history.sqlite"),
            profile: root.join("profile.json"),
            webview: root.join("webview"),
            root,
        }
    }

    fn window(&self) -> Result<tauri::WebviewWindow<test::MockRuntime>> {
        let app = crate::register(test::mock_builder(), self.paths())
            .build(test::mock_context(test::noop_assets()))?;
        Ok(WebviewWindowBuilder::new(&app, "settings", Default::default()).build()?)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn invoke(
    window: &tauri::WebviewWindow<test::MockRuntime>,
    cmd: &str,
    args: Value,
) -> Result<Value> {
    let url = if cfg!(windows) {
        "http://tauri.localhost"
    } else {
        "tauri://localhost"
    };
    let reply = test::get_ipc_response(
        window,
        InvokeRequest {
            cmd: cmd.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: url.parse()?,
            body: args.into(),
            headers: Default::default(),
            invoke_key: test::INVOKE_KEY.into(),
        },
    )
    .map_err(|v| v.to_string())?;
    Ok(reply.deserialize()?)
}

const JA: &str = r#"{
    "_meta":{"code":"ja-JP","name":"Japanese","native_name":"日本語"},
    "app":{"name":"はじみ","tagline":"  "},
    "tray":{"quit":"終了","open_settings":false},
    "settings":{"title":"{app} の設定"},
    "profile":{"json_invalid":"{oops}"},
    "__proto__":{"bad":"bad"}
}"#;

#[test]
fn commands_rescan_and_restore_the_selected_language() -> Result {
    let f = Fixture::new()?;
    let window = f.window()?;
    let initial = invoke(&window, "list_locales", json!({}))?;
    assert_eq!(initial[0]["code"], "zh-CN");
    assert_eq!(initial[1]["code"], "en-US");
    assert_eq!(
        invoke(&window, "load_locale", json!({}))?["messages"]["tray.quit"],
        "退出"
    );
    let dir = f.paths().locales;
    fs::create_dir(&dir)?;
    let file = dir.join("ja-JP.json");
    fs::write(&file, JA)?;
    assert_eq!(
        invoke(&window, "list_locales", json!({}))?[2]["native_name"],
        "日本語"
    );
    let ja = invoke(&window, "load_locale", json!({"code":"ja-JP"}))?;
    let current = window.state::<super::Language>().current();
    assert_eq!(current.title(), "はじみ の設定");
    assert_eq!(current.text("tray.quit"), "終了");
    assert_eq!(ja["messages"]["tray.quit"], "終了");
    assert_eq!(ja["messages"]["tray.open_settings"], "Open Settings");
    assert_eq!(
        ja["messages"]["app.tagline"],
        "Lightweight, safe, rule-based file organizer"
    );
    assert_eq!(
        ja["messages"]["profile.json_invalid"],
        "Invalid profile JSON ({category}, line {line}, column {column})"
    );
    assert!(ja["messages"].get("__proto__.bad").is_none());
    let reopened = f.window()?;
    assert_eq!(invoke(&reopened, "load_locale", json!({}))?, ja);
    fs::write(&file, JA.replace("終了", "閉じる"))?;
    assert_eq!(
        invoke(&reopened, "load_locale", json!({}))?["messages"]["tray.quit"],
        "閉じる"
    );
    fs::remove_file(&file)?;
    assert_eq!(
        invoke(&reopened, "load_locale", json!({}))?["meta"]["code"],
        "zh-CN"
    );
    fs::write(file, JA)?;
    assert_eq!(
        invoke(&reopened, "load_locale", json!({}))?["meta"]["code"],
        "ja-JP"
    );
    invoke(&reopened, "load_locale", json!({"code":"zh-CN"}))?;
    assert_eq!(
        invoke(&f.window()?, "load_locale", json!({}))?["meta"]["code"],
        "zh-CN"
    );
    Ok(())
}

#[test]
fn missing_english_entry_uses_chinese_and_unknown_key_stays_visible() {
    let mut en = super::EN.clone();
    en.messages.remove("tray.quit");
    let en = en.with_fallback(&super::ZH);
    assert_eq!(en.text("tray.quit"), "退出");
    assert_eq!(en.text("tray.open_settings"), "Open Settings");
    assert_eq!(en.text("unknown.key"), "unknown.key");
}

#[test]
fn bad_packs_do_not_shadow_builtins_or_escape_the_directory() -> Result {
    let f = Fixture::new()?;
    let dir = f.paths().locales;
    fs::create_dir(&dir)?;
    fs::write(f.0.join("ja-JP.json"), JA)?;
    fs::write(dir.join("bad.json"), "{")?;
    fs::write(dir.join("bad-meta.json"), JA.replace("日本語", " "))?;
    fs::write(dir.join("path.json"), JA.replace("ja-JP", "../ja-JP"))?;
    fs::write(dir.join("other.txt"), JA)?;
    fs::write(dir.join("en.json"), JA.replace("ja-JP", "en-US"))?;
    fs::write(
        dir.join("big.json"),
        format!("{JA}{}", " ".repeat(1024 * 1024)),
    )?;
    let w = f.window()?;
    let list = invoke(&w, "list_locales", json!({}))?;
    assert_eq!(list.as_array().map(Vec::len), Some(2));
    assert_eq!(
        invoke(&w, "load_locale", json!({"code":"en-US"}))?["messages"]["tray.quit"],
        "Quit"
    );
    for code in ["../ja-JP", "ja-JP", "C:\\temp", "", "en-US.json"] {
        assert!(invoke(&w, "load_locale", json!({"code":code})).is_err());
    }
    assert_eq!(
        invoke(&w, "load_locale", json!({}))?["meta"]["code"],
        "en-US"
    );
    Ok(())
}

#[test]
fn preference_failure_preserves_previous_language_and_files() -> Result {
    let f = Fixture::new()?;
    let window = f.window()?;
    let pref = f.0.join("language.txt");
    fs::create_dir(&pref)?;
    assert!(invoke(&window, "load_locale", json!({"code":"en-US"})).is_err());
    assert!(pref.is_dir());
    assert_eq!(
        invoke(&window, "load_locale", json!({}))?["meta"]["code"],
        "zh-CN"
    );
    Ok(())
}

#[test]
fn metadata_drives_discovery_and_duplicates_are_deterministic() -> Result {
    let f = Fixture::new()?;
    let dir = f.paths().locales;
    fs::create_dir(&dir)?;
    fs::write(dir.join("z.json"), JA.replace("終了", "other"))?;
    fs::write(dir.join("a.json"), format!("\u{feff}{JA}"))?;
    let w = f.window()?;
    let list = invoke(&w, "list_locales", json!({}))?;
    assert_eq!(list.as_array().map(Vec::len), Some(3));
    assert_eq!(
        invoke(&w, "load_locale", json!({"code":"ja-JP"}))?["messages"]["tray.quit"],
        "終了"
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn locales_junction_is_ignored() -> Result {
    let f = Fixture::new()?;
    fs::create_dir(f.0.join("other"))?;
    fs::write(f.0.join("other/ja.json"), JA)?;
    let link = std::process::Command::new("cmd.exe")
        .current_dir(&f.0)
        .args(["/d", "/c", "mklink", "/J", "locales", "other"])
        .output()?;
    assert!(link.status.success());
    let list = invoke(&f.window()?, "list_locales", json!({}))?;
    fs::remove_dir(f.paths().locales)?;
    assert_eq!(list.as_array().map(Vec::len), Some(2));
    Ok(())
}
