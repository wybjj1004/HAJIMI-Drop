//! Windows M2 system action providers: shortcuts (`IShellLinkW`), clipboard (`CF_UNICODETEXT` /
//! `CF_HDROP`), file properties/timestamps (`SetFileInformationByHandle`), guarded printing
//! (`ShellExecuteExW`), and direct no-shell process launch (`CreateProcessW`).
#![allow(unsafe_code)] // FFI is confined to this OS module; every COM/Win32 resource has a Drop guard.

use crate::{
    is_unsafe_external_path, ClipboardContent, ClipboardProvider, FilePropertiesProvider,
    FilePropertiesUpdate, OpenWithProvider, PlatformError, PlatformErrorKind as Kind,
    PlatformOperation as Op, PrintProvider, ShortcutProvider, ShortcutRequest,
};
use std::{
    collections::hash_map::RandomState,
    ffi::{c_void, OsStr, OsString},
    fs::{self, File, OpenOptions},
    hash::BuildHasher,
    io::{self, Read, Write},
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::OpenOptionsExt,
        io::FromRawHandle,
    },
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use windows::{
    core::{w, Error as WinError, Interface, HRESULT, PCWSTR, PWSTR},
    Win32::{
        Foundation::{
            CloseHandle, GetLastError, GlobalFree, BOOL, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND,
            ERROR_INVALID_PARAMETER, ERROR_PATH_NOT_FOUND, HANDLE, HGLOBAL, HWND, POINT,
            RPC_E_CHANGED_MODE, WIN32_ERROR,
        },
        Storage::FileSystem::{
            CreateFileW, FileBasicInfo, GetDriveTypeW, GetFileAttributesW,
            GetFileInformationByHandle, GetFinalPathNameByHandleW, MoveFileExW,
            SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY,
            FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, GETFINALPATHNAMEBYHANDLE_FLAGS,
            INVALID_FILE_ATTRIBUTES, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
            OPEN_EXISTING,
        },
        System::{
            Com::{
                CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, IPersistStream,
                IStream, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STATFLAG_NONAME, STATSTG,
                STGM_READ,
            },
            DataExchange::{
                CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
            },
            Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE},
            Ole::{CF_HDROP, CF_UNICODETEXT},
            Threading::{
                CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
            },
        },
        UI::Shell::{
            DragQueryFileW, IShellLinkW, ShellExecuteExW, ShellLink, DROPFILES, HDROP,
            SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, SLGP_RAWPATH,
        },
    },
};

#[link(name = "ole32")]
extern "system" {
    fn CreateStreamOnHGlobal(
        hglobal: HGLOBAL,
        fdeleteonrelease: BOOL,
        ppstm: *mut *mut c_void,
    ) -> HRESULT;

    fn GetHGlobalFromStream(pstm: *mut c_void, phglobal: *mut HGLOBAL) -> HRESULT;
}

const MAX_PATH_UTF16: usize = 32_000;
const MAX_CMD_LINE_UTF16: usize = 32_767;
const MAX_LINK_TEXT: usize = 32_768;
const MAX_SHORTCUT_BYTES: usize = 1024 * 1024;
// 修改点：适当放宽剪贴板打开争用重试窗口（总上限 ~500ms），仅对 ERROR_ACCESS_DENIED 重试，缓解 Windows 剪贴板监听器瞬时锁争用
const CLIPBOARD_OPEN_ATTEMPTS: usize = 25;
const CLIPBOARD_RETRY_DELAY: Duration = Duration::from_millis(20);
const WINDOWS_TO_UNIX_EPOCH_SECS: i128 = 11_644_473_600;
const TICKS_PER_SECOND: i128 = 10_000_000;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_RAMDISK: u32 = 6;

/// Standard MS-SHLLINK binary header (`HeaderSize == 0x4C` + `CLSID_ShellLink`).
pub const SHLLINK_HEADER: [u8; 20] = [
    0x4C, 0x00, 0x00, 0x00, // HeaderSize = 76
    0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x46, // CLSID_ShellLink
];

static TEMP_LNK_SEQ: AtomicU64 = AtomicU64::new(1);

const BLOCKED_PRINT_EXTENSIONS: &[&str] = &[
    "ade", "adp", "appx", "bat", "chm", "cmd", "com", "cpl", "dll", "drv", "exe", "hta", "img",
    "inf", "ins", "iso", "isp", "jar", "jnlp", "js", "jse", "lnk", "msc", "msi", "msix", "msp",
    "mst", "ocx", "pif", "pl", "ps1", "psd1", "psm1", "py", "rb", "reg", "scf", "scr", "sct", "sh",
    "shb", "shs", "sys", "url", "vb", "vbe", "vbs", "vhd", "vhdx", "wsc", "wsf", "wsh",
];

/// Shared blocklist of Windows shells, script hosts, interpreters, and LOLBins that MUST NOT be
/// launched through `OpenWith`. Re-exported from `hajimi-core` as the single source of truth.
pub use hajimi_core::planner::BLOCKED_OPEN_WITH_EXECUTABLES;

/// Stateless native Windows implementation of the 5 M2 system action provider traits.
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsActions;

fn error(op: Op, kind: Kind) -> PlatformError {
    PlatformError::new(op, kind)
}

fn os_error(op: Op, code: u32) -> PlatformError {
    let kind = match WIN32_ERROR(code) {
        ERROR_ACCESS_DENIED => Kind::PermissionDenied,
        ERROR_INVALID_PARAMETER => Kind::InvalidInput,
        _ => Kind::Io,
    };
    error(op, kind)
}

fn win_error(op: Op, err: WinError) -> PlatformError {
    let code = err.code().0 as u32;
    if code & 0xffff_0000 == 0x8007_0000 {
        os_error(op, code & 0xffff)
    } else {
        error(op, Kind::Unavailable)
    }
}

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn wide_non_empty(value: &OsStr, op: Op) -> Result<Vec<u16>, PlatformError> {
    let mut out: Vec<u16> = value.encode_wide().collect();
    if out.is_empty() || out.len() >= MAX_PATH_UTF16 || out.contains(&0) {
        return Err(error(op, Kind::InvalidInput));
    }
    out.push(0);
    Ok(out)
}

fn wide_allow_empty(value: &str, op: Op) -> Result<Vec<u16>, PlatformError> {
    if value.contains('\0') {
        return Err(error(op, Kind::InvalidInput));
    }
    let mut out: Vec<u16> = value.encode_utf16().collect();
    if out.len() >= MAX_PATH_UTF16 {
        return Err(error(op, Kind::InvalidInput));
    }
    out.push(0);
    Ok(out)
}

