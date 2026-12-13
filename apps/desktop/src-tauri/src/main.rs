#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod paths;

use paths::DataPaths;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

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
    let locale: serde_json::Value =
        serde_json::from_str(include_str!("../../../../locales/zh-CN.json"))?;
    let text = |key: &str| {
        locale["app"][key]
            .as_str()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidData))
    };
    let title = text("name")?.to_owned();
    let paths = match DataPaths::discover() {
        Ok(paths) => paths,
        Err(error) => {
            #[cfg(windows)]
            show_error(&title, text("data_unavailable")?);
            return Err(error.into());
        }
    };
    tauri::Builder::default()
        .manage(paths)
        .setup(move |app| {
            WebviewWindowBuilder::new(app, "settings", WebviewUrl::default())
                .title(title)
                .data_directory(app.state::<DataPaths>().webview.clone())
                .disable_drag_drop_handler()
                .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())?;
    Ok(())
}
