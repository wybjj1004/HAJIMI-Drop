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
            GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, RECT, WPARAM,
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
const BODY_COLOR: u32 = 0x00665d12; // COLORREF for #125d66
static SETTINGS_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FloatingSettings {
    pub image: Option<PathBuf>,
    pub opacity: u8,
    pub always_preview: bool,
    pub position: Option<(i32, i32)>,
}
impl Default for FloatingSettings {
    fn default() -> Self {
        Self {
            image: None,
            opacity: 88,
            always_preview: false,
            position: None,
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
}
struct Target {
    hwnd: HWND,
    app: AppHandle,
    settings: FloatingSettings,
    bitmap: Option<HBITMAP>,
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
        WINDOW.with_borrow(|w| {
            let target = w
                .as_ref()
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
            let visible = unsafe { IsWindowVisible(target.hwnd) != 0 };
            unsafe {
                ShowWindow(
                    target.hwnd,
                    if visible { SW_HIDE } else { SW_SHOWNOACTIVATE },
                );
            }
            Ok(())
        })
    }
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
                            crate::tray::notify(
                                &handle,
                                crate::commands::Notices {
                                    failures: 1,
                                    detail: Some("settings.save_failed"),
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
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        UpdateWindow(hwnd);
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
            if [CLR_INVALID, 0xff00ff, 0].contains(&center) || beside != BODY_COLOR {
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
        Foundation::{GlobalFree, POINT},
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

unsafe fn paint_target(
    dc: HDC,
    mut rect: RECT,
    bitmap: Option<HBITMAP>,
    caption: impl FnOnce() -> String,
) {
    if bitmap.is_some_and(|image| draw_bitmap(dc, &rect, image)) {
        return;
    }
    let old_color = SetDCBrushColor(dc, BODY_COLOR);
    FillRect(dc, &rect, GetStockObject(DC_BRUSH));
    SetDCBrushColor(dc, old_color);
    let caption: Vec<_> = caption().encode_utf16().chain([0]).collect();
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, 0x00ffffff);
    let old = SelectObject(dc, GetStockObject(DEFAULT_GUI_FONT));
    DrawTextW(
        dc,
        caption.as_ptr(),
        -1,
        &mut rect,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    if !old.is_null() {
        SelectObject(dc, old);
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
            let rect = body_rect(GetDpiForWindow(hwnd).max(96));
            WINDOW.with_borrow(|slot| {
                if let Some(target) = slot {
                    paint_target(dc, rect, target.bitmap, || {
                        target
                            .app
                            .state::<crate::i18n::Language>()
                            .current()
                            .text("drop.target")
                            .to_owned()
                    });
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
                paint_target(dc, body_rect(120), image, || {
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
            assert_eq!(default[1..], [BODY_COLOR, 0, 0]);
            assert_eq!(custom, [0xff00ff, 0xff00ff, 0, 0]);
        }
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
