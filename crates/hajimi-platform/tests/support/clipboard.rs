//! Real Win32 clipboard tests, never on the user's interactive window station.
#![allow(unsafe_code)]

use super::TestResult;
use hajimi_platform::{
    windows_actions::WindowsActions, ClipboardContent, ClipboardProvider, PlatformError,
    PlatformErrorKind, PlatformOperation,
};
use std::{env, process::Command, sync::Mutex, thread};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::{ERROR_ACCESS_DENIED, GENERIC_ALL, HANDLE, HWND},
        System::{
            DataExchange::{
                CloseClipboard, CountClipboardFormats, EmptyClipboard, GetClipboardSequenceNumber,
                OpenClipboard,
            },
            StationsAndDesktops::{
                CreateDesktopW, CreateWindowStationW, GetProcessWindowStation, GetThreadDesktop,
                GetUserObjectInformationW, SetProcessWindowStation, SetThreadDesktop, HWINSTA,
                UOI_FLAGS, USEROBJECTFLAGS,
            },
            Threading::GetCurrentThreadId,
        },
        UI::WindowsAndMessaging::{
            CWF_CREATE_ONLY, WINSTA_ACCESSCLIPBOARD, WINSTA_ALL_ACCESS, WSF_VISIBLE,
        },
    },
};

fn interactive(station: HWINSTA) -> windows::core::Result<bool> {
    let mut flags = USEROBJECTFLAGS::default();
    // SAFETY: the live station is borrowed; UOI_FLAGS takes a USEROBJECTFLAGS buffer.
    unsafe {
        GetUserObjectInformationW(
            HANDLE(station.0),
            UOI_FLAGS,
            Some(std::ptr::from_mut(&mut flags).cast()),
            std::mem::size_of_val(&flags) as u32,
            None,
        )?;
    }
    Ok(flags.dwFlags & WSF_VISIBLE as u32 != 0)
}

// Station selection is process-wide. Re-exec just this test, and keep the station
// and desktop attached until that process exits (including on panic).
pub fn isolated(test: &str, allow: bool, body: fn() -> TestResult) -> TestResult {
    static SERIAL: Mutex<()> = Mutex::new(());
    const DONE: &str = "isolated clipboard test completed";
    let args = ["--exact", test, "--nocapture"];
    if !env::args_os().skip(1).eq(args) {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let output = Command::new(env::current_exe()?).args(args).output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        // A typo in the filter must not turn a zero-test exit into success.
        if !output.status.success() || !stderr.contains(DONE) {
            return Err(format!("{test} child {}: {stderr}", output.status).into());
        }
        return Ok(());
    }

    let mask = if allow {
        WINSTA_ALL_ACCESS
    } else {
        WINSTA_ALL_ACCESS & !WINSTA_ACCESSCLIPBOARD
    } as u32;
    let name = HSTRING::from(format!("HajimiClipboard-{}", std::process::id()));
    // SAFETY: standard users can request the OS-assigned logon station. A
    // noninteractive runner must create a new station rather than reuse its own.
    unsafe {
        let station = if interactive(GetProcessWindowStation()?)? {
            CreateWindowStationW(None, 0, mask, None)
        } else {
            CreateWindowStationW(&name, CWF_CREATE_ONLY, mask, None)
        }
        .map_err(|e| format!("CreateWindowStationW: {e}"))?;
        SetProcessWindowStation(station).map_err(|e| format!("SetProcessWindowStation: {e}"))?;
        let desktop = CreateDesktopW(&name, None, None, Default::default(), GENERIC_ALL.0, None)
            .map_err(|e| format!("CreateDesktopW: {e}"))?;
        SetThreadDesktop(desktop).map_err(|e| format!("SetThreadDesktop: {e}"))?;
        if GetProcessWindowStation()? != station
            || interactive(station)?
            || GetThreadDesktop(GetCurrentThreadId())? != desktop
        {
            return Err("refusing clipboard access outside isolated station and desktop".into());
        }
    }
    body()?;
    eprintln!("{DONE}");
    Ok(())
}

fn assert_denied(result: Result<(), PlatformError>) {
    assert_eq!(
        result,
        Err(PlatformError::new(
            PlatformOperation::ClipboardWrite,
            PlatformErrorKind::PermissionDenied
        ))
    );
}

pub fn denied() -> TestResult {
    // SAFETY: the isolated station handle deliberately lacks WINSTA_ACCESSCLIPBOARD.
    match unsafe { OpenClipboard(HWND::default()) } {
        Err(e) => assert_eq!(e.code(), ERROR_ACCESS_DENIED.to_hresult()),
        Ok(()) => return Err("unexpected clipboard access".into()),
    }
    assert_denied(WindowsActions.write_clipboard(&ClipboardContent::Text("denied".into())));
    Ok(())
}

fn open_empty() -> TestResult {
    // SAFETY: inspect only metadata under the lock. Never save/restore prior data.
    unsafe {
        OpenClipboard(HWND::default())?;
        if CountClipboardFormats() != 0 {
            CloseClipboard()?;
            return Err("non-interactive clipboard in use; refusing to overwrite it".into());
        }
    }
    Ok(())
}

pub fn held() -> TestResult {
    open_empty()?;
    // SAFETY: the holder lives until the writer joins. Both use the test desktop.
    unsafe {
        let id = GetCurrentThreadId();
        let worker = thread::spawn(move || {
            SetThreadDesktop(GetThreadDesktop(id)?)?;
            Ok::<_, windows::core::Error>(
                WindowsActions.write_clipboard(&ClipboardContent::Text("busy".into())),
            )
        })
        .join();
        CloseClipboard()?;
        assert_denied(worker.map_err(|_| "clipboard worker panic")??);
    }
    Ok(())
}

pub fn roundtrip(
    content: &ClipboardContent,
    matches: impl FnOnce() -> Result<bool, PlatformError>,
) -> TestResult {
    open_empty()?;
    // SAFETY: release our preflight lock before the provider acquires its own.
    unsafe { CloseClipboard()? };
    WindowsActions.write_clipboard(content)?;
    // SAFETY: the logon station can be shared with background processes. Do not
    // clear data if the sequence changed during readback, or on a mismatch.
    let written = unsafe { GetClipboardSequenceNumber() };
    if !matches()? {
        return Err("clipboard roundtrip mismatch".into());
    }
    unsafe {
        OpenClipboard(HWND::default())?;
        let unchanged = written == GetClipboardSequenceNumber();
        if unchanged {
            EmptyClipboard()?;
        }
        CloseClipboard()?;
        if !unchanged {
            return Err("clipboard changed during readback".into());
        }
    }
    Ok(())
}
