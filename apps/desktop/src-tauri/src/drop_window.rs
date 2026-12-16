//! Thin Win32 target window. The window procedure only collects native paths and
//! posts them to the host worker; planning and filesystem work stay outside Win32.
#![allow(unsafe_code)]
use crate::{lifecycle::DesktopHost, paths::DataPaths};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        atomic::Ordering,
        mpsc::{self, Sender},
        Mutex,
    },
    thread,
};
use tauri::{AppHandle, Manager};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{
            GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
        },
        Graphics::Gdi::*,
        Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::{
                GetAwarenessFromDpiAwarenessContext, GetDpiForWindow, GetThreadDpiAwarenessContext,
                SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                DPI_AWARENESS_PER_MONITOR_AWARE,
            },
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
};

const LOGICAL_SIZE: i32 = 112;
const HOVER_TIMER_ID: usize = 1;
const HOVER_POLL_MS: u32 = 120;
static SETTINGS_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FloatingStyle {
    #[default]
    Glass,
    FluentDark,
    FluentLight,
    Classic,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FloatingSettings {
    pub image: Option<PathBuf>,
    pub opacity: u8,
    pub always_preview: bool,
    pub position: Option<(i32, i32)>,
    pub style: FloatingStyle,
}
impl Default for FloatingSettings {
    fn default() -> Self {
        Self {
            image: None,
            opacity: 88,
            always_preview: false,
            position: None,
            style: FloatingStyle::default(),
        }
    }
}
impl FloatingSettings {
    fn clamp(&mut self) {
        self.opacity = self.opacity.clamp(20, 100);
    }
}

pub fn load_settings(path: &Path) -> io::Result<FloatingSettings> {
    match fs::read(path) {
        Ok(bytes) => {
            let mut settings: FloatingSettings = serde_json::from_slice(&bytes)
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
            settings.clamp();
            Ok(settings)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(FloatingSettings::default()),
        Err(err) => Err(err),
    }
}

#[cfg(any(test, feature = "lifecycle-probe"))]
pub fn save_settings(path: &Path, settings: &FloatingSettings) -> io::Result<()> {
    let _guard = SETTINGS_LOCK
        .lock()
        .map_err(|_| io::Error::other("floating settings lock poisoned"))?;
    save_settings_unlocked(path, settings)
}

fn update_settings(path: &Path, update: impl FnOnce(&mut FloatingSettings)) -> io::Result<()> {
    let _guard = SETTINGS_LOCK
        .lock()
        .map_err(|_| io::Error::other("floating settings lock poisoned"))?;
    let mut settings = load_settings(path)?;
    update(&mut settings);
    save_settings_unlocked(path, &settings)
}

fn save_settings_unlocked(path: &Path, settings: &FloatingSettings) -> io::Result<()> {
    let mut value = settings.clone();
    value.clamp();
    let bytes = serde_json::to_vec(&value).map_err(io::Error::other)?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(err) = result {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    let temp_wide: Vec<_> = temp.as_os_str().encode_wide().chain([0]).collect();
    let path_wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    if unsafe {
        MoveFileExW(
            temp_wide.as_ptr(),
            path_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    } == 0
    {
        let error = io::Error::last_os_error();
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

pub fn physical_size(logical: i32, dpi: u32) -> i32 {
    ((logical as i64 * dpi as i64 + 48) / 96).clamp(1, i32::MAX as i64) as i32
}

pub fn enable_per_monitor_dpi() -> io::Result<()> {
    unsafe {
        if GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext())
            != DPI_AWARENESS_PER_MONITOR_AWARE
            && SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) == 0
            && GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext())
                != DPI_AWARENESS_PER_MONITOR_AWARE
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

thread_local! {
    static WINDOW: RefCell<Option<Target>> = const { RefCell::new(None) };
    static DROPS: RefCell<Option<Sender<WorkerMessage>>> = const { RefCell::new(None) };
}
enum WorkerMessage {
    Drop(Vec<PathBuf>),
    SavePosition((i32, i32)),
    SwitchProfile(String),
}
struct Target {
    hwnd: HWND,
    app: AppHandle,
    settings: FloatingSettings,
    bitmap: Option<HBITMAP>,
    hovered: bool,
    drop_worker: Option<thread::JoinHandle<()>>,
}
pub struct FloatingTarget;
impl FloatingTarget {
    pub fn visible() -> bool {
        WINDOW.with_borrow(|w| {
            w.as_ref()
                .is_some_and(|t| unsafe { IsWindowVisible(t.hwnd) != 0 })
        })
    }
    pub fn toggle() -> io::Result<()> {
        let (hwnd, visible) = WINDOW.with_borrow_mut(|w| {
            let target = w
                .as_mut()
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
            let visible = unsafe { IsWindowVisible(target.hwnd) != 0 };
            if visible {
                target.hovered = false;
            }
            Ok::<_, io::Error>((target.hwnd, visible))
        })?;
        // Release WINDOW borrow before ShowWindow because WM_SHOWWINDOW runs synchronously.
        unsafe {
            if visible {
                KillTimer(hwnd, HOVER_TIMER_ID);
            }
            ShowWindow(hwnd, if visible { SW_HIDE } else { SW_SHOWNOACTIVATE });
        }
        Ok(())
    }
}

fn notify_main_thread(app: &AppHandle, notes: crate::commands::Notices) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || crate::tray::notify(&handle, notes));
}

#[tauri::command]
pub fn get_floating_settings(
    paths: tauri::State<'_, DataPaths>,
) -> Result<FloatingSettings, String> {
    load_settings(&paths.root.join("floating.json")).map_err(|_| "settings.unavailable".into())
}

#[tauri::command]
pub fn set_floating_settings(
    app: tauri::AppHandle<impl tauri::Runtime>,
    settings: FloatingSettings,
    paths: tauri::State<'_, DataPaths>,
) -> Result<(), String> {
    if settings.image.as_ref().is_some_and(|path| !valid_bmp(path)) {
        return Err("drop.image_unavailable".into());
    }
    let settings_file = paths.root.join("floating.json");
    let mut value = settings;
    value.clamp();
    update_settings(&settings_file, |current| {
        value.position = current.position;
        *current = value.clone();
    })
    .map_err(|_| "settings.save_failed".to_owned())?;
    app.run_on_main_thread(move || {
        // The live HWND owns placement and visibility. Its last move may still be queued.
        let opacity = value.opacity;
        let hwnd = WINDOW.with_borrow_mut(|slot| {
            let target = slot.as_mut()?;
            if let Some(bitmap) = target.bitmap.take() {
                // SAFETY: paint on this same thread deselects the bitmap before returning.
                unsafe { DeleteObject(bitmap) };
            }
            target.bitmap = value.image.as_deref().and_then(load_bitmap);
            value.position = target.settings.position;
            target.settings = value;
            Some(target.hwnd)
        });
        if let Some(hwnd) = hwnd {
            unsafe {
                set_opacity(hwnd, opacity);
                InvalidateRect(hwnd, null(), 0);
            }
        }
    })
    .map_err(|_| "settings.save_failed".to_owned())?;
    Ok(())
}

fn load_bitmap(path: &Path) -> Option<HBITMAP> {
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // LoadImage asks Windows to parse the actual bitmap instead of trusting the suffix.
    let bitmap = unsafe {
        LoadImageW(
            null_mut(),
            wide.as_ptr(),
            IMAGE_BITMAP,
            0,
            0,
            LR_LOADFROMFILE | LR_CREATEDIBSECTION,
        ) as HBITMAP
    };
    (!bitmap.is_null()).then_some(bitmap)
}

fn valid_bmp(path: &Path) -> bool {
    if !path.is_file()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("bmp"))
    {
        return false;
    }
    let Some(bitmap) = load_bitmap(path) else {
        return false;
    };
    let mut info = BITMAP::default();
    let valid = unsafe {
        GetObjectW(
            bitmap,
            std::mem::size_of::<BITMAP>() as i32,
            &mut info as *mut _ as *mut _,
        ) > 0
            && info.bmWidth > 0
            && info.bmHeight > 0
    };
    unsafe { DeleteObject(bitmap) };
    valid
}

pub fn install(app: &AppHandle) -> io::Result<()> {
    let paths = app.state::<DataPaths>();
    let settings_file = paths.root.join("floating.json");
    let settings = load_settings(&settings_file)?;
    let (tx, rx) = mpsc::channel::<WorkerMessage>();
    DROPS.with(|slot| *slot.borrow_mut() = Some(tx));
    let handle = app.clone();
    let settings_file_for_worker = settings_file.clone();
    let worker = match thread::Builder::new()
        .name("drop-router".into())
        .spawn(move || {
            while let Ok(message) = rx.recv() {
                match message {
                    WorkerMessage::Drop(paths) => {
                        let host = handle.state::<DesktopHost>();
                        host.drop_paths(&handle, paths);
                    }
                    WorkerMessage::SavePosition(position) => {
                        if update_settings(&settings_file_for_worker, |settings| {
                            settings.position = Some(position);
                        })
                        .is_err()
                        {
                            notify_main_thread(
                                &handle,
                                crate::commands::Notices {
                                    failures: 1,
                                    detail: Some("settings.save_failed"),
                                    ..Default::default()
                                },
                            );
                        }
                    }
                    WorkerMessage::SwitchProfile(profile_id) => {
                        let host = handle.state::<DesktopHost>();
                        if host.switch_profile(&profile_id).is_err() {
                            notify_main_thread(
                                &handle,
                                crate::commands::Notices {
                                    failures: 1,
                                    detail: Some("floating.switch_failed"),
                                    ..Default::default()
                                },
                            );
                        }
                    }
                }
            }
        }) {
        Ok(worker) => worker,
        Err(error) => {
            DROPS.with_borrow_mut(|sender| {
                sender.take();
            });
            return Err(error);
        }
    };
    unsafe {
        let module = GetModuleHandleW(null());
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: null_mut(),
            lpszClassName: w!("HAJIMI.Drop.Floating"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            DROPS.with_borrow_mut(|sender| {
                sender.take();
            });
            let _ = worker.join();
            return Err(io::Error::last_os_error());
        }
        WINDOW.with(|slot| {
            *slot.borrow_mut() = Some(Target {
                hwnd: null_mut(),
                app: app.clone(),
                settings,
                bitmap: None,
                hovered: false,
                drop_worker: Some(worker),
            })
        });
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class.lpszClassName,
            w!("HAJIMI-Drop"),
            WS_POPUP,
            0,
            0,
            LOGICAL_SIZE,
            LOGICAL_SIZE,
            null_mut(),
            null_mut(),
            module,
            null(),
        );
        if hwnd.is_null() {
            shutdown();
            return Err(io::Error::last_os_error());
        }
        WINDOW.with_borrow_mut(|slot| {
            if let Some(target) = slot {
                target.hwnd = hwnd;
                target.bitmap = target.settings.image.as_deref().and_then(load_bitmap);
            }
        });
        DragAcceptFiles(hwnd, 1);
        let opacity = WINDOW.with_borrow(|w| w.as_ref().map_or(88, |t| t.settings.opacity));
        let dpi = GetDpiForWindow(hwnd).max(96);
        let size = physical_size(LOGICAL_SIZE, dpi);
        let position = WINDOW.with_borrow(|w| w.as_ref().and_then(|t| t.settings.position));
        let (x, y) = position.unwrap_or_else(|| {
            (
                GetSystemMetrics(SM_CXSCREEN) - size - 32,
                GetSystemMetrics(SM_CYSCREEN) - size - 64,
            )
        });
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            size,
            size,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
        if !set_opacity(hwnd, opacity) || !set_body_region(hwnd, GetDpiForWindow(hwnd)) {
            shutdown();
            return Err(io::Error::other(
                "floating window shape or opacity unavailable",
            ));
        }
        if crate::startup::initial_floating_visible(&paths.root.join(crate::startup::STARTUP_FILE))
        {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            UpdateWindow(hwnd);
        }
        Ok(())
    }
}

pub fn shutdown() {
    let target = WINDOW.with_borrow_mut(Option::take);
    let sender = DROPS.with_borrow_mut(Option::take);
    drop(sender);
    if let Some(mut target) = target {
        if !target.hwnd.is_null() {
            unsafe {
                DragAcceptFiles(target.hwnd, 0);
                DestroyWindow(target.hwnd);
            }
        }
        if let Some(worker) = target.drop_worker.take() {
            let _ = worker.join();
        }
        if let Some(bitmap) = target.bitmap.take() {
            // SAFETY: the target owns this bitmap and the window/DC have been destroyed.
            unsafe { DeleteObject(bitmap) };
        }
        #[cfg(feature = "lifecycle-probe")]
        {
            let process = unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() };
            let (gdi, user) = unsafe {
                (
                    windows_sys::Win32::System::Threading::GetGuiResources(
                        process,
                        windows_sys::Win32::System::Threading::GR_GDIOBJECTS,
                    ),
                    windows_sys::Win32::System::Threading::GetGuiResources(
                        process,
                        windows_sys::Win32::System::Threading::GR_USEROBJECTS,
                    ),
                )
            };
            crate::probe::record(
                &target.app,
                &format!("floating_destroyed gdi={gdi} user={user}"),
            );
        }
    }
}

