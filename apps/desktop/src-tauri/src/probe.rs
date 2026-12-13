//! Opt-in Release harness only. Fixed lifecycle operations, no code or file execution API.
use crate::{lifecycle, paths::DataPaths};
use hajimi_ipc::windows_pipe::Pipe;
use std::{
    env, fs,
    io::{self, Write},
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};

pub fn endpoint() -> Result<(String, Pipe), Box<dyn std::error::Error>> {
    let dir = env::current_exe()?.parent().ok_or("exe")?.to_owned();
    let name = dir.file_name().and_then(|s| s.to_str()).ok_or("dir")?;
    if !name.starts_with("s403-")
        || !dir.join("portable.flag").is_file()
        || dir
            .parent()
            .and_then(|p| p.file_name())
            .is_none_or(|s| s != "target")
    {
        return Err("isolated probe required".into());
    }
    Ok((name.into(), Pipe::named(name)?))
}
pub fn record(app: &AppHandle, text: &str) {
    let file = app.state::<DataPaths>().root.join("events.txt");
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = writeln!(file, "{text}");
    }
}
pub fn start(app: &AppHandle) {
    let handle = app.clone();
    let root = app.state::<DataPaths>().root.clone();
    record(app, "ready");
    thread::spawn(move || {
        let start = Instant::now();
        for (i, command) in ["open", "close", "open", "minimize", "quit"]
            .into_iter()
            .enumerate()
        {
            while !root.join(format!("step-{i}")).exists() {
                if root.join("step-4").exists() || start.elapsed() > Duration::from_secs(300) {
                    handle.exit(1);
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
            let app = handle.clone();
            if handle
                .run_on_main_thread(move || {
                    if command == "quit" {
                        app.exit(0);
                        return;
                    }
                    if let Err(e) = step(&app, command) {
                        record(&app, &format!("error {e}"));
                        app.exit(1);
                    }
                })
                .is_err()
            {
                return;
            }
        }
    });
}
fn step(app: &AppHandle, command: &str) -> Result<(), Box<dyn std::error::Error>> {
    if command == "open" {
        lifecycle::open_settings(app)?;
    }
    let window = app
        .get_webview_window("settings")
        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
    let hwnd = window.hwnd()?.0 as usize;
    match command {
        "close" => window.close()?,
        "minimize" => window.minimize()?,
        _ => {}
    }
    record(app, &format!("{command} {hwnd}"));
    Ok(())
}
