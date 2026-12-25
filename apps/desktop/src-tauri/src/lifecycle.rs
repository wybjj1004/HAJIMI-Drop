use crate::{
    commands::{
        profiles::{ProfileMenuSnapshot, ProfileState},
        Host, Notices,
    },
    i18n::Language,
    paths::DataPaths,
    tray,
};
use hajimi_core::{CoreError, LocalizedMessage};
use hajimi_ipc::{
    windows_pipe::{Pipe, Server},
    Rejection, Request, Response, WirePath,
};
use serde::Serialize;
use std::{
    ffi::OsString,
    io,
    os::windows::io::{FromRawHandle, OwnedHandle},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, Weak,
    },
    thread,
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};

#[derive(Debug, Clone, Copy, Serialize)]
pub struct HostStateChanged {
    pub kind: &'static str,
}

/// Emit a unified state-sync notification to any open settings WebView.
/// Best-effort: ignored cleanly when no settings window is open.
pub fn emit_host_state_changed<R: tauri::Runtime>(app: &AppHandle<R>, kind: &'static str) {
    let _ = app.emit("host-state-changed", HostStateChanged { kind });
}

/// Extract paths passed after `--send-to` (Explorer SendTo invocation).
/// Returns `None` for normal launches so standard startup and probes stay untouched.
pub fn parse_send_to_args(args: impl IntoIterator<Item = OsString>) -> Option<Vec<PathBuf>> {
    let mut iter = args.into_iter().skip(1);
    let mut found = false;
    let mut out = Vec::new();
    for arg in &mut iter {
        if !found {
            if arg == "--send-to" {
                found = true;
            }
            continue;
        }
        if arg.is_empty() {
            continue;
        }
        let path = PathBuf::from(arg);
        if path.is_absolute() {
            out.push(path);
        } else if let Ok(cwd) = std::env::current_dir() {
            out.push(cwd.join(path));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Forward SendTo paths over the local pipe to an already-running desktop host instance.
pub fn forward_send_to_paths(pipe: &Pipe, paths: &[PathBuf]) {
    let wire_paths: Vec<WirePath> = paths
        .iter()
        .filter(|p| p.is_absolute())
        .take(hajimi_ipc::MAX_DROP_PATHS)
        .map(|p| WirePath::from_path(p))
        .collect();
    if wire_paths.is_empty() {
        return;
    }
    let request = Request::DropPaths { paths: wire_paths };
    let _ = pipe.call(&request, Duration::from_secs(5));
}

#[allow(unsafe_code)]
pub fn instance(name: &str) -> io::Result<Option<OwnedHandle>> {
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_ALREADY_EXISTS},
        System::Threading::CreateMutexW,
    };
    let name: Vec<_> = format!("Local\\{name}").encode_utf16().chain([0]).collect();
    // SAFETY: the name is terminated and live. Every successful open transfers one handle.
    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let handle = OwnedHandle::from_raw_handle(handle);
        Ok((!exists).then_some(handle))
    }
}

pub fn open_settings(app: &AppHandle) -> tauri::Result<()> {
    if let Some(window) = app.get_webview_window("settings") {
        return window.set_focus();
    }
    let webview = app.state::<DataPaths>().webview.clone();
    if crate::paths::entry(&webview)?.is_some_and(|m| !m.is_dir()) {
        return Err(io::Error::from(io::ErrorKind::NotADirectory).into());
    }
    WebviewWindowBuilder::new(app, "settings", WebviewUrl::default())
        .title(app.state::<Language>().current().title())
        .inner_size(980.0, 680.0)
        .min_inner_size(720.0, 520.0)
        .center()
        .data_directory(webview)
        .disable_drag_drop_handler()
        .build()?;
    Ok(())
}

pub(crate) fn parse_window_theme(theme: &str) -> Option<tauri::Theme> {
    match theme {
        "dark" => Some(tauri::Theme::Dark),
        "light" => Some(tauri::Theme::Light),
        _ => None,
    }
}

#[tauri::command]
pub fn set_window_theme<R: tauri::Runtime>(
    window: tauri::WebviewWindow<R>,
    theme: String,
) -> Result<(), String> {
    window
        .set_theme(parse_window_theme(&theme))
        .map_err(|err| err.to_string())
}

fn keep_running(code: Option<i32>) -> bool {
    code.is_none()
}

#[derive(Default)]
pub struct Watches {
    pub paused: AtomicBool,
    pub toggle: AtomicBool,
}

struct Services {
    server: Server,
    stop: Arc<AtomicBool>,
    worker: thread::JoinHandle<()>,
}

/// Rust callers share one scheduler. The weak reference cannot keep watches or SQLite
/// alive after shutdown. Never expose Request as a webview command.
pub struct DesktopHost(Weak<Mutex<Host>>);
impl DesktopHost {
    pub fn from_shared(host: &Arc<Mutex<Host>>) -> Self {
        Self(Arc::downgrade(host))
    }

    pub fn drop_paths(&self, app: &AppHandle, paths: Vec<std::path::PathBuf>) -> bool {
        match self.drop_paths_inner(app, paths) {
            Ok(is_preview) => is_preview,
            Err(Rejection::Busy) => {
                notify(
                    app,
                    Notices {
                        failures: 1,
                        ..Default::default()
                    },
                );
                false
            }
            Err(_) => false,
        }
    }