fn wide_to_os_string(buf: &[u16]) -> OsString {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..len])
}

/// Validates that `path` is a safe local drive-letter absolute path without UNC/device prefixes,
/// traversal (`..`/`.`), BiDi controls, illegal characters, or Windows reserved device names.
fn validate_local_path(path: &Path, allow_root: bool, op: Op) -> Result<String, PlatformError> {
    if is_unsafe_external_path(path) {
        return Err(error(op, Kind::InvalidInput));
    }
    let Some(raw) = path.to_str() else {
        return Err(error(op, Kind::InvalidInput));
    };
    let bytes = raw.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !matches!(bytes[2], b'\\' | b'/')
    {
        return Err(error(op, Kind::InvalidInput));
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err(error(op, Kind::InvalidInput));
    }
    if raw.len() == 3 {
        if allow_root {
            return Ok(format!("{}:\\", bytes[0] as char));
        }
        return Err(error(op, Kind::InvalidInput));
    }
    let rest = &raw[3..];
    for part in rest.split(['\\', '/']) {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.ends_with(['.', ' '])
            || part.chars().any(|ch| {
                ch.is_control()
                    || is_bidi_control(ch)
                    || matches!(ch, ':' | '<' | '>' | '"' | '|' | '?' | '*')
            })
            || hajimi_core::is_windows_reserved_name(part)
        {
            return Err(error(op, Kind::InvalidInput));
        }
    }
    let normalized = raw.replace('/', "\\");
    let _ = wide_non_empty(OsStr::new(&normalized), op)?;
    Ok(normalized)
}

fn query_attributes(path: &Path, op: Op) -> Result<Option<u32>, PlatformError> {
    let path_wide = wide_non_empty(path.as_os_str(), op)?;
    // SAFETY: `path_wide` is NUL-terminated UTF-16 and lives for the duration of the call.
    let attrs = unsafe { GetFileAttributesW(PCWSTR(path_wide.as_ptr())) };
    if attrs == INVALID_FILE_ATTRIBUTES {
        // SAFETY: immediately follows a failing GetFileAttributesW on this thread.
        let code = unsafe { GetLastError() };
        if code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND {
            return Ok(None);
        }
        return Err(os_error(op, code.0));
    }
    Ok(Some(attrs))
}

fn ensure_allowed_local_drive(path: &Path, op: Op) -> Result<(), PlatformError> {
    let Some(raw) = path.to_str() else {
        return Err(error(op, Kind::InvalidInput));
    };
    let bytes = raw.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !matches!(bytes[2], b'\\' | b'/')
    {
        return Err(error(op, Kind::InvalidInput));
    }
    let root = [u16::from(bytes[0]), u16::from(b':'), u16::from(b'\\'), 0];
    // SAFETY: `root` is a NUL-terminated UTF-16 drive root such as "C:\\\0".
    let drive_type = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    if !matches!(drive_type, DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK) {
        return Err(error(op, Kind::InvalidInput));
    }
    Ok(())
}

/// Checks `path` and every ancestor from drive root downward to reject remote/non-local drives
/// and any reparse point. When `must_exist` is `true`, `path` and every ancestor must exist;
/// returns `path`'s attributes.
fn ensure_no_reparse_in_chain(
    path: &Path,
    must_exist: bool,
    op: Op,
) -> Result<Option<u32>, PlatformError> {
    ensure_allowed_local_drive(path, op)?;
    let mut chain: Vec<&Path> = path.ancestors().collect();
    chain.reverse();
    let mut leaf_attrs = None;
    for (index, node) in chain.iter().enumerate() {
        let is_leaf = index + 1 == chain.len();
        match query_attributes(node, op)? {
            Some(attrs) => {
                if attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                    return Err(error(op, Kind::InvalidInput));
                }
                if !is_leaf && attrs & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
                    return Err(error(op, Kind::InvalidInput));
                }
                if is_leaf {
                    leaf_attrs = Some(attrs);
                }
            }
            None => {
                if must_exist {
                    return Err(error(op, Kind::Io));
                }
            }
        }
    }
    Ok(leaf_attrs)
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0 .0.is_null() {
            // SAFETY: uniquely owns a valid Win32 handle returned by CreateFileW or CreateProcessW.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct StaGuard {
    uninit: bool,
}

impl StaGuard {
    fn init(op: Op) -> Result<Self, PlatformError> {
        // SAFETY: initializes STA on this dedicated thread; RPC_E_CHANGED_MODE must not call CoUninitialize.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Ok(Self { uninit: true })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self { uninit: false })
        } else {
            Err(win_error(op, WinError::from_hresult(hr)))
        }
    }
}

