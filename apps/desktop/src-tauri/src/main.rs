#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod atomic_io;
#[cfg(windows)]
mod backup;
#[cfg(windows)]
mod commands;
#[cfg(windows)]
mod credentials;
#[cfg(windows)]
mod drop_window;
mod i18n;
#[cfg(windows)]
mod lifecycle;
pub mod paths;
#[cfg(windows)]
pub mod portable_vault;
#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod updater_cmd;

use paths::DataPaths;
#[cfg(not(windows))]
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

fn register<R: tauri::Runtime>(builder: tauri::Builder<R>, paths: DataPaths) -> tauri::Builder<R> {
    let builder = builder.manage(i18n::Language::new(&paths)).manage(paths);
    #[cfg(windows)]
    let builder = builder
        .manage(updater_cmd::UpdaterState::default())
        .invoke_handler(tauri::generate_handler![
            i18n::list_locales,
            i18n::load_locale,
            drop_window::get_floating_settings,
            drop_window::set_floating_settings,
            drop_window::preview_floating_settings,
            commands::profiles::preview_profile_import,
            lifecycle::get_watches,
            lifecycle::save_watches,
            lifecycle::read_ignore,
            lifecycle::save_ignore,
            lifecycle::rescan_watches,
            lifecycle::set_watches_paused,
            lifecycle::get_reviews,
            lifecycle::inspect_review,
            lifecycle::approve_review,
            lifecycle::reject_review,
            lifecycle::review_result,
            lifecycle::get_history,
            lifecycle::undo_history,
            // 修改点(S7-01): 注册精确去重扫描与安全移入回收站 IPC 命令
            lifecycle::scan_duplicates,
            lifecycle::cancel_dedup_scan,
            lifecycle::trash_duplicates,
            // 修改点(S7-02): 注册轻量暂存篮 IPC 命令
            lifecycle::get_basket,
            lifecycle::set_basket_collecting,
            lifecycle::add_basket_paths,
            lifecycle::remove_basket_path,
            lifecycle::clear_basket,
            lifecycle::flush_basket_to_preview,
            lifecycle::get_profiles,
            lifecycle::save_profile,
            lifecycle::select_profile,
            // 修改点(安全删除配置): 注册 delete_profile IPC 命令。
            lifecycle::delete_profile,
            lifecycle::export_profile,
            lifecycle::copy_rule_to_profile,
            lifecycle::get_pending_drop_previews,
            lifecycle::refresh_drop_preview,
            lifecycle::get_drop_execution_result,
            lifecycle::get_recent_drop_execution_results,
            lifecycle::dismiss_drop_execution_result,
            lifecycle::approve_drop_preview,
            lifecycle::reject_drop_preview,
            lifecycle::set_window_theme,
            startup::get_startup_settings,
            startup::set_autostart,
            startup::set_start_hidden,
            startup::get_integration_settings,
            startup::set_sendto_enabled,
            startup::set_sendto_cleanup_on_exit,
            startup::pick_folder,
            startup::pick_image_file,
            startup::pick_executable_file,
            backup::export_full_backup,
            backup::import_full_backup,
            credentials::get_vault_status,
            credentials::create_vault,
            credentials::unlock_vault,
            credentials::lock_vault,
            updater_cmd::has_secret_ref,
            updater_cmd::set_secret_ref,
            updater_cmd::delete_secret_ref,
            // 修改点(Phase B1): 注册手动 SFTP/FTPS 端点指纹探测 IPC 命令
            updater_cmd::probe_upload_fingerprint,
            updater_cmd::get_updater_info,
            updater_cmd::check_for_updates,
            updater_cmd::download_verified_installer,
            updater_cmd::launch_verified_installer
        ]);
    #[cfg(not(windows))]
    let builder = builder.invoke_handler(tauri::generate_handler![
        i18n::list_locales,
        i18n::load_locale,
        set_window_theme
    ]);
    builder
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
#[tauri::command]
fn set_window_theme<R: tauri::Runtime>(
    window: tauri::WebviewWindow<R>,
    theme: String,
) -> Result<(), String> {
    let parsed = match theme.as_str() {
        "dark" => Some(tauri::Theme::Dark),
        "light" => Some(tauri::Theme::Light),
        _ => None,
    };
    window.set_theme(parsed).map_err(|err| err.to_string())
}

#[cfg(not(windows))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paths = DataPaths::discover()?;
    register(tauri::Builder::default(), paths)
        .setup(|app| {
            WebviewWindowBuilder::new(app, "settings", WebviewUrl::default())
                .title(app.state::<i18n::Language>().current().title())
                .inner_size(980.0, 680.0)
                .min_inner_size(720.0, 520.0)
                .center()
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
    drop_window::enable_per_monitor_dpi()?;
    #[cfg(not(feature = "lifecycle-probe"))]
    let (name, pipe) = (
        "hajimi-drop".to_owned(),
        hajimi_ipc::windows_pipe::Pipe::default(),
    );
    #[cfg(feature = "lifecycle-probe")]
    let (name, pipe) = probe::endpoint()?;
    let send_to = lifecycle::parse_send_to_args(std::env::args_os());
    let Some(_guard) = lifecycle::instance(&name)? else {
        if let Some(paths) = send_to {
            lifecycle::forward_send_to_paths(&pipe, &paths);
        }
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
    lifecycle::run_with_initial_drop(paths, pipe, send_to).inspect_err(|_| {
        #[cfg(not(feature = "lifecycle-probe"))]
        show_error(locale.text("app.name"), locale.text("tray.start_failed"));
    })
}