    fn drop_paths_inner(
        &self,
        app: &AppHandle,
        paths: Vec<std::path::PathBuf>,
    ) -> Result<bool, Rejection> {
        #[cfg(feature = "lifecycle-probe")]
        let path_count = paths.len();
        let Some(shared) = self.0.upgrade() else {
            return Err(Rejection::Denied);
        };
        let Ok(mut host) = shared.try_lock() else {
            return Err(Rejection::Busy);
        };
        let mut notes = Notices::default();
        // 修改点(S7-02): 若开启暂存篮收集模式，拖放到悬浮框的路径暂存到内存批次，不立即执行也不拉起 WebView2
        if host.is_basket_collecting() {
            let _ = host.add_basket_paths(paths);
            drop(host);
            emit_host_state_changed(app, "basket");
            return Ok(false);
        }
        let settings =
            crate::drop_window::load_settings(&app.state::<DataPaths>().root.join("floating.json"));
        let preview = match settings {
            Ok(settings) => host.drop_paths(paths, settings.always_preview, &mut notes),
            Err(_) => {
                notes.failures += 1;
                None
            }
        };
        let is_preview = preview.is_some();
        #[cfg(feature = "lifecycle-probe")]
        let pending_count = host.pending_previews().len();
        drop(host);
        if let Some(preview) = preview {
            let handle = app.clone();
            let _ = app.run_on_main_thread(move || {
                if open_settings(&handle).is_err() {
                    notify(
                        &handle,
                        Notices {
                            failures: 1,
                            ..Default::default()
                        },
                    );
                    return;
                }
                #[cfg(feature = "lifecycle-probe")]
                crate::probe::record(
                    &handle,
                    &format!("preview_window_open id={} label=settings", preview.id),
                );
                // The persistent pending query is authoritative if this event beats the
                // newly created WebView's listener. The frontend also subscribes before querying.
                let _ = handle.emit("drop-preview", preview);
            });
        }
        #[cfg(feature = "lifecycle-probe")]
        crate::probe::record(
            app,
            &format!("native_drop paths={path_count} preview={is_preview}"),
        );
        #[cfg(feature = "lifecycle-probe")]
        crate::probe::record(app, &format!("pending_previews count={pending_count}"));
        notify(app, notes);
        Ok(is_preview)
    }

    pub fn add_ctrl_drop_watches(&self, app: &AppHandle, paths: Vec<std::path::PathBuf>) -> usize {
        let Some(shared) = self.0.upgrade() else {
            return 0;
        };
        let Ok(mut host) = shared.try_lock() else {
            notify(
                app,
                Notices {
                    failures: 1,
                    detail: Some("watch.ctrl_drop_failed"),
                    ..Default::default()
                },
            );
            return 0;
        };
        let result = host.add_ctrl_drop_watches(&paths);
        drop(host);
        match result {
            Ok(added) if added > 0 => {
                emit_host_state_changed(app, "watches");
                notify(
                    app,
                    Notices {
                        detail: Some("watch.ctrl_drop_added"),
                        detail_count: Some(added),
                        ..Default::default()
                    },
                );
                added
            }
            Ok(_) => {
                notify(
                    app,
                    Notices {
                        detail: Some("watch.ctrl_drop_none"),
                        ..Default::default()
                    },
                );
                0
            }
            Err(key) => {
                notify(
                    app,
                    Notices {
                        failures: 1,
                        detail: Some(key),
                        ..Default::default()
                    },
                );
                0
            }
        }
    }

    pub fn dispatch(&self, app: &AppHandle, request: Request) -> Response {
        if let Request::DropPaths { paths } = request {
            let Ok(inputs) = paths
                .iter()
                .map(WirePath::to_path)
                .collect::<Result<Vec<_>, _>>()
            else {
                return Response::Rejected {
                    reason: Rejection::Denied,
                };
            };
            let response = match self.drop_paths_inner(app, inputs) {
                Ok(preview) => Response::DropAccepted { preview },
                Err(reason) => Response::Rejected { reason },
            };
            #[cfg(feature = "lifecycle-probe")]
            crate::probe::record(app, &format!("reply {response:?}"));
            return response;
        }
        let Some(shared) = self.0.upgrade() else {
            return Response::Rejected {
                reason: Rejection::Denied,
            };
        };
        // Never leave a timed-out caller queued behind another filesystem operation.
        let Ok(mut host) = shared.try_lock() else {
            return Response::Rejected {
                reason: Rejection::Busy,
            };
        };
        let mut notes = Notices::default();
        let response = host.request(request, &mut notes);
        drop(host);
        #[cfg(feature = "lifecycle-probe")]
        crate::probe::record(app, &format!("reply {response:?}"));
        notify(app, notes);
        response
    }
}

#[tauri::command(async)]
pub async fn get_pending_drop_previews(
    host: tauri::State<'_, DesktopHost>,
) -> Result<Vec<crate::commands::DropPreview>, String> {
    let Some(shared) = host.0.upgrade() else {
        return Ok(Vec::new());
    };
    tauri::async_runtime::spawn_blocking(move || {
        // A read on WebView startup must not lose pending plans to a concurrent watch tick.
        let Ok(host) = shared.lock() else {
            return Vec::new();
        };
        host.pending_previews()
    })
    .await
    .map_err(|_| "drop.preview_unavailable".to_owned())
}

#[tauri::command(async)]
pub async fn refresh_drop_preview(
    host: tauri::State<'_, DesktopHost>,
    id: String,
) -> Result<crate::commands::DropPreview, String> {
    let shared = host
        .0
        .upgrade()
        .ok_or_else(|| "drop.preview_unavailable".to_owned())?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut host = shared.try_lock().map_err(|_| "ipc.busy".to_owned())?;
        host.refresh_pending_drop(&id).map_err(str::to_owned)
    })
    .await
    .map_err(|_| "drop.preview_unavailable".to_owned())?
}

