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
const TRANSPARENT_COLOR: u32 = 0x00ff00ff;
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
        WINDOW.with_borrow_mut(|slot| {
            if let Some(target) = slot {
                if let Some(bitmap) = target.bitmap.take() {
                    // SAFETY: this bitmap is owned by the target and is no longer selected into a DC.
                    unsafe { DeleteObject(bitmap) };
                }
                target.bitmap = value.image.as_deref().and_then(load_bitmap);
                target.settings = value.clone();
                // SAFETY: all handles belong to this live target window and the calls do not block.
                unsafe {
                    SetLayeredWindowAttributes(
                        target.hwnd,
                        TRANSPARENT_COLOR,
                        (255u16 * value.opacity as u16 / 100) as u8,
                        LWA_COLORKEY | LWA_ALPHA,
                    );
                    SetWindowRgn(target.hwnd, rounded_region(target.hwnd), 1);
                    InvalidateRect(target.hwnd, null(), 1);
                    if let Some((x, y)) = value.position {
                        let dpi = GetDpiForWindow(target.hwnd);
                        SetWindowPos(
                            target.hwnd,
                            HWND_TOPMOST,
                            x,
                            y,
                            physical_size(LOGICAL_SIZE, dpi),
                            physical_size(LOGICAL_SIZE, dpi),
                            SWP_NOACTIVATE | SWP_SHOWWINDOW,
                        );
                    }
                }
            }
        });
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
        SetLayeredWindowAttributes(
            hwnd,
            TRANSPARENT_COLOR,
            (255u16 * opacity as u16 / 100) as u8,
            LWA_COLORKEY | LWA_ALPHA,
        );
        SetWindowRgn(hwnd, rounded_region(hwnd), 1);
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

unsafe fn rounded_region(hwnd: HWND) -> HRGN {
    let dpi = GetDpiForWindow(hwnd).max(96);
    let size = physical_size(LOGICAL_SIZE, dpi);
    CreateRoundRectRgn(
        0,
        0,
        size,
        size,
        physical_size(28, dpi),
        physical_size(28, dpi),
    )
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => {
            let point = POINT {
                x: (l as u32 as u16 as i16) as i32,
                y: ((l as u32 >> 16) as u16 as i16) as i32,
            };
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect) == 0 {
                return HTTRANSPARENT as isize;
            }
            let dpi = GetDpiForWindow(hwnd).max(96);
            let inset = physical_size(10, dpi);
            let x = point.x - rect.left;
            let y = point.y - rect.top;
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            let corner = if x < inset && y < inset {
                Some((inset, inset))
            } else if x < inset && y > height - inset {
                Some((inset, height - inset))
            } else if x > width - inset && y < inset {
                Some((width - inset, inset))
            } else if x > width - inset && y > height - inset {
                Some((width - inset, height - inset))
            } else {
                None
            };
            if corner.is_some_and(|(cx, cy)| (x - cx).pow(2) + (y - cy).pow(2) > inset.pow(2)) {
                HTTRANSPARENT as isize
            } else {
                HTCAPTION as isize
            }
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
            SetWindowRgn(hwnd, rounded_region(hwnd), 1);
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
            let mut rect = RECT::default();
            GetClientRect(hwnd, &mut rect);
            let brush = CreateSolidBrush(TRANSPARENT_COLOR);
            FillRect(dc, &rect, brush);
            DeleteObject(brush);
            let mut drawn = false;
            let bitmap = WINDOW.with_borrow(|slot| slot.as_ref().and_then(|t| t.bitmap));
            if let Some(bitmap) = bitmap {
                let memory = CreateCompatibleDC(dc);
                let old = SelectObject(memory, bitmap);
                let mut info = BITMAP::default();
                GetObjectW(
                    bitmap,
                    std::mem::size_of::<BITMAP>() as i32,
                    &mut info as *mut _ as *mut _,
                );
                if info.bmWidth > 0 && info.bmHeight > 0 {
                    StretchBlt(
                        dc,
                        8,
                        8,
                        rect.right - 16,
                        rect.bottom - 16,
                        memory,
                        0,
                        0,
                        info.bmWidth,
                        info.bmHeight,
                        SRCCOPY,
                    );
                    drawn = true;
                }
                SelectObject(memory, old);
                DeleteDC(memory);
            }
            if !drawn {
                WINDOW.with_borrow(|slot| {
                    if let Some(t) = slot {
                        let locale = t.app.state::<crate::i18n::Language>().current();
                        let caption: Vec<_> = locale
                            .text("drop.target")
                            .encode_utf16()
                            .chain([0])
                            .collect();
                        SetBkMode(dc, TRANSPARENT as i32);
                        SetTextColor(dc, 0x00ffffff);
                        SelectObject(dc, GetStockObject(DEFAULT_GUI_FONT));
                        DrawTextW(
                            dc,
                            caption.as_ptr(),
                            -1,
                            &mut rect,
                            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                        );
                    }
                });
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