#[cfg(feature = "lifecycle-probe")]
pub struct ProbeGeometry {
    pub hwnd: usize,
    pub dpi: u32,
    pub width: i32,
    pub height: i32,
    pub x: i32,
    pub y: i32,
    pub visible: bool,
    pub gdi: u32,
    pub user: u32,
}

#[cfg(feature = "lifecycle-probe")]
pub fn probe_geometry() -> Option<ProbeGeometry> {
    WINDOW.with_borrow(|slot| {
        slot.as_ref().map(|target| unsafe {
            let mut rect = RECT::default();
            GetWindowRect(target.hwnd, &mut rect);
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            ProbeGeometry {
                hwnd: target.hwnd as usize,
                dpi: GetDpiForWindow(target.hwnd),
                width: rect.right - rect.left,
                height: rect.bottom - rect.top,
                x: rect.left,
                y: rect.top,
                visible: IsWindowVisible(target.hwnd) != 0,
                gdi: windows_sys::Win32::System::Threading::GetGuiResources(
                    process,
                    windows_sys::Win32::System::Threading::GR_GDIOBJECTS,
                ),
                user: windows_sys::Win32::System::Threading::GetGuiResources(
                    process,
                    windows_sys::Win32::System::Threading::GR_USEROBJECTS,
                ),
            }
        })
    })
}

// Only sample the target's own redirected paint DC during the explicit probe repaint.
#[cfg(feature = "lifecycle-probe")]
thread_local! {
    static PAINT_SAMPLE: std::cell::Cell<Option<(u32, u32)>> = const { std::cell::Cell::new(None) };
}

