//! Main-thread notification icon. The same HWND + ID owns menu callbacks and balloons.
#![allow(unsafe_code)]
use crate::{
    commands::Notices,
    i18n::Language,
    lifecycle::{open_settings, Watches},
};
use std::{
    cell::RefCell,
    io,
    ptr::{null, null_mut},
    sync::atomic::Ordering,
};
use tauri::{AppHandle, Manager};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::{HWND, POINT},
        System::LibraryLoader::GetModuleHandleW,
        UI::{Shell::*, WindowsAndMessaging::*},
    },
};

const CALLBACK: u32 = WM_APP + 1;
thread_local! {
    static APP: RefCell<Option<(AppHandle,u32,HWND)>> = const { RefCell::new(None) };
}

/// S4-04 registers these main-thread callbacks only when a native target is available.
pub struct FloatingTarget {
    pub visible: fn() -> bool,
    pub toggle: fn() -> io::Result<()>,
}

pub struct Tray(HWND);
impl Tray {
    pub fn install(app: &AppHandle) -> io::Result<Self> {
        // SAFETY: static class and callback, hidden top-level window on the event loop thread.
        unsafe {
            let module = GetModuleHandleW(null());
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: module,
                lpszClassName: w!("HAJIMI.Drop.Tray"),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(io::Error::last_os_error());
            }
            let hwnd = CreateWindowExW(
                0,
                class.lpszClassName,
                null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                module,
                null(),
            );
            if hwnd.is_null() {
                return Err(io::Error::last_os_error());
            }
            let restart = RegisterWindowMessageW(w!("TaskbarCreated"));
            if !add_icon(app, hwnd) {
                DestroyWindow(hwnd);
                return Err(io::Error::other("tray.start_failed"));
            }
            APP.set(Some((app.clone(), restart, hwnd)));
            Ok(Self(hwnd))
        }
    }
    pub fn remove(self) -> bool {
        APP.set(None);
        // SAFETY: issued once before destroying our callback HWND. LoadIconW is shared.
        unsafe {
            let removed = Shell_NotifyIconW(NIM_DELETE, &icon_data(self.0)) != 0;
            DestroyWindow(self.0) != 0 && removed
        }
    }
}
fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    }
}
fn fill(buf: &mut [u16], text: &str) {
    let mut len = 0;
    for c in text.chars() {
        if len + c.len_utf16() >= buf.len() {
            break;
        }
        len += c.encode_utf16(&mut buf[len..]).len();
    }
    buf[len] = 0;
}
pub fn refresh_tooltip() {
    let Some((app, _, hwnd)) = APP.with_borrow(Clone::clone) else {
        return;
    };
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_TIP;
    fill(
        &mut data.szTip,
        app.state::<Language>().current().text("app.name"),
    );
    // SAFETY: the main-thread icon remains live for this synchronous call.
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &data);
    }
}
fn add_icon(app: &AppHandle, hwnd: HWND) -> bool {
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = CALLBACK;
    fill(
        &mut data.szTip,
        app.state::<Language>().current().text("app.name"),
    );
    // SAFETY: tauri-build embeds the application icon as resource 32512 (IDI_APPLICATION).
    unsafe {
        data.hIcon = LoadIconW(GetModuleHandleW(null()), IDI_APPLICATION);
        !data.hIcon.is_null() && Shell_NotifyIconW(NIM_ADD, &data) != 0
    }
}
pub fn notify(app: &AppHandle, notes: Notices) {
    let Some((_, _, hwnd)) = APP.with_borrow(Clone::clone) else {
        return;
    };
    let locale = app.state::<Language>().current();
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_INFO;
    data.dwInfoFlags = if notes.failures == 0 {
        NIIF_INFO
    } else {
        NIIF_WARNING
    };
    let mut lines = Vec::new();
    // 修改点(Step 2): 自动整理完成时在托盘气泡中给出简洁数量反馈。
    for (count, key) in [
        (notes.applied, "tray.applied"),
        (notes.reviews, "tray.reviews"),
        (notes.failures, "tray.failures"),
    ] {
        if count != 0 {
            lines.push(locale.text(key).replace("{count}", &count.to_string()));
        }
    }
    if let Some(key) = notes.detail {
        let text = locale.text(key);
        let formatted = match notes.detail_count {
            Some(count) => text.replace("{count}", &count.to_string()),
            None => text.to_owned(),
        };
        lines.push(formatted);
    }
    fill(&mut data.szInfoTitle, locale.text("app.name"));
    fill(&mut data.szInfo, &lines.join("\n"));
    // SAFETY: initialized bounded, terminated buffers, same live icon as NIM_ADD.
    let sent = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) != 0 };
    #[cfg(feature = "lifecycle-probe")]
    crate::probe::record(
        app,
        &format!("notice {} {} {sent}", notes.reviews, notes.failures),
    );
    if !sent {
        eprintln!("tray.notification_failed");
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: usize, l: isize) -> isize {
    // Clone before dispatch: TrackPopupMenu and WebView creation can re-enter this callback.
    if let Some((app, restart, _)) = APP.with_borrow(Clone::clone) {
        if msg == restart && restart != 0 {
            if !add_icon(&app, hwnd) {
                eprintln!("tray.start_failed");
            }
            return 0;
        }
        if msg == CALLBACK && w == 1 {
            let action = match l as u32 {
                WM_RBUTTONUP => popup(&app, hwnd),
                WM_LBUTTONUP => 1,
                _ => 0,
            };
            match action {
                1 => {
                    if open_settings(&app).is_err() {
                        notify(
                            &app,
                            Notices {
                                failures: 1,
                                ..Default::default()
                            },
                        );
                    }
                }
                2 => {
                    if app
                        .try_state::<FloatingTarget>()
                        .is_some_and(|target| (target.toggle)().is_err())
                    {
                        notify(
                            &app,
                            Notices {
                                failures: 1,
                                ..Default::default()
                            },
                        );
                    }
                }
                3 => app.state::<Watches>().toggle.store(true, Ordering::Release),
                4 => app.exit(0),
                _ => {}
            }
            return 0;
        }
    }
    // SAFETY: forward the unmodified parameters of this window procedure.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}
fn popup(app: &AppHandle, hwnd: HWND) -> i32 {
    // Build from the current language on every invocation; never cache translated labels.
    let locale = app.state::<Language>().current();
    let paused = app.state::<Watches>().paused.load(Ordering::Acquire);
    let floating = app
        .try_state::<FloatingTarget>()
        .map(|target| (target.visible)());
    // SAFETY: menu and strings live through synchronous calls. No menu handle escapes.
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        for (index, (key, enabled)) in labels(paused, floating).into_iter().enumerate() {
            if index == 3 {
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
            }
            let text: Vec<_> = locale
                .text(key)
                .replace('&', "&&")
                .encode_utf16()
                .chain([0])
                .collect();
            AppendMenuW(
                menu,
                if enabled { MF_STRING } else { MF_GRAYED },
                index + 1,
                text.as_ptr(),
            );
        }
        let mut point = POINT::default();
        GetCursorPos(&mut point);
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
        action
    }
}
fn labels(paused: bool, floating: Option<bool>) -> [(&'static str, bool); 4] {
    [
        ("tray.open_settings", true),
        (
            if floating == Some(true) {
                "tray.hide_floating"
            } else {
                "tray.show_floating"
            },
            floating.is_some(),
        ),
        (
            if paused {
                "tray.resume_watches"
            } else {
                "tray.pause_watches"
            },
            true,
        ),
        ("tray.quit", true),
    ]
}
#[test]
fn menu_reflects_real_availability_and_state() {
    assert_eq!(
        labels(false, None),
        [
            ("tray.open_settings", true),
            ("tray.show_floating", false),
            ("tray.pause_watches", true),
            ("tray.quit", true)
        ]
    );
    assert_eq!(labels(true, Some(true))[1], ("tray.hide_floating", true));
    assert_eq!(labels(true, Some(false))[2], ("tray.resume_watches", true));
}