#[tauri::command(async)]
pub async fn get_drop_execution_result(
    host: tauri::State<'_, DesktopHost>,
    id: String,
) -> Result<Option<crate::commands::DropExecutionResult>, String> {
    let Some(shared) = host.0.upgrade() else {
        return Ok(None);
    };
    tauri::async_runtime::spawn_blocking(move || {
        let Ok(host) = shared.lock() else {
            return None;
        };
        host.drop_execution_result(&id)
    })
    .await
    .map_err(|_| "drop.preview_unavailable".to_owned())
}

#[tauri::command(async)]
pub async fn get_recent_drop_execution_results(
    host: tauri::State<'_, DesktopHost>,
) -> Result<Vec<crate::commands::DropExecutionResult>, String> {
    let Some(shared) = host.0.upgrade() else {
        return Ok(Vec::new());
    };
    tauri::async_runtime::spawn_blocking(move || {
        let Ok(host) = shared.lock() else {
            return Vec::new();
        };
        host.recent_drop_results()
    })
    .await
    .map_err(|_| "drop.preview_unavailable".to_owned())
}

#[tauri::command(async)]
pub async fn dismiss_drop_execution_result(
    host: tauri::State<'_, DesktopHost>,
    id: String,
) -> Result<(), String> {
    let Some(shared) = host.0.upgrade() else {
        return Ok(());
    };
    tauri::async_runtime::spawn_blocking(move || {
        if let Ok(mut host) = shared.lock() {
            host.dismiss_execution_result(&id);
        }
    })
    .await
    .map_err(|_| "drop.preview_unavailable".to_owned())
}

#[tauri::command(async)]
pub async fn approve_drop_preview<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    id: String,
    selected_ids: Vec<usize>,
    approved_high_risk_ids: Vec<usize>,
) -> Result<crate::commands::DropExecutionResult, String> {
    let shared = host
        .0
        .upgrade()
        .ok_or_else(|| "drop.preview_unavailable".to_owned())?;
    let result = tauri::async_runtime::spawn_blocking(move || {
        let mut host = shared.try_lock().map_err(|_| "ipc.busy".to_owned())?;
        let mut notes = Notices::default();
        host.approve_pending_drop(&id, selected_ids, approved_high_risk_ids, &mut notes)
            .map_err(str::to_owned)
    })
    .await
    .map_err(|_| "drop.preview_unavailable".to_owned())??;
    // 修改点(Step 5): 预览确认执行后通知历史页实时刷新。
    emit_host_state_changed(&app, "history");
    Ok(result)
}

#[tauri::command(async)]
pub async fn reject_drop_preview<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    id: String,
) -> Result<(), String> {
    let shared = host
        .0
        .upgrade()
        .ok_or_else(|| "drop.preview_unavailable".to_owned())?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut host = shared.try_lock().map_err(|_| "ipc.busy".to_owned())?;
        host.reject_pending_drop(&id).map_err(str::to_owned)
    })
    .await
    .map_err(|_| "drop.preview_unavailable".to_owned())??;
    // 修改点(Step 5): 预览取消写入观测记录后通知历史页实时刷新。
    emit_host_state_changed(&app, "history");
    Ok(())
}

impl DesktopHost {
    pub fn profile_ids_snapshot(&self) -> Option<std::collections::HashSet<String>> {
        let shared = self.0.upgrade()?;
        let host = shared.lock().ok()?;
        Some(host.profile_ids())
    }

    pub fn profile_menu_snapshot(&self) -> Option<ProfileMenuSnapshot> {
        let shared = self.0.upgrade()?;
        // Never block the Win32 window procedure behind disk IO or watch ticks.
        let host = shared.try_lock().ok()?;
        Some(host.profile_menu_snapshot())
    }

    pub fn switch_profile(&self, id: &str) -> Result<ProfileState, LocalizedMessage> {
        self.with_host(|h| h.switch_profile(id))
    }

    pub fn with_host_ref<T>(
        &self,
        op: impl FnOnce(&Host) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let shared = self.0.upgrade().ok_or("ipc.server_unavailable")?;
        let host = shared.lock().map_err(|_| "ipc.busy")?;
        op(&host)
    }

    pub fn with_host_mut_key<T>(
        &self,
        op: impl FnOnce(&mut Host) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        let shared = self.0.upgrade().ok_or("ipc.server_unavailable")?;
        let mut host = shared.lock().map_err(|_| "ipc.busy")?;
        op(&mut host)
    }

    fn with_host<T>(
        &self,
        op: impl FnOnce(&mut Host) -> Result<T, CoreError>,
    ) -> Result<T, LocalizedMessage> {
        let shared = self
            .0
            .upgrade()
            .ok_or_else(|| LocalizedMessage::new("ipc.server_unavailable"))?;
        let mut host = shared
            .lock()
            .map_err(|_| LocalizedMessage::new("ipc.busy"))?;
        op(&mut host).map_err(|e| e.message)
    }
    async fn with_host_async<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Host) -> Result<T, CoreError> + Send + 'static,
    ) -> Result<T, LocalizedMessage> {
        let shared = self
            .0
            .upgrade()
            .ok_or_else(|| LocalizedMessage::new("ipc.server_unavailable"))?;
        tauri::async_runtime::spawn_blocking(move || {
            let mut host = shared
                .lock()
                .map_err(|_| LocalizedMessage::new("ipc.busy"))?;
            op(&mut host).map_err(|e| e.message)
        })
        .await
        .map_err(|_| LocalizedMessage::new("ipc.busy"))?
    }
}