#[cfg(feature = "lifecycle-probe")]
pub fn probe_body(app: &AppHandle, opacity: u8) -> io::Result<()> {
    let target = probe_geometry().ok_or_else(|| io::Error::other("missing target"))?;
    let hwnd = target.hwnd as HWND;
    let mid = target.width / 2;
    let inset = physical_size(8, target.dpi);
    // SAFETY: on the owner thread, inspect only this probe's HWND and our own region copy.
    unsafe {
        let (mut alpha, mut flags) = (0, 0);
        if GetLayeredWindowAttributes(hwnd, null_mut(), &mut alpha, &mut flags) == 0
            || flags != LWA_ALPHA
            || alpha != (255 * u16::from(opacity) / 100) as u8
            || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_ACCEPTFILES == 0
        {
            return Err(io::Error::other("unexpected opacity or file acceptance"));
        }
        let region = CreateRectRgn(0, 0, 0, 0);
        if region.is_null() {
            return Err(io::Error::other("cannot allocate probe region"));
        }
        let shape_ok = GetWindowRgn(hwnd, region) != 0
            && PtInRegion(region, mid, mid) != 0
            && PtInRegion(region, mid, mid / 2) != 0
            && PtInRegion(region, inset, inset) == 0
            && PtInRegion(region, mid, inset - 1) == 0;
        DeleteObject(region);
        if !shape_ok {
            return Err(io::Error::other("unexpected floating window region"));
        }
        if target.visible {
            PAINT_SAMPLE.set(Some((CLR_INVALID, CLR_INVALID)));
            InvalidateRect(hwnd, null(), 0);
            UpdateWindow(hwnd);
            let (center, beside) = PAINT_SAMPLE
                .take()
                .ok_or_else(|| io::Error::other("missing paint sample"))?;
            let (style, hovered, has_bitmap) = WINDOW.with_borrow(|slot| {
                slot.as_ref()
                    .map_or((FloatingStyle::default(), false, false), |t| {
                        (t.settings.style, t.hovered, t.bitmap.is_some())
                    })
            });
            let rect = body_rect(target.dpi.max(96));
            let expected_beside = sample_pixel(
                style,
                hovered,
                rect.right - rect.left,
                rect.bottom - rect.top,
                physical_size(28, target.dpi.max(96)) as f32 * 0.5,
                mid - rect.left,
                mid / 2 - rect.top,
            )
            .to_colorref();
            let invalid = |pixel: u32| [CLR_INVALID, 0xff00ff, 0].contains(&pixel);
            if invalid(center) || invalid(beside) || (!has_bitmap && beside != expected_beside) {
                return Err(io::Error::other(format!(
                    "unexpected target paint: {center:x}, {beside:x}"
                )));
            }
            crate::probe::record(
                app,
                &format!("floating_paint center={center:06x} beside={beside:06x} alpha={alpha}"),
            );
        }
    }
    Ok(())
}

#[cfg(feature = "lifecycle-probe")]
pub fn probe_move_position(x: i32, y: i32) -> io::Result<(i32, i32)> {
    let hwnd = WINDOW.with_borrow(|slot| slot.as_ref().map(|target| target.hwnd));
    let hwnd = hwnd.ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
    unsafe {
        if SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        // This is the native completion notification generated by an interactive move.
        SendMessageW(hwnd, WM_EXITSIZEMOVE, 0, 0);
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((rect.left, rect.top))
    }
}

/// Feed the real HWND's WM_DROPFILES receiver with a private HDROP fixture. This exercises the
/// shell-message decoder and asynchronous routing path, but is not evidence of Explorer input.
#[cfg(feature = "lifecycle-probe")]
pub fn probe_drop(app: &AppHandle, paths: &[PathBuf]) -> io::Result<()> {
    let paths = paths.to_owned();
    let (done, result) = mpsc::sync_channel(1);
    app.run_on_main_thread(move || {
        let _ = done.send(probe_drop_on_window_thread(&paths));
    })
    .map_err(|_| io::Error::other("window thread unavailable"))?;
    match result.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(result) => result,
        Err(_) => Err(io::Error::from(io::ErrorKind::TimedOut)),
    }
}

#[cfg(feature = "lifecycle-probe")]
fn probe_drop_on_window_thread(paths: &[PathBuf]) -> io::Result<()> {
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
        UI::WindowsAndMessaging::{SendMessageW, WM_DROPFILES},
    };
    let hwnd = WINDOW.with_borrow(|slot| slot.as_ref().map(|target| target.hwnd));
    let hwnd = hwnd.ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
    let mut encoded = Vec::new();
    for path in paths {
        encoded.extend(path.as_os_str().encode_wide());
        encoded.push(0);
    }
    encoded.push(0);
    let header_size = std::mem::size_of::<DROPFILES>();
    let bytes = header_size + encoded.len() * std::mem::size_of::<u16>();
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if memory.is_null() {
            return Err(io::Error::last_os_error());
        }
        let buffer = GlobalLock(memory).cast::<u8>();
        if buffer.is_null() {
            GlobalFree(memory);
            return Err(io::Error::last_os_error());
        }
        let header = DROPFILES {
            pFiles: header_size as u32,
            pt: POINT { x: 0, y: 0 },
            fNC: 0,
            fWide: 1,
        };
        std::ptr::copy_nonoverlapping(
            (&header as *const DROPFILES).cast::<u8>(),
            buffer,
            header_size,
        );
        std::ptr::copy_nonoverlapping(
            encoded.as_ptr().cast::<u8>(),
            buffer.add(header_size),
            bytes - header_size,
        );
        GlobalUnlock(memory);
        // The actual window procedure owns this handle from WM_DROPFILES through DragFinish.
        SendMessageW(hwnd, WM_DROPFILES, memory as WPARAM, 0);
    }
    Ok(())
}

// The region clips both paint and input. Alpha controls the entire body, including any
// magenta pixels a user chose for their BMP. No pixel in the body is a transparency key.
unsafe fn set_opacity(hwnd: HWND, opacity: u8) -> bool {
    SetLayeredWindowAttributes(hwnd, 0, (255 * u16::from(opacity) / 100) as u8, LWA_ALPHA) != 0
}

fn body_rect(dpi: u32) -> RECT {
    let inset = physical_size(8, dpi);
    let end = physical_size(LOGICAL_SIZE, dpi) - inset;
    RECT {
        left: inset,
        top: inset,
        right: end,
        bottom: end,
    }
}

unsafe fn rounded_region(dpi: u32) -> HRGN {
    let rect = body_rect(dpi);
    let diameter = physical_size(28, dpi);
    CreateRoundRectRgn(
        rect.left,
        rect.top,
        rect.right,
        rect.bottom,
        diameter,
        diameter,
    )
}

unsafe fn set_body_region(hwnd: HWND, dpi: u32) -> bool {
    let region = rounded_region(dpi.max(96));
    if region.is_null() {
        return false;
    }
    // SetWindowRgn transfers ownership to USER32 only on success.
    if SetWindowRgn(hwnd, region, 1) == 0 {
        DeleteObject(region);
        return false;
    }
    true
}