impl Drop for StaGuard {
    fn drop(&mut self) {
        if self.uninit {
            // SAFETY: paired 1:1 with a successful CoInitializeEx on this thread after COM objects drop.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn run_on_sta_thread<T: Send + 'static>(
    op: Op,
    task: impl FnOnce() -> Result<T, PlatformError> + Send + 'static,
) -> Result<T, PlatformError> {
    std::thread::Builder::new()
        .name("actions-com".into())
        .spawn(move || {
            let _sta = StaGuard::init(op)?;
            task()
        })
        .map_err(|_| error(op, Kind::Unavailable))?
        .join()
        .map_err(|_| error(op, Kind::Unavailable))?
}

struct TempFileGuard(Option<PathBuf>);

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

// ---------------------------------------------------------------------------
// 1. ShortcutProvider (COM IShellLinkW + IPersistStream in-memory + atomic MoveFileExW)
// ---------------------------------------------------------------------------

impl ShortcutProvider for WindowsActions {
    fn render_shortcut_bytes(
        &self,
        target: &Path,
        arguments: &str,
        description: &str,
        working_dir: Option<&Path>,
    ) -> Result<Vec<u8>, PlatformError> {
        let op = Op::ShortcutCreate;
        let target_norm = validate_local_path(target, true, op)?;
        // Reject `%` so IShellLinkW::SetPath can never expand environment variables.
        if target_norm.contains('%') {
            return Err(error(op, Kind::InvalidInput));
        }

        if arguments
            .chars()
            .any(|c| matches!(c, '\0' | '\r' | '\n') || is_bidi_control(c))
            || description
                .chars()
                .any(|c| matches!(c, '\0' | '\r' | '\n') || is_bidi_control(c))
        {
            return Err(error(op, Kind::InvalidInput));
        }

        // Target must exist locally with no reparse point anywhere in its path chain.
        let target_path = PathBuf::from(&target_norm);
        let _ = ensure_no_reparse_in_chain(&target_path, true, op)?;

        let working_dir_wide = match working_dir {
            Some(dir) => {
                let dir_norm = validate_local_path(dir, true, op)?;
                if dir_norm.contains('%') {
                    return Err(error(op, Kind::InvalidInput));
                }
                let dir_path = PathBuf::from(&dir_norm);
                let dir_attrs = ensure_no_reparse_in_chain(&dir_path, true, op)?
                    .ok_or_else(|| error(op, Kind::Io))?;
                if dir_attrs & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
                    return Err(error(op, Kind::InvalidInput));
                }
                Some(wide_non_empty(OsStr::new(&dir_norm), op)?)
            }
            None => None,
        };

        let target_wide = wide_non_empty(OsStr::new(&target_norm), op)?;
        let args_wide = if arguments.is_empty() {
            None
        } else {
            Some(wide_allow_empty(arguments, op)?)
        };
        let desc_wide = if description.is_empty() {
            None
        } else {
            Some(wide_allow_empty(description, op)?)
        };

        run_on_sta_thread(op, move || {
            // SAFETY: STA COM is active on this thread; COM interfaces drop before StaGuard;
            // all UTF-16 buffers are NUL-terminated and live through the calls; stream owns its
            // HGLOBAL (`fDeleteOnRelease = TRUE`) and frees it automatically on drop.
            unsafe {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| win_error(op, e))?;
                link.SetPath(PCWSTR(target_wide.as_ptr()))
                    .map_err(|e| win_error(op, e))?;
                if let Some(args) = &args_wide {
                    link.SetArguments(PCWSTR(args.as_ptr()))
                        .map_err(|e| win_error(op, e))?;
                }
                if let Some(desc) = &desc_wide {
                    link.SetDescription(PCWSTR(desc.as_ptr()))
                        .map_err(|e| win_error(op, e))?;
                }
                if let Some(work_dir) = &working_dir_wide {
                    link.SetWorkingDirectory(PCWSTR(work_dir.as_ptr()))
                        .map_err(|e| win_error(op, e))?;
                }

                let mut raw_stream: *mut c_void = std::ptr::null_mut();
                CreateStreamOnHGlobal(HGLOBAL::default(), BOOL(1), &mut raw_stream)
                    .ok()
                    .map_err(|e| win_error(op, e))?;
                if raw_stream.is_null() {
                    return Err(error(op, Kind::Unavailable));
                }
                let stream = IStream::from_raw(raw_stream);

                let persist: IPersistStream = link.cast().map_err(|e| win_error(op, e))?;
                persist.Save(&stream, true).map_err(|e| win_error(op, e))?;

                let mut stat = STATSTG::default();
                stream
                    .Stat(&mut stat, STATFLAG_NONAME)
                    .map_err(|e| win_error(op, e))?;
                let logical_len = usize::try_from(stat.cbSize).map_err(|_| error(op, Kind::Io))?;
                if logical_len < SHLLINK_HEADER.len() || logical_len > MAX_SHORTCUT_BYTES {
                    return Err(error(op, Kind::Io));
                }

                let mut hglobal = HGLOBAL::default();
                GetHGlobalFromStream(stream.as_raw(), &mut hglobal)
                    .ok()
                    .map_err(|e| win_error(op, e))?;
                if hglobal.0.is_null() {
                    return Err(error(op, Kind::Unavailable));
                }
                let alloc_len = GlobalSize(hglobal);
                if logical_len > alloc_len {
                    return Err(error(op, Kind::Io));
                }
                let lock = GlobalLockGuard::lock(hglobal, op)?;
                let bytes = std::slice::from_raw_parts(lock.ptr.cast::<u8>(), logical_len).to_vec();
                drop(lock);
                if !bytes.starts_with(&SHLLINK_HEADER) {
                    return Err(error(op, Kind::Io));
                }
                Ok(bytes)
            }
        })
    }

    fn create_shortcut(&self, request: &ShortcutRequest<'_>) -> Result<(), PlatformError> {
        let op = Op::ShortcutCreate;
        let link_norm = validate_local_path(request.link_path, false, op)?;
        let link_path = PathBuf::from(&link_norm);
        let has_lnk_ext = link_path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
        if !has_lnk_ext {
            return Err(error(op, Kind::InvalidInput));
        }

        // Parent directory must exist, be a real directory, and have no reparse ancestors.
        let parent = link_path
            .parent()
            .ok_or_else(|| error(op, Kind::InvalidInput))?;
        let parent_attrs =
            ensure_no_reparse_in_chain(parent, true, op)?.ok_or_else(|| error(op, Kind::Io))?;
        if parent_attrs & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
            return Err(error(op, Kind::InvalidInput));
        }

        check_shortcut_destination(&link_path, request.overwrite, op)?;

        let lnk_bytes = self.render_shortcut_bytes(
            request.target,
            request.arguments,
            request.description,
            request.working_dir,
        )?;

        let (temp_path, mut temp_file) = create_exclusive_temp_shortcut(parent, op)?;
        let mut temp_guard = TempFileGuard::new(temp_path.clone());
        temp_file
            .write_all(&lnk_bytes)
            .and_then(|_| temp_file.sync_all())
            .map_err(|_| error(op, Kind::Io))?;
        drop(temp_file);

        // Re-check destination immediately before atomic publish to minimize TOCTOU window.
        let _ = ensure_no_reparse_in_chain(parent, true, op)?;
        check_shortcut_destination(&link_path, request.overwrite, op)?;

        let temp_pub_wide = wide_non_empty(temp_path.as_os_str(), op)?;
        let link_wide = wide_non_empty(link_path.as_os_str(), op)?;
        let flags = if request.overwrite {
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
        } else {
            MOVEFILE_WRITE_THROUGH
        };
        // SAFETY: both UTF-16 paths are NUL-terminated and live for MoveFileExW.
        unsafe {
            MoveFileExW(
                PCWSTR(temp_pub_wide.as_ptr()),
                PCWSTR(link_wide.as_ptr()),
                flags,
            )
        }
        .map_err(|e| win_error(op, e))?;
        temp_guard.disarm();
        Ok(())
    }
}