#[tauri::command]
pub async fn get_profiles(
    host: tauri::State<'_, DesktopHost>,
) -> Result<ProfileState, LocalizedMessage> {
    host.with_host_async(Host::editor_state).await
}

#[tauri::command]
pub async fn save_profile<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    json: String,
    create: bool,
    expected: Option<String>,
) -> Result<ProfileState, LocalizedMessage> {
    let state = host
        .with_host_async(move |h| h.save_profile(&json, create, expected.as_deref()))
        .await?;
    crate::drop_window::sync_active_profile(&app);
    emit_host_state_changed(&app, "profiles");
    Ok(state)
}

#[tauri::command]
pub async fn select_profile<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    id: String,
    expected: Option<String>,
) -> Result<ProfileState, LocalizedMessage> {
    let state = host
        .with_host_async(move |h| h.select_profile(&id, expected.as_deref()))
        .await?;
    crate::drop_window::sync_active_profile(&app);
    emit_host_state_changed(&app, "profiles");
    Ok(state)
}

// 修改点(安全删除配置): 暴露 delete_profile IPC 命令，删除成功后同步悬浮窗活动配置并广播 profiles 状态变更。
#[tauri::command]
pub async fn delete_profile<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    id: String,
    expected: Option<String>,
) -> Result<ProfileState, LocalizedMessage> {
    let state = host
        .with_host_async(move |h| h.delete_profile(&id, expected.as_deref()))
        .await?;
    crate::drop_window::sync_active_profile(&app);
    emit_host_state_changed(&app, "profiles");
    Ok(state)
}

#[tauri::command]
pub async fn export_profile(
    host: tauri::State<'_, DesktopHost>,
    expected: Option<String>,
) -> Result<std::path::PathBuf, LocalizedMessage> {
    host.with_host_async(move |h| h.export_profile(expected.as_deref()))
        .await
}

#[tauri::command]
pub async fn copy_rule_to_profile<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    target_profile_id: String,
    rule_json: String,
) -> Result<String, LocalizedMessage> {
    let copied = host
        .with_host_async(move |h| h.copy_rule_to_profile(&target_profile_id, &rule_json))
        .await?;
    emit_host_state_changed(&app, "profiles");
    Ok(copied)
}

impl Services {
    fn start(app: &AppHandle, pipe: Pipe) -> Result<Self, Box<dyn std::error::Error>> {
        let host = Host::open(app.state::<DataPaths>().inner().clone())?;
        app.manage(host.credentials.clone());
        let host = Arc::new(Mutex::new(host));
        app.manage(DesktopHost::from_shared(&host));
        let handle = app.clone();
        let server = pipe.serve(Duration::from_secs(5), move |request| {
            handle.state::<DesktopHost>().dispatch(&handle, request)
        })?;
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let handle = app.clone();
        let worker = thread::Builder::new().name("watch".into()).spawn(move || {
            let watches = handle.state::<Watches>();
            while !done.load(Ordering::Acquire) {
                let mut notes = Notices::default();
                let mut pause_toggled = false;
                if let Ok(mut host) = host.try_lock() {
                    let prev_paused = host.paused();
                    let paused = watches.paused.load(Ordering::Acquire)
                        ^ watches.toggle.swap(false, Ordering::AcqRel);
                    host.tick(paused, &mut notes);
                    let now_paused = host.paused();
                    watches.paused.store(now_paused, Ordering::Release);
                    pause_toggled = prev_paused != now_paused;
                }
                if pause_toggled {
                    emit_host_state_changed(&handle, "watches");
                }
                notify(&handle, notes);
                thread::park_timeout(Duration::from_millis(150));
            }
        })?;
        Ok(Self {
            server,
            stop,
            worker,
        })
    }
    fn shutdown(self) -> bool {
        self.stop.store(true, Ordering::Release);
        self.worker.thread().unpark();
        let server = self.server.shutdown();
        self.worker.join().is_ok() && server.is_ok()
    }
}
fn notify(app: &AppHandle, notes: Notices) {
    if notes.reviews > 0 {
        emit_host_state_changed(app, "reviews");
    }
    // 修改点(Step 2 & Step 5): 有新历史/观测记录或自动整理完成时通知历史页实时刷新。
    if notes.applied > 0 || notes.history_changed {
        emit_host_state_changed(app, "history");
    }
    if notes.applied == 0 && notes.reviews == 0 && notes.failures == 0 && notes.detail.is_none() {
        return;
    }
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || tray::notify(&handle, notes));
}

