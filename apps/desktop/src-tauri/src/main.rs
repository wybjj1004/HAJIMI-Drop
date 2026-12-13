#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod i18n;
pub mod paths;

use paths::DataPaths;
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paths = match DataPaths::discover() {
        Ok(paths) => paths,
        Err(error) => {
            #[cfg(windows)]
            show_error(
                i18n::ZH.text("app.name"),
                i18n::ZH.text("app.data_unavailable"),
            );
            return Err(error.into());
        }
    };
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