fn create_exclusive_temp_shortcut(parent: &Path, op: Op) -> Result<(PathBuf, File), PlatformError> {
    let pid = std::process::id();
    for _ in 0..8 {
        let seq = TEMP_LNK_SEQ.fetch_add(1, Ordering::Relaxed);
        let rand_a = RandomState::new().hash_one((pid, seq));
        let rand_b = RandomState::new().hash_one((seq, rand_a));
        let candidate = parent.join(format!(
            ".hajimi-lnk-{pid}-{seq}-{rand_a:016x}{rand_b:016x}.tmp"
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(error(op, Kind::Io)),
        }
    }
    Err(error(op, Kind::Io))
}

fn check_shortcut_destination(
    link_path: &Path,
    overwrite: bool,
    op: Op,
) -> Result<(), PlatformError> {
    if let Some(attrs) = query_attributes(link_path, op)? {
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
            return Err(error(op, Kind::InvalidInput));
        }
        if !overwrite {
            return Err(error(op, Kind::Io));
        }
        // Refuse to overwrite a foreign non-shortcut file masquerading with a `.lnk` extension.
        if !has_shell_link_magic(link_path, op)? {
            return Err(error(op, Kind::InvalidInput));
        }
    }
    Ok(())
}

/// Checks the standard MS-SHLLINK binary header (`HeaderSize == 0x4C` + `CLSID_ShellLink`).
fn has_shell_link_magic(path: &Path, op: Op) -> Result<bool, PlatformError> {
    let path_wide = wide_non_empty(path.as_os_str(), op)?;
    // SAFETY: NUL-terminated UTF-16 path; OPEN_EXISTING + FILE_FLAG_OPEN_REPARSE_POINT never follows reparse points.
    let raw_handle = unsafe {
        CreateFileW(
            PCWSTR(path_wide.as_ptr()),
            0x8000_0000, // GENERIC_READ
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|e| win_error(op, e))?;
    // SAFETY: `raw_handle` is uniquely owned and transferred directly to `File` for RAII close.
    let mut file = unsafe { File::from_raw_handle(raw_handle.0) };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `raw_handle` stays valid while `file` is alive and `info` is writable stack memory.
    unsafe { GetFileInformationByHandle(raw_handle, &mut info) }.map_err(|e| win_error(op, e))?;
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err(error(op, Kind::InvalidInput));
    }
    let mut buf = [0u8; 20];
    let mut read = 0usize;
    while read < buf.len() {
        match file.read(&mut buf[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(_) => return Err(error(op, Kind::Io)),
        }
    }
    Ok(read == SHLLINK_HEADER.len() && buf == SHLLINK_HEADER)
}

/// Reads `(target, arguments, description)` from an existing local `.lnk` file without following
/// reparse points. Intended for verification and ownership inspection.
pub fn read_shortcut_target(link_path: &Path) -> Result<(PathBuf, String, String), PlatformError> {
    let op = Op::ShortcutCreate;
    let link_norm = validate_local_path(link_path, false, op)?;
    let normalized = PathBuf::from(&link_norm);
    let attrs =
        ensure_no_reparse_in_chain(&normalized, true, op)?.ok_or_else(|| error(op, Kind::Io))?;
    if attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
        return Err(error(op, Kind::InvalidInput));
    }
    let link_wide = wide_non_empty(normalized.as_os_str(), op)?;
    run_on_sta_thread(op, move || {
        // SAFETY: STA COM is active; COM interfaces drop before StaGuard; buffers are writable.
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|e| win_error(op, e))?;
            let persist: IPersistFile = link.cast().map_err(|e| win_error(op, e))?;
            persist
                .Load(PCWSTR(link_wide.as_ptr()), STGM_READ)
                .map_err(|e| win_error(op, e))?;
            let mut target_buf = vec![0u16; MAX_LINK_TEXT];
            link.GetPath(&mut target_buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
                .map_err(|e| win_error(op, e))?;
            let mut args_buf = vec![0u16; MAX_LINK_TEXT];
            link.GetArguments(&mut args_buf)
                .map_err(|e| win_error(op, e))?;
            let mut desc_buf = vec![0u16; MAX_LINK_TEXT];
            link.GetDescription(&mut desc_buf)
                .map_err(|e| win_error(op, e))?;
            Ok((
                PathBuf::from(wide_to_os_string(&target_buf)),
                wide_to_os_string(&args_buf).to_string_lossy().into_owned(),
                wide_to_os_string(&desc_buf).to_string_lossy().into_owned(),
            ))
        }
    })
}

// ---------------------------------------------------------------------------
// 2. ClipboardProvider (OpenClipboard / EmptyClipboard / SetClipboardData RAII)
// ---------------------------------------------------------------------------

// A null HWND can let another null-HWND opener take over the same lock and
// leaves EmptyClipboard without an owner for SetClipboardData. Give each write
// its own message-only window, even on CLI threads without an application HWND.
struct ClipboardOwner(HWND);

#[link(name = "user32")]
extern "system" {
    fn CreateWindowExW(
        ex_style: u32,
        class: PCWSTR,
        title: PCWSTR,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: HWND,
        menu: *mut c_void,
        instance: *mut c_void,
        param: *const c_void,
    ) -> HWND;
    fn DestroyWindow(window: HWND) -> BOOL;
}

impl ClipboardOwner {
    fn new(op: Op) -> Result<Self, PlatformError> {
        const HWND_MESSAGE: HWND = HWND(-3isize as *mut c_void);
        // SAFETY: STATIC is a predefined class; there is no callback or borrowed state.
        let window = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                PCWSTR::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if window.0.is_null() {
            return Err(win_error(op, WinError::from_win32()));
        }
        Ok(Self(window))
    }
}

impl Drop for ClipboardOwner {
    fn drop(&mut self) {
        // SAFETY: owned by this thread and destroyed only after CloseClipboard.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open(op: Op, owner: HWND) -> Result<Self, PlatformError> {
        let mut last_err = None;
        for attempt in 0..CLIPBOARD_OPEN_ATTEMPTS {
            // SAFETY: the writer keeps its owner alive; reads need no owner.
            match unsafe { OpenClipboard(owner) } {
                Ok(()) => return Ok(Self),
                Err(err) => {
                    // Both contention and insufficient station access can yield access denied.
                    let is_busy = err.code() == ERROR_ACCESS_DENIED.to_hresult();
                    last_err = Some(err);
                    if is_busy && attempt + 1 < CLIPBOARD_OPEN_ATTEMPTS {
                        std::thread::sleep(CLIPBOARD_RETRY_DELAY);
                    } else {
                        break;
                    }
                }
            }
        }
        Err(match last_err {
            Some(err) => win_error(op, err),
            None => error(op, Kind::Unavailable),
        })
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: only instantiated after a successful OpenClipboard on this thread.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

struct GlobalAllocGuard(Option<HGLOBAL>);

impl GlobalAllocGuard {
    fn alloc_and_copy(bytes: &[u8], op: Op) -> Result<Self, PlatformError> {
        if bytes.is_empty() {
            return Err(error(op, Kind::InvalidInput));
        }
        // SAFETY: allocates moveable global memory of `bytes.len()`; freed in Drop unless disarmed.
        let handle =
            unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }.map_err(|e| win_error(op, e))?;
        let guard = Self(Some(handle));
        {
            let lock = GlobalLockGuard::lock(handle, op)?;
            // SAFETY: `lock.ptr()` is writable for `bytes.len()` bytes and does not overlap `bytes`.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), lock.ptr.cast::<u8>(), bytes.len());
            }
        }
        Ok(guard)
    }

