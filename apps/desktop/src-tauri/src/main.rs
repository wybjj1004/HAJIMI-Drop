#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod commands;
mod i18n;
#[cfg(windows)]
mod lifecycle;
pub mod paths;
#[cfg(windows)]
mod tray;

use paths::DataPaths;
#[cfg(not(windows))]
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

fn register<R: tauri::Runtime>(builder: tauri::Builder<R>, paths: DataPaths) -> tauri::Builder<R> {
    builder
        .manage(i18n::Language::new(&paths))
        .manage(paths)
        .invoke_handler(tauri::generate_handler![
            i18n::list_locales,
            i18n::load_locale
        ])
}

#[cfg(windows)]
#[cfg(not(feature = "lifecycle-probe"))]
#[allow(unsafe_code)]
fn show_error(title: &str, message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    let (title, message) = (wide(title), wide(message));
    // SAFETY: both NUL-terminated buffers live until the synchronous dialog closes.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            message.as_ptr(),
            title.as_ptr(),
            MB_ICONERROR,
        )
    };
}

#[cfg(not(windows))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paths = DataPaths::discover()?;
    register(tauri::Builder::default(), paths)
        .setup(|app| {
            WebviewWindowBuilder::new(app, "settings", WebviewUrl::default())
                .title(app.state::<i18n::Language>().current().title())
                .data_directory(app.state::<DataPaths>().webview.clone())
                .disable_drag_drop_handler()
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())?;
    Ok(())
}

#[cfg(all(windows, feature = "lifecycle-probe"))]
mod probe;

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(not(feature = "lifecycle-probe"))]
    let (name, pipe) = (
        "hajimi-drop".to_owned(),
        hajimi_ipc::windows_pipe::Pipe::default(),
    );
    #[cfg(feature = "lifecycle-probe")]
    let (name, pipe) = probe::endpoint()?;
    let Some(_guard) = lifecycle::instance(&name)? else {
        return Ok(());
    };
    let paths = DataPaths::discover().inspect_err(|_| {
        #[cfg(not(feature = "lifecycle-probe"))]
        show_error(
            i18n::ZH.text("app.name"),
            i18n::ZH.text("app.data_unavailable"),
        );
    })?;
    #[cfg(not(feature = "lifecycle-probe"))]
    let locale = i18n::Language::new(&paths).current();
    lifecycle::run(paths, pipe).inspect_err(|_| {
        #[cfg(not(feature = "lifecycle-probe"))]
        show_error(locale.text("app.name"), locale.text("tray.start_failed"));
    })
}