unsafe fn draw_bitmap(dc: HDC, rect: &RECT, bitmap: HBITMAP) -> bool {
    let memory = CreateCompatibleDC(dc);
    if memory.is_null() {
        return false;
    }
    let old = SelectObject(memory, bitmap);
    let mut info = BITMAP::default();
    let drawn = !old.is_null()
        && GetObjectW(
            bitmap,
            std::mem::size_of::<BITMAP>() as i32,
            &mut info as *mut _ as *mut _,
        ) > 0
        && info.bmWidth > 0
        && info.bmHeight > 0
        && StretchBlt(
            dc,
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
            memory,
            0,
            0,
            info.bmWidth,
            info.bmHeight,
            SRCCOPY,
        ) != 0;
    if !old.is_null() {
        SelectObject(memory, old);
    }
    DeleteDC(memory);
    drawn
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rgb {
    r: u8,
    g: u8,
    b: u8,
}

impl Rgb {
    const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    const fn to_bgra(self) -> u32 {
        0xff00_0000 | ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    #[cfg(any(test, feature = "lifecycle-probe"))]
    const fn to_colorref(self) -> u32 {
        ((self.b as u32) << 16) | ((self.g as u32) << 8) | (self.r as u32)
    }

    const fn to_gdi_colorref(self) -> u32 {
        ((self.b as u32) << 16) | ((self.g as u32) << 8) | (self.r as u32)
    }

    fn blend(self, overlay: Self, alpha: f32) -> Self {
        let a = alpha.clamp(0.0, 1.0);
        let inv = 1.0 - a;
        Self {
            r: (self.r as f32 * inv + overlay.r as f32 * a).round() as u8,
            g: (self.g as f32 * inv + overlay.g as f32 * a).round() as u8,
            b: (self.b as f32 * inv + overlay.b as f32 * a).round() as u8,
        }
    }
}

#[derive(Clone, Copy)]
struct StylePalette {
    top: Rgb,
    bottom: Rgb,
    sheen: Rgb,
    sheen_strength: f32,
    border: Rgb,
    border_hover: Rgb,
    border_alpha: f32,
    icon: Rgb,
    icon_hover: Rgb,
    tray_base: Rgb,
    text: Rgb,
    glow: Rgb,
}

const fn palette_for(style: FloatingStyle) -> StylePalette {
    match style {
        FloatingStyle::Glass => StylePalette {
            top: Rgb::new(0x3a, 0x54, 0x6b),
            bottom: Rgb::new(0x1f, 0x33, 0x45),
            sheen: Rgb::new(0xe8, 0xf7, 0xff),
            sheen_strength: 0.22,
            border: Rgb::new(0xa6, 0xd8, 0xf5),
            border_hover: Rgb::new(0xd4, 0xf1, 0xff),
            border_alpha: 0.52,
            icon: Rgb::new(0x60, 0xcd, 0xff),
            icon_hover: Rgb::new(0x9a, 0xe2, 0xff),
            tray_base: Rgb::new(0xf2, 0xf9, 0xff),
            text: Rgb::new(0xf4, 0xfa, 0xff),
            glow: Rgb::new(0x60, 0xcd, 0xff),
        },
        FloatingStyle::FluentDark => StylePalette {
            top: Rgb::new(0x2b, 0x2b, 0x2b),
            bottom: Rgb::new(0x20, 0x20, 0x20),
            sheen: Rgb::new(0xff, 0xff, 0xff),
            sheen_strength: 0.08,
            border: Rgb::new(0x55, 0x55, 0x55),
            border_hover: Rgb::new(0x60, 0xcd, 0xff),
            border_alpha: 0.72,
            icon: Rgb::new(0x60, 0xcd, 0xff),
            icon_hover: Rgb::new(0x94, 0xde, 0xff),
            tray_base: Rgb::new(0xe8, 0xe8, 0xe8),
            text: Rgb::new(0xff, 0xff, 0xff),
            glow: Rgb::new(0x60, 0xcd, 0xff),
        },
        FloatingStyle::FluentLight => StylePalette {
            top: Rgb::new(0xfb, 0xfb, 0xfb),
            bottom: Rgb::new(0xeb, 0xeb, 0xeb),
            sheen: Rgb::new(0xff, 0xff, 0xff),
            sheen_strength: 0.28,
            border: Rgb::new(0xc4, 0xc4, 0xc4),
            border_hover: Rgb::new(0x00, 0x5f, 0xb8),
            border_alpha: 0.85,
            icon: Rgb::new(0x00, 0x5f, 0xb8),
            icon_hover: Rgb::new(0x00, 0x72, 0xd6),
            tray_base: Rgb::new(0x2d, 0x4a, 0x6b),
            text: Rgb::new(0x1b, 0x1b, 0x1b),
            glow: Rgb::new(0x00, 0x5f, 0xb8),
        },
        FloatingStyle::Classic => StylePalette {
            top: Rgb::new(0x1a, 0x76, 0x80),
            bottom: Rgb::new(0x12, 0x5d, 0x66),
            sheen: Rgb::new(0xc8, 0xf4, 0xf8),
            sheen_strength: 0.16,
            border: Rgb::new(0x62, 0xc4, 0xcf),
            border_hover: Rgb::new(0x9f, 0xe8, 0xf0),
            border_alpha: 0.62,
            icon: Rgb::new(0xff, 0xff, 0xff),
            icon_hover: Rgb::new(0xff, 0xff, 0xff),
            tray_base: Rgb::new(0xd8, 0xf4, 0xf7),
            text: Rgb::new(0xff, 0xff, 0xff),
            glow: Rgb::new(0x7c, 0xe8, 0xf2),
        },
    }
}

fn sd_round_box(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    let outside = (qx.max(0.0).hypot(qy.max(0.0))) - r;
    let inside = qx.max(qy).min(0.0);
    outside + inside
}

fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let pax = px - ax;
    let pay = py - ay;
    let bax = bx - ax;
    let bay = by - ay;
    let denom = bax * bax + bay * bay;
    let h = if denom > 0.0 {
        ((pax * bax + pay * bay) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (pax - bax * h).hypot(pay - bay * h)
}

fn sample_pixel(
    style: FloatingStyle,
    hovered: bool,
    width: i32,
    height: i32,
    radius: f32,
    x: i32,
    y: i32,
) -> Rgb {
    let palette = palette_for(style);
    let w = width.max(1) as f32;
    let h = height.max(1) as f32;
    let px = x as f32 + 0.5;
    let py = y as f32 + 0.5;
    let v = (py / h).clamp(0.0, 1.0);

    let mut color = palette.top.blend(palette.bottom, v);

    // Top specular glass/card sheen.
    if v < 0.44 {
        let t = (1.0 - v / 0.44).clamp(0.0, 1.0);
        let boost = if hovered { 0.07 } else { 0.0 };
        color = color.blend(palette.sheen, t * t * (palette.sheen_strength + boost));
    }

    // Subtle non-activating hover halo behind the centered drop glyph.
    if hovered {
        let gx = px - w * 0.5;
        let gy = py - h * 0.40;
        let gr = w * 0.38;
        let dist = gx.hypot(gy);
        if dist < gr {
            let falloff = 1.0 - dist / gr;
            color = color.blend(palette.glow, falloff * falloff * 0.24);
        }
    }

    // Anti-aliased inner 1px (DPI-scaled) rounded rim stroke matching rounded_region.
    let stroke = (w / 96.0).clamp(1.0, 2.5);
    let d_box = sd_round_box(
        px - w * 0.5,
        py - h * 0.5,
        w * 0.5 - 0.5,
        h * 0.5 - 0.5,
        radius,
    );
    if d_box <= 0.5 && d_box >= -(stroke + 1.0) {
        let inner_edge = (d_box + stroke + 0.5).clamp(0.0, 1.0);
        let outer_edge = (0.5 - d_box).clamp(0.0, 1.0);
        let rim_cov = inner_edge.min(outer_edge);
        let rim_color = if hovered {
            palette.border_hover
        } else {
            palette.border
        };
        let rim_alpha = if hovered {
            (palette.border_alpha + 0.28).min(0.95)
        } else {
            palette.border_alpha
        };
        color = color.blend(rim_color, rim_cov * rim_alpha);
    }

    // Anti-aliased centered vector drop icon: downward arrow + U-shaped tray base.
    let half_stroke = (w * 0.029).max(1.35);
    let arrow_d = sd_segment(px, py, w * 0.50, h * 0.26, w * 0.50, h * 0.49)
        .min(sd_segment(px, py, w * 0.36, h * 0.38, w * 0.50, h * 0.50))
        .min(sd_segment(px, py, w * 0.64, h * 0.38, w * 0.50, h * 0.50));
    let arrow_cov = (half_stroke - arrow_d + 0.5).clamp(0.0, 1.0);
    if arrow_cov > 0.0 {
        let icon_color = if hovered {
            palette.icon_hover
        } else {
            palette.icon
        };
        color = color.blend(icon_color, arrow_cov);
    }

    let tray_d = sd_segment(px, py, w * 0.27, h * 0.50, w * 0.27, h * 0.59)
        .min(sd_segment(px, py, w * 0.27, h * 0.59, w * 0.73, h * 0.59))
        .min(sd_segment(px, py, w * 0.73, h * 0.50, w * 0.73, h * 0.59));
    let tray_cov = (half_stroke - tray_d + 0.5).clamp(0.0, 1.0);
    if tray_cov > 0.0 {
        color = color.blend(palette.tray_base, tray_cov * 0.94);
    }

    color
}

unsafe fn paint_dib_surface(
    dc: HDC,
    rect: &RECT,
    dpi: u32,
    style: FloatingStyle,
    hovered: bool,
) -> bool {
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    if width <= 0 || height <= 0 {
        return false;
    }
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = width;
    info.bmiHeader.biHeight = -height; // Top-down 32-bit BGRA DIB.
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB;

    let mut bits = null_mut();
    let dib = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if dib.is_null() || bits.is_null() {
        if !dib.is_null() {
            DeleteObject(dib);
        }
        return false;
    }
    let radius = physical_size(28, dpi) as f32 * 0.5;
    let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (width * height) as usize);
    for y in 0..height {
        let row = (y * width) as usize;
        for x in 0..width {
            pixels[row + x as usize] =
                sample_pixel(style, hovered, width, height, radius, x, y).to_bgra();
        }
    }

    let memory = CreateCompatibleDC(dc);
    let mut blitted = false;
    if !memory.is_null() {
        let old = SelectObject(memory, dib);
        if !old.is_null() {
            blitted = BitBlt(
                dc, rect.left, rect.top, width, height, memory, 0, 0, SRCCOPY,
            ) != 0;
            SelectObject(memory, old);
        }
        DeleteDC(memory);
    }
    DeleteObject(dib);
    blitted
}

unsafe fn paint_target(
    dc: HDC,
    rect: RECT,
    dpi: u32,
    style: FloatingStyle,
    hovered: bool,
    bitmap: Option<HBITMAP>,
    caption: impl FnOnce() -> String,
) {
    if bitmap.is_some_and(|image| draw_bitmap(dc, &rect, image)) {
        return;
    }
    let palette = palette_for(style);
    if !paint_dib_surface(dc, &rect, dpi, style, hovered) {
        let old_color = SetDCBrushColor(dc, palette.bottom.to_gdi_colorref());
        FillRect(dc, &rect, GetStockObject(DC_BRUSH));
        SetDCBrushColor(dc, old_color);
    }
    let caption: Vec<_> = caption().encode_utf16().chain([0]).collect();
    let height = rect.bottom - rect.top;
    let pad = physical_size(6, dpi);
    let mut text_rect = RECT {
        left: rect.left + pad,
        top: rect.top + (height * 66 / 100),
        right: rect.right - pad,
        bottom: rect.bottom - physical_size(5, dpi),
    };
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, palette.text.to_gdi_colorref());
    let created_font = CreateFontW(
        -physical_size(12, dpi),
        0,
        0,
        0,
        FW_SEMIBOLD as i32,
        0,
        0,
        0,
        u32::from(DEFAULT_CHARSET),
        u32::from(OUT_DEFAULT_PRECIS),
        u32::from(CLIP_DEFAULT_PRECIS),
        u32::from(CLEARTYPE_QUALITY),
        (DEFAULT_PITCH | FF_SWISS) as u32,
        w!("Segoe UI"),
    );
    let font = if created_font.is_null() {
        GetStockObject(DEFAULT_GUI_FONT)
    } else {
        created_font
    };
    let old = SelectObject(dc, font);
    DrawTextW(
        dc,
        caption.as_ptr(),
        -1,
        &mut text_rect,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    if !old.is_null() {
        SelectObject(dc, old);
    }
    if !created_font.is_null() {
        DeleteObject(created_font);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProfileMenuEntry {
    id: Option<String>,
    label: String,
    checked: bool,
    enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ContextMenuModel {
    switch_profile_label: String,
    profiles: Vec<ProfileMenuEntry>,
    open_settings_label: String,
    toggle_watches_label: String,
    hide_floating_label: String,
    quit_label: String,
}

fn format_profile_label(id: &str, name: &str) -> String {
    if name == id {
        name.to_owned()
    } else {
        format!("{name} ({id})")
    }
}

fn escape_menu_text(text: &str) -> Vec<u16> {
    text.replace('&', "&&").encode_utf16().chain([0]).collect()
}

fn build_context_menu_model(
    locale: &crate::i18n::Locale,
    paused: bool,
    snapshot: Option<crate::commands::profiles::ProfileMenuSnapshot>,
) -> ContextMenuModel {
    let profiles = match snapshot {
        None => vec![ProfileMenuEntry {
            id: None,
            label: locale.text("floating.host_busy").to_owned(),
            checked: false,
            enabled: false,
        }],
        Some((list, _)) if list.is_empty() => vec![ProfileMenuEntry {
            id: None,
            label: locale.text("floating.no_profiles").to_owned(),
            checked: false,
            enabled: false,
        }],
        Some((list, selected)) => list
            .into_iter()
            .map(|(id, name)| {
                let checked = selected.as_deref() == Some(id.as_str());
                let label = format_profile_label(&id, &name);
                ProfileMenuEntry {
                    id: Some(id),
                    label,
                    checked,
                    enabled: true,
                }
            })
            .collect(),
    };
    ContextMenuModel {
        switch_profile_label: locale.text("floating.switch_profile").to_owned(),
        profiles,
        open_settings_label: locale.text("tray.open_settings").to_owned(),
        toggle_watches_label: locale
            .text(if paused {
                "tray.resume_watches"
            } else {
                "tray.pause_watches"
            })
            .to_owned(),
        hide_floating_label: locale.text("tray.hide_floating").to_owned(),
        quit_label: locale.text("tray.quit").to_owned(),
    }
}

const CMD_OPEN_SETTINGS: i32 = 1;
const CMD_TOGGLE_WATCHES: i32 = 2;
const CMD_HIDE_FLOATING: i32 = 3;
const CMD_QUIT: i32 = 4;
const CMD_PROFILE_BASE: i32 = 100;

unsafe fn show_context_menu(hwnd: HWND, position: Option<POINT>) {
    // Clone AppHandle before TrackPopupMenu so WINDOW is never borrowed across re-entrant messages.
    let Some(app) = WINDOW.with_borrow(|slot| slot.as_ref().map(|t| t.app.clone())) else {
        return;
    };
    let locale = app.state::<crate::i18n::Language>().current();
    let paused = app
        .state::<crate::lifecycle::Watches>()
        .paused
        .load(Ordering::Acquire);
    let snapshot = app
        .try_state::<DesktopHost>()
        .and_then(|host| host.profile_menu_snapshot());
    let model = build_context_menu_model(&locale, paused, snapshot);

    let menu = CreatePopupMenu();
    if menu.is_null() {
        return;
    }
    let submenu = CreatePopupMenu();
    if submenu.is_null() {
        DestroyMenu(menu);
        return;
    }

    let mut profile_ids = Vec::new();
    for entry in &model.profiles {
        let wide = escape_menu_text(&entry.label);
        if entry.enabled {
            if let Some(id) = &entry.id {
                let cmd_id = CMD_PROFILE_BASE as usize + profile_ids.len();
                profile_ids.push(id.clone());
                let flags = MF_STRING | if entry.checked { MF_CHECKED } else { 0 };
                AppendMenuW(submenu, flags, cmd_id, wide.as_ptr());
            }
        } else {
            AppendMenuW(submenu, MF_GRAYED, 0, wide.as_ptr());
        }
    }

    let switch_wide = escape_menu_text(&model.switch_profile_label);
    // Attach submenu to menu; once attached, DestroyMenu(menu) releases both.
    if AppendMenuW(menu, MF_POPUP, submenu as usize, switch_wide.as_ptr()) == 0 {
        DestroyMenu(submenu);
        DestroyMenu(menu);
        return;
    }
    AppendMenuW(menu, MF_SEPARATOR, 0, null());

    for (cmd_id, text) in [
        (CMD_OPEN_SETTINGS as usize, &model.open_settings_label),
        (CMD_TOGGLE_WATCHES as usize, &model.toggle_watches_label),
        (CMD_HIDE_FLOATING as usize, &model.hide_floating_label),
    ] {
        let wide = escape_menu_text(text);
        AppendMenuW(menu, MF_STRING, cmd_id, wide.as_ptr());
    }
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    let quit_wide = escape_menu_text(&model.quit_label);
    AppendMenuW(menu, MF_STRING, CMD_QUIT as usize, quit_wide.as_ptr());

    let point = position.unwrap_or_else(|| {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect) != 0 {
            POINT {
                x: (rect.left + rect.right) / 2,
                y: (rect.top + rect.bottom) / 2,
            }
        } else {
            let mut pt = POINT::default();
            GetCursorPos(&mut pt);
            pt
        }
    });

    SetForegroundWindow(hwnd);
    let action = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
        point.x,
        point.y,
        0,
        hwnd,
        null(),
    );
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);

    match action {
        CMD_OPEN_SETTINGS => {
            if crate::lifecycle::open_settings(&app).is_err() {
                crate::tray::notify(
                    &app,
                    crate::commands::Notices {
                        failures: 1,
                        ..Default::default()
                    },
                );
            }
        }
        CMD_TOGGLE_WATCHES => {
            app.state::<crate::lifecycle::Watches>()
                .toggle
                .store(true, Ordering::Release);
        }
        CMD_HIDE_FLOATING => {
            if FloatingTarget::toggle().is_err() {
                crate::tray::notify(
                    &app,
                    crate::commands::Notices {
                        failures: 1,
                        ..Default::default()
                    },
                );
            }
        }
        CMD_QUIT => app.exit(0),
        cmd if cmd >= CMD_PROFILE_BASE => {
            if let Some(id) = profile_ids.get((cmd - CMD_PROFILE_BASE) as usize) {
                DROPS.with_borrow(|sender| {
                    if let Some(sender) = sender {
                        let _ = sender.send(WorkerMessage::SwitchProfile(id.clone()));
                    }
                });
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        // Leave the whole shaped popup as client area for Explorer. Only an actual left
        // press initiates native caption movement. GetMessagePos retains signed screen XY.
        WM_LBUTTONDOWN => DefWindowProcW(
            hwnd,
            WM_NCLBUTTONDOWN,
            HTCAPTION as WPARAM,
            GetMessagePos() as LPARAM,
        ),
        WM_RBUTTONUP => {
            let mut pt = POINT::default();
            let pos = (GetCursorPos(&mut pt) != 0).then_some(pt);
            show_context_menu(hwnd, pos);
            // Return 0 without forwarding to DefWindowProcW so WM_CONTEXTMENU is not duplicated.
            0
        }
        WM_CONTEXTMENU => {
            let x = (l as i32) as i16 as i32;
            let y = ((l as i32) >> 16) as i16 as i32;
            let pos = if x == -1 && y == -1 {
                None
            } else {
                Some(POINT { x, y })
            };
            show_context_menu(hwnd, pos);
            0
        }
        WM_MOUSEMOVE => {
            let entered = WINDOW.with_borrow_mut(|slot| {
                let target = slot.as_mut()?;
                if target.hovered {
                    return None;
                }
                target.hovered = true;
                Some(())
            });
            if entered.is_some() {
                SetTimer(hwnd, HOVER_TIMER_ID, HOVER_POLL_MS, None);
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_TIMER if w == HOVER_TIMER_ID => {
            let mut pt = POINT::default();
            let mut rect = RECT::default();
            let still_inside = IsWindowVisible(hwnd) != 0
                && GetCursorPos(&mut pt) != 0
                && GetWindowRect(hwnd, &mut rect) != 0
                && pt.x >= rect.left
                && pt.x < rect.right
                && pt.y >= rect.top
                && pt.y < rect.bottom;
            if !still_inside {
                KillTimer(hwnd, HOVER_TIMER_ID);
                let changed = WINDOW.with_borrow_mut(|slot| {
                    let target = slot.as_mut()?;
                    let was = target.hovered;
                    target.hovered = false;
                    was.then_some(())
                });
                if changed.is_some() {
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_SHOWWINDOW => {
            if w == 0 {
                KillTimer(hwnd, HOVER_TIMER_ID);
                WINDOW.with_borrow_mut(|slot| {
                    if let Some(target) = slot {
                        target.hovered = false;
                    }
                });
            }
            DefWindowProcW(hwnd, msg, w, l)
        }
        WM_DPICHANGED => {
            let dpi = (w as u32 & 0xffff).max(96);
            let size = physical_size(LOGICAL_SIZE, dpi);
            let rect = &*(l as *const RECT);
            SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                rect.left,
                rect.top,
                size,
                size,
                SWP_NOACTIVATE | SWP_NOZORDER,
            );
            set_body_region(hwnd, dpi);
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_EXITSIZEMOVE => {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect) != 0 {
                WINDOW.with_borrow_mut(|slot| {
                    if let Some(t) = slot {
                        t.settings.position = Some((rect.left, rect.top));
                        if let Some(sender) = DROPS.with_borrow(|sender| sender.clone()) {
                            let _ = sender.send(WorkerMessage::SavePosition((rect.left, rect.top)));
                        }
                    }
                });
            }
            0
        }
        WM_DROPFILES => {
            let drop = w as HDROP;
            let count = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
            // Fail the entire batch closed if the native input cannot be decoded completely.
            let count_is_valid = (1..=4096).contains(&count);
            let mut paths = if count_is_valid {
                Vec::with_capacity(count as usize)
            } else {
                Vec::new()
            };
            if count_is_valid {
                for index in 0..count {
                    let len = DragQueryFileW(drop, index, null_mut(), 0);
                    if len == 0 || len > 32_767 {
                        paths.clear();
                        break;
                    }
                    let mut wide = vec![0u16; len as usize + 1];
                    if DragQueryFileW(drop, index, wide.as_mut_ptr(), wide.len() as u32) != len {
                        paths.clear();
                        break;
                    }
                    wide.truncate(len as usize);
                    paths.push(PathBuf::from(OsString::from_wide(&wide)));
                }
            }
            DragFinish(drop);
            DROPS.with_borrow(|sender| {
                if let Some(sender) = sender {
                    let _ = sender.send(WorkerMessage::Drop(paths));
                }
            });
            0
        }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            let dpi = GetDpiForWindow(hwnd).max(96);
            let rect = body_rect(dpi);
            WINDOW.with_borrow(|slot| {
                if let Some(target) = slot {
                    paint_target(
                        dc,
                        rect,
                        dpi,
                        target.settings.style,
                        target.hovered,
                        target.bitmap,
                        || {
                            target
                                .app
                                .state::<crate::i18n::Language>()
                                .current()
                                .text("drop.target")
                                .to_owned()
                        },
                    );
                }
            });
            #[cfg(feature = "lifecycle-probe")]
            if PAINT_SAMPLE.get().is_some() {
                let mid = (rect.left + rect.right) / 2;
                PAINT_SAMPLE.set(Some((GetPixel(dc, mid, mid), GetPixel(dc, mid, mid / 2))));
            }
            EndPaint(hwnd, &paint);
            0
        }
        WM_DESTROY => {
            KillTimer(hwnd, HOVER_TIMER_ID);
            DragAcceptFiles(hwnd, 0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w, l),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn floating_body_excludes_the_rim_and_rounded_corners() {
        for dpi in [96, 120, 144, 192] {
            let size = physical_size(LOGICAL_SIZE, dpi);
            let mid = size / 2;
            let inset = physical_size(8, dpi);
            // SAFETY: this test owns the standalone region and never transfers it to Windows.
            unsafe {
                let region = rounded_region(dpi);
                assert!(!region.is_null());
                let inside = |x, y| PtInRegion(region, x, y) != 0;
                let solid = inside(mid, mid) && inside(mid, mid / 2) && inside(inset, mid);
                let outside = [inset - 1, size - inset]
                    .into_iter()
                    .all(|edge| !inside(mid, edge) && !inside(edge, mid))
                    && [inset, size - inset - 1]
                        .into_iter()
                        .all(|x| !inside(x, inset) && !inside(x, size - inset - 1));
                DeleteObject(region);
                assert!(solid && outside, "DPI {dpi}");
            }
        }
    }

    #[test]
    fn floating_paints_a_solid_body_for_defaults_and_missing_images() -> io::Result<()> {
        // A 1x1, 24-bit BMP in the former transparency key color, then a missing file.
        let path = std::env::current_exe()?.with_extension("s404.bmp");
        let mut bmp = [0u8; 58];
        bmp[..2].copy_from_slice(b"BM");
        for (offset, value) in [
            (2, 58),
            (10, 54),
            (14, 40),
            (18, 1),
            (22, 1),
            (26, 1),
            (28, 24),
            (54, 255),
            (56, 255),
        ] {
            bmp[offset] = value;
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?
            .write_all(&bmp)?;
        let loaded = load_bitmap(&path);
        fs::remove_file(&path)?;
        let missing = load_bitmap(&path);
        assert!(loaded.is_some() && missing.is_none());
        let rect = body_rect(120);
        let expected_beside = sample_pixel(
            FloatingStyle::Glass,
            false,
            rect.right - rect.left,
            rect.bottom - rect.top,
            physical_size(28, 120) as f32 * 0.5,
            70 - rect.left,
            42 - rect.top,
        )
        .to_colorref();
        // SAFETY: draw only into our in-memory bitmap. No screen DC or window is used.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let canvas = CreateBitmap(140, 140, 1, 32, null());
            let original = SelectObject(dc, canvas);
            assert!(!original.is_null());
            let region = rounded_region(120);
            let samples = [None, loaded, missing].map(|image| {
                PatBlt(dc, 0, 0, 140, 140, BLACKNESS);
                SelectClipRgn(dc, region);
                paint_target(dc, rect, 120, FloatingStyle::Glass, false, image, || {
                    crate::i18n::ZH.text("drop.target").to_owned()
                });
                SelectClipRgn(dc, null_mut());
                [(70, 70), (70, 42), (70, 9), (10, 10)].map(|(x, y)| GetPixel(dc, x, y))
            });
            SelectObject(dc, original);
            DeleteObject(canvas);
            DeleteObject(region);
            if let Some(bitmap) = loaded {
                DeleteObject(bitmap);
            }
            DeleteDC(dc);
            let [default, custom, fallback] = samples;
            assert_eq!(default, fallback);
            assert!(![0, 0xff00ff, CLR_INVALID].contains(&default[0]));
            assert_eq!(default[1..], [expected_beside, 0, 0]);
            assert_eq!(custom, [0xff00ff, 0xff00ff, 0, 0]);
        }
        Ok(())
    }

    #[test]
    fn all_floating_styles_render_distinct_solid_surfaces_across_dpis() {
        let styles = [
            FloatingStyle::Glass,
            FloatingStyle::FluentDark,
            FloatingStyle::FluentLight,
            FloatingStyle::Classic,
        ];
        for dpi in [96u32, 120, 144, 192] {
            let size = physical_size(LOGICAL_SIZE, dpi);
            let mid = size / 2;
            let inset = physical_size(8, dpi);
            let rect = body_rect(dpi);
            let mut style_samples = Vec::new();
            // SAFETY: draw only into our in-memory bitmap. No screen DC or window is used.
            unsafe {
                let dc = CreateCompatibleDC(null_mut());
                let canvas = CreateBitmap(size, size, 1, 32, null());
                let original = SelectObject(dc, canvas);
                assert!(!original.is_null());
                let region = rounded_region(dpi);
                for style in styles {
                    PatBlt(dc, 0, 0, size, size, BLACKNESS);
                    SelectClipRgn(dc, region);
                    paint_target(dc, rect, dpi, style, false, None, || {
                        crate::i18n::ZH.text("drop.target").to_owned()
                    });
                    SelectClipRgn(dc, null_mut());
                    let center = GetPixel(dc, mid, mid);
                    let beside = GetPixel(dc, mid, mid / 2);
                    let outside_edge = GetPixel(dc, mid, inset - 1);
                    let outside_corner = GetPixel(dc, inset, inset);
                    assert!(
                        ![0, 0xff00ff, CLR_INVALID].contains(&center),
                        "style {style:?} dpi {dpi} center={center:x}"
                    );
                    assert!(
                        ![0, 0xff00ff, CLR_INVALID].contains(&beside),
                        "style {style:?} dpi {dpi} beside={beside:x}"
                    );
                    assert_eq!(outside_edge, 0, "style {style:?} dpi {dpi}");
                    assert_eq!(outside_corner, 0, "style {style:?} dpi {dpi}");
                    style_samples.push((center, beside));
                }
                // Hovering changes surface pixels without breaking clipping.
                PatBlt(dc, 0, 0, size, size, BLACKNESS);
                SelectClipRgn(dc, region);
                paint_target(dc, rect, dpi, FloatingStyle::Glass, true, None, || {
                    crate::i18n::ZH.text("drop.target").to_owned()
                });
                SelectClipRgn(dc, null_mut());
                let hovered_beside = GetPixel(dc, mid, mid / 2);
                assert_ne!(hovered_beside, style_samples[0].1, "dpi {dpi}");
                assert_eq!(GetPixel(dc, inset, inset), 0, "dpi {dpi}");

                SelectObject(dc, original);
                DeleteObject(canvas);
                DeleteObject(region);
                DeleteDC(dc);
            }
            for i in 0..style_samples.len() {
                for j in (i + 1)..style_samples.len() {
                    assert_ne!(
                        style_samples[i], style_samples[j],
                        "styles {:?} and {:?} collided at DPI {dpi}",
                        styles[i], styles[j]
                    );
                }
            }
        }
    }

    #[test]
    fn settings_deserialize_legacy_json_without_style_and_round_trip_all_styles() -> io::Result<()>
    {
        let legacy: FloatingSettings = serde_json::from_str(
            r#"{"image":null,"opacity":75,"always_preview":true,"position":[10,20]}"#,
        )
        .map_err(io::Error::other)?;
        assert_eq!(legacy.style, FloatingStyle::Glass);
        assert_eq!(legacy.opacity, 75);
        assert!(legacy.always_preview);
        assert_eq!(legacy.position, Some((10, 20)));

        for (style, token) in [
            (FloatingStyle::Glass, "\"glass\""),
            (FloatingStyle::FluentDark, "\"fluent_dark\""),
            (FloatingStyle::FluentLight, "\"fluent_light\""),
            (FloatingStyle::Classic, "\"classic\""),
        ] {
            let settings = FloatingSettings {
                style,
                ..Default::default()
            };
            let json = serde_json::to_string(&settings).map_err(io::Error::other)?;
            assert!(json.contains(token), "{json}");
            let restored: FloatingSettings =
                serde_json::from_str(&json).map_err(io::Error::other)?;
            assert_eq!(restored, settings);
        }
        Ok(())
    }

    #[test]
    fn context_menu_model_covers_profiles_watch_state_and_builtin_locales() -> io::Result<()> {
        let zh = &crate::i18n::ZH;
        let model = build_context_menu_model(
            zh,
            false,
            Some((
                vec![
                    ("docs".into(), "Documents".into()),
                    ("quick".into(), "quick".into()),
                ],
                Some("docs".into()),
            )),
        );
        assert_eq!(
            model.switch_profile_label,
            zh.text("floating.switch_profile")
        );
        assert_eq!(model.open_settings_label, zh.text("tray.open_settings"));
        assert_eq!(model.toggle_watches_label, zh.text("tray.pause_watches"));
        assert_eq!(model.hide_floating_label, zh.text("tray.hide_floating"));
        assert_eq!(model.quit_label, zh.text("tray.quit"));
        assert_eq!(
            model.profiles,
            vec![
                ProfileMenuEntry {
                    id: Some("docs".into()),
                    label: "Documents (docs)".into(),
                    checked: true,
                    enabled: true,
                },
                ProfileMenuEntry {
                    id: Some("quick".into()),
                    label: "quick".into(),
                    checked: false,
                    enabled: true,
                },
            ]
        );

        let paused_empty = build_context_menu_model(zh, true, Some((vec![], None)));
        assert_eq!(
            paused_empty.toggle_watches_label,
            zh.text("tray.resume_watches")
        );
        assert_eq!(
            paused_empty.profiles,
            vec![ProfileMenuEntry {
                id: None,
                label: zh.text("floating.no_profiles").to_owned(),
                checked: false,
                enabled: false,
            }]
        );

        let busy = build_context_menu_model(zh, false, None);
        assert_eq!(
            busy.profiles,
            vec![ProfileMenuEntry {
                id: None,
                label: zh.text("floating.host_busy").to_owned(),
                checked: false,
                enabled: false,
            }]
        );

        let en_json: serde_json::Value =
            serde_json::from_str(include_str!("../../../../locales/en-US.json"))
                .map_err(io::Error::other)?;
        for key in [
            "floating.switch_profile",
            "floating.no_profiles",
            "floating.host_busy",
            "floating.switch_failed",
            "tray.open_settings",
            "tray.pause_watches",
            "tray.resume_watches",
            "tray.hide_floating",
            "tray.quit",
            "drop.target",
        ] {
            assert_ne!(zh.text(key), key, "missing zh-CN key: {key}");
            let en_val = key
                .split('.')
                .try_fold(&en_json, |node, part| node.get(part))
                .and_then(serde_json::Value::as_str);
            assert!(
                en_val.is_some_and(|s| !s.trim().is_empty()),
                "missing en-US key: {key}"
            );
        }
        assert_eq!(
            String::from_utf16_lossy(&escape_menu_text("A & B")[..6]),
            "A && B"
        );
        Ok(())
    }

    #[test]
    fn settings_round_trip_through_an_atomic_local_file() -> io::Result<()> {
        let dir = std::env::current_exe()?.with_file_name(format!(
            "s404-settings-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&dir)?;
        let result = (|| {
            let path = dir.join("floating.json");
            let value = FloatingSettings {
                image: Some(PathBuf::from("D:/Pictures/drop.bmp")),
                opacity: 67,
                always_preview: true,
                position: Some((120, 240)),
                style: FloatingStyle::FluentDark,
            };
            save_settings(&path, &value)?;
            assert_eq!(load_settings(&path)?, value);
            Ok(())
        })();
        fs::remove_dir_all(dir)?;
        result
    }
    #[test]
    fn concurrent_settings_updates_preserve_independent_fields() -> io::Result<()> {
        let dir = std::env::current_exe()?.with_file_name(format!(
            "s404-settings-race-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir(&dir)?;
        let path = dir.join("floating.json");
        save_settings(&path, &FloatingSettings::default())?;
        let position_path = path.clone();
        let position = thread::spawn(move || {
            for index in 0..32 {
                update_settings(&position_path, |settings| {
                    settings.position = Some((index, index));
                })?;
            }
            Ok::<_, io::Error>(())
        });
        let opacity_path = path.clone();
        let opacity = thread::spawn(move || {
            for _ in 0..32 {
                update_settings(&opacity_path, |settings| settings.opacity = 67)?;
            }
            Ok::<_, io::Error>(())
        });
        position
            .join()
            .map_err(|_| io::Error::other("position update panicked"))??;
        opacity
            .join()
            .map_err(|_| io::Error::other("opacity update panicked"))??;
        let settings = load_settings(&path)?;
        assert_eq!(settings.position, Some((31, 31)));
        assert_eq!(settings.opacity, 67);
        fs::remove_dir_all(dir)
    }
    #[test]
    fn persisted_opacity_is_clamped_to_the_visible_range() {
        let mut low = FloatingSettings {
            opacity: 0,
            ..Default::default()
        };
        low.clamp();
        assert_eq!(low.opacity, 20);
        let mut high = FloatingSettings {
            opacity: 255,
            ..Default::default()
        };
        high.clamp();
        assert_eq!(high.opacity, 100);
    }
    #[test]
    fn logical_window_size_scales_with_target_monitor_dpi() {
        assert_eq!(physical_size(96, 96), 96);
        assert_eq!(physical_size(96, 144), 144);
        assert_eq!(physical_size(96, 192), 192);
    }
    #[test]
    fn invalid_bmp_content_is_rejected_before_persisting_settings() -> io::Result<()> {
        let path = std::env::current_exe()?
            .with_file_name(format!("s404-invalid-{}.bmp", std::process::id()));
        fs::write(&path, b"not a bitmap")?;
        let result = !valid_bmp(&path);
        fs::remove_file(path)?;
        assert!(result);
        Ok(())
    }
}