    fn raw_handle(&self) -> HANDLE {
        match self.0 {
            Some(h) => HANDLE(h.0),
            None => HANDLE::default(),
        }
    }

    /// Transfers ownership of the `HGLOBAL` to Windows after `SetClipboardData` succeeds.
    fn transfer_to_os(&mut self) {
        self.0 = None;
    }
}

impl Drop for GlobalAllocGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            // SAFETY: caller still owns this unlocked HGLOBAL because SetClipboardData did not take it.
            unsafe {
                let _ = GlobalFree(handle);
            }
        }
    }
}

struct GlobalLockGuard {
    handle: HGLOBAL,
    ptr: *mut c_void,
}

impl GlobalLockGuard {
    fn lock(handle: HGLOBAL, op: Op) -> Result<Self, PlatformError> {
        // SAFETY: `handle` is a valid HGLOBAL; paired with GlobalUnlock in Drop.
        let ptr = unsafe { GlobalLock(handle) };
        if ptr.is_null() {
            return Err(error(op, Kind::Unavailable));
        }
        Ok(Self { handle, ptr })
    }
}

impl Drop for GlobalLockGuard {
    fn drop(&mut self) {
        // SAFETY: paired 1:1 with a successful GlobalLock on `self.handle`.
        unsafe {
            let _ = GlobalUnlock(self.handle);
        }
    }
}

impl ClipboardProvider for WindowsActions {
    fn write_clipboard(&self, content: &ClipboardContent) -> Result<(), PlatformError> {
        let op = Op::ClipboardWrite;
        let (format, payload) = match content {
            ClipboardContent::Text(text) => {
                if text.contains('\0') {
                    return Err(error(op, Kind::InvalidInput));
                }
                let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0u16)).collect();
                let mut bytes = Vec::with_capacity(units.len().saturating_mul(2));
                for unit in units {
                    bytes.extend_from_slice(&unit.to_le_bytes());
                }
                (u32::from(CF_UNICODETEXT.0), bytes)
            }
            ClipboardContent::Files(paths) => {
                if paths.is_empty() {
                    return Err(error(op, Kind::InvalidInput));
                }
                let mut utf16_list = Vec::new();
                for path in paths {
                    let norm = validate_local_path(path, false, op)?;
                    let _ = ensure_no_reparse_in_chain(Path::new(&norm), false, op)?;
                    utf16_list.extend(norm.encode_utf16());
                    utf16_list.push(0);
                }
                // Double-NUL terminator required by CF_HDROP.
                utf16_list.push(0);

                let dropfiles = DROPFILES {
                    pFiles: std::mem::size_of::<DROPFILES>() as u32,
                    pt: POINT { x: 0, y: 0 },
                    fNC: BOOL(0),
                    fWide: BOOL(1),
                };
                let mut bytes = Vec::with_capacity(
                    std::mem::size_of::<DROPFILES>() + utf16_list.len().saturating_mul(2),
                );
                // SAFETY: `DROPFILES` is a plain C POD struct fully initialized above.
                let header = unsafe {
                    std::slice::from_raw_parts(
                        (&dropfiles as *const DROPFILES).cast::<u8>(),
                        std::mem::size_of::<DROPFILES>(),
                    )
                };
                bytes.extend_from_slice(header);
                for unit in utf16_list {
                    bytes.extend_from_slice(&unit.to_le_bytes());
                }
                (u32::from(CF_HDROP.0), bytes)
            }
        };

        let mut alloc = GlobalAllocGuard::alloc_and_copy(&payload, op)?;
        let owner = ClipboardOwner::new(op)?;
        let _clipboard = ClipboardGuard::open(op, owner.0)?;
        // SAFETY: clipboard is open and owned by `_clipboard`.
        unsafe { EmptyClipboard() }.map_err(|e| win_error(op, e))?;
        // SAFETY: clipboard is open and `alloc` holds an unlocked GMEM_MOVEABLE buffer;
        // ownership transfers to Windows ONLY when SetClipboardData returns Ok.
        unsafe { SetClipboardData(format, alloc.raw_handle()) }.map_err(|e| win_error(op, e))?;
        alloc.transfer_to_os();
        Ok(())
    }
}