pub fn run_with_initial_drop(
    paths: DataPaths,
    pipe: Pipe,
    mut initial_drop: Option<Vec<PathBuf>>,
) -> Result<(), Box<dyn std::error::Error>> {
    let app = crate::register(tauri::Builder::default(), paths)
        .manage(Watches::default())
        .build(tauri::generate_context!())?;
    let mut services = Some(Services::start(app.handle(), pipe)?);
    let mut tray = None;
    let mut floating_installed = false;
    let result = app.run_return(move |handle, event| match event {
        RunEvent::Ready => {
            if let Err(err) = crate::drop_window::install(handle) {
                eprintln!("{err}");
                handle.exit(1);
                return;
            }
            floating_installed = true;
            handle.manage(tray::FloatingTarget {
                visible: crate::drop_window::FloatingTarget::visible,
                toggle: crate::drop_window::FloatingTarget::toggle,
            });
            match tray::Tray::install(handle) {
                Ok(icon) => {
                    tray = Some(icon);
                    #[cfg(feature = "lifecycle-probe")]
                    crate::probe::start(handle);
                    if let Some(paths) = initial_drop.take() {
                        let app_handle = handle.clone();
                        let _ =
                            thread::Builder::new()
                                .name("send-to-init".into())
                                .spawn(move || {
                                    app_handle
                                        .state::<DesktopHost>()
                                        .drop_paths(&app_handle, paths);
                                });
                    }
                }
                Err(err) => {
                    eprintln!("{err}");
                    handle.exit(1);
                }
            }
        }
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::Destroyed,
            ..
        } if label == "settings" => {
            crate::drop_window::reload_saved_settings(handle);
            #[cfg(feature = "lifecycle-probe")]
            {
                crate::probe::record(handle, "destroyed");
                if let Some(geometry) = crate::drop_window::probe_geometry() {
                    crate::probe::record(
                        handle,
                        &format!("settings_closed floating_visible={}", geometry.visible),
                    );
                }
            }
        }
        RunEvent::WindowEvent {
            label,
            event: WindowEvent::Resized(size),
            ..
        } if label == "settings" => {
            // X uses Tauri's default destruction. Minimize must release the browser too.
            if let Some(window) = handle.get_webview_window(&label) {
                if (size.width == 0 && size.height == 0) || window.is_minimized().unwrap_or(false) {
                    if let Err(err) = window.destroy() {
                        eprintln!("{err}");
                    }
                }
            }
        }
        RunEvent::ExitRequested { code, api, .. } if keep_running(code) => api.prevent_exit(),
        RunEvent::Exit => {
            // Destroying the settings WebView is not an exit. The tray continues
            // serving watches and delegated runs until the application stops.
            handle.state::<crate::credentials::Credentials>().shutdown();
            crate::startup::cleanup_sendto_on_exit(&handle.state::<DataPaths>());
            let stopped = services.take().is_none_or(Services::shutdown);
            let removed = tray.take().is_none_or(tray::Tray::remove);
            if floating_installed {
                crate::drop_window::shutdown();
                floating_installed = false;
            }
            #[cfg(feature = "lifecycle-probe")]
            crate::probe::record(handle, &format!("shutdown {stopped} {removed}"));
            if !stopped || !removed {
                eprintln!("tray.shutdown_failed");
            }
        }
        _ => {}
    });
    if result != 0 {
        return Err(io::Error::other("tray.start_failed").into());
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_send_to_args_extracts_paths_only_when_flag_is_present() {
        let os = |items: &[&str]| items.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(parse_send_to_args(os(&["hajimi-desktop.exe"])), None);
        assert_eq!(
            parse_send_to_args(os(&["hajimi-desktop.exe", r"C:\Inbox\a.txt"])),
            None
        );
        assert_eq!(
            parse_send_to_args(os(&["hajimi-desktop.exe", "--send-to"])),
            None
        );
        assert_eq!(
            parse_send_to_args(os(&[
                "hajimi-desktop.exe",
                "--send-to",
                r"C:\Inbox\a.txt",
                "",
                r"D:\Photos\b.jpg",
            ])),
            Some(vec![
                PathBuf::from(r"C:\Inbox\a.txt"),
                PathBuf::from(r"D:\Photos\b.jpg"),
            ])
        );
    }

    #[test]
    fn single_instance_is_exclusive_until_release() -> std::io::Result<()> {
        let name = format!("s403-{}", std::process::id());
        let guard = instance(&name)?;
        assert!(guard.is_some());
        assert!(instance(&name)?.is_none());
        drop(guard);
        assert!(instance(&name)?.is_some());
        Ok(())
    }
    #[test]
    fn close_last_settings_keeps_services_but_explicit_exit_stops_them() {
        assert!(keep_running(None));
        assert!(!keep_running(Some(0)));
        assert!(!keep_running(Some(1)));
    }
    #[test]
    fn parse_window_theme_maps_known_modes_and_falls_back_to_system() {
        assert_eq!(parse_window_theme("dark"), Some(tauri::Theme::Dark));
        assert_eq!(parse_window_theme("light"), Some(tauri::Theme::Light));
        assert_eq!(parse_window_theme("system"), None);
        assert_eq!(parse_window_theme(""), None);
        assert_eq!(parse_window_theme("invalid"), None);
        assert_eq!(parse_window_theme("DARK"), None);
    }
    #[test]
    fn desktop_host_snapshots_and_switches_profiles_persisting_selection(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::paths::Mode;
        use std::fs;
        let root = std::env::current_exe()?.with_file_name(format!(
            "s410-switch-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let paths = DataPaths {
                mode: Mode::Portable,
                locales: root.join("locales"),
                history: root.join("history.sqlite"),
                profile: root.join("profile.json"),
                webview: root.join("webview"),
                root: root.clone(),
            };
            let shared = Arc::new(Mutex::new(Host::open(paths.clone())?));
            let desktop = DesktopHost::from_shared(&shared);
            assert_eq!(desktop.profile_menu_snapshot(), Some((vec![], None)));
            let first = shared
                .lock()
                .map_err(|_| io::Error::other("host lock poisoned"))?
                .save_profile(
                    r#"{"schema_version":1,"id":"docs","name":"Documents"}"#,
                    true,
                    None,
                )?;
            let first_json = serde_json::to_value(&first)?["json"]
                .as_str()
                .ok_or("first json")?
                .to_owned();
            let _ = shared
                .lock()
                .map_err(|_| io::Error::other("host lock poisoned"))?
                .save_profile(
                    r#"{"schema_version":1,"id":"photos","name":"Photos"}"#,
                    true,
                    Some(&first_json),
                )?;
            assert_eq!(
                desktop.profile_menu_snapshot(),
                Some((
                    vec![
                        ("docs".into(), "Documents".into()),
                        ("photos".into(), "Photos".into()),
                    ],
                    Some("photos".into()),
                ))
            );
            {
                let _busy = shared
                    .lock()
                    .map_err(|_| io::Error::other("host lock poisoned"))?;
                assert_eq!(desktop.profile_menu_snapshot(), None);
            }
            desktop
                .switch_profile("docs")
                .map_err(|m| io::Error::other(m.key))?;
            assert_eq!(
                desktop.profile_menu_snapshot(),
                Some((
                    vec![
                        ("docs".into(), "Documents".into()),
                        ("photos".into(), "Photos".into()),
                    ],
                    Some("docs".into()),
                ))
            );
            assert!(desktop.switch_profile("missing").is_err());
            drop(shared);
            assert_eq!(desktop.profile_menu_snapshot(), None);
            let reopened = Host::open(paths)?;
            assert_eq!(reopened.profile_menu_snapshot().1.as_deref(), Some("docs"));
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }

    #[test]
    fn ctrl_drop_watches_always_use_review_non_recursive_and_filter_invalid_paths(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::paths::Mode;
        use std::fs;
        let root = std::env::current_exe()?.with_file_name(format!(
            "s45-ctrl-drop-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let data = root.join("data");
        let inbox_a = root.join("InboxA");
        let inbox_b = root.join("InboxB");
        let plain_file = root.join("note.txt");
        fs::create_dir_all(&data)?;
        fs::create_dir_all(&inbox_a)?;
        fs::create_dir_all(&inbox_b)?;
        fs::write(&plain_file, b"file")?;

        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let paths = DataPaths {
                mode: Mode::Portable,
                locales: data.join("locales"),
                history: data.join("history.sqlite"),
                profile: data.join("profile.json"),
                webview: data.join("webview"),
                root: data.clone(),
            };
            let mut host = Host::open(paths.clone())?;
            // Without an active profile, refuses cleanly without writing watches.json.
            assert_eq!(
                host.add_ctrl_drop_watches(std::slice::from_ref(&inbox_a)),
                Err("drop.profile_unavailable")
            );
            assert!(!data.join("watches.json").exists());

            host.save_profile(
                r#"{"schema_version":1,"id":"docs","name":"Documents"}"#,
                true,
                None,
            )?;

            // Files, missing dirs, and protected data root yield Ok(0) without mutating disk.
            let ignored = host.add_ctrl_drop_watches(&[
                plain_file.clone(),
                root.join("does-not-exist"),
                data.clone(),
            ]);
            assert_eq!(ignored, Ok(0));
            assert!(!data.join("watches.json").exists());

            // Valid local dirs + duplicate entry in same batch -> adds only distinct dirs in Review + non-recursive.
            let added = host.add_ctrl_drop_watches(&[
                inbox_a.clone(),
                plain_file.clone(),
                inbox_a.clone(),
                inbox_b.clone(),
            ]);
            assert_eq!(added, Ok(2));

            // Re-dropping already watched folder adds 0.
            assert_eq!(
                host.add_ctrl_drop_watches(std::slice::from_ref(&inbox_a)),
                Ok(0)
            );

            // Verify persisted watches.json enforces Review + recursive: false.
            let persisted: serde_json::Value =
                serde_json::from_str(&fs::read_to_string(data.join("watches.json"))?)?;
            let folders = persisted["folders"].as_array().ok_or("folders array")?;
            assert_eq!(folders.len(), 2);
            for folder in folders {
                assert_eq!(folder["profile_id"], "docs");
                assert_eq!(folder["mode"], "review");
                assert_eq!(folder["recursive"], false);
            }
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }

    // 修改点(安全删除配置): 验证 Tauri IPC 命令 delete_profile 端到端删除、切换、冲突错误码与重开持久化。
    #[test]
    fn delete_profile_ipc_command_deletes_switches_and_rejects_stale_expected(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::paths::Mode;
        use serde_json::json;
        use std::fs;
        use tauri::{ipc::CallbackFn, test, webview::InvokeRequest};

        let root = std::env::current_exe()?.with_file_name(format!(
            "s5-delete-ipc-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&root)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let paths = DataPaths {
                mode: Mode::Portable,
                locales: root.join("locales"),
                history: root.join("history.sqlite"),
                profile: root.join("profile.json"),
                webview: root.join("webview"),
                root: root.clone(),
            };
            let shared = Arc::new(Mutex::new(Host::open(paths.clone())?));
            let app = crate::register(test::mock_builder(), paths.clone())
                .build(test::mock_context(test::noop_assets()))?;
            let window = WebviewWindowBuilder::new(&app, "settings", Default::default()).build()?;
            window.manage(DesktopHost::from_shared(&shared));

            let invoke =
                |cmd: &str, args: serde_json::Value| -> Result<serde_json::Value, String> {
                    let reply = test::get_ipc_response(
                        &window,
                        InvokeRequest {
                            cmd: cmd.into(),
                            callback: CallbackFn(0),
                            error: CallbackFn(1),
                            url: "http://tauri.localhost"
                                .parse()
                                .map_err(|e| format!("{e}"))?,
                            body: args.into(),
                            headers: Default::default(),
                            invoke_key: test::INVOKE_KEY.into(),
                        },
                    )
                    .map_err(|v| v.to_string())?;
                    reply.deserialize().map_err(|e| format!("{e}"))
                };

            let first = invoke(
                "save_profile",
                json!({"expected": null, "create": true, "json": r#"{"schema_version":1,"id":"alpha","name":"Alpha"}"#}),
            )?;
            let second = invoke(
                "save_profile",
                json!({"expected": first["json"], "create": true, "json": r#"{"schema_version":1,"id":"beta","name":"Beta"}"#}),
            )?;

            // 过期 expected 必须返回 rules.changed
            let stale_err = invoke(
                "delete_profile",
                json!({"id": "beta", "expected": first["json"]}),
            )
            .err()
            .ok_or("expected stale error")?;
            assert!(stale_err.contains("rules.changed"));

            // 删除当前选中的 beta，自动切回 alpha
            let after_beta = invoke(
                "delete_profile",
                json!({"id": "beta", "expected": second["json"]}),
            )?;
            assert_eq!(after_beta["profiles"], json!([["alpha", "Alpha"]]));
            assert_eq!(after_beta["json"], first["json"]);

            // 再删除最后一份 alpha，安全进入空集
            let after_alpha = invoke(
                "delete_profile",
                json!({"id": "alpha", "expected": after_beta["json"]}),
            )?;
            assert_eq!(after_alpha["profiles"], json!([]));
            assert!(after_alpha["json"].is_null());
            assert!(after_alpha["path"].is_null());

            drop(window);
            drop(app);
            drop(shared);
            let reopened = Host::open(paths)?;
            assert_eq!(reopened.profile_menu_snapshot(), (vec![], None));
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }
}

use crate::commands::{operations::*, DropExecutionResult, DropPreview};
use hajimi_core::watcher::WatchFolder;
#[tauri::command]
pub async fn get_watches(
    host: tauri::State<'_, DesktopHost>,
) -> Result<WatchState, LocalizedMessage> {
    host.with_host_async(|h| h.watches()).await
}
#[tauri::command]
pub async fn save_watches<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    expected: Vec<WatchFolder>,
    folders: Vec<WatchFolder>,
) -> Result<WatchState, LocalizedMessage> {
    let state = host
        .with_host_async(move |h| h.save_watches(expected, folders))
        .await?;
    emit_host_state_changed(&app, "watches");
    Ok(state)
}
#[tauri::command]
pub async fn read_ignore(
    host: tauri::State<'_, DesktopHost>,
    folder: WatchFolder,
) -> Result<Option<String>, LocalizedMessage> {
    host.with_host_async(move |h| h.read_ignore(&folder)).await
}
#[tauri::command]
pub async fn save_ignore<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    folder: WatchFolder,
    before: Option<String>,
    text: String,
) -> Result<WatchState, LocalizedMessage> {
    let state = host
        .with_host_async(move |h| h.save_ignore(&folder, before.as_deref(), &text))
        .await?;
    emit_host_state_changed(&app, "watches");
    Ok(state)
}
// 修改点(Step 2): 暴露「立即扫描」与「全局暂停/恢复监控」命令供监控设置页直接操作。
#[tauri::command]
pub async fn rescan_watches<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
) -> Result<WatchState, LocalizedMessage> {
    let state = host.with_host_async(Host::rescan_watches).await?;
    emit_host_state_changed(&app, "watches");
    Ok(state)
}
#[tauri::command]
pub async fn set_watches_paused<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    paused: bool,
) -> Result<WatchState, LocalizedMessage> {
    // 修改点(P1 竞态与失败回滚修复): 在持有 host 互斥锁的临界区内完成暂停切换并同步 Watches 原子标志，
    // 消除锁外与 watch 线程的竞态；切换失败时回写真实 h.paused()，防止 150ms 持续弹窗刷屏。
    let app_for_sync = app.clone();
    let state = host
        .with_host_async(move |h| {
            let result = h.set_paused(paused);
            let watches = app_for_sync.state::<Watches>();
            if result.is_ok() {
                watches.toggle.store(false, Ordering::Release);
            }
            watches.paused.store(h.paused(), Ordering::Release);
            result
        })
        .await?;
    emit_host_state_changed(&app, "watches");
    Ok(state)
}
#[tauri::command]
pub async fn get_reviews(
    host: tauri::State<'_, DesktopHost>,
    offset: u64,
) -> Result<Vec<QueueRow>, LocalizedMessage> {
    host.with_host_async(move |h| h.reviews(offset)).await
}
#[tauri::command]
pub async fn inspect_review(
    host: tauri::State<'_, DesktopHost>,
    id: i64,
) -> Result<DropPreview, LocalizedMessage> {
    host.with_host_async(move |h| h.inspect_review(id)).await
}
#[tauri::command]
pub async fn approve_review<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    id: i64,
    token: String,
    high_risk: bool,
) -> Result<DropExecutionResult, LocalizedMessage> {
    let result = host
        .with_host_async(move |h| h.approve_review(id, &token, high_risk))
        .await?;
    emit_host_state_changed(&app, "reviews");
    Ok(result)
}
#[tauri::command]
pub async fn reject_review<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    id: i64,
) -> Result<(), LocalizedMessage> {
    host.with_host_async(move |h| h.reject_review(id)).await?;
    emit_host_state_changed(&app, "reviews");
    Ok(())
}
#[tauri::command]
pub async fn review_result(
    host: tauri::State<'_, DesktopHost>,
    id: i64,
) -> Result<Decision, LocalizedMessage> {
    host.with_host_async(move |h| h.decision(id)).await
}
#[tauri::command]
pub async fn get_history(
    host: tauri::State<'_, DesktopHost>,
    filter: Filter,
) -> Result<Vec<Row>, LocalizedMessage> {
    host.with_host_async(move |h| h.history(filter)).await
}
#[tauri::command]
pub async fn undo_history<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    run: i64,
    id: Option<i64>,
) -> Result<UndoOutcome, LocalizedMessage> {
    // 修改点(A-P2-1): 撤销修改账本后统一广播 host-state-changed("history")，与其他变更命令保持一致
    let outcome = host
        .with_host_async(move |h| h.undo_history(run, id))
        .await?;
    emit_host_state_changed(&app, "history");
    Ok(outcome)
}

// 修改点(S7-01): 暴露精确去重扫描（不占 Host 互斥锁）与安全移入回收站 IPC 命令
#[tauri::command]
pub async fn scan_duplicates(
    paths: tauri::State<'_, DataPaths>,
    host: tauri::State<'_, DesktopHost>,
    roots: Vec<String>,
    recursive: bool,
    min_bytes: u64,
) -> Result<crate::commands::DedupPreview, LocalizedMessage> {
    let token = host.with_host_async(|h| Ok(h.begin_dedup_scan())).await?;
    let cancelled = token.clone();
    let protected = paths.root.clone();
    let root_paths: Vec<PathBuf> = roots
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect();
    let report = tauri::async_runtime::spawn_blocking(move || {
        crate::commands::scan_duplicates_in_roots(
            &protected, root_paths, recursive, min_bytes, &cancelled,
        )
    })
    .await
    .map_err(|_| LocalizedMessage::new("dedup.scan_failed"))??;
    host.with_host_async(move |h| h.finish_dedup_scan(token, report))
        .await
}

#[tauri::command]
pub async fn cancel_dedup_scan(
    host: tauri::State<'_, DesktopHost>,
) -> Result<(), LocalizedMessage> {
    host.with_host_async(|h| {
        h.cancel_dedup_scan();
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn trash_duplicates<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    scan_id: String,
    paths: Vec<String>,
) -> Result<crate::commands::DedupTrashSummary, LocalizedMessage> {
    let targets = paths.into_iter().map(PathBuf::from).collect();
    let summary = host
        .with_host_async(move |h| {
            h.trash_duplicates(
                &hajimi_platform::windows_fs::WindowsFs::new(),
                &scan_id,
                targets,
            )
            .map_err(hajimi_core::CoreError::from)
        })
        .await?;
    emit_host_state_changed(&app, "history");
    Ok(summary)
}

// 修改点(S7-02): 暴露轻量暂存篮查询、收集开关、增删清空与统一提交预览 IPC 命令
#[tauri::command]
pub async fn get_basket(
    host: tauri::State<'_, DesktopHost>,
) -> Result<hajimi_core::basket::BasketSnapshot, LocalizedMessage> {
    host.with_host_async(|h| Ok(h.basket_snapshot())).await
}

#[tauri::command]
pub async fn set_basket_collecting<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    collecting: bool,
) -> Result<hajimi_core::basket::BasketSnapshot, LocalizedMessage> {
    let snap = host
        .with_host_async(move |h| Ok(h.set_basket_collecting(collecting)))
        .await?;
    emit_host_state_changed(&app, "basket");
    Ok(snap)
}

#[tauri::command]
pub async fn add_basket_paths<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    paths: Vec<String>,
) -> Result<hajimi_core::basket::BasketSnapshot, LocalizedMessage> {
    // Keep the exact inputs for the same validation and skip counts as native drops.
    let paths = paths.into_iter().map(PathBuf::from).collect();
    let snap = host
        .with_host_async(move |h| Ok(h.add_basket_paths(paths)))
        .await?;
    emit_host_state_changed(&app, "basket");
    Ok(snap)
}

#[tauri::command]
pub async fn remove_basket_path<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
    path: String,
) -> Result<hajimi_core::basket::BasketSnapshot, LocalizedMessage> {
    let snap = host
        .with_host_async(move |h| Ok(h.remove_basket_path(&path)))
        .await?;
    emit_host_state_changed(&app, "basket");
    Ok(snap)
}

#[tauri::command]
pub async fn clear_basket<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
) -> Result<hajimi_core::basket::BasketSnapshot, LocalizedMessage> {
    let snap = host.with_host_async(|h| Ok(h.clear_basket())).await?;
    emit_host_state_changed(&app, "basket");
    Ok(snap)
}

#[tauri::command]
pub async fn flush_basket_to_preview<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    host: tauri::State<'_, DesktopHost>,
) -> Result<DropPreview, LocalizedMessage> {
    let preview = host
        .with_host_async(|h| {
            let mut notes = Notices::default();
            h.flush_basket_to_preview(&mut notes)
                .map_err(hajimi_core::CoreError::from)
        })
        .await?;
    emit_host_state_changed(&app, "basket");
    let _ = app.emit("drop-preview", preview.clone());
    Ok(preview)
}
