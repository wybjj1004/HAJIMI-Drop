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
#[cfg(windows)]
fn vault_ipc_requires_explicit_creation_and_never_returns_plaintext() -> Result {
    use crate::commands::Host;
    let f = Fixture::new()?;
    let w = f.window()?;
    let host = Host::open_with_store(f.paths(), hajimi_platform::mock::MockPlatform::default())?;
    w.manage(host.credentials.clone());
    let status = |state: &str| json!({"portable_mode":true,"state":state,"error_key":null});
    assert_eq!(invoke(&w, "get_vault_status", json!({}))?, status("system"));
    assert!(!f.0.join("credentials.hjvault").exists());
    let password = || json!({"masterPassword":"test-fixture-only"});
    assert_eq!(invoke(&w, "create_vault", password())?, status("unlocked"));
    let key = || json!({"secretRef":"test.ref"});
    assert_eq!(invoke(&w, "has_secret_ref", key())?, false);
    assert_eq!(
        invoke(
            &w,
            "set_secret_ref",
            json!({"secretRef":"test.ref","secret":"fixture-value"})
        )?,
        Value::Null
    );
    assert_eq!(invoke(&w, "has_secret_ref", key())?, true);
    assert!(host
        .credentials
        .read("test.ref")
        .map_err(|e| e.key)?
        .is_some_and(|s| s.as_slice() == b"fixture-value"));
    drop(w);
    let w = f.window()?;
    w.manage(host.credentials.clone());
    assert_eq!(
        invoke(&w, "get_vault_status", json!({}))?,
        status("unlocked")
    );
    assert_eq!(invoke(&w, "lock_vault", json!({}))?, status("locked"));
    for cmd in ["has_secret_ref", "set_secret_ref", "delete_secret_ref"] {
        let err = invoke(
            &w,
            cmd,
            json!({"secretRef":"test.ref","secret":"fixture-value"}),
        )
        .err()
        .ok_or("expected rejection")?;
        let msg: Value = serde_json::from_str(&err.to_string())?;
        assert_eq!(msg, json!({"key":"vault.locked","params":{}}));
    }
    assert_eq!(invoke(&w, "unlock_vault", password())?, status("unlocked"));
    assert_eq!(invoke(&w, "has_secret_ref", key())?, true);
    assert_eq!(invoke(&w, "delete_secret_ref", key())?, Value::Null);
    assert_eq!(invoke(&w, "has_secret_ref", key())?, false);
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

#[cfg(windows)]
#[test]
fn profile_import_command_previews_warnings_and_disabled_conversion_without_writing() -> Result {
    let f = Fixture::new()?;
    let window = f.window()?;
    let preview = invoke(
        &window,
        "preview_profile_import",
        json!({"legacy":true,"text":"[Pictures]\nRules=*.jpg\nAction=Rename\nDestination=%FileName%_%Unknown%.jpg\n[Blocked]\nRules=*\nAction=Delete"}),
    )?;
    let profile: Value = serde_json::from_str(preview["json"].as_str().ok_or("json")?)?;
    assert_eq!(
        profile["rules"][0]["actions"][0]["template"],
        "{name}_%Unknown%.jpg"
    );
    assert_eq!(
        profile["rules"][1]["actions"][0]["type"],
        "legacy_unapproved"
    );
    assert!(profile["rules"]
        .as_array()
        .ok_or("rules")?
        .iter()
        .all(|r| r["enabled"] == false && r["continue_matching"] == false));
    assert!(preview["warnings"]
        .as_array()
        .ok_or("warnings")?
        .iter()
        .any(|w| w["entry_index"] == 0
            && w["message"]["key"] == "legacy_template.placeholder_unsupported"));
    assert!(!f.paths().profile.exists());
    assert!(invoke(
        &window,
        "preview_profile_import",
        json!({"legacy":false,"text":r#"{"schema_version":1,"id":"a","id":"b","name":"p"}"#})
    )
    .is_err());
    Ok(())
}

#[cfg(windows)]
#[test]
fn profile_commands_import_confirm_export_switch_and_reopen() -> Result {
    use crate::{commands::Host, lifecycle::DesktopHost};
    use std::sync::{Arc, Mutex};
    let f = Fixture::new()?;
    let window = f.window()?;
    let host = Arc::new(Mutex::new(Host::open(f.paths())?));
    window.manage(DesktopHost::from_shared(&host));
    let initial = invoke(&window, "get_profiles", json!({}))?;
    assert!(initial["json"].is_null());
    let base = invoke(
        &window,
        "save_profile",
        json!({"expected":null,"create":true,"json":r#"{"schema_version":1,"id":"a","name":"Base"}"#}),
    )?;
    let preview = invoke(
        &window,
        "preview_profile_import",
        json!({"legacy":true,"text":"[A]\nRules=*.txt\nAction=Rename\nDestination=%FileName%-new.txt\n[B]\nRules=*\nAction=Delete"}),
    )?;
    assert!(!f.0.join("profiles.json").exists());
    let imported = invoke(
        &window,
        "save_profile",
        json!({"expected":base["json"],"create":true,"json":preview["json"]}),
    )?;
    assert_eq!(imported["json"], preview["json"]);
    let path = invoke(
        &window,
        "export_profile",
        json!({"expected":imported["json"]}),
    )?;
    assert_eq!(
        fs::read_to_string(path.as_str().ok_or("export")?)?,
        imported["json"].as_str().ok_or("json")?
    );
    let selected = invoke(
        &window,
        "select_profile",
        json!({"id":"a","expected":imported["json"]}),
    )?;
    assert_eq!(selected["json"], base["json"]);
    assert_eq!(
        selected["profiles"],
        json!([["a", "Base"], ["legacy-import", "legacy-import"]])
    );
    drop(host);
    assert_eq!(
        serde_json::to_value(Host::open(f.paths())?.editor_state()?)?,
        selected
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn watch_review_history_commands_survive_settings_recreation() -> Result {
    use crate::{
        commands::{Host, Notices},
        lifecycle::DesktopHost,
    };
    use std::sync::{Arc, Mutex};
    let f = Fixture::new()?;
    let sibling = f.0.with_extension("inbox");
    fs::create_dir(&sibling)?;
    let files = Fixture(sibling);
    fs::write(
        f.paths().profile,
        r#"{"schema_version":1,"id":"docs","name":"Inbox","rules":[{"id":"sort","name":"Sort","actions":[{"type":"rename","template":"ok-{filename}"}]}]}"#,
    )?;
    let mut h = Host::open(f.paths())?;
    let mut notes = Notices::default();
    let paths = [files.0.join("a.pdf.exe"), files.0.join("b.pdf.exe")];
    for path in &paths {
        fs::write(path, "test")?;
    }
    h.request(
        hajimi_ipc::Request::RunPaths {
            config: hajimi_ipc::WirePath::from_path(&f.paths().profile),
            profile_id: "docs".into(),
            paths: paths
                .iter()
                .map(|p| hajimi_ipc::WirePath::from_path(p))
                .collect(),
        },
        &mut notes,
    );
    let host = Arc::new(Mutex::new(h));
    let window = f.window()?;
    window.manage(DesktopHost::from_shared(&host));
    assert_eq!(
        invoke(&window, "get_watches", json!({}))?["folders"],
        json!([])
    );
    let folder = json!({"path":files.0,"profile_id":"docs","id":"test","mode":"paused"});
    let state = invoke(
        &window,
        "save_watches",
        json!({"expected":[],"folders":[folder]}),
    )?;
    assert_eq!(state["folders"][0]["recursive"], false);
    invoke(
        &window,
        "save_ignore",
        json!({"folder":folder,"text":"*.bak","before":null}),
    )?;
    assert_eq!(
        invoke(&window, "read_ignore", json!({"folder":folder}))?,
        "*.bak"
    );
    let rows = invoke(&window, "get_reviews", json!({"offset":0}))?;
    assert_eq!(rows[0]["inspectable"], true);
    let plan = invoke(&window, "inspect_review", json!({"id":1}))?;
    let args = json!({"id":1,"token":plan["id"],"highRisk":true});
    invoke(&window, "approve_review", args.clone())?;
    drop(window);
    let window = f.window()?;
    window.manage(DesktopHost::from_shared(&host));
    assert!(invoke(&window, "approve_review", args).is_err());
    let result = invoke(&window, "review_result", json!({"id":1}))?;
    assert_eq!(result["decision"], "approved");
    assert_eq!(
        invoke(&window, "review_result", json!({"id":2}))?["uncertain"],
        false
    );
    invoke(&window, "reject_review", json!({"id":2}))?;
    let run = &result["run_id"];
    let history = invoke(
        &window,
        "get_history",
        json!({"filter":{"run":run,"offset":0}}),
    )?;
    assert_eq!(history[0]["status"], "succeeded");
    let undo = invoke(
        &window,
        "undo_history",
        json!({"run":run,"id":history[0]["id"]}),
    )?;
    assert_eq!(undo["results"][0]["status"], "succeeded");
    for path in paths {
        assert_eq!(fs::read(path)?, b"test");
    }
    Ok(())
}

#[cfg(windows)]
#[test]
fn load_locale_and_backup_restore_do_not_deadlock_under_concurrent_access() -> Result {
    use crate::{
        backup::{build_backup_bundle, restore_backup_file, write_backup_file},
        commands::Host,
        i18n::Language,
        lifecycle::DesktopHost,
    };
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc, Mutex,
        },
        thread,
        time::Duration,
    };

    let f = Fixture::new()?;
    let paths = f.paths();
    let host = Arc::new(Mutex::new(Host::open(paths.clone())?));
    let backup_path = f.0.join("stress-backup.json");
    {
        let mut h = host.lock().map_err(|_| "host lock poisoned")?;
        h.save_profile(
            r#"{"schema_version":1,"id":"stress","name":"Stress","rules":[]}"#,
            true,
            None,
        )?;
        let bundle = build_backup_bundle(&h, &paths).map_err(io::Error::other)?;
        write_backup_file(&backup_path, &bundle).map_err(io::Error::other)?;
    }

    let window = f.window()?;
    window.manage(DesktopHost::from_shared(&host));
    let stop = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = std::sync::mpsc::channel();

    // Thread 1: rapidly toggles locale through the real `load_locale` Tauri command
    // (verifying `language.0` is released before `window.set_title` / main-thread dispatch).
    let w1 = window.clone();
    let done1 = done_tx.clone();
    let t1 = thread::spawn(move || -> std::result::Result<(), String> {
        for idx in 0..40 {
            let code = if idx % 2 == 0 { "en-US" } else { "zh-CN" };
            invoke(&w1, "load_locale", json!({ "code": code })).map_err(|e| e.to_string())?;
        }
        let _ = done1.send("locale");
        Ok(())
    });

    // Thread 2: concurrently reads `Language::current()` and exercises `DesktopHost` locks
    // in the opposite direction (simulating main-thread paint/tray tooltip while host works).
    let w2 = window.clone();
    let stop2 = Arc::clone(&stop);
    let t2 = thread::spawn(move || {
        while !stop2.load(Ordering::Acquire) {
            let _ = w2.state::<Language>().current().title();
            let _ = w2.state::<DesktopHost>().profile_menu_snapshot();
            thread::yield_now();
        }
    });

    // Thread 3: runs backup restore using the exact lock-order-safe pattern of `import_full_backup`
    // (never acquires `Language` while holding `Host`).
    let w3 = window.clone();
    let paths3 = paths.clone();
    let backup3 = backup_path.clone();
    let done3 = done_tx.clone();
    let t3 = thread::spawn(move || -> std::result::Result<(), String> {
        for _ in 0..8 {
            let summary = w3
                .state::<DesktopHost>()
                .with_host_mut_key(|h| restore_backup_file(h, &paths3, None, &backup3))
                .map_err(str::to_owned)?;
            if let Some(code) = summary.language.as_deref() {
                crate::i18n::sync_language_state(&paths3, Some(&w3.state::<Language>()), code);
            }
        }
        let _ = done3.send("backup");
        Ok(())
    });

    // Both worker threads must finish well within 15 seconds (zero deadlock / lock inversion).
    for _ in 0..2 {
        done_rx
            .recv_timeout(Duration::from_secs(15))
            .map_err(|_| "concurrent locale/backup operations timed out (potential deadlock)")?;
    }
    stop.store(true, Ordering::Release);
    t1.join().map_err(|_| "t1 panicked")??;
    t2.join().map_err(|_| "t2 panicked")?;
    t3.join().map_err(|_| "t3 panicked")??;
    Ok(())
}

#[cfg(windows)]
#[test]
fn dismiss_drop_execution_result_command_clears_cached_result_across_webview_reopen() -> Result {
    use crate::{
        commands::{Host, Notices},
        lifecycle::DesktopHost,
    };
    use std::sync::{Arc, Mutex};

    let f = Fixture::new()?;
    let sibling = f.0.with_extension("drop-dismiss");
    fs::create_dir(&sibling)?;
    let files = Fixture(sibling);
    fs::write(
        f.paths().profile,
        r#"{"schema_version":1,"id":"docs","name":"Docs","rules":[{"id":"r1","name":"Rename","actions":[{"type":"rename","template":"done-{filename}"}]}]}"#,
    )?;
    let input = files.0.join("report.txt");
    fs::write(&input, b"payload")?;

    let mut h = Host::open(f.paths())?;
    let mut notes = Notices::default();
    let preview = h
        .drop_paths(vec![input], true, &mut notes)
        .ok_or("expected preview")?;
    let host = Arc::new(Mutex::new(h));

    let window = f.window()?;
    window.manage(DesktopHost::from_shared(&host));

    let pending = invoke(&window, "get_pending_drop_previews", json!({}))?;
    assert_eq!(pending.as_array().map(Vec::len), Some(1));

    let executed = invoke(
        &window,
        "approve_drop_preview",
        json!({
            "id": preview.id,
            "selectedIds": [0],
            "approvedHighRiskIds": [0],
        }),
    )?;
    let result_id = executed["id"].as_str().ok_or("result id")?.to_owned();

    let recent = invoke(&window, "get_recent_drop_execution_results", json!({}))?;
    assert_eq!(recent.as_array().map(Vec::len), Some(1));

    invoke(
        &window,
        "dismiss_drop_execution_result",
        json!({ "id": result_id }),
    )?;
    // Idempotent second call succeeds cleanly.
    invoke(
        &window,
        "dismiss_drop_execution_result",
        json!({ "id": result_id }),
    )?;

    // Recreate Settings WebView window and confirm dismissed result never resurrects.
    drop(window);
    let reopened_window = f.window()?;
    reopened_window.manage(DesktopHost::from_shared(&host));
    let recent_after = invoke(
        &reopened_window,
        "get_recent_drop_execution_results",
        json!({}),
    )?;
    assert_eq!(recent_after, json!([]));
    Ok(())
}