/// Reads current `CF_UNICODETEXT` from the Windows clipboard (`Ok(None)` if absent).
pub fn read_clipboard_text() -> Result<Option<String>, PlatformError> {
    let op = Op::ClipboardWrite;
    let _clipboard = ClipboardGuard::open(op, HWND::default())?;
    // SAFETY: clipboard is open; returned handle is owned by the OS and must NOT be freed.
    let handle = match unsafe { GetClipboardData(u32::from(CF_UNICODETEXT.0)) } {
        Ok(h) if !h.is_invalid() && !h.0.is_null() => HGLOBAL(h.0),
        _ => return Ok(None),
    };
    // SAFETY: `handle` is a valid clipboard global memory handle while clipboard remains open.
    let byte_len = unsafe { GlobalSize(handle) };
    let unit_len = byte_len / 2;
    if unit_len == 0 {
        return Ok(Some(String::new()));
    }
    let lock = GlobalLockGuard::lock(handle, op)?;
    // SAFETY: locked buffer is readable for `byte_len` bytes until `lock` drops.
    let raw_bytes = unsafe { std::slice::from_raw_parts(lock.ptr.cast::<u8>(), unit_len * 2) };
    let mut units = Vec::with_capacity(unit_len);
    // 修改点(S6-02): 按 rust 1.93 Clippy 要求改为 as_chunks::<2>()
    for pair in raw_bytes.as_chunks::<2>().0 {
        let u = u16::from_le_bytes([pair[0], pair[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    Ok(Some(String::from_utf16_lossy(&units)))
}

/// Reads current `CF_HDROP` file list from the Windows clipboard (`Ok(None)` if absent).
pub fn read_clipboard_files() -> Result<Option<Vec<PathBuf>>, PlatformError> {
    let op = Op::ClipboardWrite;
    let _clipboard = ClipboardGuard::open(op, HWND::default())?;
    // SAFETY: clipboard is open; returned HDROP handle is owned by the OS and must NOT be freed.
    let handle = match unsafe { GetClipboardData(u32::from(CF_HDROP.0)) } {
        Ok(h) if !h.is_invalid() && !h.0.is_null() => HDROP(h.0),
        _ => return Ok(None),
    };
    // SAFETY: valid HDROP while clipboard is open; 0xFFFF_FFFF queries the file count.
    let count = unsafe { DragQueryFileW(handle, u32::MAX, None) };
    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        // SAFETY: queries required UTF-16 character length (excluding NUL) for entry `idx`.
        let chars = unsafe { DragQueryFileW(handle, idx, None) };
        if chars == 0 {
            continue;
        }
        let mut buf = vec![0u16; chars as usize + 1];
        // SAFETY: `buf` has capacity `chars + 1` including NUL terminator.
        let written = unsafe { DragQueryFileW(handle, idx, Some(&mut buf)) };
        if written > 0 {
            out.push(PathBuf::from(wide_to_os_string(&buf[..written as usize])));
        }
    }
    Ok(Some(out))
}

// ---------------------------------------------------------------------------
// 3. FilePropertiesProvider (handle-bound SetFileInformationByHandle)
// ---------------------------------------------------------------------------

/// Converts Unix epoch seconds to Windows 100-nanosecond FILETIME ticks since 1601-01-01 UTC.
/// Rejects timestamps on or before 1601-01-01T00:00:00Z and values overflowing signed `i64`.
pub fn unix_seconds_to_windows_ticks(unix_seconds: i64) -> Result<i64, PlatformError> {
    let op = Op::FileProperties;
    let win_secs = i128::from(unix_seconds)
        .checked_add(WINDOWS_TO_UNIX_EPOCH_SECS)
        .ok_or_else(|| error(op, Kind::InvalidInput))?;
    if win_secs <= 0 {
        return Err(error(op, Kind::InvalidInput));
    }
    let ticks = win_secs
        .checked_mul(TICKS_PER_SECOND)
        .ok_or_else(|| error(op, Kind::InvalidInput))?;
    if ticks <= 0 || ticks > i128::from(i64::MAX) {
        return Err(error(op, Kind::InvalidInput));
    }
    Ok(ticks as i64)
}

impl FilePropertiesProvider for WindowsActions {
    fn change_properties(
        &self,
        path: &Path,
        update: &FilePropertiesUpdate,
    ) -> Result<(), PlatformError> {
        let op = Op::FileProperties;
        if update.is_empty() {
            return Err(error(op, Kind::InvalidInput));
        }
        let last_write_ticks = match update.modified_unix_seconds {
            Some(secs) => unix_seconds_to_windows_ticks(secs)?,
            None => 0,
        };
        let norm = validate_local_path(path, false, op)?;
        let normalized = PathBuf::from(&norm);
        let _ = ensure_no_reparse_in_chain(&normalized, true, op)?;

        let path_wide = wide_non_empty(normalized.as_os_str(), op)?;
        // SAFETY: NUL-terminated UTF-16 path; OPEN_EXISTING + FILE_FLAG_OPEN_REPARSE_POINT never
        // follows symlinks/junctions, and FILE_WRITE_ATTRIBUTES succeeds even on read-only files.
        let handle = OwnedHandle(
            unsafe {
                CreateFileW(
                    PCWSTR(path_wide.as_ptr()),
                    FILE_READ_ATTRIBUTES.0 | FILE_WRITE_ATTRIBUTES.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                    None,
                )
            }
            .map_err(|e| win_error(op, e))?,
        );

        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `handle` is open and valid; `info` is stack-allocated writable memory.
        unsafe { GetFileInformationByHandle(handle.0, &mut info) }.map_err(|e| win_error(op, e))?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(error(op, Kind::InvalidInput));
        }

        let new_attrs = if update.read_only.is_some() || update.hidden.is_some() {
            let mut attrs = info.dwFileAttributes;
            if let Some(ro) = update.read_only {
                if ro {
                    attrs |= FILE_ATTRIBUTE_READONLY.0;
                } else {
                    attrs &= !FILE_ATTRIBUTE_READONLY.0;
                }
            }
            if let Some(hidden) = update.hidden {
                if hidden {
                    attrs |= FILE_ATTRIBUTE_HIDDEN.0;
                } else {
                    attrs &= !FILE_ATTRIBUTE_HIDDEN.0;
                }
            }
            if attrs & !FILE_ATTRIBUTE_NORMAL.0 != 0 {
                attrs &= !FILE_ATTRIBUTE_NORMAL.0;
            }
            if attrs == 0 {
                FILE_ATTRIBUTE_NORMAL.0
            } else {
                attrs
            }
        } else {
            // Zero tells FileBasicInfo to preserve existing attributes unchanged.
            0
        };

        let basic = FILE_BASIC_INFO {
            CreationTime: 0,
            LastAccessTime: 0,
            LastWriteTime: last_write_ticks,
            ChangeTime: 0,
            FileAttributes: new_attrs,
        };
        // SAFETY: `handle` has FILE_WRITE_ATTRIBUTES and `basic` matches FileBasicInfo size.
        unsafe {
            SetFileInformationByHandle(
                handle.0,
                FileBasicInfo,
                (&basic as *const FILE_BASIC_INFO).cast::<c_void>(),
                std::mem::size_of::<FILE_BASIC_INFO>() as u32,
            )
        }
        .map_err(|e| win_error(op, e))?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 4. PrintProvider (strict blocklist + ShellExecuteExW("print"))
// ---------------------------------------------------------------------------

/// Validates that `path` is a safe, existing, non-reparse, non-directory, non-executable file
/// before dispatching to the OS print verb.
pub fn validate_print_target(path: &Path) -> Result<PathBuf, PlatformError> {
    let op = Op::Print;
    let norm = validate_local_path(path, false, op)?;
    let normalized = PathBuf::from(&norm);
    let Some(ext) = normalized.extension().and_then(OsStr::to_str) else {
        return Err(error(op, Kind::InvalidInput));
    };
    if ext.is_empty()
        || BLOCKED_PRINT_EXTENSIONS
            .iter()
            .any(|blocked| ext.eq_ignore_ascii_case(blocked))
    {
        return Err(error(op, Kind::InvalidInput));
    }
    let attrs =
        ensure_no_reparse_in_chain(&normalized, true, op)?.ok_or_else(|| error(op, Kind::Io))?;
    if attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
        return Err(error(op, Kind::InvalidInput));
    }
    Ok(normalized)
}

impl PrintProvider for WindowsActions {
    fn print_file(&self, path: &Path) -> Result<(), PlatformError> {
        let op = Op::Print;
        let normalized = validate_print_target(path)?;
        let verb_wide = wide_non_empty(OsStr::new("print"), op)?;
        let file_wide = wide_non_empty(normalized.as_os_str(), op)?;

        run_on_sta_thread(op, move || {
            let mut info = SHELLEXECUTEINFOW {
                cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
                lpVerb: PCWSTR(verb_wide.as_ptr()),
                lpFile: PCWSTR(file_wide.as_ptr()),
                lpDirectory: PCWSTR::null(),
                nShow: 0, // SW_HIDE
                ..Default::default()
            };
            // SAFETY: STA COM is initialized; all PCWSTR pointers in `info` point to live
            // NUL-terminated UTF-16 buffers for the full synchronous ShellExecuteExW call.
            unsafe { ShellExecuteExW(&mut info) }.map_err(|e| win_error(op, e))
        })
    }
}

// ---------------------------------------------------------------------------
// 5. OpenWithProvider (direct CreateProcessW, zero shell, strict quoting)
// ---------------------------------------------------------------------------

fn final_path_by_handle(handle: HANDLE, op: Op) -> Result<String, PlatformError> {
    let mut buf = vec![0u16; 512];
    loop {
        // SAFETY: `handle` is a live Win32 file handle; `buf` is writable for `buf.len()` u16s.
        let len = unsafe {
            GetFinalPathNameByHandleW(handle, &mut buf, GETFINALPATHNAMEBYHANDLE_FLAGS(0))
        } as usize;
        if len == 0 {
            return Err(error(op, Kind::InvalidInput));
        }
        if len < buf.len() {
            return String::from_utf16(&buf[..len]).map_err(|_| error(op, Kind::InvalidInput));
        }
        if len > MAX_PATH_UTF16 {
            return Err(error(op, Kind::InvalidInput));
        }
        buf.resize(len + 1, 0);
    }
}

/// Validates that the kernel-resolved canonical path (`\\?\X:\...`) matches `requested_norm`
/// (blocking 8.3 short names like `POWERS~1.EXE` and ancestor reparse swaps) and that its
/// canonical filename is an allowed `.exe` outside [`BLOCKED_OPEN_WITH_EXECUTABLES`].
pub fn verify_canonical_executable_path(
    requested_norm: &str,
    final_path_with_prefix: &str,
) -> Result<PathBuf, PlatformError> {
    let op = Op::OpenWith;
    let Some(canonical_str) = final_path_with_prefix.strip_prefix(r"\\?\") else {
        return Err(error(op, Kind::InvalidInput));
    };
    let bytes = canonical_str.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return Err(error(op, Kind::InvalidInput));
    }
    if canonical_str.trim_end_matches('\\').to_lowercase()
        != requested_norm.trim_end_matches('\\').to_lowercase()
    {
        return Err(error(op, Kind::InvalidInput));
    }
    let canonical = PathBuf::from(canonical_str);
    let Some(ext) = canonical.extension().and_then(OsStr::to_str) else {
        return Err(error(op, Kind::InvalidInput));
    };
    if !ext.eq_ignore_ascii_case("exe") {
        return Err(error(op, Kind::InvalidInput));
    }
    let Some(file_name) = canonical.file_name().and_then(OsStr::to_str) else {
        return Err(error(op, Kind::InvalidInput));
    };
    if BLOCKED_OPEN_WITH_EXECUTABLES
        .iter()
        .any(|blocked| file_name.eq_ignore_ascii_case(blocked))
    {
        return Err(error(op, Kind::InvalidInput));
    }
    Ok(canonical)
}

/// Selects a safe working directory for `open_with` (`executable`'s parent directory, never the
/// untrusted target document's directory).
pub fn open_with_working_dir(executable: &Path) -> Option<&Path> {
    executable.parent()
}

/// Validates that `executable` is an existing local `.exe` without reparse points, 8.3 short-name
/// aliases, or blocked shell/script/LOLBin interpreter names.
pub fn validate_open_with_executable(executable: &Path) -> Result<PathBuf, PlatformError> {
    let op = Op::OpenWith;
    let norm = validate_local_path(executable, false, op)?;
    let normalized = PathBuf::from(&norm);
    let Some(ext) = normalized.extension().and_then(OsStr::to_str) else {
        return Err(error(op, Kind::InvalidInput));
    };
    if !ext.eq_ignore_ascii_case("exe") {
        return Err(error(op, Kind::InvalidInput));
    }
    let Some(file_name) = normalized.file_name().and_then(OsStr::to_str) else {
        return Err(error(op, Kind::InvalidInput));
    };
    if BLOCKED_OPEN_WITH_EXECUTABLES
        .iter()
        .any(|blocked| file_name.eq_ignore_ascii_case(blocked))
    {
        return Err(error(op, Kind::InvalidInput));
    }
    let attrs =
        ensure_no_reparse_in_chain(&normalized, true, op)?.ok_or_else(|| error(op, Kind::Io))?;
    if attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
        return Err(error(op, Kind::InvalidInput));
    }

    let path_wide = wide_non_empty(normalized.as_os_str(), op)?;
    // SAFETY: NUL-terminated UTF-16 path; OPEN_EXISTING + FILE_FLAG_OPEN_REPARSE_POINT never
    // follows symlinks/reparse points; returned handle is owned by `OwnedHandle`.
    let handle = OwnedHandle(
        unsafe {
            CreateFileW(
                PCWSTR(path_wide.as_ptr()),
                FILE_READ_ATTRIBUTES.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .map_err(|e| win_error(op, e))?,
    );

    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: `handle` is live and `info` is writable stack memory.
    unsafe { GetFileInformationByHandle(handle.0, &mut info) }.map_err(|e| win_error(op, e))?;
    if info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
        return Err(error(op, Kind::InvalidInput));
    }

    let final_path = final_path_by_handle(handle.0, op)?;
    verify_canonical_executable_path(&norm, &final_path)
}

/// Escapes one argument according to Microsoft's `CommandLineToArgvW` rules.
fn quote_windows_arg(out: &mut Vec<u16>, arg: &str) {
    out.push(u16::from(b'"'));
    let mut slashes = 0usize;
    for unit in arg.encode_utf16() {
        if unit == u16::from(b'\\') {
            slashes += 1;
            continue;
        }
        // 修改点(S6-02): 按 rust 1.93 Clippy 要求改为 repeat_n
        if unit == u16::from(b'"') {
            out.extend(std::iter::repeat_n(u16::from(b'\\'), slashes * 2 + 1));
            out.push(unit);
            slashes = 0;
        } else {
            out.extend(std::iter::repeat_n(u16::from(b'\\'), slashes));
            out.push(unit);
            slashes = 0;
        }
    }
    out.extend(std::iter::repeat_n(u16::from(b'\\'), slashes * 2));
    out.push(u16::from(b'"'));
}

/// Builds a NUL-terminated UTF-16 Windows command line for `CreateProcessW` with strict
/// `CommandLineToArgvW` quoting for `executable`, each argument, and `target`.
pub fn format_windows_command_line(
    executable: &Path,
    arguments: &[String],
    target: &Path,
) -> Result<Vec<u16>, PlatformError> {
    let op = Op::OpenWith;
    let exe_norm = validate_local_path(executable, false, op)?;
    let target_norm = validate_local_path(target, false, op)?;
    for arg in arguments {
        if arg
            .chars()
            .any(|ch| matches!(ch, '\0' | '\r' | '\n') || is_bidi_control(ch))
        {
            return Err(error(op, Kind::InvalidInput));
        }
    }

    let mut cmd = Vec::new();
    quote_windows_arg(&mut cmd, &exe_norm);
    for arg in arguments {
        cmd.push(u16::from(b' '));
        quote_windows_arg(&mut cmd, arg);
    }
    cmd.push(u16::from(b' '));
    quote_windows_arg(&mut cmd, &target_norm);
    cmd.push(0);

    if cmd.len() > MAX_CMD_LINE_UTF16 {
        return Err(error(op, Kind::InvalidInput));
    }
    Ok(cmd)
}

impl OpenWithProvider for WindowsActions {
    fn open_with(
        &self,
        executable: &Path,
        arguments: &[String],
        target: &Path,
    ) -> Result<(), PlatformError> {
        let op = Op::OpenWith;
        let exe_norm = validate_open_with_executable(executable)?;
        let target_norm_str = validate_local_path(target, false, op)?;
        let target_norm = PathBuf::from(&target_norm_str);
        let _ = ensure_no_reparse_in_chain(&target_norm, true, op)?;

        let exe_wide = wide_non_empty(exe_norm.as_os_str(), op)?;
        let mut cmd_line = format_windows_command_line(&exe_norm, arguments, &target_norm)?;
        let work_dir_wide = open_with_working_dir(&exe_norm)
            .map(|parent| wide_non_empty(parent.as_os_str(), op))
            .transpose()?;

        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut proc_info = PROCESS_INFORMATION::default();
        // SAFETY: `exe_wide`, `cmd_line`, and optional `work_dir_wide` are NUL-terminated UTF-16
        // buffers; `cmd_line` is uniquely owned mutable storage required by CreateProcessW;
        // returned process/thread handles are immediately wrapped in OwnedHandle guards.
        unsafe {
            CreateProcessW(
                PCWSTR(exe_wide.as_ptr()),
                PWSTR(cmd_line.as_mut_ptr()),
                None,
                None,
                false,
                PROCESS_CREATION_FLAGS(0),
                None,
                match &work_dir_wide {
                    Some(dir) => PCWSTR(dir.as_ptr()),
                    None => PCWSTR::null(),
                },
                &startup,
                &mut proc_info,
            )
        }
        .map_err(|e| win_error(op, e))?;

        let _process = OwnedHandle(proc_info.hProcess);
        let _thread = OwnedHandle(proc_info.hThread);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_seconds_to_windows_ticks_validates_bounds() {
        // 1970-01-01T00:00:00Z -> 11644473600 * 10_000_000
        assert_eq!(
            unix_seconds_to_windows_ticks(0),
            Ok(116_444_736_000_000_000)
        );
        // 2025-01-01T00:00:00Z = 1735689600
        assert_eq!(
            unix_seconds_to_windows_ticks(1_735_689_600),
            Ok((1_735_689_600 + 11_644_473_600) * 10_000_000)
        );
        // On or before 1601-01-01 must fail closed.
        assert_eq!(
            unix_seconds_to_windows_ticks(-11_644_473_600),
            Err(error(Op::FileProperties, Kind::InvalidInput))
        );
        assert_eq!(
            unix_seconds_to_windows_ticks(-12_000_000_000),
            Err(error(Op::FileProperties, Kind::InvalidInput))
        );
        assert_eq!(
            unix_seconds_to_windows_ticks(i64::MAX),
            Err(error(Op::FileProperties, Kind::InvalidInput))
        );
    }

    #[test]
    fn validate_local_path_rejects_unc_device_traversal_bidi_and_reserved() {
        for bad in [
            "",
            "relative\\file.txt",
            "C:relative.txt",
            "\\root_relative.txt",
            r"\\server\share\file.txt",
            r"//server/share/file.txt",
            r"\\?\C:\Windows\notepad.exe",
            r"\\.\PhysicalDrive0",
            r"\??\C:\Windows\notepad.exe",
            r"C:\safe\..\escape.txt",
            r"C:\safe\.\dot.txt",
            r"C:\safe\CON.txt",
            r"C:\safe\NUL",
            r"C:\safe\trailing.",
            r"C:\safe\trailing ",
            "C:\\safe\\bad\u{202E}txt.exe",
            "C:\\safe\\bad\0nul.txt",
            r"C:\",
        ] {
            assert_eq!(
                validate_local_path(Path::new(bad), false, Op::OpenWith),
                Err(error(Op::OpenWith, Kind::InvalidInput)),
                "must reject {bad:?}"
            );
        }
        assert_eq!(
            validate_local_path(Path::new(r"C:\"), true, Op::OpenWith),
            Ok(r"C:\".to_owned())
        );
        assert_eq!(
            validate_local_path(Path::new("C:/Users/demo/文档.txt"), false, Op::OpenWith),
            Ok(r"C:\Users\demo\文档.txt".to_owned())
        );
    }
}
