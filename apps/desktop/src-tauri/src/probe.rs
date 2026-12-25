//! Opt-in Release harness only. Fixed lifecycle operations, no code or file execution API.
use crate::{lifecycle, paths::DataPaths};
use hajimi_ipc::windows_pipe::Pipe;
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};

pub fn endpoint() -> Result<(String, Pipe), Box<dyn std::error::Error>> {
    let dir = env::current_exe()?.parent().ok_or("exe")?.to_owned();
    let name = dir.file_name().and_then(|s| s.to_str()).ok_or("dir")?;
    if !(name.starts_with("s403-") || name.starts_with("s404-"))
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
    static LOG: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    let file = app.state::<DataPaths>().root.join("events.txt");
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = file.write_all(format!("{text}\n").as_bytes());
    }
}
fn wait_limit(exe_dir: &Path) -> Duration {
    let name = exe_dir.file_name().and_then(|s| s.to_str());
    if name.is_some_and(|s| s.starts_with("s404-ui05-")) {
        Duration::from_secs(1800)
    } else {
        Duration::from_secs(300)
    }
}

pub fn start(app: &AppHandle) {
    let handle = app.clone();
    let root = app.state::<DataPaths>().root.clone();
    let dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from))
        .unwrap_or_default();
    let timeout = wait_limit(&dir);
    let s404 = dir
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.starts_with("s404-"));
    if s404 {
        if let Err(error) = crate::drop_window::FloatingTarget::toggle() {
            record(app, &format!("error cannot hide initial target: {error}"));
            app.exit(1);
            return;
        }
        record(app, "floating_initially_hidden");
    }
    record(app, "ready");
    thread::spawn(move || {
        let start = Instant::now();
        let commands: &[&str] = if dir
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with("s403-basket-"))
        {
            &[
                "open",
                "route_first",
                "route_pair",
                "route_pair",
                "route_normal",
                "quit",
            ]
        } else if s404 {
            &[
                "floating_show",
                "floating_move",
                "floating_hide",
                "floating_destroy",
                "floating_rebuild",
                "route_auto",
                "route_preview",
                "route_risk",
                "open",
                "close",
                "open",
                "minimize",
                "quit",
            ]
        } else {
            &["open", "close", "open", "minimize", "quit"]
        };
        for (i, command) in commands.iter().copied().enumerate() {
            while !root.join(format!("step-{i}")).exists() {
                if start.elapsed() >= timeout {
                    handle.exit(1);
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
            let app = handle.clone();
            if command.starts_with("route_") {
                if command == "route_preview" {
                    let mut settings =
                        crate::drop_window::load_settings(&root.join("floating.json"))
                            .unwrap_or_default();
                    settings.always_preview = true;
                    if crate::drop_window::save_settings(&root.join("floating.json"), &settings)
                        .is_err()
                    {
                        record(&app, "error cannot set isolated preview fixture");
                        app.exit(1);
                        return;
                    }
                }
                let paths = match command {
                    "route_first" => vec![dir.join("a/item.txt")],
                    "route_pair" => vec![dir.join("a/item.txt"), dir.join("b/item.txt")],
                    "route_normal" => vec![dir.join("b/normal.txt")],
                    "route_auto" => vec![dir.join("inbox/auto.txt"), dir.join("inbox/folder")],
                    "route_preview" => vec![dir.join("inbox/review.txt")],
                    "route_risk" => {
                        let mut settings =
                            crate::drop_window::load_settings(&root.join("floating.json"))
                                .unwrap_or_default();
                        settings.always_preview = false;
                        if crate::drop_window::save_settings(&root.join("floating.json"), &settings)
                            .is_err()
                        {
                            record(&app, "error cannot set isolated risk fixture");
                            app.exit(1);
                            return;
                        }
                        vec![dir.join("inbox/risk.pdf.exe")]
                    }
                    _ => unreachable!(),
                };
                if crate::drop_window::probe_drop(&app, &paths).is_err() {
                    record(&app, &format!("error native drop ingress {command}"));
                    app.exit(1);
                    return;
                }
                if !s404 {
                    record(&app, &format!("{command} submitted paths={}", paths.len()));
                    continue;
                }
                record(
                    &app,
                    &format!(
                        "{command} submitted paths={} preview={}",
                        paths.len(),
                        command != "route_auto"
                    ),
                );
                continue;
            }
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
fn check_floating_saves(app: &AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    use crate::drop_window::{
        get_floating_settings, probe_body, probe_geometry, set_floating_settings, FloatingTarget,
    };
    let before = probe_geometry().ok_or("missing hidden window")?;
    let original = get_floating_settings(app.state())?;
    if before.visible || original.position != Some((before.x, before.y)) {
        return Err("expected a hidden target at its persisted position".into());
    }
    for (visible, opacity) in [(false, 54), (true, original.opacity)] {
        let mut settings = original.clone();
        settings.position = None; // Same input as the settings form.
        settings.opacity = opacity;
        set_floating_settings(app.clone(), settings.clone(), app.state())?;
        settings.position = original.position;
        if get_floating_settings(app.state())? != settings {
            return Err("floating settings did not persist".into());
        }
        probe_body(app, opacity)?;
        let saved = probe_geometry().ok_or("window lost during save")?;
        if saved.hwnd != before.hwnd
            || saved.visible != visible
            || (saved.x, saved.y) != (before.x, before.y)
        {
            return Err("save changed placement or visibility".into());
        }
        record(
            app,
            &format!(
                "floating_saved visible={visible} x={} y={} opacity={opacity}",
                saved.x, saved.y
            ),
        );
        FloatingTarget::toggle()?;
        let toggled = probe_geometry().ok_or("window lost after toggle")?;
        if toggled.visible == visible || (toggled.x, toggled.y) != (before.x, before.y) {
            return Err("toggle failed to preserve placement".into());
        }
    }
    Ok(())
}

fn step(app: &AppHandle, command: &str) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        "floating_show" | "floating_hide" => {
            crate::drop_window::FloatingTarget::toggle()?;
            // Only the automated fixture opts in. Manual UI runs keep their own settings.
            if command == "floating_hide"
                && app
                    .state::<DataPaths>()
                    .root
                    .join("check-floating-saves")
                    .is_file()
            {
                check_floating_saves(app)?;
            }
            let geometry = crate::drop_window::probe_geometry()
                .ok_or_else(|| io::Error::other("floating window missing"))?;
            record(app, &format!("{command} hwnd={} dpi={} width={} height={} x={} y={} visible={} gdi={} user={}", geometry.hwnd, geometry.dpi, geometry.width, geometry.height, geometry.x, geometry.y, geometry.visible, geometry.gdi, geometry.user));
            return Ok(());
        }
        "floating_destroy" => {
            crate::drop_window::shutdown();
            return Ok(());
        }
        "floating_rebuild" => {
            crate::drop_window::install(app)?;
            let geometry = crate::drop_window::probe_geometry()
                .ok_or_else(|| io::Error::other("floating rebuild missing"))?;
            record(app, &format!("floating_rebuilt hwnd={} dpi={} width={} height={} x={} y={} visible={} gdi={} user={}", geometry.hwnd, geometry.dpi, geometry.width, geometry.height, geometry.x, geometry.y, geometry.visible, geometry.gdi, geometry.user));
            return Ok(());
        }
        "floating_move" => {
            let (x, y) = crate::drop_window::probe_move_position(321, 246)?;
            record(app, &format!("floating_moved x={x} y={y}"));
            return Ok(());
        }
        "open" => lifecycle::open_settings(app)?,
        _ => {}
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

#[test]
fn wait_limit_only_extends_for_the_manual_probe_directory() {
    for (dir, seconds) in [
        ("target/s404-ui05-a", 1800),
        ("target/s404-ui05-a/s404-other", 300),
        ("target/s404-ui05", 300),
        ("target/s404-auto", 300),
        ("target/s403-ui05-a", 300),
        ("", 300),
    ] {
        assert_eq!(wait_limit(Path::new(dir)).as_secs(), seconds, "{dir}");
    }
}
